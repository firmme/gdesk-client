package fun.gblg.udphole;

public final class SessionOrientationPolicyTest {
    public static void main(String[] args) {
        var p = SessionOrientationPolicy.Direction.PORTRAIT;
        var l = SessionOrientationPolicy.Direction.LANDSCAPE;
        var sys = SessionOrientationPolicy.Direction.SYSTEM;
        var keep = SessionOrientationPolicy.Direction.KEEP;
        assert SessionOrientationPolicy.entry(false,true,false,false)==l;
        assert SessionOrientationPolicy.entry(false,false,false,false)==p;
        assert SessionOrientationPolicy.entry(false,true,true,false)==sys;
        assert SessionOrientationPolicy.entry(false,true,true,true)==l;
        assert SessionOrientationPolicy.entry(true,true,false,true)==sys;
        assert SessionOrientationPolicy.reset(false,true,true)==keep;
        assert SessionOrientationPolicy.reset(false,true,false)==p;
        assert SessionOrientationPolicy.reset(true,true,false)==sys;
        assert SessionOrientationPolicy.reset(false,false,false)==keep;
        assert SessionOrientationPolicy.upright(359);
        assert SessionOrientationPolicy.upright(180);
        assert !SessionOrientationPolicy.upright(90);
        assert !SessionOrientationPolicy.upright(-1);
        System.out.println("PASS session entry, retained retry, final exit and device orientation");
    }
}
