package fun.gblg.udphole;

/** Pure per-offer state; only local UI may call approve/grant. All mutations on the main looper. */
final class HostPolicy {
    enum Phase { OFFER, SYSTEM, STARTING, LIVE, CLOSED }
    final long generation;
    final String sid;
    final boolean requestedControl;
    Phase phase = Phase.OFFER;
    boolean control, upgrade;
    private boolean approvedControl;
    HostPolicy(long generation, String sid, boolean requestedControl) {
        this.generation=generation; this.sid=sid; this.requestedControl=requestedControl;
    }
    boolean matches(long gen, String id) { return phase!=Phase.CLOSED && generation==gen && sid.equals(id); }
    boolean approve(boolean wantControl, boolean serviceEnabled) {
        if(phase!=Phase.OFFER || (wantControl && (!requestedControl || !serviceEnabled))) return false;
        approvedControl=wantControl; phase=Phase.SYSTEM; return true;
    }
    boolean beginCapture() {
        if(phase!=Phase.SYSTEM) return false;
        phase=Phase.STARTING; return true;
    }
    boolean ready(boolean geometrySafe, boolean inputEnabled) {
        if(phase!=Phase.STARTING) return false;
        control=approvedControl && geometrySafe && inputEnabled; phase=Phase.LIVE; return true;
    }
    boolean askUpgrade() {
        if(phase!=Phase.LIVE || control || upgrade) return false;
        upgrade=true; return true;
    }
    boolean grantUpgrade(boolean geometrySafe, boolean locallyEnabled) {
        if(phase!=Phase.LIVE || !upgrade || !geometrySafe || !locallyEnabled) return false;
        upgrade=false; control=true; return true;
    }
    void viewOnly() { approvedControl=false; control=false; upgrade=false; }
    boolean canInput(boolean projected, boolean unlocked, boolean geometrySafe, boolean serviceEnabled) {
        return phase==Phase.LIVE && control && !upgrade && projected && unlocked && geometrySafe && serviceEnabled;
    }
    void close() { viewOnly(); phase=Phase.CLOSED; }
    static int axis(int value,int extent) {
        if(value<0 || value>65535 || extent<1) return -1;
        return (int)((value*(long)(extent-1)+32767)/65535);
    }
    static final int[] SHORT_EDGES={360,540,720,768,900,1080,1152,1296,1440,1600,1800,2160};
    /** Scale uniformly; never upscale. Respect long, short and encoder alignment limits. */
    static int[] output(int w,int h,int size,int alignW,int alignH) {
        if(w<2 || h<2) throw new IllegalArgumentException("empty capture");
        int shortTarget=SHORT_EDGES[Math.max(0,Math.min(SHORT_EDGES.length-1,size))];
        double scale=Math.min(1d,Math.min(shortTarget/(double)Math.min(w,h),4096d/Math.max(w,h)));
        scale=Math.min(scale,Math.sqrt((3840d*2160d)/((double)w*h)));
        alignW=Math.max(2,alignW); alignH=Math.max(2,alignH);
        return new int[]{Math.max(alignW,((int)(w*scale))/alignW*alignW),
                         Math.max(alignH,((int)(h*scale))/alignH*alignH)};
    }
    static int clamp(int n,int min,int max) { return Math.max(min,Math.min(n,max)); }
}
