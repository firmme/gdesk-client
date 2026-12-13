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
            track = new AudioTrack.Builder().setAudioFormat(new AudioFormat.Builder()
                    .setSampleRate(48000).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                    .setBufferSizeInBytes(Math.max(min, 7680)).build();
            track.play();
        } catch (Exception e) { close(); throw e; }
    }

    void push(byte[] packet) {
        int i = codec.dequeueInputBuffer(0);
        if (i >= 0) {
            codec.getInputBuffer(i).put(packet);
            codec.queueInputBuffer(i, 0, packet.length, pts, 0);
        }
        pts += 10000;
        while ((i = codec.dequeueOutputBuffer(info, 0)) >= 0) {
            try {
                track.write(codec.getOutputBuffer(i), info.size, AudioTrack.WRITE_NON_BLOCKING);
            } finally { codec.releaseOutputBuffer(i, false); }
        }
    }

    public void close() {
        if (track != null) track.release();
        codec.release();
    }
}
