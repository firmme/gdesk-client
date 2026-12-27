package fun.gblg.udphole;

/** One bounded repair of a rejected or one-pixel IME show request. */
final class ImeOpenRecovery {
    enum Action { KEEP, RETRY, FAILED }
    private boolean retried;
    void begin() { retried=false; }
    boolean retried() { return retried; }
    Action check(boolean visible,int coverage,boolean typing) {
        // Zero is a valid floating IME. Positive one-pixel occlusion is the
        // observed OEM false-visible state. Never disturb active composition.
        if(typing || (visible && coverage!=1)) return Action.KEEP;
        if(retried) return Action.FAILED;
        retried=true;
        return Action.RETRY;
    }
}
