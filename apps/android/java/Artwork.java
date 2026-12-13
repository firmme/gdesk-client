package fun.gblg.udphole;

import android.content.Context;
import android.graphics.*;
import android.view.View;

// Vector artwork only. Never cache remote pixels on the phone.
final class Artwork extends View {
    enum Icon { DEVICES, ASSIST, PROFILE, SEARCH, MORE, NEXT, WINDOWS, LANDSCAPE }
    private final Icon icon;
    private final Paint p=new Paint(Paint.ANTI_ALIAS_FLAG);
    private int seed, palette;
    private static final int[][] PALETTES={
        {0xff65477e,0xffffbd88,0xffb25f68,0xff713f60,0xff382e52},
        {0xff11557f,0xffc0f3e8,0xff5cb7bd,0xff267d96,0xff103d62},
        {0xff31428b,0xffefb6ed,0xff9185d8,0xff5657a3,0xff272760},
        {0xff127884,0xffffe6ac,0xff64ac98,0xff2c8175,0xff164952},
        {0xff4978ce,0xffffe4dc,0xffa0b8df,0xff5173af,0xff283c71}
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
    Artwork(Context ctx,String key,int index) {
        this(ctx,Icon.LANDSCAPE,Color.WHITE);
        seed=key.hashCode();
        palette=index%PALETTES.length;
    }
    @Override protected void onDraw(Canvas c) {
        if(icon==Icon.LANDSCAPE) {
            c.scale(getWidth()/160f,getHeight()/96f);
            landscape(c);
            return;
        }
        float unit=Math.min(getWidth()-getPaddingLeft()-getPaddingRight(),getHeight()-getPaddingTop()-getPaddingBottom())/24f;
        c.translate(getWidth()/2f-12*unit,getHeight()/2f-12*unit);
        c.scale(unit,unit);
        switch(icon) {
            case DEVICES:
                c.drawRoundRect(2,4,17,16,2,2,p);
                c.drawLine(9,16,9,20,p);
                c.drawLine(5,20,12,20,p);
                c.drawRoundRect(15,9,22,21,1.5f,1.5f,p);
                break;
            case WINDOWS:
                p.setStyle(Paint.Style.FILL);
                for(int x:new int[]{2,13}) for(int y:new int[]{2,13}) c.drawRect(x,y,x+9,y+9,p);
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
        }
    }
    private void landscape(Canvas c) {
        int[] colors=PALETTES[palette];
        java.util.Random random=new java.util.Random(seed);
        p.setStyle(Paint.Style.FILL);
        p.setShader(new LinearGradient(0,0,0,64,colors[0],colors[1],Shader.TileMode.CLAMP));
        c.drawRect(0,0,160,96,p);
        p.setShader(null);
        float sun=84+random.nextInt(54);
        p.setColor(0x22fff6d7);
        c.drawCircle(sun,30,20,p);
        c.drawCircle(sun,30,15,p);
        p.setColor(0xfffff6dd);
        c.drawCircle(sun,30,10,p);
        for(int i=0;i<3;i++) {
            Path ridge=new Path();
            ridge.moveTo(0,96);
            for(int x=0;x<=170;x+=10)
                ridge.lineTo(x,45+i*16+10*(float)Math.sin(x*.055+i*2+seed%7)+random.nextInt(10));
            ridge.lineTo(170,96);
            p.setColor(colors[i+2]);
            c.drawPath(ridge,p);
        }
        for(int i=0;i<24;i++) {
            float x=random.nextInt(160),h=7+random.nextInt(12)+Math.abs(x-80)*.23f;
            Path tree=new Path();
            tree.moveTo(x,96-h);
            tree.lineTo(x-h*.19f,96);
            tree.lineTo(x+h*.19f,96);
            c.drawPath(tree,p);
        }
    }
}
