package fun.gblg.udphole;

import android.media.MediaCodec;
import android.media.MediaFormat;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.function.Consumer;
import java.util.function.BooleanSupplier;

// Feed access units on the network thread. Drain independently so even a
// single frame on an otherwise idle desktop receives its acknowledgement.
final class Decoder implements AutoCloseable {
    private volatile MediaCodec codec;
    private final Surface surface;
    private final MediaFormat format;
    private final Runnable decoded, presented;
    private final java.util.function.LongConsumer rendered;
    private boolean revealed;
    private final Consumer<Exception> failed;
    private final CountDownLatch first = new CountDownLatch(1);
    private Thread drain;
    private volatile boolean running = true;
    private final byte[] configuration;
    private long pts, firstPts;

    Decoder(Surface surface, int width, int height, byte[] config, Runnable decoded,
            Runnable presented, java.util.function.LongConsumer rendered, Consumer<Exception> failed, Decoder previous) throws Exception {
        this.configuration = config.clone();
        this.surface = surface;
        this.decoded = decoded;
        this.presented = presented;
        this.rendered = rendered;
        this.failed = failed;
        format = MediaFormat.createVideoFormat("video/avc", width, height);
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 4 * 1024 * 1024);
        if (android.os.Build.VERSION.SDK_INT >= 30) format.setInteger("low-latency", 1);
        if (config.length > 0) {
            int pps = 0;
            for (int i = 0; i + 4 < config.length; i++) {
                if (config[i] == 0 && config[i+1] == 0 && config[i+2] == 1
                        && (config[i+3] & 31) == 8) {
                    pps = i > 0 && config[i-1] == 0 ? i-1 : i;
                    break;
                }
            }
            if (pps == 0) throw new IllegalArgumentException("视频缺少 PPS");
            format.setByteBuffer("csd-0", ByteBuffer.wrap(Arrays.copyOf(config, pps)));
            format.setByteBuffer("csd-1", ByteBuffer.wrap(Arrays.copyOfRange(config, pps, config.length)));
        }
        // Each stream begins with an IDR. Reuse a configured decoder only
        // when its surface, dimensions and parameter sets are identical.
        MediaCodec warm = previous == null ? null : previous.detach(surface, width, height, config);
        if (warm != null) {
            firstPts = pts = previous.pts;
            try {
                start(warm, true);
                return;
            } catch (RuntimeException ignored) {
                firstPts = pts = 0;
            }
        }
        start(MediaCodec.createDecoderByType("video/avc"), false);
    }

    // Runs on the serial decode executor. No queued output or acknowledgement
    // from the previous generation may be attributed to the new stream.
    private MediaCodec detach(Surface next, int width, int height, byte[] config) {
        if (running && codec != null && surface == next && first.getCount() == 0
                && format.getInteger(MediaFormat.KEY_WIDTH) == width
                && format.getInteger(MediaFormat.KEY_HEIGHT) == height
                && Arrays.equals(config, configuration)) {
            running = false;
            try {
                drain.join(100);
                if (!drain.isAlive()) {
                    MediaCodec current = codec;
                    current.flush();
                    codec = null;
                    return current;
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            } catch (IllegalStateException ignored) {}
        }
        close();
        return null;
    }

    private void start(MediaCodec decoder, boolean warm) {
        if (surface == null || !surface.isValid()) {
            decoder.release();
            throw new IllegalStateException("视频渲染表面未就绪");
        }
        codec = decoder;
        running = true;
        try {
            if (!warm) codec.configure(format, surface, null, 0);
            codec.setOnFrameRenderedListener((source, timestamp, nanoTime) -> {
                if (running && source == codec && timestamp >= firstPts) {
                    rendered.accept(nanoTime);
                    reveal(source);
                }
            }, main);
            if (!warm) codec.start();
        } catch (Exception ex) {
            close();
            throw ex;
        }
        drain = new Thread(() -> {
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            try {
                while (running) {
                    int index = codec.dequeueOutputBuffer(info, 20000);
                    if (index >= 0) {
                        codec.releaseOutputBuffer(index, true);
                        if (replay) replay = false;
                        else if (running) {
                            if (first.getCount() != 0) {
                                // Some codecs batch render callbacks until a second
                                // frame. An idle app may only ever send the first.
                                main.postDelayed(() -> reveal(decoder), 250);
                            }
                            first.countDown();
                            decoded.run();
                        }
                    }
                }
            } catch (Exception ex) {
                if (running) failed.accept(ex);
            }
        }, "avc-output");
        drain.start();
    }

    // The sender deliberately waits for one real decode ACK before feeding
    // more frames. Some codecs buffer an entire reorder window despite low-latency.
    void push(byte[] frame, BooleanSupplier current) throws Exception {
        if (!running || codec == null) return;
        queue(frame);
        if (pts - firstPts != 33333 || !firstTimedOut(first, current, 600)) return;
        String currentName = codec != null ? codec.getName() : "";
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (info.isEncoder() || info.getName().equals(currentName)) continue;
            boolean software = android.os.Build.VERSION.SDK_INT >= 29 ? info.isSoftwareOnly()
                    : info.getName().startsWith("OMX.google.");
            if (!software || !Arrays.asList(info.getSupportedTypes()).contains("video/avc")) continue;
            close();
            if (!current.getAsBoolean()) return;
            if (android.os.Build.VERSION.SDK_INT >= 29) format.removeKey("low-latency");
            try {
                start(MediaCodec.createByCodecName(info.getName()), false);
            } catch (Exception ignored) {
                close();
                continue;
            }
            firstPts = pts = 0;
            // A late hardware output already delivered the first ACK. Decode
            // the keyframe again to prime the new reference chain without a second ACK.
            replay = first.getCount() == 0;
            queue(frame);
            if (firstTimedOut(first, current, 1500)) throw new IllegalStateException("首帧解码超时");
            return;
        }
        if (firstTimedOut(first, current, 1000)) throw new IllegalStateException("首帧解码超时");
    }

    // The decode executor is serial. Do not make a newer stream wait for
    // obsolete hardware and software decoder timeouts on each rotation.
    static boolean firstTimedOut(CountDownLatch first, BooleanSupplier current, int millis)
            throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(millis);
        while (current.getAsBoolean()) {
            long remaining = deadline - System.nanoTime();
            if (remaining <= 0) return first.getCount() != 0;
            if (first.await(Math.min(remaining, TimeUnit.MILLISECONDS.toNanos(20)),
                    TimeUnit.NANOSECONDS)) return false;
        }
        return false;
    }

    private final android.os.Handler main = new android.os.Handler(android.os.Looper.getMainLooper());
    private void reveal(MediaCodec source) {
        if (running && source == codec && !revealed) {
            revealed = true;
            presented.run();
        }
    }

    private volatile boolean replay;

    private void queue(byte[] frame) {
        MediaCodec current = codec;
        if (!running || current == null) return;
        int index = current.dequeueInputBuffer(250000);
        if (index < 0) throw new IllegalStateException("视频解码超时");
        ByteBuffer buffer = current.getInputBuffer(index);
        if (buffer == null) throw new IllegalStateException("解码缓冲区不可用");
        if (frame.length > buffer.capacity()) throw new IllegalStateException("视频帧超出解码缓冲区");
        buffer.clear();
        buffer.put(frame);
        current.queueInputBuffer(index, 0, frame.length, pts, 0);
        pts += 33333;
    }

    public void close() {
        running = false;
        MediaCodec current = codec;
        if (current == null) return;
        try { if (drain != null && drain != Thread.currentThread()) drain.join(1000); }
        catch (InterruptedException ex) { Thread.currentThread().interrupt(); }
        try { current.stop(); } catch (Throwable ignored) {}
        try { current.release(); } catch (Throwable ignored) {}
        codec = null;
    }
}
