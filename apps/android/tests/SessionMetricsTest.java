package fun.gblg.udphole;
public final class SessionMetricsTest {
    public static void main(String[] args) {
        SessionMetrics m=new SessionMetrics();
        m.streamChanged();m.sample(1000);
        for(int i=0;i<30;i++){
            m.receive(8000);m.decoded();
            m.rendered(1_000_000_000L+i*33_333_333L);
        }
        String stable=m.sample(2000);
        assert stable.contains("解码 30 / 渲染 30 FPS") : stable;
        assert stable.contains("1.92 Mbps") : stable;
        assert stable.contains("P95 33.3 ms") : stable;
        assert stable.contains("流重建 0") : stable;
        assert m.compact().equals("30 FPS · 1.9 Mbps") : m.compact();
        m.streamChanged();
        m.receive(500);m.decoded();m.rendered(3_000_000_000L);
        m.rendered(2_000_000_000L); // out-of-order callback ignored
        String next=m.sample(3000);
        assert next.contains("解码 1 / 渲染 1 FPS") : next;
        assert next.contains("流重建 1") : next;
        m.streamChanged();m.decoded();m.rendered(500_000_000L);
        String resetClock=m.sample(4000);
        assert resetClock.contains("解码 1 / 渲染 1 FPS") : resetClock;
        m.decoded();
        String noCallback=m.sample(5000);
        assert noCallback.contains("解码 1 / 渲染 — FPS") : noCallback;
        assert m.compact().equals("1 解码 FPS · 0 Kbps") : m.compact();
        System.out.println("PASS media HUD frame rates, bitrate, P95, stream count and missing render callbacks");
    }
}
