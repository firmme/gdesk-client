package fun.gblg.udphole;

import android.media.*;
import java.nio.ByteBuffer;

// The desktop sends one 10 ms stereo Opus packet per datagram. Never wait
// for an audio buffer on the QUIC thread.
final class Sound implements AutoCloseable {
    private final MediaCodec codec;
    private AudioTrack track;
    private final MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
    private long pts;
    private volatile boolean closed;

    Sound() throws Exception {
        MediaFormat format = MediaFormat.createAudioFormat("audio/opus", 48000, 2);
        format.setByteBuffer("csd-0", ByteBuffer.wrap(new byte[]{
            'O','p','u','s','H','e','a','d',1,2,0,0,(byte)128,(byte)187,0,0,0,0,0}));
        format.setByteBuffer("csd-1", ByteBuffer.allocate(8));
        format.setByteBuffer("csd-2", ByteBuffer.allocate(8));
        codec = MediaCodec.createDecoderByType("audio/opus");
        try {
            codec.configure(format, null, null, 0);
            codec.start();
            int min = AudioTrack.getMinBufferSize(48000, AudioFormat.CHANNEL_OUT_STEREO,
                    AudioFormat.ENCODING_PCM_16BIT);
            track = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_UNKNOWN)
                            .build())
                    .setAudioFormat(new AudioFormat.Builder()
                            .setSampleRate(48000).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                    .setBufferSizeInBytes(Math.max(Math.max(min, 0), 7680))
                    .build();
            track.play();
        } catch (Exception e) { close(); throw e; }
    }

    void push(byte[] packet) {
        if (closed || packet == null || packet.length == 0) return;
        int i = codec.dequeueInputBuffer(0);
        if (i >= 0) {
            ByteBuffer in = codec.getInputBuffer(i);
            if (in != null && packet.length <= in.capacity()) {
                in.clear();
                in.put(packet);
                codec.queueInputBuffer(i, 0, packet.length, pts, 0);
            }
        }
        pts += 10000;
        while ((i = codec.dequeueOutputBuffer(info, 0)) >= 0) {
            try {
                ByteBuffer out = codec.getOutputBuffer(i);
                if (out != null && info.size > 0 && track != null) {
                    out.position(info.offset);
                    out.limit(info.offset + info.size);
                    track.write(out, info.size, AudioTrack.WRITE_NON_BLOCKING);
                }
            } finally { codec.releaseOutputBuffer(i, false); }
        }
    }

    public void close() {
        if (closed) return;
        closed = true;
        AudioTrack t = track;
        track = null;
        if (t != null) {
            try { t.stop(); } catch (Throwable ignored) {}
            try { t.release(); } catch (Throwable ignored) {}
        }
        try { codec.stop(); } catch (Throwable ignored) {}
        try { codec.release(); } catch (Throwable ignored) {}
    }
}
