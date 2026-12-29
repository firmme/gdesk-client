package fun.gblg.udphole;

import android.graphics.*;
import android.graphics.drawable.Drawable;

// 24-unit monochrome icons for the session controls.
final class Symbol extends Drawable {
    enum Kind { USER, FOLDER, TERMINAL, ROUTE, SPEED, PIN, SETTINGS, KEYBOARD, DESKTOP, WINDOWS, EXIT, ROTATE, SOUND, EYE, DISPLAY, DOCK, CLIP, IMAGE, COLOR, FIT, REFRESH, HELP, BACK, HOME, RECENTS, MOUSE, TOUCH, MORE, COLLAPSE_LEFT, COLLAPSE_RIGHT, CHIP, SHIELD, LOCK, SCALE, LOG }
    private static final Path EYE_PATH = new Path();
    static {
        EYE_PATH.moveTo(1, 12);
        EYE_PATH.quadTo(12, -3, 23, 12);
        EYE_PATH.quadTo(12, 27, 1, 12);
    }
    private final Paint p=new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Kind kind;
    Symbol(Kind kind,int size) {
        this.kind=kind;
        p.setStyle(Paint.Style.STROKE);
        p.setStrokeWidth(1.7f);
        p.setStrokeCap(Paint.Cap.ROUND);
        p.setStrokeJoin(Paint.Join.ROUND);
        p.setColor(Color.WHITE);
        setBounds(0,0,size,size);
    }
    @Override public void setAlpha(int a){p.setAlpha(a);}
    @Override public void setColorFilter(ColorFilter f){p.setColorFilter(f);}
    @Override public int getOpacity(){return PixelFormat.TRANSLUCENT;}
    private void line(Canvas c,float... points){c.drawLines(points,p);}
    @Override public void draw(Canvas c) {
        c.save();
        c.translate(getBounds().left,getBounds().top);
        c.scale(getBounds().width()/24f,getBounds().height()/24f);
        switch(kind) {
            case CHIP:
                c.drawRoundRect(5,5,19,19,2,2,p);
                c.drawRoundRect(9,9,15,15,1,1,p);
                for(int n=8;n<=16;n+=4){line(c,n,2,n,5,n,19,n,22,2,n,5,n,19,n,22,n);}
                break;
            case SHIELD:
                line(c,12,2,21,5,21,5,20,14,20,14,12,22,12,22,4,14,4,14,3,5,3,5,12,2);
                line(c,8,12,11,15,11,15,16,9);
                break;
            case LOCK:
                c.drawRoundRect(5,10,19,22,2,2,p);
                c.drawArc(8,2,16,14,180,180,false,p);
                line(c,8,8,8,10,16,8,16,10,12,15,12,18);
                break;
            case SCALE:
                c.drawRoundRect(3,3,21,21,2,2,p);
                line(c,8,16,16,8,10,8,16,8,16,8,16,14);
                break;
            case LOG:
                c.drawRoundRect(5,3,19,21,2,2,p);
                line(c,9,8,15,8,9,12,15,12,9,16,15,16);
                break;
            case MOUSE:
                c.drawRoundRect(5,2,19,22,7,7,p);
                line(c,12,6,12,10);
                break;
            case TOUCH:
                c.drawCircle(10,8,6,p);
                line(c,10,12,10,7,10,7,20,16,20,16,16,21,16,21,8,21,8,21,4,16,4,16,6,15,6,15,10,17,10,17,10,12);
                break;
            case MORE:
                for(int x=4;x<=20;x+=8)c.drawCircle(x,12,1.25f,p);
                break;
            case COLLAPSE_LEFT: case COLLAPSE_RIGHT:
                if(kind==Kind.COLLAPSE_LEFT)c.scale(-1,1,12,12);
                line(c,7,5,14,12,14,12,7,19,19,5,19,19);
                break;
            case BACK:
                line(c,16,4,7,12,7,12,16,20);
                break;
            case HOME:
                c.drawCircle(12,12,8,p);
                break;
            case RECENTS:
                c.drawRoundRect(4,4,20,20,3,3,p);
                break;
            case USER:
                c.drawCircle(12,7,4,p);
                c.drawArc(4,14,20,28,180,180,false,p);
                break;
            case FOLDER:
                c.drawRoundRect(2,7,22,20,2,2,p);
                line(c,3,7,3,4,3,4,10,4,10,4,13,7);
                break;
            case TERMINAL:
                c.drawRoundRect(2,4,22,20,3,3,p);
                line(c,6,9,9,12,9,12,6,15,12,15,17,15);
                break;
            case ROUTE:
                c.drawRoundRect(3,3,10,10,1.5f,1.5f,p);
                c.drawRoundRect(14,14,21,21,1.5f,1.5f,p);
                line(c,6.5f,10,6.5f,17.5f,6.5f,17.5f,14,17.5f);
                break;
            case SPEED:
                c.drawArc(2,3,22,23,140,260,false,p);
                line(c,12,13,17,8,6,20,18,20);
                c.drawCircle(12,13,1,p);
                break;
            case PIN:
                line(c,7,3,17,3,9,3,8,11,15,3,16,11,8,11,5,15,16,11,19,15,5,15,19,15,12,15,12,22);
                break;
            case SETTINGS:
                c.drawRoundRect(2,4,22,10,3,3,p);
                c.drawCircle(6,7,1,p);
                c.drawRoundRect(2,14,22,20,3,3,p);
                c.drawCircle(18,17,1,p);
                break;
            case KEYBOARD:
                c.drawRoundRect(1,5,23,19,2,2,p);
                for(int i=4;i<=20;i+=4) for(int j=9;j<=12;j+=3) c.drawPoint(i,j,p);
                c.drawLine(8,15.5f,16,15.5f,p);
                break;
            case DOCK:
                c.drawRoundRect(2,13,22,21,2,2,p);
                for(int x=6;x<=18;x+=6)c.drawRoundRect(x-1.6f,5,x+1.6f,11,1,1,p);
                break;
            case DESKTOP: case DISPLAY: case WINDOWS: case IMAGE:
                c.drawRoundRect(2,4,22,18,2,2,p);
                if(kind==Kind.WINDOWS) line(c,12,4,12,18,2,11,22,11);
                else if(kind==Kind.IMAGE) {
                    c.drawCircle(8,9,1.6f,p);
                    line(c,5,18,14,9,14,9,22,16);
                } else line(c,12,18,12,21,6,21,18,21);
                break;
            case EXIT:
                line(c,12,7,12,3,12,3,4,3,4,3,4,21,4,21,12,21,12,21,12,17,
                    9,12,22,12,18,8,22,12,18,16,22,12);
                break;
            case ROTATE: case REFRESH:
                c.drawArc(2,2,22,22,188,125,false,p);
                c.drawArc(2,2,22,22,8,125,false,p);
                line(c,19,2,19,6,19,6,15,6,5,22,5,18,5,18,9,18);
                if(kind==Kind.ROTATE) c.drawRoundRect(9,7,15,17,1,1,p);
                break;
            case SOUND:
                line(c,2,9,6,9,6,9,12,4,12,4,12,20,12,20,6,15,6,15,2,15,2,15,2,9);
                c.drawArc(7,7,17,17,-45,90,false,p);
                c.drawArc(3,3,21,21,-45,90,false,p);
                break;
            case EYE:
                c.drawPath(EYE_PATH,p); c.drawCircle(12,12,3,p);
                break;
            case CLIP:
                c.drawRoundRect(4,4,20,22,2,2,p);
                c.drawRoundRect(9,2,15,6,1,1,p);
                line(c,8,11,16,11,8,15,14,15);
                break;
            case COLOR:
                c.drawCircle(12,8,5,p); c.drawCircle(8,15,5,p); c.drawCircle(16,15,5,p);
                break;
            case FIT:
                for(int i=0;i<4;i++) {line(c,3,9,3,3,3,3,9,3);c.rotate(90,12,12);}
                break;
            case HELP:
                c.drawCircle(12,12,10,p);
                c.drawArc(9,6,15,12,180,270,false,p);
                line(c,12,12,12,14); c.drawPoint(12,17,p);
                break;
        }
        c.restore();
    }
}
