package fun.gblg.udphole;

/** Pure Java; the transport is tested separately. Each new session starts without a grant. */
public final class AndroidHostControllerTest {
    private static int checks;
    private static void ok(boolean actual) {
        checks++;
        if (!actual) throw new AssertionError("check " + checks);
    }
    public static void main(String[] args) {
        AndroidHostController s = new AndroidHostController();
        ok(AndroidHostController.hostRole("android-host"));
        ok(!AndroidHostController.hostRole("android") && !AndroidHostController.hostRole("ios") && !AndroidHostController.hostRole(null));

        // A view request remains view even if an unexpected control grant arrives.
        s.begin(true, false, false);
        ok(s.android() && !s.inputsAllowed() && "view".equals(s.requestedMode()));
        s.status("control");
        ok(!s.inputsAllowed() && !s.request(true));
        ok(!s.screens(false, "control") && !s.inputsAllowed());
        ok(s.screens(true, "control") && !s.inputsAllowed());
        s.status("control");
        ok(!s.inputsAllowed());

        // View -> control needs a *live* grant, not a local toggle or repeated display header.
        ok(s.request(true) && s.pending() && !s.inputsAllowed());
        ok(!s.request(true));
        ok(s.screens(true, "control") && s.pending() && !s.inputsAllowed());
        s.status("view");
        ok(!s.pending() && !s.inputsAllowed());
        ok(s.request(true));
        s.status("control");
        ok(s.inputsAllowed() && !s.pending());
        ok(s.request(false) && !s.inputsAllowed());
        s.status("control");
        ok(!s.inputsAllowed());
        ok(s.request(true));
        ok(s.request(false) && !s.pending());
        s.status("control");
        ok(!s.inputsAllowed());

        // Explicit control is only exposed if the first authorized Screens confirms it.
        s.begin(true, false, true);
        ok(!s.inputsAllowed() && "control".equals(s.requestedMode()));
        s.screens(true, "control");
        ok(s.inputsAllowed());
        s.status("unknown-future-mode");
        ok(!s.inputsAllowed());
        s.begin(true, false, true);
        s.screens(true, null);
        ok(!s.inputsAllowed() && !s.wantsControl());

        // New peer/reroute: never retain a grant; allow ordinary desktop sessions afterwards.
        s.begin(false, true, true);
        ok(!s.desktop() && !s.android() && !s.inputsAllowed());
        s.status("control");
        ok(!s.inputsAllowed());
        s.screens(true, "view");
        ok(s.android() && !s.inputsAllowed());
        s.begin(false, true, false);
        ok(!s.inputsAllowed());
        ok(s.screens(false, "") && s.desktop() && !s.wantsControl());
        s.begin(false, true, true);
        ok(s.screens(false, "") && s.desktop() && s.wantsControl() && s.inputsAllowed());
        s.begin(false, false, true);
        ok(s.desktop() && s.inputsAllowed() && !s.screens(false, "") && !s.request(true));
        System.out.println("Android host controller access: " + checks + " checks passed");
    }
}
