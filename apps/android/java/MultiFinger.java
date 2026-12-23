package fun.gblg.udphole;

/** Recognizes intentional shortcuts without taking over ordinary two-finger motion. */
final class MultiFinger {
    enum Action { NONE, RIGHT_CLICK, BACK, FORWARD, TASKS }
    private final float slop,swipe,pinch;
    private final int tapTimeout,placementTimeout;
    private int contacts;
    private long firstDown;
    private float ax,ay,bx,by,cx,cy,span;
    private float midpointX,midpointY;
    private boolean tap,eligible,ended;
    private Action action=Action.NONE;

    MultiFinger(float slop,float swipe,float pinch,int tapTimeout,int placementTimeout) {
        this.slop=slop; this.swipe=swipe; this.pinch=pinch;
        this.tapTimeout=tapTimeout; this.placementTimeout=placementTimeout;
    }

    void begin(long now) {
        cancel();
        firstDown=now;
        ended=false;
    }

    void second(float a,float b,float c,float d,long now,boolean eligible) {
        if(contacts!=0 || ended) { cancel(); return; }
        contacts=2;
        ax=a; ay=b; bx=c; by=d;
        midpointX=(a+c)/2; midpointY=(b+d)/2;
        tap=this.eligible=eligible && now-firstDown<=placementTimeout;
    }

    void observeTwo(float a,float b,float c,float d,boolean motionStarted) {
        if(contacts!=2 || ended) return;
        if(motionStarted || Math.hypot(a-ax,b-ay)>slop || Math.hypot(c-bx,d-by)>slop)
            tap=eligible=false;
    }

    void third(float a,float b,float c,float d,float e,float f,long now,boolean allowed) {
        boolean valid=contacts==2 && !ended && eligible && allowed && now-firstDown<=placementTimeout;
        cancel();
        if(!valid) return;
        contacts=3;
        ended=false;
        ax=a; ay=b; bx=c; by=d; cx=e; cy=f;
        span=spread(a,b,c,d,e,f);
    }

    void observeThree(float a,float b,float c,float d,float e,float f) {
        if(contacts!=3 || ended || action!=Action.NONE) return;
        float dx=((a-ax)+(c-bx)+(e-cx))/3;
        float dy=((b-ay)+(d-by)+(f-cy))/3;
        float squeeze=span-spread(a,b,c,d,e,f);
        float dir=Math.signum(dx);
        // Swipe must be shared by all fingers. Pinch is only a contraction.
        if(Math.abs(dx)>=swipe && Math.abs(dx)>Math.abs(dy)*1.6f
                && Math.min((a-ax)*dir,Math.min((c-bx)*dir,(e-cx)*dir))>=slop
                && Math.abs(squeeze)<Math.abs(dx)*.65f)
            action=dx<0?Action.BACK:Action.FORWARD;
        else if(squeeze>=pinch && squeeze>=span*.18f && squeeze>Math.hypot(dx,dy)*1.6f)
            action=Action.TASKS;
    }

    private static float spread(float a,float b,float c,float d,float e,float f) {
        return (GestureMotion.span(a,b,c,d)+GestureMotion.span(a,b,e,f)+GestureMotion.span(c,d,e,f))/3;
    }

    void firstLift(float survivorX,float survivorY) {
        if(contacts==2 && !ended && tap) {
            // Track the last finger after either finger lifts, until the final up.
            ax=survivorX; ay=survivorY;
        }
        ended=true;
    }

    void observeRemaining(float x,float y) {
        if(contacts==2 && ended && Math.hypot(x-ax,y-ay)>slop) tap=false;
    }

    Action finish(long now) {
        Action result=contacts==3 && ended ? action : contacts==2 && ended && tap
                && now-firstDown<=tapTimeout ? Action.RIGHT_CLICK : Action.NONE;
        cancel();
        return result;
    }

    float midpointX() { return midpointX; }
    float midpointY() { return midpointY; }

    static int[] shortcut(Action action,boolean mac,boolean singleApp) {
        switch(action) {
            case BACK: return new int[]{mac?91:18,mac?219:37};
            case FORWARD: return new int[]{mac?91:18,mac?221:39};
            case TASKS: if(!singleApp) return mac?new int[]{17,38}:new int[]{91,9}; break;
            default: break;
        }
        return null;
    }

    void cancel() {
        contacts=0;
        tap=eligible=false;
        ended=true;
        action=Action.NONE;
    }
}
