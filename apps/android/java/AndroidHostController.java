package fun.gblg.udphole;

/** Per connection: a local preference or request is never a remote control grant. */
final class AndroidHostController {
    enum Target { DESKTOP, UNRESOLVED, ANDROID }
    private Target target = Target.DESKTOP;
    private boolean requested, granted, pending, identified;

    static boolean hostRole(String role) { return "android-host".equals(role); }

    void begin(boolean knownAndroid, boolean unknownAssist, boolean wantControl) {
        target = knownAndroid ? Target.ANDROID : unknownAssist ? Target.UNRESOLVED : Target.DESKTOP;
        requested = wantControl;
        granted = pending = identified = false;
    }

    boolean android() { return target == Target.ANDROID; }
    boolean desktop() { return target == Target.DESKTOP; }
    boolean identified() { return identified; }
    boolean pending() { return pending; }
    boolean wantsControl() { return requested; }
    boolean inputsAllowed() { return desktop() || (android() && requested && granted); }
    String requestedMode() { return requested ? "control" : "view"; }

    /** True only when the caller must reconcile the local input mode. */
    boolean screens(boolean androidHeader, String actualMode) {
        if (androidHeader) {
            target = Target.ANDROID;
            if (!identified) {
                identified = true;
                status(actualMode);
                return true;
            }
            // Subsequent Screens also follows encoder/display changes; it is not
            // an answer to an outstanding upgrade. Only the access event grants it.
            if (granted && !"control".equals(actualMode)) status(actualMode);
            return true;
        }
        if (target == Target.UNRESOLVED) {
            target = Target.DESKTOP;
            identified = true;
            return true;
        }
        // A missing Android marker cannot turn a known Android device into a PC.
        return false;
    }

    boolean request(boolean control) {
        if (!android() || !identified || (control ? (granted || pending) : (!granted && !pending))) return false;
        requested = control;
        granted = false; // stop sending before the downgrade goes on the wire
        pending = control;
        return true;
    }

    void status(String mode) {
        if (!android() || !identified) return;
        boolean approved = requested && "control".equals(mode);
        granted = approved;
        requested = approved; // a late unsolicited grant cannot undo a denial or downgrade
        pending = false;
    }
}
