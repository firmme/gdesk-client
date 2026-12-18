package fun.gblg.udphole;

import java.util.Locale;

// MediaCodec output counts are not display or network-drop counts.
final class SessionMetrics {
    private long started, bytes, received, decoded, baseBytes, baseReceived, baseDecoded;
    private long receivedBeforeReset, decodedBeforeReset;
    private String last = "";

    synchronized void streamChanged() {
        receivedBeforeReset = received;
        decodedBeforeReset = decoded;
    }
    synchronized void receive(int size) { received++; bytes += size; }
    synchronized void decoded() { decoded++; }

    synchronized String sample(long now) {
        if (started == 0) {
            started = now;
            baseBytes = bytes;
            baseReceived = received;
            baseDecoded = decoded;
        }
        long ms = now - started;
        if (ms < 950) return last;
        long skipped = Math.max(0, receivedBeforeReset - decodedBeforeReset);
        last = String.format(Locale.ROOT,
                "收到 %.1f 帧/秒 · 解码 %.1f 帧/秒\n视频 %.2f Mbps · 换流未输出 %d 帧",
                (received - baseReceived) * 1000.0 / ms,
                (decoded - baseDecoded) * 1000.0 / ms,
                (bytes - baseBytes) * .008 / ms, skipped);
        started = now;
        baseBytes = bytes;
        baseReceived = received;
        baseDecoded = decoded;
        return last;
    }
}
