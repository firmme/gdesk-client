package fun.gblg.udphole;

import android.content.Context;
import android.graphics.*;
import java.util.Locale;
import android.view.View;

// Local device illustrations and vector controls. Never cache remote pixels on the phone.
final class Artwork extends View {
    enum Icon { NAV_MONITOR, NAV_CONNECT, NAV_ACCOUNT, WORKSPACE, CODE, PREFERENCES, DEVICES, ASSIST, PROFILE, SEARCH, MORE, NEXT, WINDOWS, COVER, APPLE, ANDROID, LAPTOP, MINI, PHONE, TABLET, MACBOOK, WIN_LAPTOP, WIN_DESKTOP, MAC_DESKTOP, IPHONE, IPAD, ANDROID_PHONE, ANDROID_TABLET }
    enum Platform {
        WINDOWS, MAC, ANDROID, GENERIC;

        static Platform from(String role, boolean mobile, boolean service) {
            String value=role==null?"":role.toLowerCase(Locale.ROOT);
            if(AndroidHostController.hostRole(value)) return ANDROID;
            if(service || "win".equals(value) || "windows".equals(value)) return WINDOWS;
            if("mac".equals(value) || "macos".equals(value) || "darwin".equals(value)) return MAC;
            if(mobile || "android".equals(value)) return ANDROID;
            return GENERIC;
        }
    }

    private final Icon icon;
    private final Paint p=new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path shape=new Path();
    private Platform platform=Platform.GENERIC;
    private String hardware="";
    private int accent, light, shade, signature;
    private Shader backdrop;
    private static Bitmap deviceAtlas;
    private static boolean atlasAttempted;
    private static final ColorMatrixColorFilter GRAYSCALE;
    static {ColorMatrix matrix=new ColorMatrix();matrix.setSaturation(0);GRAYSCALE=new ColorMatrixColorFilter(matrix);}
    private final Paint bitmapPaint=new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
    void muteDevice(){bitmapPaint.setColorFilter(GRAYSCALE);setAlpha(.62f);invalidate();}
    private final Rect sourceTile=new Rect();
    private final RectF targetTile=new RectF();

    static Icon deviceIcon(Platform platform,String hardware) {
        String form=hardware==null?"":hardware.toLowerCase(Locale.ROOT);
        if(form.contains("ipad"))return Icon.IPAD;
        if(form.contains("iphone"))return Icon.IPHONE;
        if(form.contains("macbook"))return Icon.MACBOOK;
        if(form.contains("macmini")||form.contains("mac mini"))return Icon.MINI;
        if("ios_unknown".equals(form))return Icon.DEVICES;
        if(platform==Platform.ANDROID)return form.contains("tablet")?Icon.ANDROID_TABLET:Icon.ANDROID_PHONE;
        if(platform==Platform.MAC)return Icon.MAC_DESKTOP;
        if(platform==Platform.WINDOWS)return form.contains("laptop")||form.contains("notebook")?Icon.WIN_LAPTOP:Icon.WIN_DESKTOP;
        return Icon.DEVICES;
    }
    static int deviceIndex(Icon icon){
        switch(icon){
            case MACBOOK:return 0;case MINI:return 1;case MAC_DESKTOP:return 2;
            case WIN_LAPTOP:return 3;case WIN_DESKTOP:return 4;case IPHONE:return 5;
            case IPAD:return 6;case ANDROID_PHONE:return 7;case ANDROID_TABLET:return 8;
            default:return -1;
        }
    }
    private static synchronized Bitmap atlas(Context context){
        if(!atlasAttempted){
            atlasAttempted=true;
            int id=context.getResources().getIdentifier("gdesk_device_icons","drawable",context.getPackageName());
            if(id!=0){
                BitmapFactory.Options options=new BitmapFactory.Options();options.inScaled=false;
                Bitmap candidate=BitmapFactory.decodeResource(context.getResources(),id,options);
                if(candidate!=null&&candidate.getWidth()==576&&candidate.getHeight()==576)deviceAtlas=candidate;
            }
        }
        return deviceAtlas;
    }
    private boolean drawDevice(Canvas c,int index,float centerX,float centerY,float size){
        if(index<0||size<=0)return false;
        Bitmap atlas=atlas(getContext());if(atlas==null)return false;
        int x=index%3*192,y=index/3*192;
        sourceTile.set(x,y,x+192,y+192);
        targetTile.set(centerX-size/2,centerY-size/2,centerX+size/2,centerY+size/2);
        c.drawBitmap(atlas,sourceTile,targetTile,bitmapPaint);
        return true;
    }

    // Background, deep background, main accent and light accent, grouped by OS.
    private static final int[][][] COLORS={
        { // Windows: clear, straight-edged cool panes.
            {0xff174e8e,0xff11294c,0xff58bafc,0xffbceaff},
            {0xff184e90,0xff18285e,0xff8c9cff,0xffd3d9ff},
            {0xff116783,0xff10334e,0xff59dfeb,0xffc1f4f2},
            {0xff225eaa,0xff152849,0xff83bcff,0xffd0e5ff},
            {0xff3a4d91,0xff222b58,0xffa5b6ff,0xffe4e6ff},
        },
        { // macOS: translucent, warm and saturated overlapping forms.
            {0xff543477,0xff242147,0xffd994e5,0xffffd9f6},
            {0xff75516e,0xff41243e,0xffffa68c,0xffffdfc9},
            {0xff364778,0xff262849,0xffafa0fa,0xffdedbff},
            {0xff783f68,0xff362341,0xffef90b0,0xffffd3e1},
            {0xff3d587a,0xff25364f,0xff8dcee9,0xffdbf3fb},
        },
        { // Android: high-contrast blocks and a consistent green family.
            {0xff235a4e,0xff0f342f,0xffa7e49c,0xffe1f8bd},
            {0xff396555,0xff203e32,0xffcce68c,0xfff1fac7},
            {0xff25626a,0xff183846,0xff8cdfc1,0xffcaf6dd},
            {0xff455e35,0xff243720,0xffc2e585,0xffeef6c4},
            {0xff355d5a,0xff203637,0xffa5e7bf,0xffdaf6e9},
        },
        { // Unknown hosts: deliberately not attributed to another system.
            {0xff445472,0xff263247,0xff99b8de,0xffe2ecfa},
            {0xff4d5569,0xff2b303c,0xffb2bfd4,0xffe7edf5},
            {0xff415e67,0xff273840,0xff9dd1da,0xffd9eff2},
        },
    };

    Artwork(Context ctx,Icon icon,int color) {
        super(ctx);
        this.icon=icon;
        p.setColor(color);
        p.setStrokeWidth(1.8f);
        p.setStrokeCap(Paint.Cap.ROUND);
        p.setStrokeJoin(Paint.Join.ROUND);
        p.setStyle(Paint.Style.STROKE);
    }
    Artwork(Context ctx,Platform platform,String deviceKey) {
        this(ctx,platform,deviceKey,"");
    }
    Artwork(Context ctx,Platform platform,String deviceKey,String hardware) {
        this(ctx,Icon.COVER,Color.WHITE);
        this.hardware=hardware==null?"":hardware;
        this.platform=platform==null?Platform.GENERIC:platform;
        int seed=deviceKey==null?0:mixKey(deviceKey.hashCode());
        int[][] palette=COLORS[this.platform.ordinal()];
        int[] colors=palette[Math.floorMod(seed,palette.length)];
        signature=(seed>>>7)&15;
        shade=colors[1];
        accent=colors[2];
        light=colors[3];
        backdrop=new LinearGradient(154,2,6,108,colors[0],shade,Shader.TileMode.CLAMP);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
    }

    private static int mixKey(int key) {
        key^=key>>>16;
        key*=0x7feb352d;
        key^=key>>>15;
        key*=0x846ca68b;
        return key^(key>>>16);
    }

    @Override protected void onDraw(Canvas c) {
        if(getWidth()<=0 || getHeight()<=0)return;
        c.save();
        if(icon==Icon.COVER) {
            c.scale(getWidth()/160f,getHeight()/104f);
            int i=deviceIndex(deviceIcon(platform,hardware));
            if(i>=0 && atlas(getContext())!=null){
                p.setStyle(Paint.Style.FILL);p.setShader(backdrop);
                c.drawRect(0,0,160,104,p);p.setShader(null);
                c.restore();
                drawDevice(c,i,getWidth()/2f,getHeight()*0.59f,Math.min(getWidth()*0.72f,getHeight()*0.76f));
            }else{cover(c);c.restore();}
            return;
        }
        int tileIndex=deviceIndex(icon);
        float size=Math.min(getWidth()-getPaddingLeft()-getPaddingRight(),getHeight()-getPaddingTop()-getPaddingBottom());
        if(drawDevice(c,tileIndex,getWidth()/2f,getHeight()/2f,size)){c.restore();return;}
        float unit=Math.min(getWidth()-getPaddingLeft()-getPaddingRight(),getHeight()-getPaddingTop()-getPaddingBottom())/24f;
        c.translate(getWidth()/2f-12*unit,getHeight()/2f-12*unit);
        c.scale(unit,unit);
        switch(icon) {
            // Bottom navigation: equal 24-unit boxes, stroke weight and
            // optical center. The silhouettes match their actual destinations.
            case NAV_MONITOR:
                c.drawRoundRect(3,4,21,16,2.5f,2.5f,p);
                c.drawLine(12,16,12,20,p);
                c.drawLine(8,20,16,20,p);
                break;
            case NAV_CONNECT:
                c.drawRoundRect(3,3,9,9,1.3f,1.3f,p);
                c.drawRoundRect(15,3,21,9,1.3f,1.3f,p);
                c.drawRoundRect(3,15,9,21,1.3f,1.3f,p);
                c.drawLine(15,15,15,21,p);
                c.drawLine(15,21,21,21,p);
                c.drawPoint(21,15,p);
                break;
            case NAV_ACCOUNT:
                c.drawCircle(12,7.5f,3.8f,p);
                shape.rewind();shape.moveTo(4,21);
                shape.cubicTo(4,16.5f,7.4f,14.5f,12,14.5f);
                shape.cubicTo(16.6f,14.5f,20,16.5f,20,21);
                c.drawPath(shape,p);
                break;
            case WORKSPACE:
                c.drawRoundRect(2,3,10,14,2,2,p);
                c.drawRoundRect(14,3,22,9,2,2,p);
                c.drawRoundRect(2,18,10,21,1.5f,1.5f,p);
                c.drawRoundRect(14,13,22,21,2,2,p);
                break;
            case CODE:
                for(int dx:new int[]{-1,1})for(int dy:new int[]{-1,1}){
                    c.drawLine(12+dx*9,12+dy*9,12+dx*4,12+dy*9,p);
                    c.drawLine(12+dx*9,12+dy*9,12+dx*9,12+dy*4,p);
                }
                for(int x=7;x<=17;x+=5)c.drawCircle(x,12,1,p);
                break;
            case PREFERENCES:
                for(int i=0;i<3;i++){
                    int y=5+i*7, x=i==1?8:16;
                    c.drawLine(2,y,x-2.5f,y,p);
                    c.drawCircle(x,y,2.5f,p);
                    c.drawLine(x+2.5f,y,22,y,p);
                }
                break;
            case DEVICES:
                c.drawRoundRect(2,4,17,16,2,2,p);
                c.drawLine(9,16,9,20,p);
                c.drawLine(5,20,12,20,p);
                c.drawRoundRect(15,9,22,21,1.5f,1.5f,p);
                break;
            case MACBOOK:case WIN_LAPTOP:case LAPTOP:
                c.drawRoundRect(3,3,21,16,1.5f,1.5f,p);
                if(icon==Icon.MACBOOK)c.drawLine(10,4,14,4,p);
                if(icon==Icon.WIN_LAPTOP)windowsMini(c,9,7,6);
                c.drawLine(1,20,23,20,p);
                c.drawLine(1,20,3,16,p);c.drawLine(21,16,23,20,p);
                break;
            case MINI:
                c.drawRoundRect(2,7,22,17,3,3,p);
                c.drawCircle(18,13,0.8f,p);
                break;
            case IPHONE:case PHONE:
                c.drawRoundRect(6,2,18,22,2.5f,2.5f,p);c.drawLine(10,5,14,5,p);c.drawLine(10,19,14,19,p);break;
            case IPAD:case TABLET:
                c.drawRoundRect(3,2,21,22,2.5f,2.5f,p);c.drawCircle(12,4.5f,.5f,p);c.drawLine(10,19,14,19,p);break;
            case ANDROID_PHONE:case ANDROID_TABLET:
                if(icon==Icon.ANDROID_PHONE)c.drawRoundRect(6,2,18,22,2,2,p);else c.drawRoundRect(2,4,22,20,2,2,p);
                c.drawLine(9,9,7.5f,7,p);c.drawLine(15,9,16.5f,7,p);c.drawRoundRect(8,9,16,15,2,2,p);c.drawCircle(10.5f,11.5f,.4f,p);c.drawCircle(13.5f,11.5f,.4f,p);break;
            case WIN_DESKTOP:case MAC_DESKTOP:
                c.drawRoundRect(2,3,icon==Icon.WIN_DESKTOP?17:22,17,1.5f,1.5f,p);c.drawLine(9,17,9,21,p);c.drawLine(5,21,13,21,p);
                if(icon==Icon.WIN_DESKTOP){c.drawRoundRect(19,5,23,21,1,1,p);windowsMini(c,7,7,6);}else{c.drawLine(10,4,14,4,p);c.drawLine(4,14,20,14,p);}break;
            case WINDOWS:
                p.setStyle(Paint.Style.FILL);
                c.drawRect(2,2,11,11,p);
                c.drawRect(13,2,22,11,p);
                c.drawRect(2,13,11,22,p);
                c.drawRect(13,13,22,22,p);
                break;
            case APPLE:
                appleMark(c);
                break;
            case ANDROID:
                androidMark(c);
                break;
            case PROFILE:
                c.drawCircle(12,7,4.4f,p);
                c.drawArc(3,14,21,28,185,170,false,p);
                break;
            case ASSIST:
                c.drawRoundRect(2,3,15,13,2,2,p);
                c.drawRoundRect(9,11,22,21,2,2,p);
                c.drawArc(4,11,11,19,90,90,false,p);
                c.drawArc(13,5,20,13,270,90,false,p);
                break;
            case SEARCH:
                c.drawCircle(10,10,7,p);
                c.drawLine(15,15,21,21,p);
                break;
            case NEXT:
                c.drawLine(9,6,15,12,p);
                c.drawLine(15,12,9,18,p);
                break;
            case MORE:
                p.setStrokeWidth(3);
                for(int x=5;x<=19;x+=7) c.drawPoint(x,12,p);
                break;
            case COVER:
                break;
        }
        c.restore();
    }

    private void appleMark(Canvas c) {
        p.setStyle(Paint.Style.FILL);
        shape.rewind();
        shape.moveTo(12,7);
        shape.cubicTo(14,7,15,5.5f,17.9f,6.7f);
        shape.cubicTo(19,7.1f,19.9f,7.9f,20.4f,8.8f);
        shape.cubicTo(17.3f,10.7f,17.6f,14.1f,21,15.6f);
        shape.cubicTo(20,18.9f,17.7f,22,15.6f,22);
        shape.cubicTo(14.2f,22,13.7f,21.1f,12,21.1f);
        shape.cubicTo(10.3f,21.1f,9.8f,22,8.4f,22);
        shape.cubicTo(6,22,3.1f,17.5f,3,13.5f);
        shape.cubicTo(2.8f,9.5f,5.1f,6.5f,8.2f,6.5f);
        shape.cubicTo(9.8f,6.5f,10.7f,7,12,7);
        shape.close();
        shape.moveTo(11.8f,6);
        shape.cubicTo(11.7f,3.7f,13.9f,1.7f,16.4f,1.5f);
        shape.cubicTo(16.4f,3.9f,14.2f,6.1f,11.8f,6);
        shape.close();
        c.drawPath(shape,p);
    }

    private void androidMark(Canvas c) {
        p.setStyle(Paint.Style.STROKE);
        p.setStrokeWidth(1.5f);
        c.drawLine(6.8f,9.5f,4.4f,5.2f,p);
        c.drawLine(17.2f,9.5f,19.6f,5.2f,p);
        p.setStyle(Paint.Style.FILL);
        shape.rewind();
        shape.setFillType(Path.FillType.EVEN_ODD);
        shape.moveTo(1,19);
        shape.cubicTo(1,12.9f,5.8f,7.9f,12,7.9f);
        shape.cubicTo(18.2f,7.9f,23,12.9f,23,19);
        shape.close();
        shape.addCircle(7,14.5f,1.2f,Path.Direction.CW);
        shape.addCircle(17,14.5f,1.2f,Path.Direction.CW);
        c.drawPath(shape,p);
    }

    private void windowsMini(Canvas c,float x,float y,float size){
        Paint.Style old=p.getStyle();p.setStyle(Paint.Style.FILL);float a=size*.44f;
        for(int i=0;i<2;i++)for(int j=0;j<2;j++)c.drawRect(x+i*size*.56f,y+j*size*.56f,x+i*size*.56f+a,y+j*size*.56f+a,p);
        p.setStyle(old);
    }
    private void cover(Canvas c) {
        p.setStyle(Paint.Style.FILL);
        p.setShader(backdrop);
        c.drawRect(0,0,160,104,p);
        p.setShader(null);
        switch(platform) {
            case WINDOWS: windows(c); if("win_laptop".equals(hardware)) laptopCover(c,false); break;
            case MAC:
                if("iphone".equals(hardware)||"ipad".equals(hardware)) handheldCover(c,"ipad".equals(hardware),true);
                else if("macmini".equals(hardware)) miniCover(c);
                else if("macbook".equals(hardware)) laptopCover(c,true);else mac(c);break;
            case ANDROID: if("android_tablet".equals(hardware))handheldCover(c,true,false);else android(c);break;
            case GENERIC: generic(c); break;
        }
    }

    private static int opacity(int color,int alpha) {
        return (alpha<<24)|(color&0x00ffffff);
    }

    private void round(Canvas c,float l,float t,float r,float b,float radius,int color) {
        p.setColor(color);
        c.drawRoundRect(l,t,r,b,radius,radius,p);
    }

    private void dot(Canvas c,float x,float y,float radius,int color) {
        p.setColor(color);
        c.drawCircle(x,y,radius,p);
    }

    private void panel(Canvas c,float l,float t,float r,float b,float skew,int color) {
        shape.rewind();
        shape.moveTo(l,t);
        shape.lineTo(r,t-skew);
        shape.lineTo(r,b+skew);
        shape.lineTo(l,b);
        shape.close();
        p.setColor(color);
        c.drawPath(shape,p);
    }

    private void windows(Canvas c) {
        // Four angular panes, with a single vanishing direction and clear gutters.
        float shift=(signature&3)-1.5f;
        c.save();
        c.translate(shift,0);
        panel(c,58,38,154,92,18,opacity(accent,36));
        panel(c,24,72,91,104,10,opacity(accent,32));
        panel(c,67,39,99,88,9,opacity(shade,133));
        panel(c,105,31,148,87,10,opacity(shade,133));
        panel(c,72,42,100,61,5,accent);
        panel(c,105,35,143,60,6,light);
        panel(c,72,65,100,83,0,opacity(accent,225));
        panel(c,105,66,143,84,5,opacity(light,213));
        c.restore();
    }

    private void mac(Canvas c) {
        // An overlapping desktop window, traffic-light controls, and Dock.
        float shift=(signature&3)-1.5f;
        dot(c,143,67,36,opacity(accent,47));
        dot(c,55+signature,105,37,opacity(accent,45));
        c.save();
        c.translate(shift,0);
        round(c,77,23,146,69,8,opacity(accent,88));
        round(c,57,33,136,81,8,opacity(shade,220));
        round(c,58,32,137,79,8,opacity(light,227));
        round(c,62,44,133,73,5,shade);
        round(c,69,49,95,67,3,opacity(accent,185));
        round(c,100,49,125,52,1.5f,opacity(light,215));
        round(c,100,56,121,59,1.5f,opacity(light,140));
        round(c,100,63,128,66,1.5f,opacity(light,115));
        dot(c,67,39,1.9f,0xffc54d5d);
        dot(c,73,39,1.9f,0xffb67922);
        dot(c,79,39,1.9f,0xff429169);
        round(c,76,82,129,94,6,opacity(light,120));
        for(int i=0;i<5;i++) {
            float x=81+i*9;
            round(c,x,84.5f,x+6,90.5f,1.7f,i==(signature%5)?light:opacity(accent,232-i*20));
        }
        c.restore();
    }

    private void android(Canvas c) {
        // A phone silhouette, Material controls, and the two familiar antennae.
        float x=92+(signature&3);
        dot(c,141,63,37,opacity(accent,44));
        round(c,47,60,80,82,11,opacity(accent,74));
        round(c,x-2,16,x+51,99,12,opacity(shade,210));
        round(c,x,14,x+49,96,11,light);
        round(c,x+3,17,x+46,93,8,shade);
        dot(c,x+24.5f,22,1.5f,opacity(light,209));
        round(c,x+8,49,x+40,72,8,accent);
        p.setColor(accent);
        p.setStrokeWidth(1.55f);
        c.drawLine(x+15,53,x+11,45,p);
        c.drawLine(x+32,53,x+36,45,p);
        dot(c,x+17,59,2.15f,shade);
        dot(c,x+31,59,2.15f,shade);
        round(c,x+8,77,x+40,84,3.5f,opacity(light,signature%2==0?103:157));
        round(c,x+18,88,x+31,89.5f,.75f,opacity(light,187));
    }

    private void laptopCover(Canvas c,boolean apple){
        round(c,56,28,145,79,5,light);round(c,60,32,141,75,3,shade);
        if(apple){round(c,95,32,107,35,1.5f,light);round(c,67,43,133,64,4,accent);}else{p.setColor(accent);windowsMini(c,90,43,25);}
        round(c,50,80,151,85,2,light);round(c,90,80,111,82,1,shade);
    }
    private void miniCover(Canvas c){round(c,58,43,146,75,9,light);round(c,61,63,143,80,5,shade);dot(c,134,71,2,light);}
    private void handheldCover(Canvas c,boolean tablet,boolean apple){
        float l=tablet?62:86,r=tablet?145:136;round(c,l,13,r,97,10,light);round(c,l+3,16,r-3,94,8,shade);
        float mid=(l+r)/2;
        if(apple){round(c,mid-8,19,mid+8,22,1.5f,light);round(c,l+8,35,r-8,76,6,accent);round(c,mid-9,88,mid+9,89.7f,1,light);}
        else{round(c,mid-16,40,mid+16,64,7,accent);p.setColor(accent);p.setStrokeWidth(2);c.drawLine(mid-10,44,mid-15,36,p);c.drawLine(mid+10,44,mid+15,36,p);dot(c,mid-6,49,2,shade);dot(c,mid+6,49,2,shade);}
    }
    private void generic(Canvas c) {
        dot(c,134,67,40,opacity(accent,34));
        round(c,66,33,142,81,9,opacity(light,220));
        round(c,70,37,138,76,6,shade);
        round(c,77,47,115+signature,53,3,opacity(accent,195));
        round(c,77,58,104,64,3,opacity(light,100));
        round(c,100,80,109,90,4,accent);
        round(c,88,89,123,94,2.5f,light);
    }
}
