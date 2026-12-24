package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.content.pm.ServiceInfo;
import android.hardware.display.*;
import android.media.projection.*;
import android.os.*;
import android.view.Display;

/** Exactly one foreground notification, projection grant and virtual display per accepted session. */
public final class HostCaptureService extends Service implements HostEncoder.Listener {
    private static volatile HostCaptureService running;
    private final Handler main=new Handler(Looper.getMainLooper());
    private HandlerThread thread; private Handler io;
    private volatile HostSession host;
    private volatile boolean accepting, visible=true, configured, closed;
    private MediaProjection projection; private VirtualDisplay display;
    private DisplayManager displays; private volatile HostEncoder encoder;
    private boolean registered, listening, hasProjectionCallback, awaitingGeometry;
    private int w,h,rotation,epoch,desiredSize,desiredFps,desiredRate;
    private final Runnable switchOutput=()->reconfigure();
    private final BroadcastReceiver screen=new BroadcastReceiver(){
        public void onReceive(Context c,Intent i){if(Intent.ACTION_SCREEN_OFF.equals(i.getAction()))stopFor("锁屏或熄屏，共享已结束");}
    };
    private final DisplayManager.DisplayListener changes=new DisplayManager.DisplayListener(){
        public void onDisplayAdded(int id){}
        public void onDisplayRemoved(int id){if(id==Display.DEFAULT_DISPLAY)stopFor("被共享的屏幕已断开");}
        public void onDisplayChanged(int id){
            if(id!=Display.DEFAULT_DISPLAY || closed)return;
            int[] d=HostSession.geometry(host.owner);
            if(d[2]!=rotation){
                rotation=d[2]; awaitingGeometry=Build.VERSION.SDK_INT>=34;
                blockUntilFrame();w=d[0];h=d[1];scheduleResize();
            }
        }
    };
    private final MediaProjection.Callback revoked=new MediaProjection.Callback(){
        @Override public void onStop(){stopFor("系统已停止屏幕共享");}
        @Override public void onCapturedContentResize(int width,int height){
            if(closed || width<1 || height<1)return;
            int[] d=HostSession.geometry(host.owner); boolean wasAwaiting=awaitingGeometry;awaitingGeometry=false;
            if(w==width && h==height && rotation==d[2]&&!wasAwaiting)return;
            w=width;h=height;rotation=d[2];blockUntilFrame();scheduleResize();
        }
        @Override public void onCapturedContentVisibilityChanged(boolean yes){
            visible=yes;
            if(!yes){accepting=false;main.post(()->{if(host!=null){host.frameSent=false;HostAccessibility.clear();}});}
            else if(!closed && configured && !awaitingGeometry){accepting=true;if(encoder!=null)encoder.resumeOutput();}
        }
    };
    static boolean outputAllowed(HostEncoder e){HostCaptureService v=running;return v!=null&&v.encoder==e&&v.configured&&v.visible&&v.accepting&&!v.closed;}
    static boolean live(HostSession s){HostCaptureService v=running;return v!=null&&v.host==s&&v.accepting&&v.visible&&!v.closed;}
    static void end(HostSession s){HostCaptureService v=running;if(v!=null&&v.host==s){v.accepting=false;v.stopSelf();}}
    static void refresh(HostSession s){
        HostCaptureService v=running;
        if(v!=null&&v.host==s&&!v.closed)try{v.getSystemService(NotificationManager.class).notify(HostSession.LIVE_ID,s.notice(v));}catch(RuntimeException ignored){}
    }
    static void configure(HostSession s){HostCaptureService v=running;if(v==null||v.host!=s||v.closed||v.io==null)return;
        int size=s.size,fps=s.fps,rate=s.rate;
        v.io.post(()->{if(v.closed || (v.desiredFps==fps&&v.desiredRate==rate&&v.desiredSize==size))return;
            v.desiredSize=size;v.desiredFps=fps;v.desiredRate=rate;v.blockUntilFrame();v.scheduleResize();});
    }
    static void keyframe(HostSession s){HostCaptureService v=running;if(v!=null&&v.host==s&&v.io!=null)
        v.io.post(()->{if(!v.closed&&v.encoder!=null)v.encoder.sync();});}
    @Override public IBinder onBind(Intent intent){return null;}
    @Override public int onStartCommand(Intent i,int flags,int id){
        HostSession s=HostSession.current;
        if(i!=null && "gdesk.host.STOP".equals(i.getAction())){
            if(HostSession.offerMatches(i,s))s.finish(true,"已停止共享");
            if(host==null)stopSelf(id);return START_NOT_STICKY;
        }
        if(!HostSession.offerMatches(i,s) || s.policy.phase!=HostPolicy.Phase.STARTING ||
                host!=null || closed || !HostSession.unlocked(this) || !HostSession.liveNotice(this)){
            if(host==null)stopSelf(id);return START_NOT_STICKY;
        }
        host=s;running=this;
        try{
            if(Build.VERSION.SDK_INT>=29)startForeground(HostSession.LIVE_ID,s.notice(this),ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION);
            else startForeground(HostSession.LIVE_ID,s.notice(this));
            Intent token=i.getParcelableExtra("projection");int result=i.getIntExtra("result",Activity.RESULT_CANCELED);
            if(token==null || result!=Activity.RESULT_OK)throw new IllegalArgumentException();
            projection=getSystemService(MediaProjectionManager.class).getMediaProjection(result,token);
            i.removeExtra("projection");
            if(projection==null)throw new IllegalStateException();
            thread=new HandlerThread("GDesk-host-AVC");thread.start();io=new Handler(thread.getLooper());
            projection.registerCallback(revoked,io);hasProjectionCallback=true;
            displays=getSystemService(DisplayManager.class);displays.registerDisplayListener(changes,io);listening=true;
            IntentFilter f=new IntentFilter(Intent.ACTION_SCREEN_OFF);
            if(Build.VERSION.SDK_INT>=33)registerReceiver(screen,f,Context.RECEIVER_NOT_EXPORTED);else registerReceiver(screen,f);
            registered=true;
            desiredFps=s.fps;desiredRate=s.rate;desiredSize=s.size;
            int[] geom=HostSession.geometry(s.owner);w=geom[0];h=geom[1];rotation=geom[2];
            // On API 34+ a user/OEM may choose a single app. Its actual captured bounds
            // arrive via callback; use view-only until those bounds are confirmed.
            awaitingGeometry=Build.VERSION.SDK_INT>=34;
            io.post(this::reconfigure);
        }catch(RuntimeException e){stopFor("系统未能启动屏幕共享");}
        return START_NOT_STICKY;
    }
    private void blockUntilFrame(){
        accepting=false;configured=false;
        main.post(()->{if(!closed && host!=null && host.same()){host.frameSent=false;HostAccessibility.clear();}});
    }
    private void scheduleResize(){io.removeCallbacks(switchOutput);io.postDelayed(switchOutput,80);}
    private void reconfigure(){
        if(closed || projection==null || w<2 || h<2)return;
        HostEncoder next=null;
        try{
            HostEncoder previous=encoder;accepting=false;configured=false;encoder=null;
            if(display!=null)display.setSurface(null);
            if(previous!=null)previous.release();
            if(closed)return;
            next=new HostEncoder(host,io,this,++epoch,w,h,desiredSize,desiredFps,desiredRate);
            next.open();if(closed){next.release();return;}
            encoder=next;
            int density=Math.max(1,getResources().getConfiguration().densityDpi);
            if(display==null){
                display=projection.createVirtualDisplay("GDesk · 用户授权的屏幕共享",next.width,next.height,density,
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,next.surface,null,io);
                if(display==null)throw new IllegalStateException();
            }else{
                display.resize(next.width,next.height,density);display.setSurface(next.surface);
            }
            final HostEncoder instance=next;final int turn=rotation;final boolean known=!awaitingGeometry;
            configured=true;
            main.post(()->{
                if(closed||encoder!=instance||!host.same())return;
                if(!HostSession.unlocked(host.owner)){stopFor("设备已锁定");return;}
                // Do not signal ready with assumed bounds on Android 14+. The initial
                // resize callback is required even when the dimensions do not change.
                if(!known)return;
                host.captured(instance.sourceW,instance.sourceH,turn);accepting=visible;
                if(host.sendVideo)io.post(()->{if(!closed&&encoder==instance)instance.sync();});
            });
        }catch(Exception e){
            if(next!=null && next!=encoder)next.release();stopFor("屏幕编码不可用，请重新共享");
        }
    }
    public void frameSent(HostEncoder which){
        main.post(()->{if(!closed && encoder==which && host.same() && host.sendVideo && configured)host.frameSent=true;});
    }
    public void error(HostEncoder which){if(which==encoder && !closed)stopFor("屏幕编码中断，请重新共享");}
    private void stopFor(String why){
        accepting=false;HostSession s=host;if(s!=null)s.sendVideo=false;
        main.post(()->{if(s!=null&&s.same())s.finish(true,why);stopSelf();});
    }
    @Override public void onTaskRemoved(Intent root){stopFor("已关闭 GDesk，共享已结束");super.onTaskRemoved(root);}
    @Override public void onDestroy(){
        closed=true;accepting=false;configured=false;
        if(running==this)running=null;
        if(host!=null){host.sendVideo=false;if(host.same())host.finish(true,"屏幕共享已结束");}
        if(registered){try{unregisterReceiver(screen);}catch(RuntimeException ignored){}registered=false;}
        if(listening){try{displays.unregisterDisplayListener(changes);}catch(RuntimeException ignored){}listening=false;}
        Runnable release=()->{
            if(display!=null){try{display.release();}catch(RuntimeException ignored){}display=null;}
            if(encoder!=null){encoder.release();encoder=null;}
            if(projection!=null){try{if(hasProjectionCallback)projection.unregisterCallback(revoked);}catch(RuntimeException ignored){}
                try{projection.stop();}catch(RuntimeException ignored){}projection=null;}
            if(thread!=null)thread.quitSafely();
        };
        if(io!=null){io.removeCallbacks(switchOutput);io.post(release);}else release.run();
        stopForeground(STOP_FOREGROUND_REMOVE);super.onDestroy();
    }
}
