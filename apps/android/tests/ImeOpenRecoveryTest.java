package fun.gblg.udphole;

public final class ImeOpenRecoveryTest {
    public static void main(String[] args) {
        ImeOpenRecovery r=new ImeOpenRecovery();
        assert r.check(true,1062,false)==ImeOpenRecovery.Action.KEEP;
        assert r.check(true,0,false)==ImeOpenRecovery.Action.KEEP; // floating IME
        assert r.check(true,1,true)==ImeOpenRecovery.Action.KEEP; // typing stays alive
        assert r.check(true,1,false)==ImeOpenRecovery.Action.RETRY;
        assert r.retried();
        assert r.check(true,1062,false)==ImeOpenRecovery.Action.KEEP;
        assert r.check(true,1,false)==ImeOpenRecovery.Action.FAILED;
        r.begin();
        assert r.check(false,0,false)==ImeOpenRecovery.Action.RETRY;
        assert r.check(false,0,false)==ImeOpenRecovery.Action.FAILED;
        r.begin();
        assert !r.retried();
        assert r.check(true,1,false)==ImeOpenRecovery.Action.RETRY;
        assert r.check(true,0,false)==ImeOpenRecovery.Action.KEEP;
        System.out.println("IME open recovery tests passed");
    }
}
