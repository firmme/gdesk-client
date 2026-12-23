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
        double fps = (decoded - baseDecoded) * 1000.0 / ms;
        double mbps = (bytes - baseBytes) * .008 / ms;
        last = skipped > 0
                ? String.format(Locale.ROOT, "%.0f FPS · %.2f Mbps · 丢帧 %d", fps, mbps, skipped)
                : String.format(Locale.ROOT, "%.0f FPS · %.2f Mbps", fps, mbps);
        started = now;
        baseBytes = bytes;
        baseReceived = received;
        baseDecoded = decoded;
        return last;
    }
}
