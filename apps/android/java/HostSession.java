package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.graphics.Point;
import android.hardware.display.DisplayManager;
import android.os.*;
import android.provider.Settings;
import android.view.Display;
import android.widget.Toast;
import org.json.*;

/** All session transitions and dispatch to accessibility run on the main looper.
 * No screen-sharing token or consent is stored on disk or reused after stop. */
final class HostSession {
    private static final Handler UI=new Handler(Looper.getMainLooper());
    private static final String CHANNEL="gdesk_incoming_screen", LIVE_CHANNEL="gdesk_screen_sharing";
    static final int INCOMING_ID=4113, LIVE_ID=4114;
    static HostSession current;
    final Main owner;
    final HostPolicy policy;
    final String peer, name;
    int fps, rate, size;
    int sourceW, sourceH, rotation=-1;
    volatile boolean sendVideo;
    boolean fullGeometry, frameSent;
    private long timeoutToken;
    private HostConsentActivity prompt;
    private int unique;
    private static int serial;
    private HostSession(Main owner,long gen,JSONObject event) {
        this.owner=owner; policy=new HostPolicy(gen,event.optString("sid"),"control".equals(event.optString("access")));
        peer=clean(event.optString("peer"),128); name=clean(event.optString("name"),80);
        fps=HostPolicy.clamp(event.optInt("fps",30),5,60);rate=HostPolicy.clamp(event.optInt("rate",6),1,32);
        size=HostPolicy.clamp(event.optInt("size",5),0,11); unique=++serial;
    }
    private static String clean(String s,int n) {
        String safe=s.replaceAll("[\\p{Cntrl}\\p{Cf}]"," ").trim();
        return safe.substring(0,Math.min(n,safe.length()));
    }
    String displayName() { return name.isEmpty()?"远程设备":name; }
    String identity() { return peer; }
    static boolean retain(Main a) { return current!=null && current.owner==a && current.policy.phase!=HostPolicy.Phase.CLOSED; }
    static boolean unlocked(Context c) {
        KeyguardManager kg=c.getSystemService(KeyguardManager.class);
        PowerManager pm=c.getSystemService(PowerManager.class);
        return kg!=null && !kg.isDeviceLocked() && !kg.isKeyguardLocked() && pm!=null && pm.isInteractive();
    }
    static int[] geometry(Context c) {
        DisplayManager dm=c.getSystemService(DisplayManager.class);
        Display d=dm==null?null:dm.getDisplay(Display.DEFAULT_DISPLAY);
        if(d==null)return new int[]{0,0,-1};
        Point p=new Point(); d.getRealSize(p);
        if(Build.VERSION.SDK_INT>=30 && c instanceof Activity) {
            android.view.WindowManager wm=((Activity)c).getWindowManager();
            if(wm!=null){android.graphics.Rect b=wm.getMaximumWindowMetrics().getBounds();p.set(b.width(),b.height());}
        }
        return new int[]{p.x,p.y,d.getRotation()};
    }
    static void handle(Main a,long gen,JSONObject event) {
        String type=event.optString("event"), sid=event.optString("sid");
        if(sid.isEmpty() || sid.length()>160)return;
        HostSession s=current;
        if("request".equals(type)) {
            if(s!=null && s.policy.matches(gen,sid))return;
            if(s!=null || !unlocked(a) || a.isFinishing() || a.isDestroyed()) {
                HostNative.signal(gen,sid,"deny","{}"); return;
            }
            current=s=new HostSession(a,gen,event);
            s.armTimeout(60000); s.invite(); return;
        }
        if(s==null || s.owner!=a || !s.policy.matches(gen,sid))return;
        switch(type){
        case "stop": s.finish(false,"屏幕共享已结束"); break;
        case "upgrade":
            if(s.policy.askUpgrade()){s.armTimeout(45000);s.invite();}
            break;
        case "access":
            // Peer/native may revoke, but can never manufacture a local grant.
            if(!"control".equals(event.optString("access")))s.toView(false);
            break;
        case "input":
            if(s.canInput())HostAccessibility.input(s,event.opt("action"));
            break;
        case "keyframe": HostCaptureService.keyframe(s);break;
        case "configure":
            s.fps=HostPolicy.clamp(event.optInt("fps",s.fps),5,60);
            s.rate=HostPolicy.clamp(event.optInt("rate",s.rate),1,32);
            s.size=HostPolicy.clamp(event.optInt("size",s.size),0,11);
            HostCaptureService.configure(s);break;
        }
    }
    boolean same(){return current==this && policy.phase!=HostPolicy.Phase.CLOSED;}
    private void armTimeout(long ms) {
        long t=++timeoutToken;
        UI.postDelayed(()->{if(!same() || t!=timeoutToken)return;
            if(policy.upgrade){declineUpgrade();return;}
            if(policy.phase!=HostPolicy.Phase.LIVE)finish(true,"请求已超时");
        },ms);
    }
    void invite() {
        if(!same())return;
        channels(owner);
        Intent intent=promptIntent(owner);
        if(owner.isForeground() && owner.hasWindowFocus()) {
            try {owner.startActivity(intent);return;}catch(RuntimeException ignored){}
        }
        if(!notifications(owner,CHANNEL)){if(policy.upgrade)declineUpgrade();else finish(true,"无法显示确认通知");return;}
        PendingIntent p=PendingIntent.getActivity(owner,unique,intent,PendingIntent.FLAG_UPDATE_CURRENT|PendingIntent.FLAG_IMMUTABLE);
        owner.getSystemService(NotificationManager.class).notify(INCOMING_ID,
            new Notification.Builder(owner,CHANNEL).setSmallIcon(android.R.drawable.ic_menu_view)
            .setContentTitle("GDesk · 协助请求").setContentText(displayName()+" 请求"+(policy.upgrade||policy.requestedControl?"控制":"查看")+"此设备，点按确认")
            .setVisibility(Notification.VISIBILITY_PRIVATE).setAutoCancel(true).setTimeoutAfter(60000).setContentIntent(p).build());
    }
    private Intent promptIntent(Context c){return new Intent(c,HostConsentActivity.class).putExtra("offer",unique);}
    static HostSession promptFor(Intent i) {
        HostSession s=current;
        return s!=null && s.same() && i!=null && i.getIntExtra("offer",-1)==s.unique && unlocked(s.owner)?s:null;
    }
    void attachPrompt(HostConsentActivity a){prompt=a;owner.getSystemService(NotificationManager.class).cancel(INCOMING_ID);}
    void detachPrompt(HostConsentActivity a){if(prompt==a)prompt=null;}
    private void closePrompt() {HostConsentActivity a=prompt;prompt=null;if(a!=null&&!a.isFinishing())a.finish();}
    void declineUpgrade(){if(!policy.upgrade)return;toView(true);closePrompt();}
    boolean approveSystem(boolean control){
        if(!same() || !unlocked(owner) || !notifications(owner,LIVE_CHANNEL))return false;
        boolean ok=policy.approve(control,HostAccessibility.available());
        if(ok)armTimeout(60000);return ok;
    }
    void startCapture(Activity visible,int result,Intent consent) {
        if(!same() || !unlocked(owner) || !notifications(owner,LIVE_CHANNEL) ||
                result!=Activity.RESULT_OK || consent==null || !policy.beginCapture()) {finish(true,"已取消系统屏幕共享授权");return;}
        try{
            Intent i=new Intent(visible,HostCaptureService.class).putExtra("offer",unique).putExtra("result",result).putExtra("projection",consent);
            visible.startForegroundService(i);armTimeout(18000);
        }catch(RuntimeException ex){finish(true,"系统未允许启动屏幕共享");}
    }
    void captured(int w,int h,int rot) {
        if(!same())return;
        geometryChanged(w,h,rot);
        if(policy.phase==HostPolicy.Phase.STARTING) {
            if(!unlocked(owner)||!policy.ready(fullGeometry,HostAccessibility.available())){finish(true,"共享无法开始");return;}
            if(!HostNative.signal(policy.generation,policy.sid,"ready","{\"access\":\""+(policy.control?"control":"view")+"\",\"width\":"+w+",\"height\":"+h+"}")){finish(false,"连接已结束");return;}
            timeoutToken++;sendVideo=true;closePrompt();HostCaptureService.refresh(this);
        }
    }
    void geometryChanged(int w,int h,int rot) {
        if(!same())return;int[] d=geometry(owner); boolean safe=w>0 && w==d[0] && h==d[1] && rot==d[2];
        if(w!=sourceW||h!=sourceH||rot!=rotation) {frameSent=false;HostAccessibility.clear();}
        sourceW=w;sourceH=h;rotation=rot;fullGeometry=safe;
        if(!safe && policy.control)toView(true);
    }
    boolean canInput(){
        if(!same() || !policy.canInput(sendVideo && frameSent,unlocked(owner),fullGeometry,HostAccessibility.available()))return false;
        int[] d=geometry(owner);
        return sourceW==d[0] && sourceH==d[1] && rotation==d[2] && HostCaptureService.live(this);
    }
    void grantUpgrade() {
        if(!same()||!unlocked(owner)||!sendVideo||!frameSent||!policy.grantUpgrade(fullGeometry,HostAccessibility.available())) {declineUpgrade();return;}
        timeoutToken++;
        if(!HostNative.signal(policy.generation,policy.sid,"access","{\"access\":\"control\"}"))toView(false);
        closePrompt();HostCaptureService.refresh(this);
    }
    void toView(boolean signal){
        boolean g=policy.control || policy.upgrade;policy.viewOnly();HostAccessibility.clear();
        if(g && signal && same())HostNative.signal(policy.generation,policy.sid,"access","{\"access\":\"view\"}");
        if(g){closePrompt();HostCaptureService.refresh(this);}
    }
    static void reset(Main a){if(retain(a))current.finish(true,"连接已结束");}
    void finish(boolean signal,String why){
        if(!same())return;
        boolean live=policy.phase==HostPolicy.Phase.LIVE;
        sendVideo=false;policy.close();current=null;timeoutToken++;HostAccessibility.clear();
        if(signal)HostNative.signal(policy.generation,policy.sid,live?"stop":"deny","{}");
        closePrompt();owner.getSystemService(NotificationManager.class).cancel(INCOMING_ID);
        HostCaptureService.end(this);
        if(owner.isForeground()&&!why.isEmpty())Toast.makeText(owner,why,Toast.LENGTH_SHORT).show();
    }
    static void settings(Main a){
        HostSession s=current;
        AlertDialog.Builder b=new AlertDialog.Builder(a).setTitle("本机屏幕共享");
        if(s!=null && s.policy.phase==HostPolicy.Phase.LIVE){
            b.setMessage("正在向 "+s.displayName()+" 共享屏幕（"+(s.policy.control?"允许控制":"仅查看")+"）")
                .setNegativeButton("停止共享",(d,w)->s.finish(true,"已停止共享"));
            if(s.policy.control)b.setNeutralButton("切为仅查看",(d,w)->s.toView(true));
        }else{
            b.setMessage("打开 GDesk 接收请求。每次连接都要在这台手机上确认。仅查看只需录屏授权；允许操作还需要手动开启 GDesk 辅助功能。\n\n辅助功能："+(HostAccessibility.available()?"已开启":"未开启"))
                .setNeutralButton("辅助功能设置",(d,w)->a.startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)));
        }
        b.setPositiveButton("完成",null).show();
    }
    static void channels(Context c){
        NotificationManager nm=c.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CHANNEL,"屏幕共享请求",NotificationManager.IMPORTANCE_HIGH));
        nm.createNotificationChannel(new NotificationChannel(LIVE_CHANNEL,"正在共享屏幕",NotificationManager.IMPORTANCE_LOW));
    }
    static boolean liveNotice(Context c){channels(c);return notifications(c,LIVE_CHANNEL);}
    private static boolean notifications(Context c,String chan){
        NotificationManager nm=c.getSystemService(NotificationManager.class);NotificationChannel ch=nm.getNotificationChannel(chan);
        return nm.areNotificationsEnabled() && ch!=null && ch.getImportance()!=NotificationManager.IMPORTANCE_NONE;
    }
    Notification notice(Context c) {
        channels(c);
        PendingIntent stop=PendingIntent.getService(c,unique,new Intent(c,HostCaptureService.class).setAction("gdesk.host.STOP").putExtra("offer",unique),
                PendingIntent.FLAG_IMMUTABLE|PendingIntent.FLAG_UPDATE_CURRENT);
        PendingIntent home=PendingIntent.getActivity(c,unique,new Intent(c,Main.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP|Intent.FLAG_ACTIVITY_CLEAR_TOP),
                PendingIntent.FLAG_IMMUTABLE|PendingIntent.FLAG_UPDATE_CURRENT);
        Notification.Builder b=new Notification.Builder(c,LIVE_CHANNEL).setSmallIcon(android.R.drawable.ic_menu_view)
             .setContentTitle(policy.control?"GDesk · 正在允许远程控制":"GDesk · 正在共享屏幕")
             .setContentText(displayName()+(policy.control?" 可查看并操作本机":" 只能查看本机"))
             .setOngoing(true).setOnlyAlertOnce(true).setVisibility(Notification.VISIBILITY_PRIVATE)
             .setContentIntent(home).addAction(new Notification.Action.Builder(null,"停止共享",stop).build());
        if(Build.VERSION.SDK_INT>=31)b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        return b.build();
    }
    static boolean offerMatches(Intent i,HostSession s){return i!=null&&s!=null&&i.getIntExtra("offer",-1)==s.unique;}
}
