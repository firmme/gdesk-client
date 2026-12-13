package fun.gblg.udphole;

import java.util.ArrayList;

public final class PointerTest {
    public static void main(String[] args) {
        ArrayList<String> events = new ArrayList<>();
        Pointer p = new Pointer(events::add, 5, 30);
        p.down(0, 0, 100, 100);
        p.move(25, 10, 100, 100);
        p.up();
        assert events.size() == 1;
        assert events.get(0).equals("{\"Move\":{\"seq\":1,\"x\":49151,\"y\":39321}}");
        p.down(5, 5, 100, 100);
        p.up();
        assert events.get(1).contains("[0,true,") && events.get(2).contains("[0,false,");
        assert p.x == .75f;
        events.clear();

        p.down(5, 5, 100, 100);
        p.hold();
        p.move(150, -300, 100, 100);
        p.cancel();
        p.up();
        assert events.size() == 3 && events.get(0).contains("[0,true,");
        assert p.x == 1 && p.y == 0;
        assert events.get(2).equals("\"Release\"");
        events.clear();

        p.direct = true;
        p.down(-5, 50, 100, 100);
        p.up();
        assert events.isEmpty();
        p.down(20, 25, 100, 100);
        p.move(90, 95, 100, 100);
        p.up();
        assert events.get(0).contains("\"x\":13107,\"y\":16384");
        assert events.get(2).contains("[0,false,");
        assert p.x == .9f && p.y == .95f;
        events.clear();

        p.down(40, 80, 100, 100);
        p.hold();
        p.up();
        assert events.get(0).contains("[1,true,") && events.get(1).contains("[1,false,");
        events.clear();
        p.down(40, 80, 100, 100);
        p.second(80);
        p.wheel(70);
        p.wheel(45);
        p.up();
        assert events.size() == 1 && events.get(0).contains("\"Wheel\":[-120,");
        System.out.println("Pointer tests passed");
    }
}
