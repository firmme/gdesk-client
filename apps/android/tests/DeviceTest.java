package fun.gblg.udphole;

import android.app.*;

import android.os.*;
import android.view.*;
import android.widget.Button;
import java.io.InputStream;
import java.lang.reflect.*;
import java.util.Arrays;

// Separate instrumentation APK. No special launch intents or test endpoints in Main.
public final class DeviceTest extends Instrumentation {
    private Activity app;

    private void tap(View v) {
        runOnMainSync(v::performClick);
        waitForIdleSync();
    }

    private void checkKeyboard(View remote) throws Exception {
        ViewGroup rail=(ViewGroup)get(app,"rail");
        ViewGroup keyboard=(ViewGroup)get(app,"keyboard");
        ViewGroup tabs=(ViewGroup)get(keyboard,"tabs");
        ViewGroup body=(ViewGroup)get(keyboard,"body");
        View stage=(View)get(app,"stage");
        tap(rail.getChildAt(1));
        if(!keyboard.isShown() || rail.isShown() || body.getChildCount()!=2)
            throw new Exception("landscape shortcut layout");
        tap(((ViewGroup)body.getChildAt(0)).getChildAt(0));
        if(!keyboard.isShown()) throw new Exception("shortcut dismissed keyboard");
        tap(tabs.getChildAt(2));
        ViewGroup bottom=(ViewGroup)body.getChildAt(4);
        View modifier=bottom.getChildAt(0);
        tap(modifier);
        if(!modifier.isSelected()) throw new Exception("modifier selection");
        tap(((ViewGroup)body.getChildAt(2)).getChildAt(1));
        if(modifier.isSelected()) throw new Exception("modifier release");
        tap(tabs.getChildAt(3));
        tap((View)get(app,"handle"));
        tap(rail.getChildAt(0));
        ViewGroup menu=(ViewGroup)((ViewGroup)get(app,"panel")).getChildAt(0);
        tap(((ViewGroup)menu.getChildAt(0)).getChildAt(1));
        for(int i=0;i<50 && remote.getWidth()>remote.getHeight();i++) SystemClock.sleep(100);
        waitForIdleSync();
        tap((View)get(app,"handle"));
        tap(rail.getChildAt(1));
        SystemClock.sleep(350);
        if(body.getChildCount()!=(remote.getWidth()>=560*app.getResources().getDisplayMetrics().density?2:4)
                || stage.getHeight()<remote.getHeight()*.47f)
            throw new Exception("portrait keyboard "+body.getChildCount()+" "+stage.getHeight()+"/"+remote.getHeight());
        if(Build.VERSION.SDK_INT>=30 && remote.getRootWindowInsets().isVisible(WindowInsets.Type.statusBars()))
            throw new Exception("status bar visible");
        View pad=(View)get(app,"pad");
        if(Math.abs(pad.getY()+pad.getHeight()-stage.getHeight())>2)
            throw new Exception("desktop not docked");
        tap(tabs.getChildAt(0));
        SystemClock.sleep(650);
        if(!((View)get(keyboard,"field")).hasFocus() || stage.getHeight()<=0)
            throw new Exception("IME focus or stage");
        tap(tabs.getChildAt(2));
        SystemClock.sleep(450);
        runOnMainSync(app::onBackPressed);
        if(keyboard.isShown() || !remote.isShown()) throw new Exception("back from keyboard");
    }

    @Override public void onCreate(Bundle args) { super.onCreate(args); start(); }

    private Object get(Object target, String key) throws Exception {
        Field f = target.getClass().getDeclaredField(key);
        f.setAccessible(true);
        return f.get(target);
    }
    private void swipe(View pad, float x, float y, float dx, float dy) {
        long t = SystemClock.uptimeMillis();
        int[] steps = { MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE, MotionEvent.ACTION_UP };
        for (int action : steps) {
            MotionEvent event = MotionEvent.obtain(t,SystemClock.uptimeMillis(),action,x,y,0);
            pad.dispatchTouchEvent(event);
            event.recycle();
            if (action == MotionEvent.ACTION_DOWN) { x += dx; y += dy; }
        }
    }
    @Override public void onStart() {
        Bundle result = new Bundle();
        int code = Activity.RESULT_CANCELED;
        try {
            ActivityMonitor monitor = addMonitor("fun.gblg.udphole.Main", null, false);
            try (ParcelFileDescriptor fd=getUiAutomation().executeShellCommand("am start -n fun.gblg.udphole/.Main")) {
                app = waitForMonitorWithTimeout(monitor, 8000);
            }
            if (app == null) throw new Exception("launch timeout");
            waitForIdleSync();
            // Stop the real coordinator before injecting synthetic events. Drain the
            // single network executor so a late disconnect cannot close the decoder.
            Method reset=app.getClass().getDeclaredMethod("reset");
            reset.setAccessible(true);
            runOnMainSync(()->{
                try { reset.invoke(app); } catch(Exception e) {throw new RuntimeException(e);}
            });
            ((java.util.concurrent.ExecutorService)get(app,"NETWORK")).submit(()->{}).get();
            Method event=app.getClass().getDeclaredMethod("event",long.class,String.class,byte[].class);
            event.setAccessible(true);
            long id=(long)get(app,"session");
            String device="{\"id\":\"test1\",\"machine\":\"one\",\"role\":\"win\",\"online\":true,\"number\":\"0123456789AB\",\"name\":\"PC\"}";
            String service="{\"id\":\"test2\",\"machine\":\"one\",\"role\":\"svc\",\"online\":true,\"name\":\"PC\"}";
            String legacy="{\"id\":\"synthetic\",\"machine\":null,\"online\":true,\"name\":\"PC\"}";
            String mobile="{\"id\":\"phone\",\"controllerOnly\":true,\"online\":true,\"name\":\"Android\"}";
            event.invoke(app,id,"peers ["+device+","+service+","+legacy+","+mobile+"]",new byte[0]);
            waitForIdleSync();
            if(((ViewGroup)get(app,"devices")).getChildCount()!=3) throw new Exception("machine groups");
            ViewGroup nav=(ViewGroup)get(app,"nav");
            tap(nav.getChildAt(2));
            ViewGroup profile=(ViewGroup)get(app,"info");
            ViewGroup actions=(ViewGroup)profile.getChildAt(1);
            for(int i=0;i<4;i++) {
                tap(actions.getChildAt(i));
                ViewGroup page=(ViewGroup)get(app,i==0?"accountPanel":i==1?"updatePanel":"guidePanel");
                if(!page.isShown() || profile.isShown() || nav.isShown()) throw new Exception("profile detail "+i);
                runOnMainSync(app::onBackPressed);
                waitForIdleSync();
                if(!profile.isShown() || !nav.isShown()) throw new Exception("profile back");
            }
            tap(nav.getChildAt(0));
            android.widget.EditText number=(android.widget.EditText)get(app,"number");
            android.widget.TextView match=(android.widget.TextView)get(app,"match");
            runOnMainSync(()->number.setText("0123456789ab"));
            if(!match.getText().toString().equals("PC · 在线")) throw new Exception("machine number");
            app.getSharedPreferences("identity",0).edit().remove("directsynthetic").apply();
            View home = (View)get(app,"home"), remote = (View)get(app,"remote");
            View pad = (View)get(app,"pad");
            Button mode = (Button)get(app,"mode");
            Object pointer = get(pad,"pointer");
            runOnMainSync(() -> {
                home.setVisibility(View.GONE);
                remote.setVisibility(View.VISIBLE);
            });
            for (int i=0; i<100 && get(app,"surface")==null; i++) SystemClock.sleep(50);
            if (get(app,"surface")==null) throw new Exception("no surface");

            // Regression: connecting with a live Surface must not wait for
            // another surfaceCreated callback. The coordinator is stopped.
            Method connect=app.getClass().getDeclaredMethod("connect",String.class,boolean.class);
            connect.setAccessible(true);
            runOnMainSync(()->{
                try { connect.invoke(app,"synthetic",false); }
                catch(Exception e) { throw new RuntimeException(e); }
            });
            if (!(boolean)get(app,"requested")) throw new Exception("missing desktop request");
            waitForIdleSync();

            byte[] data;
            try (InputStream in = getContext().getAssets().open("frame.avc")) {
                data = new byte[in.available()];
                new java.io.DataInputStream(in).readFully(data);
            }
            int split = 0;
            for (int i=4; i<data.length-4; i++) {
                if (data[i]==0 && data[i+1]==0 && data[i+2]==1 && (data[i+3]&31)==6) {
                    split = data[i-1]==0 ? i-1 : i;
                    break;
                }
            }
            if (split==0) throw new Exception("no SEI");
            event.invoke(app,id,"video 1 1280 720",Arrays.copyOf(data,split));
            event.invoke(app,id,"frame",Arrays.copyOfRange(data,split,data.length));
            for (int i=0; i<100; i++) {
                waitForIdleSync();
                if ((boolean)get(app,"ready")) break;
                SystemClock.sleep(50);
            }
            if (!(boolean)get(app,"ready")) throw new Exception("first frame timeout, status="+((android.widget.TextView)get(app,"status")).getText()+", session="+get(app,"session"));
            if (((View)get(app,"waiting")).isShown()) throw new Exception("waiting overlay");
            int w=pad.getWidth(), h=pad.getHeight();
            runOnMainSync(() -> swipe(pad,.1f*w,.1f*h,.2f*w,.2f*h));
            if (Math.abs((float)get(pointer,"x")-.7f)>.01f) throw new Exception("trackpad");
            runOnMainSync(() -> {
                mode.performClick();
                swipe(pad,.1f*w,.1f*h,.2f*w,.2f*h);
            });
            if (Math.abs((float)get(pointer,"x")-.3f)>.01f) throw new Exception("touch");
            event.invoke(app,id,"screens {\"mac\":true,\"screens\":[[0,\"main\"],[1,\"external\"]]}",new byte[0]);
            event.invoke(app,id,"status {\"Delay\":23}",new byte[0]);
            waitForIdleSync();
            if (!(boolean)get(app,"mac") || !get(app,"delay").toString().contains("23"))
                throw new Exception("enhanced negotiation");
            Button watch=(Button)get(app,"watch");
            runOnMainSync(()->{
                watch.performClick();
                swipe(pad,0,0,.6f*w,.6f*h);
            });
            if (!(boolean)get(app,"viewOnly") || mode.isEnabled() ||
                    Math.abs((float)get(pointer,"x")-.3f)>.01f) throw new Exception("view-only");
            runOnMainSync(()->watch.performClick());
            event.invoke(app,id,"status {\"Paused\":true}",new byte[0]);
            waitForIdleSync();
            if ((boolean)get(app,"ready")) throw new Exception("pause");
            event.invoke(app,id,"status {\"Paused\":false}",new byte[0]);
            waitForIdleSync();
            if (!(boolean)get(app,"ready")) throw new Exception("resume");
            Button sound=(Button)get(app,"soundButton");
            runOnMainSync(()->sound.performClick());
            for (int i=0;i<20;i++) {
                event.invoke(app,id,"audio",new byte[]{(byte)0xf4,(byte)0xff,(byte)0xfe});
                SystemClock.sleep(10);
            }
            if (get(app,"audio")==null || !(boolean)get(app,"listening"))
                throw new Exception("Opus initialization");
            runOnMainSync(()->sound.performClick());
            checkKeyboard(remote);
            result.putString("result","PASS keyboard, rotation, enhanced screens, view-only, pause, Opus init, H264 1280x720, trackpad, touch, viewport "+w+"x"+h);
            code = Activity.RESULT_OK;
        } catch (Throwable ex) {
            result.putString("result",android.util.Log.getStackTraceString(ex));
        } finally {
            if (app!=null) runOnMainSync(() -> {
                app.getSharedPreferences("identity",0).edit().remove("directsynthetic").apply();
                app.finish();
            });
            finish(code,result);
        }
    }
}
