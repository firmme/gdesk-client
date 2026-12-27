package fun.gblg.udphole;

public final class GestureMotionTest {
    public static void main(String[] args) {
        // Visible focus must preserve the original pan, even if the picture
        // extends behind the keyboard. A hidden focus moves only as needed.
        assert GestureMotion.focusOffset(.1f,.2f,1000,600,200,200,12)==200;
        assert Math.abs(GestureMotion.focusOffset(.8f,.9f,1000,600,200,200,12)+112)<.01f;
        assert GestureMotion.focusOffset(.1f,.2f,1000,600,0,0,12)>0;
        assert GestureMotion.focusOffset(.1f,.2f,400,600,100,100,12)==100;
        // Even a visible focus must not let the keyboard cover pixels when
        // the full image fits by moving it up without changing scale.
        assert GestureMotion.focusOffset(.1f,.2f,400,600,230,230,12)==100;
        assert GestureMotion.focusOffset(.05f,.95f,1000,600,200,-200,12)==-200;
        // Original portrait desktop spans y=950..1850; keyboard starts at
        // 1740: move just 110 px, rather than recentering in 1740 px.
        assert GestureMotion.keyboardOffset(.5f,900,1740,2800)==420f;
        // No overlap: preserve original top (no forced recentering).
        assert GestureMotion.keyboardOffset(.5f,600,2200,2800)==300f;
        // Landscape/tall canvas remains unscaled, bottom touches keyboard.
        assert GestureMotion.keyboardOffset(.5f,1260,600,1260)==-330f;
        // Floating/no IME has exactly the previous scale/offset.
        assert GestureMotion.keyboardOffset(.25f,1200,900,900)==GestureMotion.offset(.25f,1200,900);

        for(int rate=1;rate<=100;rate++) assert GestureMotion.bitrateAt(GestureMotion.bitratePosition(rate))==rate : rate;
        assert GestureMotion.bitrateAt(500)==10 && GestureMotion.bitrateAt(800)==30;
        assert Math.abs(GestureMotion.nativePixelZoom(1920,1080,1920,1080,1080,2400)*.5625f-1)<.001f;
        assert Math.abs(GestureMotion.nativePixelZoom(640,360,640,360,1280,720)-.5f)<.001f;
        assert Math.abs(GestureMotion.railTop(.2f,2800,120)+60-560)<.01f;
        float saved=GestureMotion.railCenterFraction(840,2800,120);
        assert Math.abs(GestureMotion.railTop(saved,2800,120)-840)<.01f;
        assert Math.abs(GestureMotion.railTop(saved,1260,120)+60-saved*1260)<.01f;
        assert GestureMotion.railTop(1f,100,48)==52;
        assert GestureMotion.railTop(0f,100,48)==0;
        assert GestureMotion.validRailFraction(Float.NaN)==.2f;

        assert !GestureMotion.matchesViewport(false,1080,2148,320,1080,2148,320);
        assert !GestureMotion.matchesViewport(true,2148,1080,320,1080,2148,320);
        assert !GestureMotion.matchesViewport(true,2148,1080,320,2148,1080,240);
        assert GestureMotion.matchesViewport(true,2148,1080,320,2148,1080,320);
        assert GestureMotion.remoteDensityDpi(480,0)==320;
        assert GestureMotion.remoteDensityDpi(480,2)==200;
        assert GestureMotion.viewportJson(1206,2622,1.25f,200).contains("\"width_px\":1206,\"height_px\":2622,\"density_dpi\":200");
        assert GestureMotion.portraitCoverZoom(1920,1080,1206,2622)>3f;
        assert GestureMotion.portraitCoverZoom(1206,2622,1206,2622)==1f;
        assert GestureMotion.portraitCoverZoom(1920,1080,2622,1206)==1f;
        assert GestureMotion.logicalSize(1080,3,160)==360;
        assert GestureMotion.viewportJson(1080,2148,3,480).equals(
                "{\"width\":360,\"height\":716,\"width_px\":1080,\"height_px\":2148,\"density_dpi\":480}");
        assert GestureMotion.viewportJson(2148,1080,3,480).equals(
                "{\"width\":716,\"height\":360,\"width_px\":2148,\"height_px\":1080,\"density_dpi\":480}");
        assert GestureMotion.fitScale(1440,900,1080,2148)==.75f;
        assert GestureMotion.fitScale(1440,900,2148,1080)==1.2f;
        assert GestureMotion.fitScale(0,900,2148,1080)==0;
        for(int[] v:new int[][]{{1080,2148},{2148,1080}}) {
            float f=GestureMotion.fitScale(1440,900,v[0],v[1]);
            assert Math.round(1440*f)<=v[0] && Math.round(900*f)<=v[1];
        }
        assert GestureMotion.logicalSize(115,3,120)==120;
        assert GestureMotion.logicalSize(9000,2,160)==2048;
        // A Mac window with a 1001 pt minimum width must remain readable
        // in both orientations, with its whole width reachable by panning.
        for(int[] size:new int[][]{{390,800},{800,390}}) {
            int sw=size[0]*3, sh=size[1]*3;
            float fit=GestureMotion.fitScale(1001,size[1],sw,sh);
            float zoom=GestureMotion.readableZoom(1001,size[1],sw,sh,3,96);
            int width=Math.round(1001*fit*zoom);
            assert width==3003;
            assert GestureMotion.offset(0,width,sw)==(width-sw)/2f;
            assert GestureMotion.offset(1,width,sw)==(sw-width)/2f;
        }
        assert GestureMotion.readableZoom(360,760,1080,2280,3,96)==1;
        assert GestureMotion.readableZoom(540,1140,1080,2280,3,144)==1;
        assert GestureMotion.readableZoom(1440,900,1080,2280,3,96)==4;
        assert GestureMotion.readableZoom(960,640,1080,2280,3,128)==2;
        assert GestureMotion.readableZoom(900,600,1800,720,2,96)>1;
        assert GestureMotion.offset(0,4320,1080)==1620;
        assert GestureMotion.offset(1,4320,1080)==-1620;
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
        fingers.begin(40,50,100,50);
        assert fingers.update(55,52,114,53)==GestureMotion.Intent.TRANSLATE;
        assert GestureMotion.translation(30,4,false,false,true)==GestureMotion.Translation.SCROLL_X;
        assert GestureMotion.translation(-30,4,false,true,true)==GestureMotion.Translation.SCROLL_X;
        assert GestureMotion.translation(4,30,false,false,true)==GestureMotion.Translation.SCROLL_Y;
        assert GestureMotion.translation(30,4,true,false,true)==GestureMotion.Translation.PAN;
        assert GestureMotion.translation(4,30,false,true,true)==GestureMotion.Translation.PAN;
        assert GestureMotion.translation(30,4,false,false,false)==GestureMotion.Translation.PAN;
        assert GestureMotion.translation(30,4,false,false,true,true)==GestureMotion.Translation.PAN;
        assert GestureMotion.translation(4,30,true,false,true,true)==GestureMotion.Translation.PAN;
        assert GestureMotion.edgeVelocity(100,200,40,500)==0;
        assert GestureMotion.edgeVelocity(20,200,40,500)==125;
        assert GestureMotion.edgeVelocity(180,200,40,500)==-125;
        assert GestureMotion.clampOffset(200,300,200)==50;

        float center=GestureMotion.center(-200,1000,400);
        assert Math.abs(center-.7f)<.0001;
        assert Math.abs(GestureMotion.offset(center,800,300)+160)<.0001;
        assert GestureMotion.offset(center,600,650)==0;
        assert Math.abs(GestureMotion.offset(center,1000,400)+200)<.0001;
        assert GestureMotion.autoVideoRate(3,720)==3;
        assert GestureMotion.autoVideoRate(3,900)==5;
        assert GestureMotion.autoVideoRate(3,1440)==6;
        assert GestureMotion.autoVideoShortEdge(720,1260,2696)==1260;
        assert GestureMotion.autoVideoShortEdge(720,2696,1260)==1260;
        assert GestureMotion.autoVideoShortEdge(720,1920,3200)==1440;
        assert GestureMotion.autoVideoShortEdge(540,1260,2696)==540;
        assert GestureMotion.autoVideoShortEdge(1080,720,1280)==1080;
        assert GestureMotion.revealOffset(.5f,1000,400,0,12)==0;
        assert Math.abs(GestureMotion.revealOffset(.8f,1000,400,0,12)+112)<.001f;
        assert Math.abs(GestureMotion.revealOffset(.2f,1000,400,0,12)-112)<.001f;
        assert GestureMotion.revealOffset(1,1000,400,0,12)==-300;
        assert GestureMotion.revealOffset(0,1000,400,0,12)==300;
        assert GestureMotion.revealOffset(.9f,300,400,0,12)==0;
        assert !GestureMotion.needsDefaultFit(false,false,1f);
        assert !GestureMotion.needsDefaultFit(false,false,1.5f); // layout/IME alone
        assert GestureMotion.needsDefaultFit(true,false,1.5f);
        assert !GestureMotion.needsDefaultFit(true,false,1f);
        assert GestureMotion.needsDefaultFit(false,true,1.5f);
        System.out.println("Gesture intent and viewport tests passed");
    }
}
