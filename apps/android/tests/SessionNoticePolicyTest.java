package fun.gblg.udphole;

public final class SessionNoticePolicyTest {
    public static void main(String[] args){
        assert !SessionNoticePolicy.suppress(300_999,1000,2000);
        assert SessionNoticePolicy.suppress(301_000,1000,2000);
        assert SessionNoticePolicy.suppress(301_000,0,1000);
        assert !SessionNoticePolicy.suppress(600_000,0,599_999);
        assert !SessionNoticePolicy.suppress(600_000,0,0);
        System.out.println("PASS stale disconnect notice, five-minute boundary, and fresh notices");
    }
}
