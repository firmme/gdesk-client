package fun.gblg.udphole;

final class GestureMotion {
    enum Intent { UNDECIDED, TRANSLATE, PINCH }

    private final float travel, separation;
    private float ax, ay, bx, by, span;
    Intent intent=Intent.UNDECIDED;

    GestureMotion(float travel, float separation) {
        this.travel=travel;
        this.separation=separation;
    }

    void begin(float ax,float ay,float bx,float by) {
        this.ax=ax; this.ay=ay; this.bx=bx; this.by=by;
        span=span(ax,ay,bx,by);
        intent=Intent.UNDECIDED;
    }

    Intent update(float x,float y,float u,float v) {
        if(intent!=Intent.UNDECIDED) return intent;
        float center=(float)Math.hypot(((x-ax)+(u-bx))/2,((y-ay)+(v-by))/2);
        float change=Math.abs(span(x,y,u,v)-span);
        // Two fingers moving together win as soon as their common motion is clear.
        // Small asymmetries in a scroll cannot become a pinch later in the gesture.
        if(change>=separation && change>center*2.4f) intent=Intent.PINCH;
        else if(center>=travel && change<=center*1.65f) intent=Intent.TRANSLATE;
        return intent;
    }

    enum Translation { UNDECIDED, PAN, SCROLL_X, SCROLL_Y }

    static Translation translation(float dx, float dy, boolean canPanX, boolean canPanY, boolean remoteInput) {
        boolean horizontal=Math.abs(dx)>Math.abs(dy);
        if(!remoteInput || (horizontal ? canPanX : canPanY)) return Translation.PAN;
        return horizontal ? Translation.SCROLL_X : Translation.SCROLL_Y;
    }

    static float span(float x,float y,float u,float v) {
        return Math.max(1,(float)Math.hypot(x-u,y-v));
    }

    static int logicalSize(int pixels,float density,int minimum) {
        return Math.min(2048,Math.max(minimum,Math.round(pixels/Math.max(.5f,density))));
    }

    static String viewportJson(int w,int h,float density,int densityDpi) {
        return "{\"width\":"+logicalSize(w,density,160)+",\"height\":"+logicalSize(h,density,120)
                +",\"width_px\":"+w+",\"height_px\":"+h+",\"density_dpi\":"+densityDpi+"}";
    }

    static float fitScale(int w,int h,int sw,int sh) {
        return w<=0 || h<=0 || sw<=0 || sh<=0 ? 0 : Math.min(sw/(float)w,sh/(float)h);
    }

    static float maxZoom(int w,int h,int sw,int sh) {
        float fit=fitScale(w,h,sw,sh);
        return Math.max(1,Math.min(12,8192f/(Math.max(w,h)*fit)));
    }

    // A Windows source pixel occupies 96/dpi logical units. Mac frames report
    // points. Keep roughly one phone dp per unit even for fixed-width windows.
    static float readableZoom(int w,int h,int sw,int sh,float density,int dpi) {
        float fit=fitScale(w,h,sw,sh);
        if(fit<=0) return 1;
        float natural=density*96f/Math.max(96,dpi);
        return Math.min(maxZoom(w,h,sw,sh),Math.max(1,natural/fit));
    }

    static float edgeVelocity(float cursor,float viewport,float edge,float maxSpeed) {
        if (viewport<=0 || edge<=0) return 0;
        edge=Math.min(edge,viewport/3);
        float ratio=cursor<edge ? (edge-cursor)/edge
                : cursor>viewport-edge ? (viewport-edge-cursor)/edge : 0;
        ratio=Math.min(1,Math.max(-1,ratio));
        return ratio*Math.abs(ratio)*maxSpeed;
    }

    static float clampOffset(float offset,float content,float viewport) {
        float limit=Math.max(0,(content-viewport)/2);
        return Math.max(-limit,Math.min(limit,offset));
    }

    static float offset(float center,float content,float viewport) {
        return clampOffset((.5f-center)*content,content,viewport);
    }

    static float center(float offset,float content,float viewport) {
        if(content<=0) return .5f;
        return .5f-clampOffset(offset,content,viewport)/content;
    }
}
