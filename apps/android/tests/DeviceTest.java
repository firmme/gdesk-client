package fun.gblg.udphole;

import android.app.*;

import android.os.*;
import android.view.*;
import android.view.accessibility.AccessibilityNodeInfo;
import android.widget.Button;
import java.io.InputStream;
import java.lang.reflect.*;
import java.util.Arrays;

// Separate instrumentation APK. No special launch intents or test endpoints in Main.
public final class DeviceTest extends Instrumentation {
    private Activity app;
    private boolean keyboardOnly, viewportIme, androidController;

    private void tap(View v) {
        runOnMainSync(v::performClick);
        waitForIdleSync();
    }

    private boolean clickMenuText(AccessibilityNodeInfo node,String title) {
        if(node==null) return false;
        if(title.contentEquals(node.getText()==null?"":node.getText())) {
            AccessibilityNodeInfo current=node;
            while(current!=null) {
                if(current.isClickable() && current.performAction(AccessibilityNodeInfo.ACTION_CLICK))
                    return true;
                current=current.getParent();
            }
        }
        for(int i=0;i<node.getChildCount();i++) {
            if(clickMenuText(node.getChild(i),title)) return true;
        }
        return false;
    }

    private View findView(View view,String title,boolean byDescription) {
        CharSequence value=byDescription?view.getContentDescription():
                view instanceof android.widget.TextView?((android.widget.TextView)view).getText():null;
        if(value!=null && title.contentEquals(value)) return view;
        if(view instanceof ViewGroup) {
            ViewGroup group=(ViewGroup)view;
            for(int i=0;i<group.getChildCount();i++) {
                View found=findView(group.getChildAt(i),title,byDescription);
                if(found!=null) return found;
            }
        }
        return null;
    }

    private AccessibilityNodeInfo findNode(AccessibilityNodeInfo node,String description) {
        if(node==null)return null;
        if(description.contentEquals(node.getContentDescription()==null?"":node.getContentDescription()))return node;
        for(int i=0;i<node.getChildCount();i++){
            AccessibilityNodeInfo found=findNode(node.getChild(i),description);
            if(found!=null)return found;
        }
        return null;
    }

    private void checkDeviceApps(ViewGroup devices) throws Exception {
        Field user=app.getClass().getDeclaredField("user");
        Field account=app.getClass().getDeclaredField("accountReady");
        Method render=app.getClass().getDeclaredMethod("renderPeers");
        user.setAccessible(true);
        account.setAccessible(true);
        render.setAccessible(true);
        long previousUser=user.getLong(app);
        boolean previousAccount=account.getBoolean(app);
        Runnable refresh=()->{
            try { render.invoke(app); } catch(Exception e) { throw new RuntimeException(e); }
        };
        try {
            user.setLong(app,42L);
            account.setBoolean(app,true);
            runOnMainSync(refresh);
            waitForIdleSync();
            if(findView(devices,"应用",false)!=null || findView(devices,"远程应用",false)!=null)
                throw new Exception("app entry leaked to first-level device cards");
            View more=findView(devices,"PC 更多",true);
            if(more==null) throw new Exception("missing synthetic device control");
            android.content.SharedPreferences prefs=app.getPreferences(0);
            String pinKey="appPins:synthetic";
            String previous=prefs.getString(pinKey,null);
            String a=String.format("%064x",1), b=String.format("%064x",2);
            prefs.edit().putString(pinKey,new org.json.JSONArray()
                    .put(new org.json.JSONObject().put("id",a).put("name","Chrome"))
                    .put(new org.json.JSONObject().put("id",b).put("name","Editor"))
                    .put(new org.json.JSONObject().put("id",a).put("name","Duplicate"))
                    .toString()).apply();
            try {
                tap(more);
                AccessibilityNodeInfo root=null, libraryTile=null, chrome=null, editor=null;
                for(int i=0;i<20 && editor==null;i++){
                    root=getUiAutomation().getRootInActiveWindow();
                    libraryTile=findNode(root,"应用");
                    chrome=findNode(root,"Chrome");
                    editor=findNode(root,"Editor");
                    if(editor==null) SystemClock.sleep(50);
                }
                if(libraryTile==null || chrome==null || editor==null || findNode(root,"Duplicate")!=null)
                    throw new Exception("device sheet missing ordered app shortcuts");
                android.graphics.Rect entry=new android.graphics.Rect(), first=new android.graphics.Rect(), second=new android.graphics.Rect();
                libraryTile.getBoundsInScreen(entry);
                chrome.getBoundsInScreen(first);
                editor.getBoundsInScreen(second);
                if(entry.top!=first.top || first.top!=second.top || !(entry.left<first.left && first.left<second.left))
                    throw new Exception("app shortcuts are not in one horizontal row");
                if(!libraryTile.performAction(AccessibilityNodeInfo.ACTION_CLICK))
                    throw new Exception("apps entry was not clickable");
            } finally {
                prefs.edit().putString(pinKey,previous).apply();
            }
            waitForIdleSync();
            Dialog library=(Dialog)get(app,"dialog");
            if(library==null || !library.isShowing()
                    || findView(library.getWindow().getDecorView(),"选择运行中的窗口",false)==null
                    || findView(library.getWindow().getDecorView(),"添加应用",false)==null)
                throw new Exception("apps entry did not open the full app library");
            runOnMainSync(library::dismiss);
        } finally {
            user.setLong(app,previousUser);
            account.setBoolean(app,previousAccount);
            runOnMainSync(refresh);
            waitForIdleSync();
        }
    }

    private void keyboardOption(String title) throws Exception {
        View rail=(View)get(app,"rail");
        if(!rail.isShown()) tap((View)get(app,"handle"));
        View button=(View)get(app,"sessionKeyboard");
        if(!((View)get(app,"keyboard")).isShown() && !(boolean)get(app,"keyboardPassthrough")) {
            tap(button);
            waitForIdleSync();
            if(!((View)get(app,"keyboard")).isShown()) throw new Exception("keyboard did not open");
            if(!rail.isShown()) tap((View)get(app,"handle"));
        }
        tap(button);
        waitForIdleSync();
        for(int i=0;i<20;i++) {
            if(clickMenuText(getUiAutomation().getRootInActiveWindow(),title)) {
                waitForIdleSync();
                return;
            }
            SystemClock.sleep(50);
        }
        throw new Exception("keyboard toolbar option not found: "+title);
    }

    private void checkRail(ViewGroup rail,View handle,View stage,boolean left) throws Exception {
        String[] names={"应用","键盘",((boolean)get(get(get(app,"pad"),"pointer"),"direct"))?"触控":"鼠标","更多","旋转","断开","收起"};
        if(!rail.isShown() || rail.getChildCount()!=names.length || rail.getWidth()<=0
                || rail.getX()<0 || rail.getX()+rail.getWidth()>stage.getWidth()+1
                || rail.getY()<0 || rail.getY()+rail.getHeight()>stage.getHeight()+1)
            throw new Exception("toolbar bounds");
        float edge=left?rail.getX():stage.getWidth()-rail.getX()-rail.getWidth();
        if(edge>7*app.getResources().getDisplayMetrics().density
                || Math.abs(rail.getY()+rail.getHeight()/2f-handle.getY()-handle.getHeight()/2f)>2)
            throw new Exception("toolbar not anchored to handle");
        int end=0;
        for(int i=0;i<names.length;i++) {
            View key=rail.getChildAt(i);
            if(!key.isShown() || key!=findView(rail,names[i],false) || key.getLeft()<end
                    || key.getWidth()<=0 || key.getRight()>rail.getWidth())
                throw new Exception("toolbar slot "+names[i]);
            end=key.getRight();
        }
    }

    private void checkKeyboard(View remote) throws Exception {
        ViewGroup rail=(ViewGroup)get(app,"rail");
        ViewGroup keyboard=(ViewGroup)get(app,"keyboard");
        ViewGroup body=(ViewGroup)get(keyboard,"body");
        View stage=(View)get(app,"stage");
        android.content.SharedPreferences prefs=app.getSharedPreferences("identity",0);
        boolean old=prefs.getBoolean("floatingKeyboard",false);
        int previousType=prefs.getInt("sessionKeyboardType",1);
        try {
            prefs.edit().putBoolean("floatingKeyboard",false).commit();
            keyboardOption("快捷键");
            int shortcutRows=remote.getWidth()>=560*app.getResources().getDisplayMetrics().density?2:4;
            if(!keyboard.isShown() || rail.isShown() || body.getChildCount()!=shortcutRows)
                throw new Exception("landscape shortcut layout");
            tap(((ViewGroup)body.getChildAt(0)).getChildAt(0));
            if(!keyboard.isShown()) throw new Exception("shortcut dismissed keyboard");
            keyboardOption("电脑键盘");
            runOnMainSync(()->{try {
                Object current=get(app,"keyboard");
                current.getClass().getDeclaredMethod("close").invoke(current);
            } catch(Exception e) { throw new RuntimeException(e); }});
            tap((View)get(app,"handle"));
            tap((View)get(app,"sessionKeyboard"));
            waitForIdleSync();
            if(!keyboard.isShown() || body.getChildCount()!=5)
                throw new Exception("single tap did not restore last keyboard type");
            ViewGroup letters=(ViewGroup)body.getChildAt(2);
            if(findView(letters,"Caps",false)!=letters.getChildAt(0)
                    || findView(letters,"A",false)!=letters.getChildAt(1))
                throw new Exception("Caps must precede A");
            ViewGroup bottom=(ViewGroup)body.getChildAt(4);
            for(int i=0;i<3;i++) tap(bottom.getChildAt(i));
            tap(((ViewGroup)body.getChildAt(3)).getChildAt(0)); // Shift
            tap(bottom.getChildAt(bottom.getChildCount()-1));
            bottom=(ViewGroup)body.getChildAt(4);
            for(int i=0;i<3;i++)
                if(!bottom.getChildAt(i).isSelected()) throw new Exception("modifier lost across pages");
            ViewGroup nav=(ViewGroup)body.getChildAt(3);
            if(!nav.getChildAt(0).isSelected()) throw new Exception("Shift lost across pages");
            tap(nav.getChildAt(3)); // PgUp consumes the pending chord.
            if(nav.getChildAt(0).isSelected() || bottom.getChildAt(0).isSelected())
                throw new Exception("modifier not released after chord");
            tap(bottom.getChildAt(bottom.getChildCount()-1));
            if(stage.getHeight()>=remote.getHeight()) throw new Exception("keyboard not docked");
            keyboardOption("悬浮 GDesk 键盘");
            if(keyboard.getParent()!=stage || stage.getHeight()!=remote.getHeight())
                throw new Exception("floating keyboard resized viewport");
            View drag=((ViewGroup)get(keyboard,"grip")).getChildAt(0);
            runOnMainSync(()->swipe(drag,drag.getWidth()/2f,drag.getHeight()/2f,0,-32));
            if(keyboard.getTranslationY()>=0) throw new Exception("floating keyboard did not drag");
            View ctrl=((ViewGroup)body.getChildAt(4)).getChildAt(0);
            tap(ctrl);
            if(!ctrl.isSelected()) throw new Exception("modifier did not arm in floating mode");
            keyboardOption("收起键盘");
            if(keyboard.isShown() || ctrl.isSelected()) throw new Exception("keyboard did not close cleanly");
            keyboardOption("外接键盘直通");
            if(!(boolean)get(app,"keyboardPassthrough") || keyboard.isShown())
                throw new Exception("hardware passthrough did not take over");
            keyboardOption("手机输入法");
            if((boolean)get(app,"keyboardPassthrough"))
                throw new Exception("hardware passthrough stayed on in IME mode");
            SystemClock.sleep(650);
            if(!((View)get(keyboard,"direct")).hasFocus() || stage.getHeight()<=0)
                throw new Exception("IME focus or stage");
            runOnMainSync(app::onBackPressed);
            if(keyboard.isShown() || !remote.isShown()) throw new Exception("back from keyboard");

            tap((View)get(app,"handle"));
            View handle=(View)get(app,"handle");
            checkRail(rail,handle,stage,false);
            for(int i=0;i<55 && !handle.isShown();i++) SystemClock.sleep(100);
            if(!handle.isShown() || rail.isShown())throw new Exception("toolbar did not fold on idle");
            runOnMainSync(()->swipe(handle,handle.getWidth()/2f,handle.getHeight()/2f,-stage.getWidth(),stage.getHeight()/4f));
            waitForIdleSync();
            if(handle.getX()>1 || rail.isShown())throw new Exception("toolbar drag did not dock left");
            tap(handle);
            checkRail(rail,handle,stage,true);
            tap(findView(rail,"更多",false));
            if(rail.isShown() || !((View)get(app,"panel")).isShown())throw new Exception("more panel");
            runOnMainSync(app::onBackPressed);
            waitForIdleSync();
            checkRail(rail,handle,stage,true);
            tap(findView(rail,"旋转",false));
            for(int i=0;i<50 && remote.getWidth()>remote.getHeight();i++) SystemClock.sleep(100);
            waitForIdleSync();
            tap(handle);
            checkRail(rail,handle,stage,true);
            tap(findView(rail,"收起",false));
            if(!handle.isShown())throw new Exception("manual toolbar collapse");
            prefs.edit().putBoolean("floatingKeyboard",false).commit();
            keyboardOption("电脑键盘");
            if(body.getChildCount()!=5 || stage.getHeight()<remote.getHeight()*.47f)
                throw new Exception("portrait keyboard "+body.getChildCount()+" "+stage.getHeight()+"/"+remote.getHeight());
            if(Build.VERSION.SDK_INT>=30 && remote.getRootWindowInsets().isVisible(WindowInsets.Type.statusBars()))
                throw new Exception("status bar visible");
            View pad=(View)get(app,"pad");
            if(Math.abs(pad.getY()+pad.getHeight()-stage.getHeight())>2)
                throw new Exception("desktop not docked");
            runOnMainSync(app::onBackPressed);
        } finally {
            prefs.edit().putBoolean("floatingKeyboard",old).putInt("sessionKeyboardType",previousType).commit();
        }
    }

    @Override public void onCreate(Bundle args) {
        androidController="true".equals(args.getString("androidController"));
        keyboardOnly="true".equals(args.getString("keyboardOnly"));
        viewportIme="true".equals(args.getString("viewportIme"));
        super.onCreate(args);
        start();
    }

    private void checkKeyboardRoutes() throws Exception {
        View remote=(View)get(app,"remote");
        View home=(View)get(app,"home");
        ViewGroup keyboard=(ViewGroup)get(app,"keyboard");
        android.content.SharedPreferences prefs=app.getSharedPreferences("identity",0);
        int old=prefs.getInt("sessionKeyboardType",1);
        try {
            prefs.edit().putInt("sessionKeyboardType",1).commit();
            runOnMainSync(()->{
                try {
                    home.setVisibility(View.GONE);
                    remote.setVisibility(View.VISIBLE);
                    for(String name:new String[]{"foreground","resumed","ready","desktopTextInput"}) {
                        Field field=app.getClass().getDeclaredField(name);
                        field.setAccessible(true);
                        field.setBoolean(app,true);
                    }
                } catch(Exception ex) { throw new RuntimeException(ex); }
            });
            waitForIdleSync();
            keyboardOption("外接键盘直通");
            if(!(boolean)get(app,"keyboardPassthrough") || keyboard.isShown())
                throw new Exception("hardware mode did not activate");
            keyboardOption("手机输入法");
            if((boolean)get(app,"keyboardPassthrough") || !keyboard.isShown())
                throw new Exception("IME mode did not replace hardware mode");
            android.widget.EditText editor=(android.widget.EditText)get(keyboard,"direct");
            for(int i=0;i<30 && !editor.hasWindowFocus();i++) SystemClock.sleep(50);
            runOnMainSync(()->{
                if(!editor.isShown() || !editor.hasFocus()) throw new AssertionError("IME editor focus");
                android.view.inputmethod.InputConnection input=editor.onCreateInputConnection(
                        new android.view.inputmethod.EditorInfo());
                if(input==null || !input.setComposingText("zhongwen",1)
                        || !"zhongwen".contentEquals(input.getTextBeforeCursor(20,0)))
                    throw new AssertionError("IME preedit");
                if(editor.getAlpha()!=0 || keyboard.getHeight()>1)
                    throw new AssertionError("direct phone IME must not display a local editor or toolbar");
                if(!input.deleteSurroundingText(1,0)
                        || !"zhongwe".contentEquals(input.getTextBeforeCursor(20,0)))
                    throw new AssertionError("IME preedit backspace");
                if(!input.commitText("中文",1) || !input.finishComposingText()
                        || input.getTextBeforeCursor(20,0).length()!=0)
                    throw new AssertionError("candidate commit must consume preedit before finish");
                if(!input.setComposingText("swipe",1) || !input.finishComposingText()
                        || !input.finishComposingText() || input.getTextBeforeCursor(20,0).length()!=0)
                    throw new AssertionError("finishing composition must drain it once");
                if(Build.VERSION.SDK_INT>=34 && (!input.setComposingText("zhongwen",1)
                        || !input.replaceText(0,8,"中文",1,null)
                        || input.getTextBeforeCursor(20,0).length()!=0))
                    throw new AssertionError("IME replaceText must commit the selected candidate");
            });
        } finally {
            prefs.edit().putInt("sessionKeyboardType",old).commit();
        }
    }

    private void setField(String key,Object value) throws Exception {
        Field field=app.getClass().getDeclaredField(key);
        field.setAccessible(true);
        field.set(app,value);
    }

    private Object call(String name,Class<?>[] types,Object... args) throws Exception {
        Method method=app.getClass().getDeclaredMethod(name,types);
        method.setAccessible(true);
        return method.invoke(app,args);
    }

    // Exercise the real Activity and its buttons with synthetic events only. The
    // coordinator is stopped by onStart before this runs; no device is contacted.
    private void checkAndroidController() throws Exception {
        final java.util.concurrent.atomic.AtomicReference<Throwable> failed=new java.util.concurrent.atomic.AtomicReference<>();
        runOnMainSync(()->{
            try {
                final String key="synthetic-android-host";
                org.json.JSONObject target=new org.json.JSONObject().put("id",key).put("role","android-host")
                    .put("online",true).put("controllerOnly",false).put("name","Android host");
                setField("peers",new org.json.JSONArray().put(target));
                setField("connState",1);
                call("connect",new Class<?>[]{String.class,boolean.class},key,false);
                Button mode=(Button)get(app,"sessionWatch");
                View keyboard=(View)get(app,"sessionKeyboard"), nav=(View)get(app,"androidNavigation");
                if(!(boolean)get(app,"viewOnly") || keyboard.isEnabled() || mode.isEnabled())
                    throw new AssertionError("input before peer consent");
                long id=(long)get(app,"session");
                String header="screens "+new org.json.JSONObject().put("android_host",true).put("android_access","view")
                    .put("desktop_text_input",true).put("screens",new org.json.JSONArray().put(new org.json.JSONArray().put(0).put("Android")));
                Class<?>[] signature={long.class,String.class};
                call("update",signature,id,header);
                if(!(boolean)get(app,"viewOnly") || !mode.isEnabled() || nav.getVisibility()==View.VISIBLE)
                    throw new AssertionError("incorrect view state");
                mode.performClick();
                if(!(boolean)get(app,"viewOnly") || keyboard.isEnabled()) throw new AssertionError("unapproved upgrade");
                call("update",signature,id,"status {\"AndroidAccess\":\"view\"}");
                mode.performClick();
                call("update",signature,id,"status {\"AndroidAccess\":\"control\"}");
                if((boolean)get(app,"viewOnly") || !keyboard.isEnabled() || nav.getVisibility()!=View.VISIBLE
                    || findView(nav,"返回",false)==null || findView(nav,"主页",false)==null || findView(nav,"最近任务",false)==null
                    || ((View)get(app,"sessionInputActions")).getVisibility()!=View.GONE
                    || ((View)get(app,"sessionRemoteDisplay")).getVisibility()!=View.GONE)
                    throw new AssertionError("control grant did not expose only Android controls");
                mode.performClick();
                call("update",signature,id,"status {\"AndroidAccess\":\"control\"}");
                if(!(boolean)get(app,"viewOnly") || keyboard.isEnabled())throw new AssertionError("late grant after downgrade");
                call("reset",new Class<?>[0]);
                if(!(boolean)get(app,"viewOnly") || (boolean)get(app,"ready"))throw new AssertionError("grant retained at disconnect");
            }catch(Throwable t){failed.set(t);}
        });
        if(failed.get()!=null)throw new Exception("Android controller instrumentation",failed.get());
    }

    private String checkViewportIme() throws Exception {
        if(Build.VERSION.SDK_INT<30) throw new Exception("viewportIme requires platform IME visibility");
        final View remote=(View)get(app,"remote"), stage=(View)get(app,"stage");
        final View keyboard=(View)get(app,"keyboard"), video=(View)get(app,"video"), curtain=(View)get(app,"videoCurtain");
        final Class<?>[] none=new Class<?>[0];
        runOnMainSync(()->{try {
            ((View)get(app,"home")).setVisibility(View.GONE);
            remote.setVisibility(View.VISIBLE);
            call("setRemoteInsets",new Class<?>[]{boolean.class},true);
            call("immersive",none);
            for(String f:new String[]{"foreground","resumed","singleApp","ready","appOpened","appTextInput","appInteractive","appViewportLayoutReady"}) setField(f,true);
            for(String f:new String[]{"paused","blocked","viewOnly","parkingApp"})setField(f,false);
            app.getSharedPreferences("identity",0).edit().putInt("sessionKeyboardType",3).apply();
        } catch(Exception e) { throw new RuntimeException(e); }});
        byte[] stream;
        try(InputStream in=getContext().getAssets().open("frame.avc")){
            stream=new byte[in.available()];new java.io.DataInputStream(in).readFully(stream);
        }
        int cut=0;
        for(int i=4;i<stream.length-4;i++){
            if(stream[i]==0 && stream[i+1]==0 && stream[i+2]==1 && (stream[i+3]&31)==6){
                cut=stream[i-1]==0?i-1:i;break;
            }
        }
        if(cut==0)throw new Exception("no test frame");
        Method event=app.getClass().getDeclaredMethod("event",long.class,String.class,byte[].class);
        event.setAccessible(true);
        StringBuilder result=new StringBuilder("PASS");
        for(int orient:new int[]{android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE,android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT}) {
            boolean landscape=orient==android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE;
            runOnMainSync(()->app.setRequestedOrientation(orient));
            for(int i=0;i<60 && (stage.getWidth()==0 || (stage.getWidth()>stage.getHeight())!=landscape);i++) SystemClock.sleep(50);
            waitForIdleSync();SystemClock.sleep(500);
            int w=remote.getWidth(),h=remote.getHeight(),dpi=app.getResources().getDisplayMetrics().densityDpi;
            if(w<=0||h<=0||(w>h)!=landscape)throw new Exception("could not orient test window: "+w+"x"+h);
            long id=(long)get(app,"session");
            long epoch=10+orient;
            event.invoke(app,id,"video "+epoch+" 1280 720 1280 720 "+epoch+" 96 "+w+" "+h+" "+dpi,Arrays.copyOf(stream,cut));
            event.invoke(app,id,"frame",Arrays.copyOfRange(stream,cut,stream.length));
            for(int i=0;i<60 && ((long)get(app,"appFrameEpoch")!=epoch || !(boolean)get(app,"framePresented"));i++)SystemClock.sleep(50);
            waitForIdleSync();
            if(!(boolean)get(app,"ready") || curtain.isShown()) throw new Exception("test frame not displayed");
            final String target=(String)call("appViewport",none);
            final int before=stage.getHeight(); final StringBuilder clipExample=new StringBuilder(); final int[] preDraws={0},changes={0},blackouts={0},clipped={0};
            ViewTreeObserver.OnPreDrawListener watch=()->{try{
                preDraws[0]++;
                if(!target.equals(call("appViewport",none)))changes[0]++;
                if(curtain.isShown() || !(boolean)get(app,"ready"))blackouts[0]++;
                if(!video.isLayoutRequested() && (video.getX() < -1 || video.getY() < -1
                        || video.getX()+video.getWidth()>stage.getWidth()+1 || video.getY()+video.getHeight()>stage.getHeight()+1)){
                    clipped[0]++;
                    if(clipExample.length()==0)clipExample.append(" at ").append(video.getX()).append(",").append(video.getY())
                            .append(" surface=").append(video.getWidth()).append("x").append(video.getHeight())
                            .append(" stage=").append(stage.getWidth()).append("x").append(stage.getHeight());
                }
                return true;
            } catch(Exception e){throw new RuntimeException(e);} };
            runOnMainSync(()->stage.getViewTreeObserver().addOnPreDrawListener(watch));
            int occupied=0;
            try {
                for(int cycle=0;cycle<2;cycle++){
                    View rail=(View)get(app,"rail");
                    if(!rail.isShown())tap((View)get(app,"handle"));
                    tap((View)get(app,"sessionKeyboard"));
                    for(int i=0;i<60 && !remote.getRootWindowInsets().isVisible(WindowInsets.Type.ime());i++)SystemClock.sleep(50);
                    if(!remote.getRootWindowInsets().isVisible(WindowInsets.Type.ime()) || !keyboard.isShown())
                        throw new Exception("toolbar did not open actual system IME: "+orient+"/"+cycle);
                    SystemClock.sleep(300);
                    occupied=Math.max(occupied,before-stage.getHeight());
                    if(keyboard.getHeight()>1)throw new Exception("visible local editor");
                    // This is handled by the real input method or the OS, not app.onBackPressed().
                    try(ParcelFileDescriptor p=getUiAutomation().executeShellCommand("input keyevent KEYCODE_BACK");
                            java.io.InputStream in=new ParcelFileDescriptor.AutoCloseInputStream(p)) {while(in.read()!=-1){}}
                    for(int i=0;i<60 && (keyboard.isShown() || remote.getRootWindowInsets().isVisible(WindowInsets.Type.ime()));i++)SystemClock.sleep(50);
                    if(keyboard.isShown() || remote.getRootWindowInsets().isVisible(WindowInsets.Type.ime()))
                        throw new Exception("system dismissed but GDesk keyboard stayed open");
                    waitForIdleSync();SystemClock.sleep(300);
                    if(before!=stage.getHeight()||!remote.isShown())throw new Exception("stage did not recover");
                }
            } finally {runOnMainSync(()->stage.getViewTreeObserver().removeOnPreDrawListener(watch));}
            if(changes[0]!=0||blackouts[0]!=0||clipped[0]!=0)throw new Exception("viewport changed="+changes[0]+", black="+blackouts[0]+", clipped="+clipped[0]+clipExample);
            result.append(" ").append(w).append("x").append(h).append(": IME cycles=2, occupied=").append(occupied)
                    .append(", traversals=").append(preDraws[0]).append(", viewport changes/curtains/clips=0;");
        }
        return result.toString();
    }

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
            try (ParcelFileDescriptor fd=getUiAutomation().executeShellCommand("am start -n "+getTargetContext().getPackageName()+"/fun.gblg.udphole.Main")) {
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
            if(androidController) {
                checkAndroidController();
                result.putString("result","PASS Android controller consent, denial, upgrade, navigation, revoke and disconnect");
                code=Activity.RESULT_OK;
                return;
            }
            if(viewportIme) {
                result.putString("result", checkViewportIme());
                code=Activity.RESULT_OK;
                return;
            }
            if(keyboardOnly) {
                checkKeyboardRoutes();
                result.putString("result","PASS hardware/IME toolbar switching, focus and composition");
                code=Activity.RESULT_OK;
                return;
            }
            Method event=app.getClass().getDeclaredMethod("event",long.class,String.class,byte[].class);
            event.setAccessible(true);
            long id=(long)get(app,"session");
            String device="{\"id\":\"test1\",\"machine\":\"one\",\"role\":\"win\",\"online\":true,\"number\":\"0123456789AB\",\"name\":\"PC\"}";
            String service="{\"id\":\"test2\",\"machine\":\"one\",\"role\":\"svc\",\"online\":true,\"name\":\"PC\"}";
            String legacy="{\"id\":\"synthetic\",\"machine\":null,\"online\":true,\"name\":\"PC\"}";
            String mobile="{\"id\":\"phone\",\"controllerOnly\":true,\"online\":true,\"name\":\"Android\"}";
            event.invoke(app,id,"peers ["+device+","+service+","+legacy+","+mobile+"]",new byte[0]);
            waitForIdleSync();
            ViewGroup devices=(ViewGroup)get(app,"devices");
            if(devices.getChildCount()!=3) throw new Exception("machine groups");
            checkDeviceApps(devices);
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
            event.invoke(app,id,"screens {\"mac\":true,\"desktop_text_input\":true,\"screens\":[[0,\"main\"],[1,\"external\"]]}",new byte[0]);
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
            result.putString("result","PASS device app entry, keyboard, rotation, enhanced screens, view-only, pause, Opus init, H264 1280x720, trackpad, touch, viewport "+w+"x"+h);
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
