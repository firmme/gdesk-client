package fun.gblg.udphole;

import java.util.function.Consumer;

// Coordinates are normalized to the fitted video rectangle. Trackpad motion
// accumulates here so that the local pointer and remote clicks always agree.
final class Pointer {
    // Local logical size, independent of the remote DPI and viewport zoom.
    static final float CURSOR_SIZE_DP=16f;
    static float cursorArrowScale(float density) { return CURSOR_SIZE_DP*density/21f; }
    static float cursorShapeScale(float density) { return CURSOR_SIZE_DP*density/20f; }
    static float cursorArrowDirection(float at,float visibleEnd,float extent,float scale) {
        return at+extent*scale>visibleEnd?-scale:scale;
    }
    private final Consumer<String> send;
    private final float slop, step;
    interface RightClickFeedback { void clicked(float x,float y,boolean touch); }
    RightClickFeedback rightClickFeedback = (x,y,touch)->{};
    float x = .5f, y = .5f;
    boolean direct;
    private float startX, startY, lastX, lastY, scroll, scrollX, scrollY;
    private boolean active, moved, dragging, multi, held, secondTap;
    private long lastTap=-1;
    private float tapX,tapY;
    private long seq;

    Pointer(Consumer<String> send, float slop, float step) {
        this.send = send;
        this.slop = slop;
        this.step = step;
    }

    private String position() {
        return "{\"seq\":" + (++seq) + ",\"x\":" + Math.round(x * 65535)
                + ",\"y\":" + Math.round(y * 65535) + "}";
    }

    private void button(int b, boolean down) {
        send.accept("{\"Button\":[" + b + "," + down + "," + position() + "]}");
    }

    private static float clamp(float v) { return Math.min(1, Math.max(0, v)); }

    void down(float px,float py,int w,int h) {
        down(px,py,px,py,w,h,-1,0,0);
    }

    void down(float px,float py,float localX,float localY,int w,int h,
              long time,int doubleTapTimeout,float doubleTapSlop) {
        if(w<=0 || h<=0 || (direct && (localX<0 || localX>=w || localY<0 || localY>=h))) {
            lastTap=-1;
            return;
        }
        active=true;
        moved=dragging=multi=held=false;
        lastX=startX=px;
        lastY=startY=py;
        scrollX=scrollY=0;
        secondTap=!direct && lastTap>=0 && time>=lastTap && time-lastTap<=doubleTapTimeout
                && Math.hypot(px-tapX,py-tapY)<=doubleTapSlop;
        lastTap=-1;
        if(direct) {
            x=localX/w;
            y=localY/h;
        }
    }

    void hold() {
        if (active && !moved && !multi && !secondTap) held = true;
    }

    void move(float px,float py,int w,int h) {
        move(px,py,px,py,w,h);
    }

    void move(float px,float py,float localX,float localY,int w,int h) {
        move(px,py,localX,localY,w,h,false,false,1);
    }

    void move(float px,float py,float localX,float localY,int w,int h,boolean desktop,boolean mac,float density) {
        if (!active || multi || w <= 0 || h <= 0) return;
        if (!moved && Math.hypot(px - startX, py - startY) < slop) return;
        if (!moved && (held || (direct && !desktop) || secondTap)) {
            button(0, true);
            dragging = true;
        }
        if(direct && desktop && !dragging) {
            if(!moved) send.accept("{\"Move\":"+position()+"}");
            moved=true;
            float scale=Math.max(1,density);
            scrollX+=(mac?px-lastX:lastX-px)/scale;
            scrollY+=(py-lastY)/scale;
            lastX=px;lastY=py;
            float unit=mac?1:30;int tickX=(int)(scrollX/unit),tickY=(int)(scrollY/unit);
            scrollX-=tickX*unit;scrollY-=tickY*unit;
            if(tickX!=0 || tickY!=0) {
                int factor=mac?1:120;
                send.accept("{\"Scroll\":["+tickX*factor+","+tickY*factor+","+position()+"]}");
            }
            return;
        }
        moved = true;
        x = clamp(direct ? localX / w : x + (px - lastX) / w);
        y = clamp(direct ? localY / h : y + (py - lastY) / h);
        lastX = px;
        lastY = py;
        send.accept("{\"Move\":" + position() + "}");
    }

    boolean isDragging() { return active && dragging; }

    void followPan(float dx,float dy,int w,int h) {
        if(!isDragging() || w<=0 || h<=0) return;
        float nx=clamp(x-dx/w), ny=clamp(y-dy/h);
        if(nx==x && ny==y) return;
        x=nx; y=ny;
        send.accept("{\"Move\":"+position()+"}");
    }

    boolean multitapEligible() { return active && !moved && !dragging && !held && !multi; }

    void rightClick(float px,float py,int w,int h) {
        if(direct) {
            if(w<=0 || h<=0 || px<0 || px>=w || py<0 || py>=h) return;
            x=px/w;
            y=py/h;
        }
        clickRight(true);
    }

    void hardwareRightClick(float px,float py,int w,int h) {
        if(w<=0 || h<=0 || px<0 || px>=w || py<0 || py>=h) return;
        x=px/w;y=py/h;
        clickRight(false);
    }

    private void clickRight(boolean touch) {
        lastTap=-1;
        button(1,true);
        button(1,false);
        rightClickFeedback.clicked(x,y,touch);
    }

    void second(float middleX, float middleY) {
        lastTap=-1;
        secondTap=false;
        if (!active) return;
        if (dragging) button(0, false);
        dragging = false;
        multi = true;
        lastX = middleX;
        lastY = middleY;
        scroll = 0;
    }

    void wheel(float middleX, float middleY, boolean horizontal, boolean mac) {
        if (!active || !multi) return;
        scroll += horizontal ? middleX - lastX : middleY - lastY;
        lastX = middleX;
        lastY = middleY;
        int ticks = (int)(scroll / step);
        if (ticks == 0) return;
        scroll -= ticks * step;
        ticks = Math.max(-10, Math.min(10, ticks));
        if (horizontal) {
            // Match desktop trackpad direction: Windows HWHEEL is positive right.
            int delta = ticks * (mac ? 40 : -120);
            send.accept("{\"Scroll\":[" + delta + ",0," + position() + "]}");
        } else {
            send.accept("{\"Wheel\":[" + (120 * ticks) + "," + position() + "]}");
        }
    }

    void up() { up(-1); }

    void up(long time) {
        if (!active) return;
        if (dragging) button(0, false);
        else if (!multi && !moved) {
            if(held) clickRight(true);
            else {button(0,true);button(0,false);}
            if(!direct && !held && !secondTap) {
                lastTap=time;
                tapX=startX;
                tapY=startY;
            }
        }
        active=dragging=secondTap=false;
    }

    void cancel() {
        active=dragging=secondTap=false;
        lastTap=-1;
        send.accept("\"Release\"");
    }
}
