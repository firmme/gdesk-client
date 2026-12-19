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

// Feed access units on the network thread. Drain independently so even a
// single frame on an otherwise idle desktop receives its acknowledgement.
final class Decoder implements AutoCloseable {
    private volatile MediaCodec codec;
    private final Surface surface;
    private final MediaFormat format;
    private final Runnable decoded, presented;
    private boolean revealed;
    private final Consumer<Exception> failed;
    private final CountDownLatch first = new CountDownLatch(1);
    private Thread drain;
    private volatile boolean running = true;
    private long pts;

    Decoder(Surface surface, int width, int height, byte[] config, Runnable decoded,
            Runnable presented, Consumer<Exception> failed) throws Exception {
        this.surface = surface;
        this.decoded = decoded;
        this.presented = presented;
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
        start(MediaCodec.createDecoderByType("video/avc"));
    }

    private void start(MediaCodec decoder) {
        codec = decoder;
        running = true;
        try {
            codec.configure(format, surface, null, 0);
            codec.setOnFrameRenderedListener((source, pts, nanoTime) -> reveal(source), main);
            codec.start();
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
    void push(byte[] frame) throws Exception {
        queue(frame);
        if (pts != 33333 || first.await(600, TimeUnit.MILLISECONDS)) return;
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (info.isEncoder() || info.getName().equals(codec.getName())) continue;
            boolean software = android.os.Build.VERSION.SDK_INT >= 29 ? info.isSoftwareOnly()
                    : info.getName().startsWith("OMX.google.");
            if (!software || !Arrays.asList(info.getSupportedTypes()).contains("video/avc")) continue;
            close();
            if (android.os.Build.VERSION.SDK_INT >= 29) format.removeKey("low-latency");
            start(MediaCodec.createByCodecName(info.getName()));
            pts = 0;
            // A late hardware output already delivered the first ACK. Decode
            // the keyframe again to prime the new reference chain without a second ACK.
            replay = first.getCount() == 0;
            queue(frame);
            if (!first.await(1500, TimeUnit.MILLISECONDS)) throw new IllegalStateException("首帧解码超时");
            return;
        }
        if (!first.await(1000, TimeUnit.MILLISECONDS)) throw new IllegalStateException("首帧解码超时");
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
        int index = codec.dequeueInputBuffer(250000);
        if (index < 0) throw new IllegalStateException("视频解码超时");
        ByteBuffer buffer = codec.getInputBuffer(index);
        buffer.clear();
        buffer.put(frame);
        codec.queueInputBuffer(index, 0, frame.length, pts, 0);
        pts += 33333;
    }

    public void close() {
        running = false;
        if (codec == null) return;
        try { if (drain != null) drain.join(); }
        catch (InterruptedException ex) { Thread.currentThread().interrupt(); }
        codec.release();
        codec = null;
    }
}
