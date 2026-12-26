package fun.gblg.udphole;

import java.util.Locale;

// MediaCodec output counts are not display or network-drop counts.
final class SessionMetrics {
    private long started, bytes, received, decoded, baseBytes, baseReceived, baseDecoded;
    private long receivedBeforeReset, decodedBeforeReset;
    private long rendered, baseRendered, lastRenderNS;
    private int streams;
    private final java.util.ArrayDeque<Long> intervals = new java.util.ArrayDeque<>();
    private String last = "", compact = "";

    synchronized String compact() { return compact; }

    synchronized void streamChanged() {
        streams++;
        receivedBeforeReset = received;
        decodedBeforeReset = decoded;
        // A replacement codec may report a new render clock origin. Only
        // reject out-of-order timestamps within one stream generation.
        lastRenderNS = 0;
    }
    synchronized void receive(int size) { received++; bytes += size; }
    synchronized void decoded() { decoded++; }
    // MediaCodec reports the actual render timestamp; not a SurfaceFlinger display-vsync counter.
    synchronized void rendered(long nanoTime) {
        if (nanoTime <= 0 || nanoTime <= lastRenderNS) return;
        if (lastRenderNS > 0) {
            if (intervals.size() >= 120) intervals.removeFirst();
            intervals.addLast(nanoTime-lastRenderNS);
        }
        rendered++; lastRenderNS=nanoTime;
    }

    synchronized String sample(long now) {
        if (started == 0) {
            started = now;
            baseBytes = bytes;
            baseReceived = received;
            baseDecoded = decoded;
            baseRendered = rendered;
        }
        long ms = now - started;
        if (ms < 950) return last;
        long skipped = Math.max(0, receivedBeforeReset - decodedBeforeReset);
        double fps = (decoded - baseDecoded) * 1000.0 / ms;
        double mbps = (bytes - baseBytes) * .008 / ms;
        double renderFPS = (rendered-baseRendered) * 1000.0 / ms;
        java.util.ArrayList<Long> sorted = new java.util.ArrayList<>(intervals);
        java.util.Collections.sort(sorted);
        double p95 = sorted.isEmpty()?0:sorted.get((int)Math.ceil(sorted.size()*.95)-1)/1e6;
        // A vendor decoder may omit render callbacks. Don't report these
        // unavailable samples as a measured zero display FPS.
        String renderRate = fps>0 && renderFPS==0 ? "—" : String.format(Locale.ROOT,"%.0f",renderFPS);
        last = String.format(Locale.ROOT,"解码 %.0f / 渲染 %s FPS · %.2f Mbps\n渲染 P95 %.1f ms · 流重建 %d",fps,renderRate,mbps,p95,Math.max(0,streams-1));
        if(skipped>0)last += " · 未解码 "+skipped;
        String rate = mbps < 1 ? String.format(Locale.ROOT,"%.0f Kbps",mbps*1000) : String.format(Locale.ROOT,"%.1f Mbps",mbps);
        compact = (renderRate.equals("—") ? String.format(Locale.ROOT,"%.0f 解码 FPS",fps) : renderRate+" FPS")+" · "+rate;
        started = now;
        baseBytes = bytes;
        baseReceived = received;
        baseDecoded = decoded;
        baseRendered = rendered;
        return last;
    }
}
