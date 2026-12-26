package fun.gblg.udphole;

import java.util.ArrayList;

public final class PointerTest {
    public static void main(String[] args) {
        for(float density:new float[]{1,2,3,3.5f}){
            float scale=Pointer.cursorArrowScale(density);
            assert Math.abs(21*scale/density-16)<.001;
            assert Math.abs(20*Pointer.cursorShapeScale(density)/density-16)<.001;
            for(float zoom:new float[]{1,2,4,6}){
                float at=100*zoom;
                assert Pointer.cursorArrowDirection(at,at+100,21,scale)==scale;
                assert Pointer.cursorArrowDirection(at,at+1,21,scale)==-scale;
            }
        }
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
        p.second(40,80);
        p.wheel(40,70,false,false);
        p.wheel(40,45,false,false);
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
        p.second(55,42);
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
        events.clear();
        p.x = p.y = .5f;
        p.down(50,10,50,-30,100,100,2000,300,24);
        p.move(60,30,60,-10,100,100);
        p.up(2100);
        assert events.size()==1 && events.get(0).contains("\"x\":39321,\"y\":45875");
        p.down(80,5,80,-35,100,100,3000,300,24);
        p.up(3100);
        assert events.size()==3 && events.get(1).contains("[0,true,")
                && events.get(2).contains("[0,false,");
        assert events.get(1).contains("\"x\":39321,\"y\":45875");
        p.down(120,50,120,50,100,100,4000,300,24);
        p.second(120,50);
        p.wheel(120,83,false,false);
        p.up(4150);
        assert events.size()==4 && events.get(3).contains("\"Wheel\":[120,");
        p.direct=true;
        p.down(80,5,80,-35,100,100,5000,300,24);
        p.move(85,90,85,50,100,100);
        p.up(5100);
        assert events.size()==4 : "Black bars must not inject in direct-touch mode";
        for(int[] size:new int[][]{{1260,2696},{2696,1260},{1260,2696}}) {
            int w=size[0], h=size[1];
            for(int x:new int[]{0,w-1}) for(int y:new int[]{0,h-1}) {
                events.clear();
                p.down(x+23,y+48,x,y,w,h,6000,300,24);
                p.up(6050);
                String point="\"x\":"+Math.round(x/(float)w*65535)+",\"y\":"+Math.round(y/(float)h*65535);
                assert events.size()==2 && events.get(0).contains(point) && events.get(1).contains(point);
            }
        }
        events.clear();
        p.direct=false;
        p.down(50,50,100,100);
        p.second(50,50);
        p.wheel(65,60,true,false);
        assert events.isEmpty();
        p.wheel(81,65,true,false);
        p.up();
        assert events.size()==1 && events.get(0).contains("\"Scroll\":[-120,0,");
        events.clear();
        p.direct=true;
        p.down(50,50,100,100);
        p.second(50,50);
        p.wheel(18,54,true,true);
        p.up();
        assert events.size()==1 && events.get(0).contains("\"Scroll\":[-40,0,");
        events.clear();
        p.down(50,50,100,100);
        p.second(50,50);
        p.wheel(81,50,true,true);
        p.up();
        assert events.size()==1 && events.get(0).contains("\"Scroll\":[40,0,");
        events.clear();
        p.down(80,50,80,50,100,100,1000,300,24);
        p.move(20,50,20,50,100,100,true,true,1);
        p.up();
        assert events.size()==2 && events.get(0).contains("Move") && events.get(1).contains("\"Scroll\":[-60,0,");
        assert events.stream().noneMatch(x->x.contains("Button"));
        events.clear();
        p.down(20,50,20,50,100,100,2000,300,24);
        p.move(80,20,80,20,100,100,true,false,1);p.up();
        assert events.get(1).contains("\"Scroll\":[-240,-120,");
        events.clear();
        p.down(20,50,20,50,100,100,3000,300,24);p.hold();
        p.move(85,50,85,50,100,100,true,true,1);p.up();
        assert events.get(0).contains("[0,true,") && events.get(2).contains("[0,false,");
        assert events.stream().noneMatch(x->x.contains("Scroll"));
        events.clear();
        p.down(20,50,100,100);p.move(85,50,85,50,100,100,false,false,1);p.up();
        assert events.get(0).contains("[0,true,") && events.get(2).contains("[0,false,"); // Android-host touch unchanged
        // Feedback happens once per actual right click, never for drag or left click.
        Pointer feedback=new Pointer(events::add,5,30);
        ArrayList<String> pulses=new ArrayList<>();
        feedback.rightClickFeedback=(x,y,touch)->pulses.add(x+","+y+","+touch);
        feedback.direct=true;
        feedback.down(20,40,100,100);feedback.hold();feedback.up();
        assert pulses.size()==1 && pulses.get(0).equals("0.2,0.4,true");
        feedback.rightClick(30,50,100,100);
        assert pulses.size()==2 && pulses.get(1).equals("0.3,0.5,true");
        feedback.down(20,40,100,100);feedback.hold();feedback.move(40,50,100,100);feedback.up();
        feedback.down(20,40,100,100);feedback.up();
        feedback.rightClick(-1,50,100,100);
        assert pulses.size()==2;
        feedback.direct=false;feedback.x=.6f;feedback.y=.7f;
        feedback.rightClick(1,1,100,100);
        assert pulses.size()==3 && pulses.get(2).equals("0.6,0.7,true");
        feedback.hardwareRightClick(80,90,100,100);
        assert pulses.size()==4 && pulses.get(3).equals("0.8,0.9,false");
        feedback.hardwareRightClick(100,90,100,100);
        assert pulses.size()==4;
        System.out.println("Pointer tests passed");
    }
}
