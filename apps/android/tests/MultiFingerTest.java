package fun.gblg.udphole;
import java.util.ArrayList;
import java.util.Arrays;

public final class MultiFingerTest {
    private static MultiFinger start() {
        MultiFinger g=new MultiFinger(8,42,20,280,180);
        g.begin(0);
        g.second(30,30,130,30,40,true);
        return g;
    }

    private static MultiFinger three() {
        MultiFinger g=start();
        g.third(30,30,130,30,80,120,80,true);
        return g;
    }

    public static void main(String[] args) {
        MultiFinger g=start();
        g.observeTwo(32,33,132,32,false);
        g.firstLift(132,32);
        g.observeRemaining(134,32);
        assert g.finish(145)==MultiFinger.Action.RIGHT_CLICK;
        assert g.midpointX()==80 && g.midpointY()==30;
        assert g.finish(149)==MultiFinger.Action.NONE;

        g=start();
        g.observeTwo(40,30,140,30,true);
        g.firstLift(140,30);
        assert g.finish(139)==MultiFinger.Action.NONE;
        g=start();
        g.observeTwo(45,30,117,30,true);
        g.firstLift(117,30);
        assert g.finish(139)==MultiFinger.Action.NONE;
        g=start();
        g.firstLift(130,30);
        g.observeRemaining(160,30);
        assert g.finish(140)==MultiFinger.Action.NONE;
        g=start();
        g.firstLift(130,30);
        assert g.finish(290)==MultiFinger.Action.NONE;

        g=three();
        g.observeThree(83,33,192,30,140,120);
        g.observeThree(-25,30,70,30,20,120);
        g.firstLift(70,30);
        assert g.finish(300)==MultiFinger.Action.FORWARD;
        assert g.finish(302)==MultiFinger.Action.NONE;

        g=three();
        g.observeThree(-25,30,70,30,20,120);
        g.firstLift(70,30);
        assert g.finish(200)==MultiFinger.Action.BACK;
        g=three();
        g.observeThree(55,53,106,53,80,90);
        g.firstLift(106,53);
        assert g.finish(210)==MultiFinger.Action.TASKS;

        g=three();
        g.observeThree(20,20,140,20,80,150); // spreading out does not launch Tasks
        g.firstLift(140,20);
        assert g.finish(240)==MultiFinger.Action.NONE;
        g=three();
        g.observeThree(30,90,130,90,80,180); // vertical swipe remains unassigned
        g.firstLift(130,90);
        assert g.finish(240)==MultiFinger.Action.NONE;
        g=three();
        g.observeThree(0,0,130,30,80,120); // one finger moving is not a three-finger swipe
        g.firstLift(130,30);
        assert g.finish(240)==MultiFinger.Action.NONE;
        g=three();
        g.observeThree(83,33,192,30,140,120);
        g.cancel();
        g.firstLift(192,30);
        assert g.finish(240)==MultiFinger.Action.NONE;

        g=start();
        g.observeTwo(37,39,134,38,true);
        g.third(30,30,130,30,80,120,120,true);
        g.observeThree(83,33,192,30,140,120);
        g.firstLift(192,30);
        assert g.finish(240)==MultiFinger.Action.NONE;

        assert Arrays.equals(MultiFinger.shortcut(MultiFinger.Action.BACK,false,false),new int[]{18,37});
        assert Arrays.equals(MultiFinger.shortcut(MultiFinger.Action.FORWARD,true,false),new int[]{91,221});
        assert Arrays.equals(MultiFinger.shortcut(MultiFinger.Action.TASKS,true,false),new int[]{17,38});
        assert Arrays.equals(MultiFinger.shortcut(MultiFinger.Action.TASKS,false,false),new int[]{91,9});
        assert MultiFinger.shortcut(MultiFinger.Action.TASKS,false,true)==null;

        ArrayList<String> events=new ArrayList<>();
        Pointer pointer=new Pointer(events::add,8,36);
        pointer.direct=true;
        pointer.down(20,20,100,100);
        assert pointer.multitapEligible();
        pointer.second(50,40);
        pointer.up();
        pointer.rightClick(50,40,100,100);
        assert events.size()==2 && events.get(0).contains("[1,true,")
                && events.get(1).contains("[1,false,") && events.get(0).contains("\"x\":32768,\"y\":26214");
        pointer.rightClick(150,40,100,100);
        assert events.size()==2;
        pointer.direct=false;
        pointer.rightClick(80,80,100,100);
        assert events.size()==4 && events.get(2).contains("\"x\":32768,\"y\":26214");

        events.clear();
        pointer.direct=true;
        pointer.down(20,20,100,100);
        pointer.move(50,50,100,100); // already dragging: may scroll, but can't right click
        assert !pointer.multitapEligible();
        pointer.second(55,60);
        pointer.up();
        assert events.size()==3 && events.get(2).contains("[0,false,");
        System.out.println("Multi-finger gesture and input event tests passed");
    }
}
