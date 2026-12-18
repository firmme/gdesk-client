package fun.gblg.udphole;

public final class GestureMotionTest {
    public static void main(String[] args) {
        GestureMotion fingers=new GestureMotion(6,12);
        fingers.begin(40,50,100,50);
        assert fingers.update(41,54,100,52)==GestureMotion.Intent.UNDECIDED;
        assert fingers.update(45,63,102,68)==GestureMotion.Intent.TRANSLATE;
        assert fingers.update(5,70,150,75)==GestureMotion.Intent.TRANSLATE;

        fingers.begin(40,50,100,50);
        assert fingers.update(39,51,101,51)==GestureMotion.Intent.UNDECIDED;
        assert fingers.update(32,52,110,52)==GestureMotion.Intent.PINCH;
        assert fingers.update(45,122,115,122)==GestureMotion.Intent.PINCH;

        fingers.begin(40,50,100,50);
        assert fingers.update(50,50,90,50)==GestureMotion.Intent.PINCH;
        assert GestureMotion.edgeVelocity(100,200,40,500)==0;
        assert GestureMotion.edgeVelocity(20,200,40,500)==125;
        assert GestureMotion.edgeVelocity(180,200,40,500)==-125;
        assert GestureMotion.clampOffset(200,300,200)==50;

        float center=GestureMotion.center(-200,1000,400);
        assert Math.abs(center-.7f)<.0001;
        assert Math.abs(GestureMotion.offset(center,800,300)+160)<.0001;
        assert GestureMotion.offset(center,600,650)==0;
        assert Math.abs(GestureMotion.offset(center,1000,400)+200)<.0001;
        System.out.println("Gesture intent and viewport tests passed");
    }
}
