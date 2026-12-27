package fun.gblg.udphole;

final class GestureMotion {
    // Piecewise integer Mbps slider: 1–10 uses 50%, 10–30 30%, 30–100 20%.
    static int bitrateAt(int position){
        int p=Math.max(0,Math.min(1000,position));
        return p<=500?1+Math.round(p*9f/500):p<=800?10+Math.round((p-500)*20f/300):30+Math.round((p-800)*70f/200);
    }
    static int bitratePosition(int rate){
        int r=Math.max(1,Math.min(100,rate));
        return r<=10?Math.round((r-1)*500f/9):r<=30?500+Math.round((r-10)*300f/20):800+Math.round((r-30)*200f/70);
    }
    static float nativePixelZoom(int codedW,int codedH,int sourceW,int sourceH,int stageW,int stageH){
        float fit=fitScale(sourceW,sourceH,stageW,stageH);
        if(fit<=0||codedW<=0||codedH<=0)return 1;
        return Math.min(codedW/(float)sourceW,codedH/(float)sourceH)/fit;
    }
    enum Intent { UNDECIDED, TRANSLATE, PINCH }
    static final float DEFAULT_RAIL_FRACTION=.2f;
    static float validRailFraction(float fraction){
        return Float.isFinite(fraction)?Math.max(0,Math.min(1,fraction)):DEFAULT_RAIL_FRACTION;
    }
    static float railTop(float fraction,int stageHeight,int handleHeight){
        return Math.max(0,Math.min(Math.max(0,stageHeight-handleHeight),validRailFraction(fraction)*stageHeight-handleHeight/2f));
    }
    static float railCenterFraction(float top,int stageHeight,int handleHeight){
        return stageHeight>0?validRailFraction((top+handleHeight/2f)/stageHeight):DEFAULT_RAIL_FRACTION;
    }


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
        return translation(dx,dy,canPanX,canPanY,remoteInput,false);
    }

    static Translation translation(float dx,float dy,boolean canPanX,boolean canPanY,boolean remoteInput,boolean forcePan) {
        boolean horizontal=Math.abs(dx)>Math.abs(dy);
        if(forcePan || !remoteInput || (horizontal ? canPanX : canPanY)) return Translation.PAN;
        return horizontal ? Translation.SCROLL_X : Translation.SCROLL_Y;
    }

    static float span(float x,float y,float u,float v) {
        return Math.max(1,(float)Math.hypot(x-u,y-v));
    }

    static int logicalSize(int pixels,float density,int minimum) {
        return Math.min(2048,Math.max(minimum,Math.round(pixels/Math.max(.5f,density))));
    }

    static final int[] DISPLAY_DENSITY_PERCENT = {0,100,125,150,175,200,250,300};
    static int remoteDensityDpi(int nativeDpi,int choice) {
        int percent=choice>=0 && choice<DISPLAY_DENSITY_PERCENT.length?DISPLAY_DENSITY_PERCENT[choice]:0;
        return percent==0?Math.max(160,Math.min(320,nativeDpi)):(percent*160+50)/100;
    }

    static float portraitCoverZoom(int w,int h,int sw,int sh) {
        float fit=fitScale(w,h,sw,sh);
        return fit>0 && sh>sw && w>=h ? Math.min(maxZoom(w,h,sw,sh),Math.max(1,sh/(float)h/fit)):1;
    }

    static boolean matchesViewport(boolean measured,int width,int height,int dpi,
                                   int frameWidth,int frameHeight,int frameDpi) {
        return measured && width>0 && height>0 && dpi>0 && width==frameWidth
                && height==frameHeight && dpi==frameDpi;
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

    // Reveal a relative pointer by moving only the local viewport. Never
    // change normalized coordinates or inject a second remote mouse move.
    static float revealOffset(float point,float content,float viewport,float offset,float margin) {
        if(content<=viewport || viewport<=0) return 0;
        margin=Math.max(0,Math.min(viewport/3,margin));
        float screen=(point-.5f)*content+viewport/2+offset;
        if(screen<margin) offset+=margin-screen;
        else if(screen>viewport-margin) offset+=viewport-margin-screen;
        return clampOffset(offset,content,viewport);
    }

    static int autoVideoRate(int nominal,int shortEdge) {
        return Math.max(nominal,Math.min(6,Math.round(nominal*shortEdge*(float)shortEdge/(720f*720))));
    }

    static int autoVideoShortEdge(int nominal,int displayWidth,int displayHeight) {
        if(displayWidth<=0 || displayHeight<=0 || nominal<=540) return nominal;
        return Math.max(nominal,Math.min(1440,Math.min(displayWidth,displayHeight)));
    }

    // Keyboard docking changes available height, not this user intent.
    static boolean needsDefaultFit(boolean manuallyZoomed, boolean autoRead, float zoom) {
        return autoRead || (manuallyZoomed && Float.isFinite(zoom) && Math.abs(zoom-1)>.005f);
    }

    static float clampOffset(float offset,float content,float viewport) {
        float limit=Math.max(0,(content-viewport)/2);
        return Math.max(-limit,Math.min(limit,offset));
    }

    static float offset(float center,float content,float viewport) {
        return clampOffset((.5f-center)*content,content,viewport);
    }

    // Keep the original full-canvas scale and position. Move only the part
    // that would be obscured by a docked keyboard, including wide landscape
    // and tall app canvases. Offset is relative to the *visible* stage center.
    static float keyboardOffset(float center,float content,float visible,float full) {
        if(full<=visible || visible<=0 || content<=0) return offset(center,content,visible);
        float top=(full-content)/2+offset(center,content,full);
        float overlap=Math.max(0,top+content-visible);
        top-=Math.min(full-visible,overlap);
        if(content<=visible) top=Math.max(0,Math.min(visible-content,top));
        else top=Math.max(visible-content,Math.min(0,top));
        return top-(visible-content)/2;
    }

    // Reveal only the focused bounds, preserving the original full-canvas
    // placement when possible. Translation is relative to the visible center.
    static float focusOffset(float lo,float hi,float content,float visible,float original,float current,float margin) {
        if(content<=0 || visible<=0 || lo<0 || hi>1 || hi<=lo)return current;
        float natural=(visible-content)/2+original;
        // If the complete image fits, reveal every pixel first. Focus-based
        // clipping is reserved for actual overflow of the visible viewport.
        if(content<=visible)return Math.max(0,Math.min(visible-content,natural))-(visible-content)/2;
        float top=(visible-content)/2+current;
        float a=top+lo*content,b=top+hi*content;
        margin=Math.max(0,Math.min(margin,visible/6));
        if(b-a>visible-2*margin) {
            if(b<margin)top+=margin-b;
            else if(a>visible-margin)top+=visible-margin-a;
        } else if(a<0)top+=margin-a;
        else if(b>visible)top+=visible-margin-b;
        float min=Math.min(natural,Math.min(0,visible-content));
        float max=Math.max(natural,Math.max(0,visible-content));
        return Math.max(min,Math.min(max,top))-(visible-content)/2;
    }

    static float center(float offset,float content,float viewport) {
        if(content<=0) return .5f;
        return .5f-clampOffset(offset,content,viewport)/content;
    }
}
