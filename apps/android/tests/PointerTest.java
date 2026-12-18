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
        p.direct=false;
        events.clear();
        p.down(30,30,30,30,100,100,100,300,24);
        p.up(130);
        p.down(31,30,31,30,100,100,211,300,24);
        p.up(230);
        assert events.size()==4;
        assert events.stream().noneMatch(s->s.contains("[1,") || s.contains("Move"));
        events.clear();

        p.down(30,30,30,30,100,100,600,300,24);
        p.up(630);
        p.down(32,30,32,30,100,100,710,300,24);
        p.hold();
        p.move(55,43,55,43,100,100);
        assert p.isDragging() && events.get(2).contains("[0,true,");
        p.followPan(10,0,100,100);
        assert events.get(4).contains("Move");
        p.second(42);
        p.up(800);
        assert events.size()==6 && events.get(5).contains("[0,false,");
        assert !p.isDragging();
        events.clear();

        p.down(30,30,30,30,100,100,1200,300,24);
        p.up(1220);
        p.down(31,31,31,31,100,100,1280,300,24);
        p.move(65,64,65,64,100,100);
        p.cancel();
        p.up(1350);
        assert events.get(4).equals("\"Release\"") && events.size()==5;
        events.clear();
        p.down(31,31,31,31,100,100,1380,300,24);
        p.move(60,60,60,60,100,100);
        p.up(1420);
        assert events.size()==1 && events.get(0).contains("Move");
        System.out.println("Pointer tests passed");
    }
}
