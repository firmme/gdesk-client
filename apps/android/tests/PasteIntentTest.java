package fun.gblg.udphole;

public final class PasteIntentTest {
    private static void expect(boolean value) {if(!value) throw new AssertionError();}
    public static void main(String[] args) {
        PasteIntent intent=new PasteIntent();
        intent.arm(12,5);
        expect(!intent.take(11,5,true));
        expect(intent.take(12,5,true));
        expect(!intent.take(12,5,true)); // duplicate acknowledgement
        intent.arm(12,5);
        expect(!intent.take(12,6,true)); // local clipboard changed
        intent.arm(12,6);
        expect(!intent.take(12,6,false)); // focus or consent lost
        expect(!intent.take(12,6,true));
        intent.arm(13,7);
        intent.cancel();
        expect(!intent.take(13,7,true));
        System.out.println("PasteIntent: 7 session, generation, focus and cancellation checks passed");
    }
}
