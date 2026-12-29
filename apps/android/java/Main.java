package fun.gblg.udphole;

import android.app.Activity;
import android.content.*;
import android.content.pm.ActivityInfo;
import android.graphics.*;
import android.os.Bundle;
import android.util.Base64;
import android.view.*;
import android.widget.*;
import org.json.*;
import java.security.SecureRandom;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicLong;

public final class Main extends Activity {
    static { System.loadLibrary("gdesk_android"); }
    private native void runClient(long session, byte[] seed, boolean tablet);
    private native boolean sendMedia(long id,int kind,byte[] data);
    private native boolean queueClipboardBulk(long id,int kind,byte[] data);
    private static final ExecutorService CLIPS = Executors.newSingleThreadExecutor();
    private boolean mediaEnabled, mediaBulk;
    private boolean desktopTextInput, keyboardPassthrough, remoteLocked;
    private final ImeCommit.LockPrompt lockPrompt=new ImeCommit.LockPrompt();
    private final HardwareKeys hardwareKeys=new HardwareKeys();
    private volatile boolean mediaBusy, mediaDiscard, mediaPreparing;
    private long clipFetchStamp, clipBytes;
    private final PasteIntent pasteIntent=new PasteIntent();
    private Button clipAction,systemShortcut;
    private final java.util.concurrent.atomic.AtomicReference<java.util.List<java.io.File>> stagedClipboard
            = new java.util.concurrent.atomic.AtomicReference<>();
    private native boolean command(long session, String message);
    private native boolean queueInput(long session,String batch);
    private static final ExecutorService NETWORK = Executors.newSingleThreadExecutor();
    private static final ExecutorService DECODE = Executors.newSingleThreadExecutor();
    private static final AtomicLong NEXT = new AtomicLong();
    private final AtomicLong decodeGen = new AtomicLong();
    private volatile long session;
    private volatile Surface surface;
    private Decoder decoder;

    private void closeDecoderAsync() {
        decodeGen.incrementAndGet();
        DECODE.execute(() -> {
            if (decoder != null) {
                decoder.close();
                decoder = null;
            }
        });
    }
    private LinearLayout home, remote, devices, statusBox;
    private TextView statusTitle, statusDetail, path, waiting, localIdentityValue;
    private String localKey="";
    private Button statusRetry;
    private int connState; // 0 = connecting, 1 = connected, 2 = failed
    private String connError = "";
    private FrameLayout stage;
    private SurfaceView video;
    private View videoCurtain;
    private Pad pad;
    private RemoteKeyboard keyboard;
    private byte[] seed;
    private String peer, route;
    private volatile boolean foreground;
    private long backgroundedAt;
    private boolean ready;
    private boolean windowsHost;
    private boolean retryOpening,homePortraitPending;
    private int lastPhysicalOrientation=-1;
    private android.view.OrientationEventListener homePortraitListener;
    private boolean tablet(){return getResources().getConfiguration().smallestScreenWidthDp>=600;}
    private boolean landscape(){return getResources().getConfiguration().orientation==android.content.res.Configuration.ORIENTATION_LANDSCAPE;}
    private void applyDirection(SessionOrientationPolicy.Direction d){
        switch(d){
            case SYSTEM:setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);break;
            case PORTRAIT:setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT);break;
            case LANDSCAPE:setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);break;
            case KEEP:break;
        }
    }
    private void cancelHomePortraitLock(){
        homePortraitPending=false;lastPhysicalOrientation=-1;
        if(homePortraitListener!=null)homePortraitListener.disable();
    }
    private void maybeReleaseHomePortrait(){
        if(homePortraitPending && peer==null && retryPeer==null && !landscape()
                && SessionOrientationPolicy.upright(lastPhysicalOrientation)){
            cancelHomePortraitLock();applyDirection(SessionOrientationPolicy.Direction.SYSTEM);
        }
    }
    private void activateHomePortraitListener(){
        if(!homePortraitPending || !resumed)return;
        if(homePortraitListener==null)homePortraitListener=new android.view.OrientationEventListener(this){
            @Override public void onOrientationChanged(int value){
                lastPhysicalOrientation=value;maybeReleaseHomePortrait();
            }
        };
        if(homePortraitListener.canDetectOrientation())homePortraitListener.enable();
    }
    private void restoreHomePortrait(){
        cancelHomePortraitLock();
        applyDirection(SessionOrientationPolicy.reset(tablet(),true,false));
        if(!tablet()){homePortraitPending=true;activateHomePortraitListener();}
    }
    private void retainRetryDirection(){
        cancelHomePortraitLock();
        if(tablet())return;
        int current=getRequestedOrientation();
        // Preserve an explicit manual direction even if configuration is
        // still catching up. A sensor-following session gets a temporary
        // hold on its currently visible orientation.
        if(current==ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                || current==ActivityInfo.SCREEN_ORIENTATION_SENSOR
                || current==ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
                || current==ActivityInfo.SCREEN_ORIENTATION_USER)
            applyDirection(SessionOrientationPolicy.entry(false,landscape(),false,true));
    }
    private static final long BACKGROUND_GRACE_MS = 30_000;
    private static final long RETRY_WINDOW_MS = 30_000;
    private static final long RETRY_COOLDOWN_MS = 45_000;
    private final android.os.Handler sessionTimer = new android.os.Handler(android.os.Looper.getMainLooper());
    private final Runnable backgroundExpiry = () -> {
        if (!foreground) {
            restart();
        }
    };
    private boolean assistanceConnection;
    private volatile boolean surfaceNeedsRefresh;
    private int mediaRecoveryAttempts=0;
    private final Runnable mediaRecoveryTimeout=()->{
        if(peer!=null && foreground && this.requested && !this.hasFrame && !surfaceNeedsRefresh){
            recoverMedia(session,"画面恢复超时");
        }
    };
    private void recoverMedia(long id,String message){
        runOnUiThread(()->{
            if(session!=id || peer==null)return;
            if(!foreground || surface==null || !surface.isValid()){surfaceNeedsRefresh=true;return;}
            if(mediaRecoveryAttempts>=2){
                waiting.setText("画面暂未恢复，可尝试刷新或断开："+message);
                return;
            }
            mediaRecoveryAttempts++;
            framePresented=hasFrame=ready=false;pad.release();releaseHardwareKeys();
            if(!retainAppFrame)coverVideo();
            closeDecoderAsync();command(id,"\"Refresh\"");
            waiting.setText("正在恢复画面…");
            sessionTimer.removeCallbacks(mediaRecoveryTimeout);
            sessionTimer.postDelayed(mediaRecoveryTimeout,singleApp?2000:5000);
        });
    }
    private String retryApplication;
    private boolean retrySingleApp;
    private long retryNotBefore;
    private final Runnable retryPoll=new Runnable(){
        @Override public void run(){
            if(retryPeer==null)return;
            resumeRetriedDesktop();
            if(retryPeer!=null)sessionTimer.postDelayed(this,1000);
        }
    };
    private boolean backgroundSound;
    private String retryPeer;
    private long retryAccount, retryUntil, nextRetryAllowed;
    private boolean retryViewOnly;
    private String retryFailure, pendingSessionNotice;
    private long pendingSessionNoticeAt;
    private boolean resumed;
    private final Runnable retryExpiry = this::endDesktopRetry;
    private volatile SessionMetrics metrics = new SessionMetrics();
    private TextView statistics,performanceHUD;
    private android.widget.Switch performanceHUDToggle;
    private Button nativeGPUChoice;
    private LinearLayout cursorModeGroup;
    private Button[] cursorModeOptions;
    private boolean syncingPerformanceHUD;
    private final Runnable refreshStats = new Runnable() {
        @Override public void run() {
            if (!foreground || peer == null) return;
            boolean showPanel=statistics!=null && statistics.isShown();
            boolean showHUD=performanceHUD!=null && performanceHUD.isShown();
            if(!showPanel && !showHUD)return;
            String sample = metrics.sample(android.os.SystemClock.elapsedRealtime());
            String summary=sample.isEmpty()?"正在统计视频…":sample;
            if(showPanel)statistics.setText(summary);
            if(showHUD)performanceHUD.setText((route.isEmpty()?"连接中":route)+" · "+(hasFrame?width+"×"+height:"—")+delay+"\n"+(metrics.compact().isEmpty()?"— FPS · —":metrics.compact()));
            sessionTimer.postDelayed(this, 1000);
        }
    };
    boolean isForeground(){return foreground;}
    private int width = 16, height = 9;
    private int displayWidth = 16, displayHeight = 9;
    private static final int GREEN = 0xff65e1be;

    int dp(int n) { return Math.round(n * getResources().getDisplayMetrics().density); }
    LinearLayout column() {
        LinearLayout v = new LinearLayout(this);
        v.setOrientation(LinearLayout.VERTICAL);
        return v;
    }
    TextView label(LinearLayout parent, String text, int size, int color) {
        TextView v = new TextView(this);
        v.setTextSize(size);
        v.setTextColor(color);
        v.setText(text);
        v.setPadding(0, dp(6), 0, dp(6));
        parent.addView(v);
        return v;
    }
    Button button(LinearLayout parent, String text, Runnable action) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(text);
        b.setTextColor(GREEN);
        b.setOnClickListener(v -> action.run());
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(dp(48));
        b.setStateListAnimator(null);
        b.setPadding(dp(16),0,dp(16),0);
        style(b,SOFT,26);
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(-2,-2);
        lp.setMargins(dp(3),dp(4),dp(3),dp(4));
        parent.addView(b,lp);
        return b;
    }


    private static final String[] QUALITY = {"流畅 · 540p / 24 FPS / 2 Mbps", "标准 · 720p / 30 FPS / 3 Mbps",
            "高清 · 1080p / 30 FPS / 6 Mbps", "高帧率 · 1080p / 60 FPS / 12 Mbps",
            "超清 · 2K / 30 FPS / 16 Mbps"};
    private static final int[] BITRATES={0,2,3,4,6,8,10,12,16,20,30};
    private static final String[] BITRATE_OPTIONS={"自动","2 Mbps","3 Mbps","4 Mbps","6 Mbps","8 Mbps","10 Mbps","12 Mbps","16 Mbps","20 Mbps","30 Mbps"};
    private static final String[] RESOLUTIONS = {"自动清晰", "768p", "1080p", "2K（1440p）", "4K（2160p）"};
    private static final String[] DISPLAY_DENSITIES = {"自动（适合本机）","100%","125%","150%","175%","200%","250%","300%"};
    private static final String[] DISPLAY_MATCH = {"不改变远端显示器", "让远端显示器匹配本机"};
    private static final String[] ROUTES = {"自动选择", "仅 LAN/P2P", "UDP Relay", "WebSocket Relay"};
    private static final String[] PATHS = {"auto", "direct", "udp", "ws"};
    private static final String[] COLORS = {"真彩", "高彩", "256 色", "黑白"};
    private static final String[] COLOR_IDS = {"True", "High", "Indexed", "Gray"};
    private static final String[] INPUT_MODES = {"鼠标指针", "屏幕触控"};
    private static final String[] SWITCHES = {"关闭", "开启"};
    private static final String[] KEYBOARD_PREFERENCES={"剪贴板粘贴","快捷键","电脑键盘","手机输入法","外接键盘"};
    private static final String[] SOUND_MODES={"关闭","仅主控","两端播放"};
    private static final String[] NATIVE_GPU_CHOICES = {"自动（Intel）", "兼容", "实验"};
    private static final String[] NATIVE_GPU_WIRE = {"auto_intel", "compatible", "experimental"};
    private static final String CONNECTION_DEFAULTS = "connectionDefault.";
    private SharedPreferences prefs;
    private JSONArray peers = new JSONArray(), screens = new JSONArray();
    private boolean screenModeCapability;
    private long expandedScreen=-1, confirmedScreen=-1, requestedScreen=-1;
    private final java.util.Set<Long> manualDisplayIDs=new java.util.HashSet<>();
    private final java.util.Map<Long,TextView> screenBadges=new java.util.HashMap<>();
    private android.app.Dialog screenDialog;
    private Button screenModeArrow;
    private LinearLayout screenModePanel;
    private int screenModeRequest;
    private EditText search;
    android.app.Dialog dialog;
    private LinearLayout tools;
    private final AndroidHostController androidPeer = new AndroidHostController();
    private boolean viewOnly, mac, paused, blocked, hasFrame, waitingCopy;
    private boolean hotSwitch, pickerPending, pickerShowingApps, appCatalogSwitch;
    private long pickerId;
    private AppLibrary.HotPicker hotPicker;
    private String pendingPickerLaunch;
    private Button sessionWindows;
    private final java.util.ArrayList<String> recentWindows=new java.util.ArrayList<>();
    private boolean singleApp, appInteractive, appTextInput, appFocusRecovery, appOpened;
    private boolean freshPeers, returnWatch;
    private long appAccount, selectedWindow, selectedPid, nextRecoveryAt, appFrameEpoch, minimumAppEpoch, videoGeneration;
    private AppReturn desktopApp, switchingApp;
    private boolean switchingBack, switchingWatch, unlockReady, parkingApp;
    private View unlockCover;
    private boolean appViewportUpdates, autoRead, appViewportLayoutReady, appLiveMode;
    private int appViewportOrientation;
    private ViewTreeObserver.OnPreDrawListener appViewportLayout;
    private String sentAppViewport="", switchingViewport="";
    private boolean remoteInsets;
    private int frameAreaWidth, frameAreaHeight, frameDensity;
    private boolean framePresented;
    // A retained SurfaceView image is only a visual placeholder. It must
    // never authorize input or survive a change of desktop/session.
    private boolean retainAppFrame;
    private String remoteCursor="Default";
    private boolean nativeCursor;
    private int appDpi=96;
    private final Runnable handoffTimeout=()->{
        if(switchingApp==null)return;
        clearAppHandoff();
        toast("切换超时，请在设备列表中重试");
    };

    private static final class AppReturn {
        final String peer, catalog, title;
        final long account, window, pid;
        boolean unlock, scan;
        String origin;
        AppReturn(String peer,String catalog,String title,long account,long window,long pid) {
            this.peer=peer;this.catalog=catalog;this.title=title;this.account=account;
            this.window=window;this.pid=pid;
        }
    }
    private String appTitle="", appLaunch="";
    private boolean appCatalogScan;
    private final AppLibrary appLibrary=new AppLibrary(this);
    boolean inSingleApp() { return singleApp; }
    boolean appTextInput() { return appTextInput; }
    private volatile boolean listening;
    private boolean audioPlayback, audioBoth;
    private void sendAudio(boolean enabled) {
        if(singleApp && !audioPlayback)return;
        command(session,audioPlayback?"{\"SoundMode\":{\"enabled\":"+enabled+",\"both\":"+audioBoth+"}}":"{\"Sound\":"+enabled+"}");
    }
    private Sound audio;
    private int quality, color, resolution;
    private boolean matchRemoteDisplay;
    private String sentVideoMode = "";
    private String delay = "", issue = "";
    private float zoom = 1, offsetX, offsetY, centerX=.5f, centerY=.5f;
    private float keyboardPanY=Float.NaN,focusPanX=Float.NaN,focusPanY=Float.NaN;
    private float[] remoteFocusRect;
    private boolean focusDirty;
    private int focusMisses;
    private long focusRequest,focusGeneration,focusEpoch,focusSession;
    private int focusStageWidth,focusStageHeight,focusContentWidth,focusContentHeight;
    private final Runnable focusPoll=new Runnable() {
        @Override public void run(){
            if(keyboard==null || !keyboard.isShown() || !keyboard.phoneIme())return;
            if(androidPeer.desktop() && imeDeliveryReady()){
                focusGeneration=videoGeneration;focusEpoch=singleApp?appFrameEpoch:0;focusSession=session;
                command(session,"focus-query "+Long.toUnsignedString(++focusRequest));
                if(android.util.Log.isLoggable("GDeskFocusQA",android.util.Log.DEBUG))android.util.Log.d("GDeskFocusQA","query epoch="+focusEpoch+" id="+focusRequest);
            }
            stage.postDelayed(this,650);
        }
    };
    private void clearRemoteFocus(){
        remoteFocusRect=null;focusPanX=focusPanY=Float.NaN;focusDirty=false;focusMisses=0;focusSession=0;
    }
    private void receiveRemoteFocus(JSONObject value){
        if(android.util.Log.isLoggable("GDeskFocusQA",android.util.Log.DEBUG))android.util.Log.d("GDeskFocusQA","reply epoch="+value.optLong("epoch",-1)+" id="+value.optLong("id",-1)+" rect="+value.optJSONArray("rect"));
        if(keyboard==null || !keyboard.isShown() || !keyboard.phoneIme() ||
                focusSession!=session || focusGeneration!=videoGeneration ||
                focusEpoch!=(singleApp?appFrameEpoch:0) ||
                value.optLong("id",-1)!=focusRequest || value.optLong("epoch",-1)!=focusEpoch)return;
        JSONArray a=value.optJSONArray("rect");float[] next=null;
        if(a!=null && a.length()==4){
            next=new float[4];
            for(int i=0;i<4;i++)next[i]=(float)(a.optDouble(i,Double.NaN)/65535d);
            if(!(next[0]>=0 && next[1]>=0 && next[2]<=1 && next[3]<=1 &&
                    next[2]>next[0] && next[3]>next[1]))next=null;
        }
        focusMisses=next==null?Math.min(2,focusMisses+1):0;
        if(next==null && remoteFocusRect!=null && focusMisses<2)return;
        if(java.util.Arrays.equals(remoteFocusRect,next))return;
        remoteFocusRect=next;focusDirty=true;
        if(next==null)focusPanX=focusPanY=Float.NaN;
        fit();
    }
    private TextView restoreFitHint;
    private boolean manuallyZoomed,portraitAutoCover,autoCoverApplied,pixelExact;
    private int activeDensityChoice=-1;

    private int connectionChoice(String key,String field,String[] choices,int fallback) {
        int value=prefs.getInt(CONNECTION_DEFAULTS+field,fallback);
        if(value<0 || value>=choices.length) value=fallback;
        if(key==null) return value;
        int override=prefs.getInt(field+key,value);
        return override>=0 && override<choices.length ? override : value;
    }

    private boolean connectionToggle(String key,String field,boolean fallback) {
        boolean value=prefs.getBoolean(CONNECTION_DEFAULTS+field,fallback);
        return key==null ? value : prefs.getBoolean(field+key,value);
    }

    private int nativeGPUChoice(String key) {
        int global=connectionChoice(null,"nativeGPUPolicy",NATIVE_GPU_CHOICES,connectionToggle(null,"nativeGPU",false)?2:0);
        if(key==null)return global;
        int fallback=prefs.getBoolean("nativeGPU"+key,false)?2:global;
        int selected=prefs.getInt("nativeGPUPolicy"+key,fallback);
        return selected>=0 && selected<NATIVE_GPU_CHOICES.length?selected:global;
    }

    private int displayDensityChoice(String key) {
        return connectionChoice(key,"displayDensity",DISPLAY_DENSITIES,0);
    }
    private int effectiveRemoteDpi() {
        return GestureMotion.remoteDensityDpi(getResources().getDisplayMetrics().densityDpi,activeDensityChoice>=0 && peer!=null?activeDensityChoice:displayDensityChoice(peer));
    }

    private int savedResolution(String key) {
        return connectionChoice(key,"resolution",RESOLUTIONS,0);
    }

    private boolean savedDisplayMatch(String key) {
        boolean value=connectionToggle(null,"matchRemoteDisplay",false);
        if(key==null) return value;
        return prefs.getBoolean("matchRemoteDisplay"+key,prefs.getInt("resolution"+key,0)==5 || value);
    }

    private void saveResolution(String key,int value) {
        SharedPreferences.Editor edit=prefs.edit();
        if(prefs.getInt("resolution"+key,0)==5 && !prefs.contains("matchRemoteDisplay"+key))
            edit.putBoolean("matchRemoteDisplay"+key,true);
        edit.putInt("resolution"+key,value).apply();
    }

    private int savedKeyboardType(String key){
        return connectionChoice(key,"sessionKeyboardType",KEYBOARD_PREFERENCES,Math.max(0,Math.min(KEYBOARD_PREFERENCES.length-1,prefs.getInt("sessionKeyboardType",1))));
    }
    private boolean savedFloatingKeyboard(String key){
        return connectionToggle(key,"floatingKeyboard",prefs.getBoolean("floatingKeyboard",false));
    }
    private void useGlobalConnectionDefaults(String key) {
        SharedPreferences.Editor edit=prefs.edit();
        for(String field:new String[]{"quality","bitrate","bitrateMbps","resolution","matchRemoteDisplay","displayDensity","direct","appDirect","pixelExact","color","route","syncClipboard","sound","sound_both","performanceHUD","rawCursor","nativeGPU","nativeGPUPolicy","viewOnly","privacyScreen","lockAfter","sessionKeyboardType","floatingKeyboard"})
            edit.remove(field+key);
        edit.apply();
    }

    private int bitrateLimit(String key){
        int legacy=BITRATES[connectionChoice(key,"bitrate",BITRATE_OPTIONS,0)];
        int global=prefs.getInt(CONNECTION_DEFAULTS+"bitrateMbps",BITRATES[connectionChoice(null,"bitrate",BITRATE_OPTIONS,0)]);
        if(key==null)return Math.max(0,Math.min(100,global));
        int selected=prefs.contains("bitrateMbps"+key)?prefs.getInt("bitrateMbps"+key,0):prefs.contains("bitrate"+key)?legacy:global;
        return Math.max(0,Math.min(100,selected));
    }
    private void saveBitrate(String key,int rate){prefs.edit().putInt(key==null?CONNECTION_DEFAULTS+"bitrateMbps":"bitrateMbps"+key,Math.max(0,Math.min(100,rate))).apply();}

    private String settings() {
        int[] m = new int[][]{{1,24,2},{2,30,3},{5,30,6},{5,60,12},{8,30,16}}[quality];
        int index=m[0], w=new int[]{640,960,1280,1360,1600,1920,2048,2304,2560}[index],
            h=new int[]{360,540,720,768,900,1080,1152,1296,1440}[index];
        int rate=m[2];
        String monitor="";
        if(resolution>0) {
            index=new int[]{0,3,5,8,11}[resolution];
            w=new int[]{0,1360,1920,2560,3840}[resolution];
            h=new int[]{0,768,1080,1440,2160}[resolution];
        } else {
            // Base auto negotiation on physical screen pixels. The IME and
            // computer keyboard do not change the host resolution.
            android.util.DisplayMetrics metrics=new android.util.DisplayMetrics();
            getWindowManager().getDefaultDisplay().getRealMetrics(metrics);
            int shortEdge=GestureMotion.autoVideoShortEdge(h,metrics.widthPixels,metrics.heightPixels);
            if(shortEdge>h) {
                h=shortEdge;
                w=Math.min(2560,(shortEdge*16/9+3)/4*4);
                // Compatibility for older peers that ignore the Fit envelope.
                index=shortEdge<=768?3:shortEdge<=1080?5:8;
                // Only the implicit standard profile adapts its default bitrate.
                // A saved device/global quality is an explicit user choice.
                if(quality==1 && !prefs.contains(CONNECTION_DEFAULTS+"quality")
                        && (peer==null || !prefs.contains("quality"+peer)))
                    rate=GestureMotion.autoVideoRate(rate,h);
            }
        }
        if(matchRemoteDisplay && !singleApp) {
            android.util.DisplayMetrics metrics=new android.util.DisplayMetrics();
            getWindowManager().getDefaultDisplay().getRealMetrics(metrics);
            monitor=",\"monitor\":["+metrics.widthPixels+","+metrics.heightPixels+","+
                Math.round(effectiveRemoteDpi()*100f/160)+"]";
        }
        int selectedRate=bitrateLimit(peer);
        if(selectedRate>0)rate=selectedRate;
        String fit=",\"fit\":{\"width\":"+w+",\"height\":"+h+",\"follow_source\":true}";
        return "{\"size\":"+index+",\"fps\":"+m[1]+",\"rate\":"+rate+",\"hevc\":false,\"native_gpu\":"+(nativeGPUChoice(peer)==2)+",\"native_gpu_policy\":\""+NATIVE_GPU_WIRE[nativeGPUChoice(peer)]+"\",\"cursor_updates\":true,\"relative_input\":false,\"independent_cursor\":true,\"target_cursor\":"+connectionToggle(peer,"rawCursor",false)+fit+monitor+"}";
    }

    private void applyVideoMode() {
        if(peer==null || work.active() || !requested || (singleApp && !appLiveMode)) return;
        String settings=settings();
        if(!settings.equals(sentVideoMode)) {
            sentVideoMode=settings;
            command(session,"{\"Mode\":"+settings+"}");
        }
    }

    private final Runnable updateViewportMode = () -> {
        if(singleApp && appOpened && appViewportUpdates && peer!=null && appViewportLayoutReady) {
            String viewport=appViewport();
            if(viewport!=null && !viewport.equals(sentAppViewport)) {
                pad.release();
                keyboard.stopRepeat();
                sessionTimer.removeCallbacks(mediaRecoveryTimeout);
                mediaRecoveryAttempts=0;
                sentAppViewport=viewport;
                // A viewport change already starts a new stream with an IDR.
                if(foreground && surface!=null && surface.isValid()) surfaceNeedsRefresh=false;
                command(session,"app-viewport "+viewport);
                syncAppFrame();
            }
        } else if(matchRemoteDisplay) applyVideoMode();
    };


    static final int BG=0xff101416, CARD=0xff1c2225, SOFT=0xff273134, MUTED=0xffb8c8c9, INK=0xff073833;
    android.graphics.drawable.GradientDrawable shape(int color,int radius) {
        android.graphics.drawable.GradientDrawable s=new android.graphics.drawable.GradientDrawable();
        s.setCornerRadius(dp(radius));
        s.setColor(color);
        return s;
    }
    void style(View v,int color,int radius) {
        v.setBackground(new android.graphics.drawable.RippleDrawable(
                android.content.res.ColorStateList.valueOf(0x3377edda),shape(color,radius),shape(Color.WHITE,radius)));
    }
    LinearLayout row(LinearLayout parent) {
        LinearLayout line=new LinearLayout(this);
        line.setGravity(Gravity.CENTER_VERTICAL);
        parent.addView(line,new LinearLayout.LayoutParams(-1,-2));
        return line;
    }
    void grow(View v) {v.setLayoutParams(new LinearLayout.LayoutParams(0,-2,1));}
    LinearLayout card(LinearLayout parent) {
        LinearLayout box=column();
        box.setBackground(shape(CARD,24));
        box.setPadding(dp(18),dp(14),dp(18),dp(16));
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(-1,-2);
        lp.bottomMargin=dp(14);
        parent.addView(box,lp);
        return box;
    }
    static int PAPER,BLUE,TEXT,SUB,SURFACE,PRIMARY,HOME_SOFT,ACCENT_BG,ACCENT_TEXT,NAV,LINE,OFFLINE,DANGER,DANGER_BG,HOME_GREEN;
    private boolean themeDark,themeRecreationPending;
    boolean darkTheme(){return themeDark;}
    static boolean systemDark(android.content.res.Configuration c){return (c.uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK)==android.content.res.Configuration.UI_MODE_NIGHT_YES;}
    private void applyThemeBeforeViews(){
        int mode=ThemePalette.mode(prefs.getInt(ThemePalette.PREF,ThemePalette.AUTO));
        themeDark=ThemePalette.isDark(mode,systemDark(getResources().getConfiguration()));
        ThemePalette t=new ThemePalette(themeDark);
        PAPER=t.paper;SURFACE=t.surface;BLUE=t.blue;PRIMARY=t.primary;TEXT=t.text;SUB=t.sub;HOME_SOFT=t.soft;
        ACCENT_BG=t.accentBg;ACCENT_TEXT=t.accentText;NAV=t.nav;LINE=t.line;OFFLINE=t.offline;DANGER=t.danger;DANGER_BG=t.dangerBg;HOME_GREEN=t.green;
        setTheme(themeDark?android.R.style.Theme_Material_NoActionBar:android.R.style.Theme_Material_Light_NoActionBar);
    }
    private void applyPendingTheme(){
        if(prefs==null || themeRecreationPending || isFinishing() || isDestroyed() || peer!=null || retryPeer!=null || HostSession.retain(this) || (work!=null&&work.active()))return;
        if(ThemePalette.isDark(prefs.getInt(ThemePalette.PREF,ThemePalette.AUTO),systemDark(getResources().getConfiguration()))==themeDark)return;
        themeRecreationPending=true;
        recreate();
    }
    private void openThemeChoice(){
        int current=ThemePalette.mode(prefs.getInt(ThemePalette.PREF,ThemePalette.AUTO));
        choose("外观主题",ThemePalette.LABELS,n->{
            prefs.edit().putInt(ThemePalette.PREF,n).apply();
            if(themeChoice!=null)themeChoice.setText(ThemePalette.LABELS[n]);
            stage.post(this::applyPendingTheme);
        });
    }
    private TextView themeChoice;
    private LinearLayout info,header,nav;
    private TextView heading,filter,detailTitle;
    private ScrollView scroll;
    private static final String[] NAV_LABELS={"工作台","连接码","账户"};
    private static final Artwork.Icon[] NAV_ICONS={
        Artwork.Icon.NAV_MONITOR,Artwork.Icon.NAV_CONNECT,Artwork.Icon.NAV_ACCOUNT
    };
    private int tab,scope;
    private static final String[] FILTERS={"全部设备","仅在线","仅置顶"};

    private void buildHome(LinearLayout list) {
        home.setBackgroundColor(PAPER);
        header=row(list);
        heading=label(header,NAV_LABELS[0],22,TEXT);
        heading.setTypeface(Typeface.DEFAULT_BOLD);
        grow(heading);
        Artwork find=new Artwork(this,Artwork.Icon.SEARCH,TEXT);
        find.setContentDescription("搜索设备");
        header.addView(find,dp(44),dp(44));
        find.setPadding(dp(11),dp(11),dp(11),dp(11));
        find.setOnClickListener(v->{
            boolean open=search.getVisibility()!=View.VISIBLE;
            search.setVisibility(open?View.VISIBLE:View.GONE);
            if(open) search.requestFocus();
            else search.setText("");
        });
        filter=label(header,FILTERS[0],13,TEXT);
        style(filter,HOME_SOFT,20);
        filter.setPadding(dp(14),dp(8),dp(14),dp(8));
        filter.setOnClickListener(v->choose("显示设备",FILTERS,i->{
            scope=i; filter.setText(FILTERS[i]); renderPeers();
        }));
        statusBox=column();
        LinearLayout.LayoutParams sblp=new LinearLayout.LayoutParams(-1,-2);
        sblp.topMargin=dp(8);
        sblp.bottomMargin=dp(10);
        list.addView(statusBox,sblp);
        statusTitle=label(statusBox,"正在连接服务器…",15,TEXT);
        statusTitle.setTypeface(Typeface.DEFAULT_BOLD);
        statusTitle.setPadding(0,0,0,dp(2));
        statusDetail=label(statusBox,"",13,SUB);
        statusDetail.setPadding(0,0,0,dp(8));
        statusRetry=button(statusBox,"重新连接",()->{if(retryPeer!=null){clearRetry();restoreHomePortrait();updateConnBanner();toast("已取消自动重连");}else restart();});
        style(statusRetry,PRIMARY,12);
        statusRetry.setTextColor(Color.WHITE);
        LinearLayout.LayoutParams srlp=new LinearLayout.LayoutParams(-2,dp(40));
        srlp.topMargin=dp(4);
        statusRetry.setLayoutParams(srlp);
        statusBox.setOnClickListener(v->{if(connState==2) restart();});
        search=new EditText(this);
        search.setSingleLine();
        search.setHint("搜索设备名称或公钥");
        search.setTextColor(TEXT);
        search.setTextSize(15);
        search.setHintTextColor(SUB);
        search.setBackground(shape(SURFACE,14));
        search.setPadding(dp(16),0,dp(16),0);
        list.addView(search,-1,dp(46));
        search.setVisibility(View.GONE);
        search.addTextChangedListener(new android.text.TextWatcher() {
            public void beforeTextChanged(CharSequence s,int start,int count,int after) {}
            public void onTextChanged(CharSequence s,int start,int before,int count) {}
            public void afterTextChanged(android.text.Editable s) { renderPeers(); }
        });
        devices=column();
        list.addView(devices);
        buildAssistance(list);
        info=column();
        list.addView(info);
        buildProfile();
        detailPage=column();
        list.addView(detailPage);
        detailTitle=new TextView(this);
        detailTitle.setTextSize(21);
        detailTitle.setTypeface(Typeface.DEFAULT_BOLD);
        detailTitle.setTextColor(TEXT);
        detailTitle.setGravity(Gravity.CENTER_VERTICAL);
        detailTitle.setOnClickListener(v->showTab(tab));
        detailPage.addView(detailTitle,new LinearLayout.LayoutParams(-1,dp(62)));
        accountPanel=lightCard(detailPage);
        updatePanel=lightCard(detailPage);
        guidePanel=column();
        detailPage.addView(guidePanel);
        refreshAccount();
        try {
            String version=getPackageManager().getPackageInfo(getPackageName(),0).versionName;
            LinearLayout brand=row(updatePanel);
            ImageView brandIcon=new ImageView(this);
            brandIcon.setImageResource(getApplicationInfo().icon);
            brandIcon.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            LinearLayout.LayoutParams brandSize=new LinearLayout.LayoutParams(dp(30),dp(30));
            brandSize.rightMargin=dp(8);
            brand.addView(brandIcon,brandSize);
            label(brand,"GDesk  v"+version,19,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
            updateControl=new Updates(this,updatePanel,prefs,version);
        } catch(android.content.pm.PackageManager.NameNotFoundException ignored) {}
        nav=row(home);
        nav.setBackgroundColor(NAV);
        showTab(0);
        if(prefs.getLong("authorizationUntil",0)>System.currentTimeMillis()) openAccount();
    }

    private LinearLayout accountPanel,updatePanel,guidePanel,detailPage;
    private boolean inDetail;
    LinearLayout lightCard(LinearLayout parent) {
        LinearLayout panel=card(parent);
        panel.setBackground(shape(SURFACE,20));
        return panel;
    }
    Button lightButton(LinearLayout parent,String text,Runnable action) {
        Button b=button(parent,text,action);
        style(b,ACCENT_BG,13);
        b.setTextColor(ACCENT_TEXT);
        b.setPadding(dp(10),0,dp(10),0);
        boolean inline=parent.getOrientation()==LinearLayout.HORIZONTAL;
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(inline?0:-1,-2,inline?1:0);
        lp.setMargins(dp(2),dp(5),dp(2),dp(5));
        b.setLayoutParams(lp);
        return b;
    }
    private void openAccount() {
        showTab(2);
        detail("账号与设备",accountPanel);
    }
    private void updateConnBanner() {
        if (statusBox == null) return;
        if(retryPeer!=null && tab==0 && !inDetail){
            statusBox.setVisibility(View.VISIBLE);
            statusTitle.setText(retryFailure==null?"正在等待远端重新上线":retryFailure);
            statusTitle.setTextColor(BLUE);
            statusDetail.setVisibility(View.GONE);
            statusRetry.setText("取消重连");statusRetry.setVisibility(View.VISIBLE);
            return;
        }
        statusRetry.setText("重新连接");
        if (inDetail || connState == 1) {
            statusBox.setVisibility(View.GONE);
            return;
        }
        if (connState == 0) {
            if (tab != 0) {
                statusBox.setVisibility(View.GONE);
                return;
            }
            statusBox.setVisibility(View.VISIBLE);
            statusBox.setBackground(shape(ACCENT_BG, 14));
            statusBox.setPadding(dp(14), dp(10), dp(14), dp(10));
            statusTitle.setText("正在连接服务器…");
            statusTitle.setTextSize(14);
            statusTitle.setTextColor(ACCENT_TEXT);
            statusDetail.setVisibility(View.GONE);
            statusRetry.setVisibility(View.GONE);
            return;
        }
        String reason = (connError == null || connError.isEmpty()) ? "无法连接服务器，请检查网络" : connError;
        statusBox.setVisibility(View.VISIBLE);
        if (tab == 0) {
            statusBox.setBackground(shape(SURFACE, 18));
            statusBox.setPadding(dp(18), dp(16), dp(18), dp(16));
            statusTitle.setText("暂未连接到服务器");
            statusTitle.setTextSize(16);
            statusTitle.setTextColor(DANGER);
            statusDetail.setText(reason);
            statusDetail.setMaxLines(2);
            statusDetail.setEllipsize(android.text.TextUtils.TruncateAt.END);
            statusDetail.setVisibility(View.VISIBLE);
            statusRetry.setVisibility(View.VISIBLE);
        } else {
            statusBox.setBackground(shape(DANGER_BG, 12));
            statusBox.setPadding(dp(14), dp(9), dp(14), dp(9));
            statusTitle.setText("未连接服务器 · 点此重试");
            statusTitle.setTextSize(13);
            statusTitle.setTextColor(DANGER);
            statusDetail.setVisibility(View.GONE);
            statusRetry.setVisibility(View.GONE);
        }
    }

    private void detail(String title,LinearLayout content) {
        search.setVisibility(View.GONE);
        getSystemService(android.view.inputmethod.InputMethodManager.class).hideSoftInputFromWindow(home.getWindowToken(),0);
        inDetail=true;
        scroll.scrollTo(0,0);
        info.setVisibility(View.GONE);
        assistance.setVisibility(View.GONE);
        devices.setVisibility(View.GONE);
        nav.setVisibility(View.GONE);
        header.setVisibility(View.GONE);
        updateConnBanner();
        detailPage.setVisibility(View.VISIBLE);
        for(LinearLayout page:new LinearLayout[]{accountPanel,updatePanel,guidePanel})
            page.setVisibility(page==content?View.VISIBLE:View.GONE);
        detailTitle.setText("‹   "+title);
        detailTitle.setContentDescription("返回，"+title);
        if(content==updatePanel && updateControl!=null) updateControl.onPageOpened();
    }
    private void guide(String title,String... sections) {
        guidePanel.removeAllViews();
        for(int i=0;i<sections.length;i+=2) {
            LinearLayout panel=lightCard(guidePanel);
            label(panel,sections[i],17,BLUE).setTypeface(Typeface.DEFAULT_BOLD);
            label(panel,sections[i+1],15,TEXT).setLineSpacing(dp(4),1);
        }
        detail(title,guidePanel);
    }
    private boolean accountReady,confirming;
    private long user;
    private JSONArray providers=new JSONArray();
    private boolean auditSupported;
    private JSONArray connectionAudit;
    private Boolean feishuConfigured;
    private boolean feishuToggleSupported, crossAssistSupported;
    private JSONObject feishuPrefs;

    private static String localStamp(long unixSeconds) {
        if (unixSeconds <= 0 || unixSeconds > Long.MAX_VALUE / 1000) return "未知";
        // Resolve the device timezone per format, including the timestamp's DST rule.
        java.text.DateFormat format = java.text.DateFormat.getDateTimeInstance();
        format.setTimeZone(java.util.TimeZone.getDefault());
        return format.format(new java.util.Date(unixSeconds * 1000));
    }
    private void showOfflinePresence(LinearLayout panel, JSONObject device) {
        if (device.optBoolean("online")) return;
        long activity = device.optLong("last_seen", 0);
        String ip = device.isNull("last_ip") ? "" : device.optString("last_ip", "").trim();
        String details = activity > 0 ? "最后活动：" + localStamp(activity) : "";
        if (!ip.isEmpty()) details += (details.isEmpty() ? "" : " · ") + "IP：" + ip;
        if (!details.isEmpty()) label(panel, details, 14, SUB);
    }
    private boolean viewingConnectionAudit(){
        return inDetail && detailTitle.getText().toString().equals("‹   连接日志");
    }
    private void openConnectionAudit(){
        detail("连接日志",guidePanel);
        connectionAudit=null;
        renderConnectionAudit();
        if(auditSupported && user!=0)command(session,"connection-audit");
    }
    private void renderConnectionAudit(){
        if(!viewingConnectionAudit())return;
        guidePanel.removeAllViews();
        if(connState==2){
            label(guidePanel,"暂未连接到服务器",16,DANGER).setTypeface(Typeface.DEFAULT_BOLD);
            label(guidePanel,connError.isEmpty()?"请检查网络后重新连接。":connError,14,SUB);
            lightButton(guidePanel,"重新连接",this::restart);
            return;
        }
        if(user==0){label(guidePanel,"登录后查看本账号最近 30 天连接。",15,SUB);return;}
        if(!auditSupported){label(guidePanel,"服务器暂不支持连接日志。",15,SUB);return;}
        renderFeishuSettings();
        LinearLayout auditHeading=row(guidePanel);
        TextView auditLabel=label(auditHeading,"连接记录",16,TEXT);
        auditLabel.setTypeface(Typeface.DEFAULT_BOLD);
        grow(auditLabel);
        Button refresh=button(auditHeading,"刷新",()->{connectionAudit=null;renderConnectionAudit();command(session,"connection-audit");});
        style(refresh,ACCENT_BG,13);
        refresh.setTextColor(ACCENT_TEXT);
        if(connectionAudit==null){label(guidePanel,"正在读取连接日志…",15,SUB);return;}
        if(connectionAudit.length()==0)label(guidePanel,"暂无连接记录。",15,SUB);
        for(int i=0;i<connectionAudit.length();i++){
            JSONObject entry=connectionAudit.optJSONObject(i);
            if(entry==null)continue;
            LinearLayout panel=lightCard(guidePanel);
            String kind="连接";
            switch(entry.optString("kind")){
                case "Desktop":kind="远程桌面";break;
                case "Assist":kind="远程协助";break;
                case "Files":kind="文件管理";break;
                case "Terminal":kind="终端";break;
                case "Tcp":kind="端口映射";break;
            }
            String status=!entry.isNull("opened")?(entry.isNull("ended")?"已打开":"已结束"):(entry.isNull("ended")?"连接中":"未确认打开");
            label(panel,entry.optString("caller")+" → "+entry.optString("target"),16,TEXT);
            String stamp=localStamp(entry.optLong("started"));
            label(panel,kind+" · "+status+" · "+stamp,14,SUB);
        }
    }

    private void renderFeishuSettings(){
        LinearLayout panel=lightCard(guidePanel);
        label(panel,"飞书通知",16,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
        label(panel,"同账号共享通知设置",13,SUB);
        final long account=user;
        if(feishuToggleSupported){
            if(feishuPrefs==null){
                label(panel,"正在读取账号设置…",15,SUB);
            }else{
                boolean has=feishuPrefs.optBoolean("has_webhook");
                android.widget.Switch toggle=new android.widget.Switch(this);
                toggle.setText("启用通知");
                toggle.setTextColor(TEXT);
                toggle.setMinHeight(dp(48));
                toggle.setChecked(feishuPrefs.optBoolean("enabled"));
                toggle.setEnabled(has);
                panel.addView(toggle);
                toggle.setOnCheckedChangeListener((b,enabled)->{
                    toggle.setEnabled(false);
                    feishuChange(account,"Enable",enabled);
                });
                if(!has)label(panel,"先添加 Webhook，再开启。",13,SUB);
                lightButton(panel,has?"更换 Webhook":"添加 Webhook",this::editFeishu);
                if(has)lightButton(panel,"移除 Webhook…",()->confirmAction("移除此账号保存的 Webhook？",()->sendFeishuChange(account,"Remove")));
            }
            lightButton(panel,"刷新通知状态",()->command(session,"feishu-subscribe "+account));
        }else{
            label(panel,"飞书通知："+(feishuConfigured==null?"未读取":feishuConfigured?"已开启":"未设置"),15,SUB);
            label(panel,"服务器版本较旧，不支持保留 Webhook 的开关。",13,SUB);
            lightButton(panel,Boolean.TRUE.equals(feishuConfigured)?"更换 Webhook":"添加 Webhook",this::editFeishu);
            if(Boolean.TRUE.equals(feishuConfigured))lightButton(panel,"关闭并移除 Webhook…",()->confirmAction("关闭通知并删除此账号的 Webhook？",()->{
                if(user==account)saveFeishu(null);
            }));
        }
    }
    private void sendFeishuChange(long account,Object payload){
        if(account==0 || user!=account || !feishuToggleSupported)return;
        command(session,"feishu-change "+new JSONArray().put(account).put(payload));
    }
    private void feishuChange(long account,String op,Object value){
        try{sendFeishuChange(account,new JSONObject().put(op,value));}
        catch(JSONException e){toast("通知设置保存失败");}
    }
    private void saveFeishu(String webhook){
        if(user==0 || !auditSupported)return;
        JSONArray args=new JSONArray().put(user).put(webhook==null?JSONObject.NULL:webhook);
        command(session,"feishu-webhook "+args);
    }
    private void editFeishu(){
        final long account=user;
        EditText input=new EditText(this);
        input.setSingleLine(true);
        input.setInputType(android.text.InputType.TYPE_CLASS_TEXT|android.text.InputType.TYPE_TEXT_VARIATION_PASSWORD);
        input.setHint("飞书自定义机器人 Webhook");
        android.app.AlertDialog dialog=new android.app.AlertDialog.Builder(this)
            .setTitle("飞书通知 · 此账号")
            .setMessage("链接只发送到 GDesk 服务器保存，不会再次显示。")
            .setView(input)
            .setPositiveButton("保存",(d,i)->{
                String hook=input.getText().toString().trim();
                if(hook.isEmpty()){toast("请粘贴 Webhook");return;}
                if(user==account){
                    if(feishuToggleSupported)feishuChange(account,"Save",hook);
                    else saveFeishu(hook);
                }
            })
            .setNegativeButton("取消",null).create();
        dialog.setOnDismissListener(d->input.setText(""));
        dialog.show();
    }
    private void confirmAction(String title,Runnable action){
        new android.app.AlertDialog.Builder(this).setTitle(title)
            .setPositiveButton("继续",(d,i)->action.run()).setNegativeButton("取消",null).show();
    }
    private boolean hasProvider(String name) {
        for (int i = 0; i < providers.length(); i++) {
            if (name.equals(providers.optString(i))) return true;
        }
        return false;
    }

    private void refreshAccount(){
        accountPanel.removeAllViews();
        if(!accountReady){
            if(connState==2){
                label(accountPanel,"暂未连接到服务器",16,DANGER).setTypeface(Typeface.DEFAULT_BOLD);
                label(accountPanel,connError.isEmpty()?"请检查网络后重新连接。":connError,14,SUB);
                lightButton(accountPanel,"重新连接",this::restart);
            } else {
                label(accountPanel,"正在连接账号服务…",15,SUB);
            }
            return;
        }
        label(accountPanel,user==0?"登录 GDesk":"账号 #"+user,18,TEXT);
        if(user==0) label(accountPanel,"使用同一账号登录电脑和手机。",14,SUB);
        for(String p:new String[]{"github","microsoft"}){
            String name=p.equals("github")?"GitHub":"Microsoft";
            if(hasProvider(p)) label(accountPanel,"已关联 "+name,14,HOME_GREEN);
            else lightButton(accountPanel,(user==0?"使用 "+name+" 登录":"关联 "+name),()->command(session,"login "+p));
        }
        if(prefs.getLong("authorizationUntil",0)>System.currentTimeMillis()){
            label(accountPanel,"在浏览器授权后，输入 8 位确认码",14,SUB);
            EditText pin=new EditText(this);
            pin.setInputType(android.text.InputType.TYPE_CLASS_NUMBER);
            pin.setTextColor(TEXT);
            pin.setHint("确认码");
            pin.setHintTextColor(SUB);
            pin.setSingleLine();
            pin.setBackground(shape(PAPER,12));
            pin.setPadding(dp(14),0,dp(14),0);
            accountPanel.addView(pin,-1,dp(52));
            lightButton(accountPanel,"粘贴验证码",()->{
                ClipData data=getSystemService(ClipboardManager.class).getPrimaryClip();
                CharSequence raw=data==null || data.getItemCount()==0?null:data.getItemAt(0).getText();
                String code=raw==null?"":raw.toString().trim();
                if(code.matches("[0-9]{8}")) {pin.setText(code);pin.setSelection(8);}
                else toast("请先复制 8 位数字确认码");
            });
            LinearLayout line=row(accountPanel);
            lightButton(line,"确认",()->{
                String input=pin.getText().toString().trim();
                if(!input.matches("[0-9]{8}")){toast("请输入 8 位确认码");return;}
                confirming=true;
                command(session,"pin "+input);
            });
            lightButton(line,"取消",()->{prefs.edit().remove("authorizationUntil").apply();refreshAccount();});
        }
        if(user==0)return;
        if(peers.length()>0) lightButton(accountPanel,"管理设备",()->{
            String[] names=new String[peers.length()];
            final JSONArray list=peers;
            for(int i=0;i<names.length;i++){
                JSONObject peer=list.optJSONObject(i);
                String pid=peer==null?"":peer.optString("id");
                String shortId=pid.length()>8?pid.substring(0,8):pid;
                names[i]=(peer==null?"":peer.optString("name"))+(peer!=null && peer.optBoolean("controllerOnly")?" · 仅主控":peer!=null && "svc".equals(peer.optString("role"))?" · 服务":"")+" · "+shortId;
            }
            new android.app.AlertDialog.Builder(this).setTitle("选择要移除的设备").setItems(names,(d,i)->
                confirmAction("移除 "+names[i]+" 并断开其会话？",()->command(session,"remove "+list.optJSONObject(i).optString("id")))).show();
        });
        LinearLayout line=row(accountPanel);
        lightButton(line,"退出登录",()->confirmAction("退出本机并断开会话？",()->command(session,"logout")));
        lightButton(line,"注销账号",()->{
            String provider=providers.length()>0?providers.optString(0):"";
            if(provider.isEmpty()){toast("未找到已关联的登录方式");return;}
            confirmAction("重新授权并输入确认码后将永久注销账号，解除所有登录关联并断开全部设备。",()->
                command(session,"delete "+provider));
        });
    }

    private void buildProfile() {
        LinearLayout hero=lightCard(info);
        LinearLayout top=row(hero);
        Artwork avatar=new Artwork(this,Artwork.Icon.DEVICES,BLUE);
        avatar.setBackground(shape(ACCENT_BG,16));
        avatar.setPadding(dp(11),dp(11),dp(11),dp(11));
        top.addView(avatar,dp(52),dp(52));
        LinearLayout details=column();
        details.setPadding(dp(14),0,0,0);
        top.addView(details,new LinearLayout.LayoutParams(0,-2,1));
        label(details,android.os.Build.MODEL,20,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
        label(details,"Android "+android.os.Build.VERSION.RELEASE,13,SUB)
                .setPadding(0,0,0,dp(6));
        TextView deviceDetails=label(top,"设备详情",14,BLUE);
        deviceDetails.setGravity(Gravity.CENTER);
        deviceDetails.setMinHeight(dp(48));
        deviceDetails.setPadding(dp(10),0,dp(4),0);
        deviceDetails.setOnClickListener(v->openLocalDeviceDetails());
        LinearLayout accountActions=profileSection("应用");
        profileAction(accountActions,Symbol.Kind.USER,"账号与设备","",this::openAccount);
        themeChoice=profileAction(accountActions,Symbol.Kind.SETTINGS,"外观主题",ThemePalette.LABELS[ThemePalette.mode(prefs.getInt(ThemePalette.PREF,ThemePalette.AUTO))],this::openThemeChoice);
        LinearLayout defaults=profileSection("远程连接");
        profileAction(defaults,Symbol.Kind.DISPLAY,"默认画面","",()->openDefaultSection(0));
        profileAction(defaults,Symbol.Kind.KEYBOARD,"默认输入与声音","",()->openDefaultSection(1));
        profileAction(defaults,Symbol.Kind.SHIELD,"默认连接与隐私","",()->openDefaultSection(2));
        profileAction(defaults,Symbol.Kind.ROTATE,"重新连接","",this::restart);

        LinearLayout helpActions=profileSection("系统");
        profileAction(helpActions,Symbol.Kind.LOG,"连接日志","",this::openConnectionAudit);
        profileAction(helpActions,Symbol.Kind.HELP,"手势指南","",()->guide("手势指南",
            "鼠标指针","单指滑动移动指针，轻点左击，长按拖动。",
            "屏幕触控","轻点定位点击，单指滑动拖拽，长按右击。",
            "双指","轻点右击，横向或纵向滑动滚动，捏合缩放。放大后可双指平移。",
            "三指","左滑后退，右滑前进；向内捏合打开任务视图或调度中心（仅完整桌面）。"));
        profileAction(helpActions,Symbol.Kind.KEYBOARD,"键盘使用","",()->guide("键盘使用",
            "快速切换","打开键盘后，可直接点击顶部标签在输入法、快捷键和电脑键盘间切换。",
            "更多模式","长按工具栏「键盘」可开启外接键盘直通或悬浮键盘。"));
        profileAction(helpActions,Symbol.Kind.REFRESH,"软件更新","",()->detail("软件更新",updatePanel));
    }

    private int defaultSection=0;
    private void openDefaultSection(int section){defaultSection=section;renderConnectionDefaults(0);}
    private void openConnectionDefaults() { openDefaultSection(0); }

    private void renderConnectionDefaults(int position) {
        guidePanel.removeAllViews();
        detail(new String[]{"默认画面","默认输入与声音","默认连接与隐私"}[defaultSection],guidePanel);
        label(guidePanel,"新会话默认 · 保留设备独立设置",13,SUB);
        LinearLayout picture=lightCard(guidePanel);
        LinearLayout behavior=lightCard(guidePanel);
        LinearLayout privacy=lightCard(guidePanel);
        connectionSettings(picture,behavior,privacy,null,false,true,true,()->renderConnectionDefaults(scroll.getScrollY()));
        picture.setVisibility(defaultSection==0?View.VISIBLE:View.GONE);
        behavior.setVisibility(defaultSection==1?View.VISIBLE:View.GONE);
        privacy.setVisibility(defaultSection==2?View.VISIBLE:View.GONE);
        profileAction(defaultSection==0?picture:defaultSection==1?behavior:privacy,Symbol.Kind.REFRESH,"重置会话默认偏好","",()->{
            new android.app.AlertDialog.Builder(this).setTitle("重置会话默认偏好？")
                .setMessage("恢复全局默认值，保留账号、设备和设备专属设置。")
                .setNegativeButton("取消",null).setPositiveButton("重置",(d,n)->{
                    SharedPreferences.Editor edit=prefs.edit();
                    for(String key:prefs.getAll().keySet())if(key.startsWith(CONNECTION_DEFAULTS))edit.remove(key);
                    edit.remove("sessionKeyboardType").remove("floatingKeyboard");
                    edit.apply();renderConnectionDefaults(scroll.getScrollY());
                }).show();
        });
        if(position>0) scroll.post(()->{ if(inDetail && guidePanel.isShown()) scroll.scrollTo(0,position); });
    }

    /** Shared defaults and device overrides; unsupported host features are
     * skipped without removing stored values. Each edit writes only its field. */
    private void connectionSettings(LinearLayout picture,LinearLayout behavior,String key,
            boolean androidTarget,boolean windowsTarget,boolean macTarget,Runnable refresh) {
        connectionSettings(picture,behavior,behavior,key,androidTarget,windowsTarget,macTarget,refresh);
    }
    private void connectionSettings(LinearLayout picture,LinearLayout behavior,LinearLayout privacy,String key,
            boolean androidTarget,boolean windowsTarget,boolean macTarget,Runnable refresh) {
        String prefix=key==null?CONNECTION_DEFAULTS:"";
        String suffix=key==null?"":key;
        label(picture,"画面",13,SUB);
        settingChoice(picture,key,Symbol.Kind.IMAGE,"画质","quality",QUALITY,1,refresh);
        picture.addView(new RateControl(false,()->key,()->{}));
        settingChoice(picture,key,Symbol.Kind.DISPLAY,"传输分辨率","resolution",RESOLUTIONS,0,refresh);
        settingChoice(picture,key,Symbol.Kind.FIT,"画面布局","pixelExact",new String[]{"适应屏幕","1:1"},false,refresh);
        if(!androidTarget){
            settingSwitch(picture,key,"匹配本机分辨率","matchRemoteDisplay",savedDisplayMatch(key));
            settingChoice(picture,key,Symbol.Kind.SCALE,"远端显示缩放","displayDensity",DISPLAY_DENSITIES,0,refresh);
            settingChoice(picture,key,Symbol.Kind.COLOR,"色彩","color",COLORS,0,refresh);
        }
        label(behavior,"输入与声音",13,SUB);
        label(privacy,"连接",13,SUB);
        settingChoice(privacy,key,Symbol.Kind.ROUTE,"连接线路","route",ROUTES,0,refresh);
        settingChoice(behavior,key,Symbol.Kind.MOUSE,"输入方式","direct",INPUT_MODES,androidTarget,refresh);
        if(!androidTarget){
            settingChoice(behavior,key,Symbol.Kind.MOUSE,"单应用输入方式","appDirect",INPUT_MODES,true,refresh);
            settingChoice(privacy,key,Symbol.Kind.EYE,"操作权限","viewOnly",new String[]{"远程控制","仅观看"},false,refresh);
            settingSwitch(behavior,key,"同步剪贴板","syncClipboard",connectionToggle(key,"syncClipboard",true));
            externalDeviceChoice(behavior,Symbol.Kind.KEYBOARD,"默认键盘类型",KEYBOARD_PREFERENCES,savedKeyboardType(key),n->{
                prefs.edit().putInt(prefix+"sessionKeyboardType"+suffix,n).apply();refresh.run();
            });
            settingSwitch(behavior,key,"电脑键盘悬浮","floatingKeyboard",savedFloatingKeyboard(key));
            if(macTarget)settingChoice(behavior,key,Symbol.Kind.MOUSE,"鼠标指针","rawCursor",new String[]{"智能","原始"},false,refresh);
            int audio=!connectionToggle(key,"sound",true)?0:connectionToggle(key,"sound_both",false)?2:1;
            label(behavior,"声音",13,SUB);
            Button[][] buttons={null};
            buttons[0]=segments(behavior,SOUND_MODES,audio,false,n->{
                prefs.edit().putBoolean(prefix+"sound"+suffix,n!=0).putBoolean(prefix+"sound_both"+suffix,n==2).apply();
                selectSegment(buttons[0],n,false);
            });
            label(privacy,"隐私与安全",13,SUB);
            settingSwitch(privacy,key,"连接时开启隐私屏","privacyScreen",connectionToggle(key,"privacyScreen",false));
            settingSwitch(privacy,key,"断开时锁屏","lockAfter",connectionToggle(key,"lockAfter",false));
        }
        label(privacy,"诊断",13,SUB);
        settingSwitch(privacy,key,"性能浮窗","performanceHUD",connectionToggle(key,"performanceHUD",false));
        if(windowsTarget)externalDeviceChoice(picture,Symbol.Kind.CHIP,"Windows GPU 编码",NATIVE_GPU_CHOICES,nativeGPUChoice(key),n->{
            prefs.edit().putInt(prefix+"nativeGPUPolicy"+suffix,n).apply();refresh.run();
        });
    }
    private void settingChoice(LinearLayout body,String key,Symbol.Kind icon,String title,String field,String[] values,int fallback,Runnable refresh){
        externalDeviceChoice(body,icon,title,values,connectionChoice(key,field,values,fallback),n->{
            if("resolution".equals(field) && key!=null)saveResolution(key,n);
            else prefs.edit().putInt(key==null?CONNECTION_DEFAULTS+field:field+key,n).apply();
            refresh.run();
        });
    }
    private void settingChoice(LinearLayout body,String key,Symbol.Kind icon,String title,String field,String[] values,boolean fallback,Runnable refresh){
        externalDeviceChoice(body,icon,title,values,connectionToggle(key,field,fallback)?1:0,n->{
            prefs.edit().putBoolean(key==null?CONNECTION_DEFAULTS+field:field+key,n==1).apply();refresh.run();
        });
    }
    private void settingSwitch(LinearLayout body,String key,String title,String field,boolean value){
        Switch sw=new Switch(this);sw.setText(title);sw.setTextColor(TEXT);sw.setMinHeight(dp(44));sw.setChecked(value);body.addView(sw);
        sw.setOnCheckedChangeListener((v,on)->prefs.edit().putBoolean(key==null?CONNECTION_DEFAULTS+field:field+key,on).apply());
    }

    private void openLocalDeviceDetails() {
        guidePanel.removeAllViews();
        LinearLayout card=lightCard(guidePanel);
        label(card,android.os.Build.MODEL,17,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
        label(card,"Android "+android.os.Build.VERSION.RELEASE+" · 支持本机确认后共享屏幕",13,SUB);
        profileAction(card,Symbol.Kind.USER,"本机屏幕共享","",()->HostSession.settings(this));
        label(card,"本机公钥",13,SUB).setPadding(0,dp(16),0,dp(6));
        localIdentityValue=label(card,localKey,13,TEXT);
        localIdentityValue.setTypeface(Typeface.MONOSPACE);
        localIdentityValue.setTextIsSelectable(true);
        localIdentityValue.setHint("正在获取本机身份…");
        localIdentityValue.setHintTextColor(SUB);
        profileAction(card,Symbol.Kind.CLIP,"复制公钥","",()->{
            if(localKey.isEmpty()){toast("正在获取本机身份");return;}
            copy(localKey);
            toast("已复制本机公钥");
        });
        detail("本机 · 设备详情",guidePanel);
    }

    private LinearLayout profileSection(String title) {
        TextView heading=label(info,title,14,SUB);
        heading.setTypeface(Typeface.DEFAULT_BOLD);
        heading.setPadding(dp(6),dp(2),0,dp(8));
        LinearLayout section=lightCard(info);
        section.setPadding(dp(6),dp(2),dp(6),dp(2));
        return section;
    }

    private TextView profileAction(LinearLayout parent,Symbol.Kind icon,String title,String value,Runnable action) {
        LinearLayout line=row(parent);
        style(line,Color.TRANSPARENT,14);
        line.setOnClickListener(v->action.run());
        line.setMinimumHeight(dp(48));
        line.setPadding(dp(10),dp(6),dp(10),dp(6));
        ImageView image=new ImageView(this);
        image.setImageDrawable(new Symbol(icon,dp(20)));
        image.setBackground(shape(ACCENT_BG,12));
        image.setColorFilter(BLUE);
        image.setPadding(dp(7),dp(7),dp(7),dp(7));
        line.addView(image,dp(34),dp(34));
        TextView name=label(line,title,16,TEXT);
        grow(name);
        name.setPadding(dp(10),0,dp(6),0);
        TextView current=null;
        if(!value.isEmpty()) {
            current=label(line,value,14,SUB);
            current.setGravity(Gravity.END | Gravity.CENTER_VERTICAL);
            current.setMaxWidth(dp(Math.max(88,Math.min(150,getResources().getConfiguration().screenWidthDp/3))));
            current.setMaxLines(2);
            current.setEllipsize(android.text.TextUtils.TruncateAt.END);
            current.setPadding(0,0,dp(6),0);
        }
        line.addView(new Artwork(this,Artwork.Icon.NEXT,SUB),dp(16),dp(16));
        return current;
    }

    private void showTab(int index) {
        if(inDetail) getSystemService(android.view.inputmethod.InputMethodManager.class).hideSoftInputFromWindow(home.getWindowToken(),0);
        inDetail=false;
        detailPage.setVisibility(View.GONE);
        header.setVisibility(View.VISIBLE);
        nav.setVisibility(View.VISIBLE);
        tab=index;
        scroll.scrollTo(0,0);
        boolean mine=tab==2;
        assistance.setVisibility(tab==1?View.VISIBLE:View.GONE);
        info.setVisibility(mine?View.VISIBLE:View.GONE);
        devices.setVisibility(tab==0?View.VISIBLE:View.GONE);
        for(int i=1;i<header.getChildCount();i++) header.getChildAt(i).setVisibility(tab!=0?View.GONE:View.VISIBLE);
        if(tab==0 && search.length()>0) search.setVisibility(View.VISIBLE);
        if(tab!=0) {search.setVisibility(View.GONE); search.setText("");}
        heading.setText(NAV_LABELS[tab]);
        nav.removeAllViews();
        for(int i=0;i<3;i++) {
            final int n=i;
            int tint=i==tab?BLUE:SUB;
            LinearLayout item=column();
            item.setGravity(Gravity.CENTER);
            Artwork icon=new Artwork(this,NAV_ICONS[i],tint);
            icon.setPadding(dp(9),dp(4),dp(9),dp(4));
            if(i==tab)icon.setBackground(shape(ACCENT_BG,14));
            item.addView(icon,dp(42),dp(32));
            TextView caption=label(item,NAV_LABELS[i],12,tint);
            if(i==tab)caption.setTypeface(Typeface.DEFAULT_BOLD);
            caption.setGravity(Gravity.CENTER);
            caption.setPadding(0,dp(3),0,0);
            item.setOnClickListener(v->showTab(n));
            item.setContentDescription(NAV_LABELS[i]);
            item.setSelected(i==tab);
            item.setMinimumHeight(dp(58));
            nav.addView(item,new LinearLayout.LayoutParams(0,-2,1));
        }
        renderPeers();
        updateConnBanner();
    }

    private JSONObject controlledPeer(java.util.List<JSONObject> members) {
        for(JSONObject item:members) if(item.optBoolean("online") && item.optJSONObject("desktop_session")!=null) return item;
        return null;
    }
    private String controlCaption(JSONObject presence) {
        return presence.optBoolean("local")?"本机已连接":"其他设备已连接";
    }
    private int controlColor(JSONObject presence) {
        return presence.optBoolean("local")?ACCENT_TEXT:themeDark?0xffffb469:0xffa1530a;
    }
    private void disconnectDesktop(JSONObject target,Runnable after) {
        JSONObject presence=target.optJSONObject("desktop_session");
        if(presence==null)return;
        final String device=target.optString("id"), sid=presence.optString("sid");
        final long owner=user;
        if(sid.isEmpty() || owner==0)return;
        new android.app.AlertDialog.Builder(this)
            .setTitle("断开 "+target.optString("name")+" 的连接？")
            .setNegativeButton("取消",null)
            .setPositiveButton("断开",(dialog,which)->{
                if(user!=owner || !accountReady)return;
                for(int i=0;i<peers.length();i++){
                    JSONObject current=peers.optJSONObject(i);
                    if(current==null || !current.optString("id").equals(device))continue;
                    JSONObject state=current.optJSONObject("desktop_session");
                    if(state!=null && sid.equals(state.optString("sid"))){
                        if(command(session,"disconnect-desktop "+new JSONArray().put(device).put(sid)))after.run();
                        else toast("断开请求发送失败，请重试");
                    }
                    return;
                }
            }).show();
    }
    private void deviceCard(String machine,java.util.List<JSONObject> members,JSONObject d,boolean pinned) {
        String key=d.optString("id"),name=d.optString("name"),role=d.optString("role");
        boolean online=d.optBoolean("online"), service="svc".equals(role);
        LinearLayout box=row(devices);
        style(box,SURFACE,13);
        box.setClipToOutline(true);
        LinearLayout.LayoutParams lp=(LinearLayout.LayoutParams)box.getLayoutParams();
        lp.height=-2;
        box.setMinimumHeight(dp(68));
        lp.bottomMargin=dp(8);
        FrameLayout cover=new FrameLayout(this);
        LinearLayout.LayoutParams coverSlot=new LinearLayout.LayoutParams(dp(66),dp(58));
        coverSlot.setMarginStart(dp(7));
        box.addView(cover,coverSlot);
        cover.setBackground(shape(PAPER,12));
        boolean local=key.equals(localKey);
        boolean mobile=d.optBoolean("controllerOnly");
        String hardware=d.optString("form_factor").toLowerCase(java.util.Locale.ROOT);
        // Before the server supports form_factor, only controller-only
        // iPhone/iPad names are sufficiently specific for display fallback.
        if(hardware.isEmpty() && mobile) {
            String legacyName=name.toLowerCase(java.util.Locale.ROOT);
            if(legacyName.contains("iphone")) hardware="iphone";
            else if(legacyName.contains("ipad")) hardware="ipad";
        }
        Artwork.Platform devicePlatform=hardware.startsWith("win_")?Artwork.Platform.WINDOWS:
                hardware.startsWith("android_")?Artwork.Platform.ANDROID:
                hardware.startsWith("mac")||"iphone".equals(hardware)||"ipad".equals(hardware)||"ios_unknown".equals(hardware)?Artwork.Platform.MAC:
                Artwork.Platform.from(role,mobile && d.isNull("machine"),service || (mobile && !d.isNull("machine")));
        String form=hardware.isEmpty()?name.toLowerCase(java.util.Locale.ROOT):hardware;
        Artwork deviceArt=new Artwork(this,Artwork.deviceIcon(devicePlatform,form),SUB);
        deviceArt.setPadding(dp(7),dp(7),dp(7),dp(7));
        if(!online)deviceArt.muteDevice();
        cover.addView(deviceArt,new FrameLayout.LayoutParams(-1,-1));
        // Presence only matters for remotely controllable devices. The
        // controller-only section must not look like an actionable host.
        if(!mobile){
            View dot=new View(this);
            dot.setBackground(shape(online?0xff30df87:0xffaeb9c7,6));
            dot.setContentDescription(online?"在线":"离线");
            FrameLayout.LayoutParams tag=new FrameLayout.LayoutParams(dp(9),dp(9),Gravity.TOP|Gravity.START);
            tag.setMargins(dp(8),dp(8),0,0);
            cover.addView(dot,tag);
        }
        LinearLayout body=column();
        grow(body);
        box.addView(body);
        body.setPadding(dp(10),0,0,0);
        TextView title=label(body,(pinned?"★  ":"")+name,16,online?TEXT:OFFLINE);
        title.setSingleLine();
        title.setEllipsize(android.text.TextUtils.TruncateAt.END);
        title.setPadding(0,0,0,dp(3));
        final String platform;
        switch(devicePlatform) {
            case WINDOWS: platform="Windows"; break;
            case MAC: platform="iphone".equals(hardware)||"ios_unknown".equals(hardware)?"iOS":"ipad".equals(hardware)?"iPadOS":"macOS"; break;
            case ANDROID: platform="Android"; break;
            default: platform="客户端"; break;
        }
        String meta=platform+(AndroidHostController.hostRole(role)?" · 协助需确认":"");
        JSONObject controlled=controlledPeer(members);
        JSONObject presence=controlled==null?null:controlled.optJSONObject("desktop_session");
        boolean localConnected=online && ready && key.equals(peer);
        String subtitle=presence!=null?controlCaption(presence):localConnected?"本机已连接":meta;
        int tint=presence!=null?controlColor(presence):localConnected?ACCENT_TEXT:online?SUB:OFFLINE;
        TextView caption=label(body,subtitle,12,tint);
        caption.setSingleLine();
        caption.setEllipsize(android.text.TextUtils.TruncateAt.END);
        caption.setPadding(0,0,0,0);
        bindSpeedCaption(caption,key,subtitle,true);
        Artwork more=new Artwork(this,Artwork.Icon.NEXT,SUB);
        more.setPadding(dp(14),dp(12),dp(14),dp(12));
        more.setContentDescription(name+" 详情");
        box.addView(more,dp(46),dp(48));
        if(local || mobile) {
            more.setOnClickListener(v->{
                if(local){openLocalDeviceDetails();return;}
                guidePanel.removeAllViews();
                detail("设备信息",guidePanel);
                label(guidePanel,name+"  ·  "+(online?"在线":"离线"),17,TEXT);
                showOfflinePresence(guidePanel,d);
                label(guidePanel,"客户端版本："+d.optString("app_version","未知"),14,SUB);
                label(guidePanel,"设备公钥",14,SUB);
                label(guidePanel,key,14,TEXT).setTextIsSelectable(true);
            });
            box.setOnClickListener(v->more.performClick());
            return;
        }
        more.setOnClickListener(v->openExternalDeviceSheet(machine,members,d,pinned,platform));
        box.setOnClickListener(v->more.performClick());
        cover.setContentDescription(name+(online?"，连接远程桌面":"，设备离线"));
        cover.setOnClickListener(v->{
            if(!online) toast("设备离线，无法连接");
            else if(AndroidHostController.hostRole(role)) chooseAccess(key,false);
            else connect(key,false);
        });
    }
    private android.app.Dialog desktopStatusDialog;
    private LinearLayout desktopStatusRows;
    private String desktopStatusMachine, desktopStatusSignature;
    private void refreshDeviceConnectionStatus() {
        if(desktopStatusDialog==null || desktopStatusRows==null)return;
        JSONObject controlled=null;
        if(accountReady && user!=0 && connState==1){
            for(int i=0;i<peers.length();i++){
                JSONObject item=peers.optJSONObject(i);
                if(item==null || !item.optBoolean("online") || item.optJSONObject("desktop_session")==null)continue;
                String machine=item.isNull("machine")?"":item.optString("machine");
                if(machine.isEmpty())machine=item.optString("id");
                if(machine.equals(desktopStatusMachine)){controlled=item;break;}
            }
        }
        JSONObject presence=controlled==null?null:controlled.optJSONObject("desktop_session");
        String signature=presence==null?"":controlled.optString("id")+":"+presence.toString();
        if(signature.equals(desktopStatusSignature))return;
        desktopStatusSignature=signature;
        desktopStatusRows.removeAllViews();
        desktopStatusRows.setVisibility(presence==null?View.GONE:View.VISIBLE);
        if(presence!=null){
            final JSONObject target=controlled;
            final android.app.Dialog sheet=desktopStatusDialog;
            label(desktopStatusRows,controlCaption(presence),13,controlColor(presence));
            lightButton(desktopStatusRows,"断开连接",()->disconnectDesktop(target,sheet::dismiss));
        }
    }
    private void openExternalDeviceSheet(String machine,java.util.List<JSONObject> members,
            JSONObject device,boolean pinned,String platform) {
        android.app.Dialog sheet=new android.app.Dialog(this);
        sheet.setOnDismissListener(dialog->{
            if(desktopStatusDialog==sheet){
                desktopStatusDialog=null;desktopStatusRows=null;desktopStatusMachine=null;desktopStatusSignature=null;
            }
        });
        sheet.requestWindowFeature(android.view.Window.FEATURE_NO_TITLE);
        LinearLayout shell=column();
        android.graphics.drawable.GradientDrawable panelBackground=shape(SURFACE,0);
        panelBackground.setCornerRadii(new float[]{dp(24),dp(24),dp(24),dp(24),0,0,0,0});
        shell.setBackground(panelBackground);
        shell.setPadding(dp(18),dp(8),dp(18),dp(16));
        shell.setOnApplyWindowInsetsListener((view,insets)->{
            view.setPadding(dp(18),dp(8),dp(18),dp(16)+insets.getSystemWindowInsetBottom());
            return insets;
        });
        FrameLayout grip=new FrameLayout(this);
        View bar=new View(this);
        bar.setBackground(shape(LINE,4));
        grip.addView(bar,new FrameLayout.LayoutParams(dp(36),dp(4),Gravity.TOP|Gravity.CENTER_HORIZONTAL));
        grip.setContentDescription("关闭设备菜单，也可向下拖动");
        grip.setOnClickListener(v->sheet.dismiss());
        shell.addView(grip,-1,dp(32));
        grip.setOnTouchListener(new View.OnTouchListener() {
            private final int slop=ViewConfiguration.get(Main.this).getScaledTouchSlop();
            private float startY;
            private boolean dragging,tracking;

            @Override public boolean onTouch(View view,MotionEvent event) {
                float dy=event.getRawY()-startY;
                switch(event.getActionMasked()){
                    case MotionEvent.ACTION_DOWN:
                        shell.animate().cancel();
                        startY=event.getRawY()-shell.getTranslationY();
                        dragging=shell.getTranslationY()>0;
                        tracking=true;
                        return true;
                    case MotionEvent.ACTION_MOVE:
                        if(tracking && (dragging || dy>slop)){
                            dragging=true;
                            shell.setTranslationY(Math.max(0,dy));
                        }
                        return true;
                    case MotionEvent.ACTION_UP:
                        if(tracking && dragging && dy>=dp(64)){
                            sheet.dismiss();
                        }else if(tracking && !dragging && Math.abs(dy)<=slop){
                            view.performClick();
                        }else{
                            shell.animate().translationY(0).setDuration(160).start();
                        }
                        tracking=false;
                        return true;
                    case MotionEvent.ACTION_POINTER_DOWN:
                    case MotionEvent.ACTION_CANCEL:
                        tracking=false;
                        shell.animate().translationY(0).setDuration(160).start();
                        return true;
                    default:
                        return true;
                }
            }
        });
        ScrollView scrollArea=new ScrollView(this){
            @Override protected void onMeasure(int width,int height){
                int limit=dp((int)(getResources().getConfiguration().screenHeightDp*0.80));
                int cap=MeasureSpec.getMode(height)==MeasureSpec.UNSPECIFIED
                        ?limit:Math.min(limit,MeasureSpec.getSize(height));
                super.onMeasure(width,MeasureSpec.makeMeasureSpec(cap,MeasureSpec.AT_MOST));
            }
        };
        scrollArea.setClipToPadding(false);
        shell.addView(scrollArea,-1,-2);
        LinearLayout body=column();
        scrollArea.addView(body,-1,-2);
        renderExternalDeviceSheet(sheet,body,machine,members,device,pinned,platform,false);
        sheet.setContentView(shell);
        android.view.Window window=sheet.getWindow();
        if(window!=null){
            window.setBackgroundDrawable(new android.graphics.drawable.ColorDrawable(Color.TRANSPARENT));
            window.setGravity(Gravity.BOTTOM);
        }
        sheet.show();
        if(window!=null) window.setLayout(Math.min(getResources().getDisplayMetrics().widthPixels,dp(520)),-2);
        shell.requestApplyInsets();
    }

    private void renderExternalDeviceSheet(android.app.Dialog sheet,LinearLayout body,String machine,
            java.util.List<JSONObject> members,JSONObject device,boolean pinned,String platform,boolean advanced) {
        ScrollView deviceScroll=body.getParent() instanceof ScrollView?(ScrollView)body.getParent():null;
        int position=deviceScroll==null?0:deviceScroll.getScrollY();
        body.removeAllViews();
        if(deviceScroll!=null)deviceScroll.post(()->deviceScroll.scrollTo(0,position));
        String key=device.optString("id"),name=device.optString("name");
        boolean online=device.optBoolean("online"), service="svc".equals(device.optString("role"));
        LinearLayout header=row(body);
        TextView title=label(header,name,21,TEXT);
        grow(title);
        JSONObject appHost=accountReady && user!=0 && online && !device.optBoolean("controllerOnly") ? device : null;
        boolean androidTarget=AndroidHostController.hostRole(device.optString("role"));
        title.setPadding(0,dp(12),0,dp(3));
        label(body,(online?"在线":"离线")+" · "+platform+" · "+(androidTarget?"本次连接须由对方同意":service?"后台服务":"前台客户端"),13,online?BLUE:SUB);
        showOfflinePresence(body,device);
        desktopStatusDialog=sheet;desktopStatusMachine=machine;desktopStatusSignature=null;
        desktopStatusRows=column();body.addView(desktopStatusRows,-1,-2);
        refreshDeviceConnectionStatus();
        Runnable refresh=()->renderExternalDeviceSheet(sheet,body,machine,members,device,pinned,platform,advanced);

        if(appHost!=null){
            LinearLayout launch=row(body);
            if(androidTarget) {
                externalDeviceTile(launch,null,"仅查看",true,true,()->{sheet.dismiss();connect(key,true);});
                externalDeviceTile(launch,null,"请求控制",false,true,()->{sheet.dismiss();connect(key,false);});
            } else {
                externalDeviceTile(launch,null,"连接桌面",true,true,()->{sheet.dismiss();connect(key,false);});
                externalDeviceTile(launch,null,"仅观看",false,true,()->{sheet.dismiss();connect(key,true);});
            }
        }
        if(appHost!=null && !androidTarget){
            JSONObject permissions=device.optJSONObject("permissions");
            if(permissions==null || permissions.optBoolean("files",true) || permissions.optBoolean("terminal",true) || permissions.optBoolean("tcp",true)){
            label(body,"远程工具",13,SUB);
            LinearLayout actions=row(body);
            externalDeviceTool(actions,sheet,permissions,"files",Symbol.Kind.FOLDER,"文件管理","Files",key,name);
            externalDeviceTool(actions,sheet,permissions,"terminal",Symbol.Kind.TERMINAL,"终端","Terminal",key,name);
            externalDeviceTool(actions,sheet,permissions,"tcp",Symbol.Kind.ROUTE,"端口映射","Tcp",key,name);
            }

            if(appHost!=null){
                label(body,"远程应用",13,SUB);
                appLibrary.addShortcuts(body,key,()->{
                    sheet.dismiss();
                    openAppLibrary(key);
                },application->{
                    sheet.dismiss();
                    connectApp(key,application);
                });
            }
        }

        boolean configurable=!device.optBoolean("controllerOnly") && (androidTarget || service || !java.util.Arrays.asList("ios","android","mobile","ctrl","win","ui").contains(device.optString("role")));
        if(configurable)profileAction(body,Symbol.Kind.SETTINGS,advanced?"收起连接设置":"连接设置","",()->renderExternalDeviceSheet(sheet,body,machine,members,device,pinned,platform,!advanced));
        if(configurable && advanced) {

        boolean windowsTarget="svc".equals(device.optString("role")) || "host".equals(device.optString("role")) || "windows".equals(device.optString("role"));
        boolean macTarget=!androidTarget && !windowsTarget && (platform.toLowerCase(java.util.Locale.ROOT).contains("mac") || device.optString("role").contains("mac"));
        connectionSettings(body,body,key,androidTarget,windowsTarget,macTarget,refresh);
        profileAction(body,Symbol.Kind.REFRESH,"使用全局连接默认值","",()->{
            useGlobalConnectionDefaults(key);
            refresh.run();
            toast("已恢复使用全局连接默认值");
        });

        }
        label(body,"设备管理",13,SUB);
        profileAction(body,Symbol.Kind.PIN,pinned?"取消置顶":"置顶设备","",()->{
            SharedPreferences.Editor edit=prefs.edit();
            for(JSONObject item:members) edit.remove("pin"+item.optString("id"));
            edit.putBoolean("pin"+machine,!pinned).apply();
            renderPeers();
            renderExternalDeviceSheet(sheet,body,machine,members,device,!pinned,platform,advanced);
        });
        profileAction(body,Symbol.Kind.USER,"设备信息","",()->{
            sheet.dismiss();
            guidePanel.removeAllViews();
            detail("设备信息",guidePanel);
            label(guidePanel,name,17,TEXT);
            label(guidePanel,platform+" · "+(service?"后台服务":"前台客户端")+" · "+(online?"在线":"离线"),14,SUB);
            showOfflinePresence(guidePanel,device);
            if(device.has("number")) label(guidePanel,"设备 ID："+device.optString("number"),14,TEXT);
            for(JSONObject item:members) {
                String prefix=members.size()>1?("svc".equals(item.optString("role"))?"后台服务版本：":"前台客户端版本："):"客户端版本：";
                label(guidePanel,prefix+item.optString("app_version","未知"),14,SUB);
            }
            label(guidePanel,"设备公钥",14,SUB);
            label(guidePanel,key,14,TEXT).setTextIsSelectable(true);
            profileAction(guidePanel,Symbol.Kind.CLIP,"复制公钥","",()->{copy(key);toast("已复制设备公钥");});
        });

        if(advanced && !androidTarget){
            String speed=recentSpeedText(key,false);
            if(online){
                TextView value=profileAction(body,Symbol.Kind.SPEED,"上传测速",speed,()->{
                    sheet.dismiss();openTool(key,"Benchmark",name);
                });
                if(value!=null)bindSpeedCaption(value,key,"",false);
            }else if(!speed.isEmpty())bindSpeedCaption(label(body,speed,13,SUB),key,"",false);
        }
    }

    private void externalDeviceTile(LinearLayout row,Symbol.Kind icon,String title,
            boolean primary,boolean allowed,Runnable action) {
        Button tile=new Button(this);
        tile.setText(allowed?title:title+"\n未授权");
        tile.setAllCaps(false);
        tile.setTextSize(icon==null?15:13);
        tile.setGravity(Gravity.CENTER);
        tile.setPadding(dp(3),dp(5),dp(3),dp(5));
        tile.setMinWidth(0);
        int color=primary?Color.WHITE:allowed?BLUE:SUB;
        tile.setTextColor(color);
        tile.setBackground(shape(primary?PRIMARY:allowed?ACCENT_BG:HOME_SOFT,12));
        if(icon!=null) {
            Symbol glyph=new Symbol(icon,dp(22));
            glyph.setColorFilter(new android.graphics.PorterDuffColorFilter(color,android.graphics.PorterDuff.Mode.SRC_IN));
            tile.setCompoundDrawables(null,glyph,null,null);
            tile.setCompoundDrawablePadding(dp(4));
        }
        tile.setMinimumHeight(dp(icon==null?46:75));
        LinearLayout.LayoutParams slot=new LinearLayout.LayoutParams(0,-2,1);
        slot.setMargins(dp(3),dp(4),dp(3),dp(7));
        row.addView(tile,slot);
        tile.setEnabled(allowed);
        tile.setContentDescription(allowed?title:title+"：目标设备未开放此权限");
        if(allowed) tile.setOnClickListener(v->action.run());
    }

    private void externalDeviceTool(LinearLayout row,android.app.Dialog sheet,JSONObject permissions,
            String permission,Symbol.Kind icon,String title,String action,String key,String name) {
        boolean allowed=permissions==null || permissions.optBoolean(permission,true);
        if(allowed)externalDeviceTile(row,icon,title,false,true,()->{sheet.dismiss();openTool(key,action,name);});
    }

    private void externalDeviceChoice(LinearLayout body,Symbol.Kind icon,String title,String[] choices,
            int current,java.util.function.IntConsumer selected) {
        if(choices.length==2){label(body,title,14,TEXT);Button[][] state={null};state[0]=segments(body,choices,current,false,n->{selectSegment(state[0],n,false);selected.accept(n);});}
        else profileAction(body,icon,title,choices[current],()->AppLibrary.choices(this,title,"",choices,current,false,selected,null));
    }


    private LinearLayout assistance;
    private EditText number;
    private TextView match;

    private EditText inputField(String title,String hint) {
        label(assistance,title,15,TEXT);
        EditText field=new EditText(this);
        field.setSingleLine();
        field.setTextSize(16);
        field.setHint(hint);
        field.setHintTextColor(SUB);
        field.setTextColor(TEXT);
        field.setBackground(shape(SURFACE,12));
        field.setPadding(dp(16),0,dp(16),0);
        assistance.addView(field,-1,dp(54));
        return field;
    }

    private void buildAssistance(LinearLayout list) {
        assistance=column();
        list.addView(assistance);
        assistance.setPadding(0,dp(18),0,0);
        number=inputField("对方的连接码","12 位数字或 A–F 字母");
        number.setInputType(android.text.InputType.TYPE_CLASS_TEXT|android.text.InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS|
                android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        match=label(assistance,"",13,SUB);
        number.addTextChangedListener(new android.text.TextWatcher() {
            public void beforeTextChanged(CharSequence s,int start,int count,int after) {}
            public void onTextChanged(CharSequence s,int start,int before,int count) {}
            public void afterTextChanged(android.text.Editable s) {
                findTarget();
            }
        });
        Button submit=button(assistance,"发起远程协助",()->{
            JSONObject target=findTarget();
            if(target==null) {
                String machine=assistNumber();
                if(!machine.matches("[A-F0-9]{12}")) {
                    number.setError("请输入完整的 12 位连接码");
                    number.requestFocus();
                    return;
                }
                if(!unknownAssistTarget || !crossAssistSupported || user==0 || connState!=1) {
                    if(connState!=1)match.setText("服务未连接，请稍后重试");
                    number.requestFocus();
                    return;
                }
                chooseAccess(machine,true);
                return;
            }
            String key=target.optString("id");
            if(AndroidHostController.hostRole(target.optString("role"))) { chooseAccess(key,true); return; }
            EditText code=new EditText(this);
            code.setSingleLine();
            code.setHint("伙伴的验证码");
            code.setInputType(android.text.InputType.TYPE_CLASS_TEXT|android.text.InputType.TYPE_TEXT_VARIATION_PASSWORD);
            code.setSaveEnabled(false);
            android.app.AlertDialog prompt=new android.app.AlertDialog.Builder(this)
                .setTitle("连接 "+target.optString("name")).setMessage(target.optString("number"))
                .setView(code).setNegativeButton("取消",null)
                .setNeutralButton("请对方接受",(dlg,which)->{assistCode="";connect(key,false);})
                .setPositiveButton("验证并连接",null).create();
            dialog=prompt;
            prompt.show();
            prompt.getButton(android.content.DialogInterface.BUTTON_POSITIVE).setOnClickListener(v->{
                String value=code.getText().toString();
                if(!value.matches("[!-~]{8,64}")){
                    code.setError("请输入 8 至 64 位字母、数字或英文符号");return;
                }
                prompt.dismiss();
                assistCode=value;
                connect(key,false);
            });
        });
        style(submit,PRIMARY,12);
        submit.setTextColor(Color.WHITE);
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(-1,dp(52));
        lp.topMargin=dp(24);
        submit.setLayoutParams(lp);

    }

    private void chooseAccess(String key,boolean byAssistId) {
        choose("选择连接方式",new String[]{"仅查看画面","请求控制"},n->{
            assistCode=null;
            connect(key,n==0,byAssistId);
        });
    }

    private String assistNumber() {
        return number.getText().toString().trim().replace(" ","").toUpperCase(java.util.Locale.ROOT);
    }

    private boolean unknownAssistTarget;
    private JSONObject findTarget() {
        unknownAssistTarget=false;
        String value=assistNumber();
        match.setTextColor(SUB);
        if(!value.matches("[A-F0-9]{12}")) {
            match.setText(value.matches("[A-F0-9]{0,11}")?"":"请输入 12 位数字或 A–F 字母");
            return null;
        }
        JSONObject result=null;
        for(int i=0;i<peers.length();i++) {
            JSONObject d=peers.optJSONObject(i);
            if(d==null || d.optBoolean("controllerOnly") || !value.equals(d.optString("number")) || "svc".equals(d.optString("role"))) continue;
            if(result!=null) {match.setText("连接码不唯一，请核对");return null;}
            result=d;
        }
        if(result==null) {
            unknownAssistTarget=true;
            match.setText(!crossAssistSupported?"协调服务尚未支持跨账号协助":
                    user==0?"请先登录再发起远程协助":"可发起跨账号协助，对方需要确认");
            return null;
        }
        boolean online=result.optBoolean("online");
        match.setTextColor(online?BLUE:SUB);
        match.setText(result.optString("name")+(online?" · 在线":" · 离线"));
        return online?result:null;
    }
    private String assistCode;
    private boolean crossAssistRequest;
    private boolean ownerDesktop, privacyAllowed, privacyActive, lockSupported, lockActive;
    private boolean privacyPending, lockPending;
    private boolean privacyPreferenceApplied, lockPreferenceApplied;
    private Switch privacyAction, lockAction;
    private LinearLayout securityActions;

    private void updatePrivacyActions() {
        if (privacyAction == null || lockAction == null) return;
        privacyAction.setVisibility(ownerDesktop && desktopApp==null && !viewOnly && (privacyAllowed || privacyActive || privacyPending)?View.VISIBLE:View.GONE);
        lockAction.setVisibility(ownerDesktop && desktopApp==null && !viewOnly && lockSupported?View.VISIBLE:View.GONE);
        privacyAction.setEnabled(!privacyPending);
        lockAction.setEnabled(!lockPending);
        securityActions.setVisibility(privacyAction.getVisibility()==View.VISIBLE || lockAction.getVisibility()==View.VISIBLE
                ? View.VISIBLE : View.GONE);
        privacyAction.setChecked(privacyActive);
        lockAction.setChecked(lockActive);
        privacyAction.setText(privacyPending?(remoteLocked?"隐私屏 · 等待解锁":"隐私屏 · 正在准备"):"隐私屏");
        lockAction.setText(lockPending?"断开时锁屏 · 等待确认":"断开时锁屏");
    }

    private void requestPrivacySetting(boolean privacy) {
        if (!ownerDesktop || desktopApp!=null || !canInput()) return;
        if(!sendProtectionPreference(privacy,privacy?!privacyActive:!lockActive,true))
            toast("设置请求未送出，请重试");
    }
    private boolean sendProtectionPreference(boolean privacy,boolean desired,boolean remember) {
        if(peer==null || !ownerDesktop || desktopApp!=null || singleApp || assistanceConnection)return false;
        if(privacy && ((!privacyAllowed && !privacyActive) || privacyPending))return false;
        if(!privacy && (!lockSupported || lockPending))return false;
        if(!command(session,"{\""+(privacy?"PrivacyScreen":"LockOnDisconnect")+"\":"+desired+"}"))return false;
        if(privacy){privacyPending=true;privacyPreferenceApplied=true;}
        else{lockPending=true;lockPreferenceApplied=true;}
        // Explicit user intent only. Pending/failed or temporarily revoked
        // remote protection is not a change to the saved preference.
        if(remember)prefs.edit().putBoolean((privacy?"privacyScreen":"lockAfter")+peer,desired).apply();
        updatePrivacyActions();
        return true;
    }
    private void applyInitialProtectionPreferences(){
        if(peer==null || !ownerDesktop || singleApp || desktopApp!=null || assistanceConnection
                || !foreground || !ready || viewOnly || blocked || parkingApp)return;
        if(!privacyPreferenceApplied && privacyAllowed){
            privacyPreferenceApplied=true;
            if(connectionToggle(peer,"privacyScreen",false) && !privacyActive)sendProtectionPreference(true,true,false);
        }
        if(!lockPreferenceApplied && lockSupported){
            lockPreferenceApplied=true;
            if(connectionToggle(peer,"lockAfter",false) && !lockActive)sendProtectionPreference(false,true,false);
        }
    }
    private Workbench work;
    // Speed is a transient observation, not a saved device property. A
    // monotonic timestamp and a single timer keep all visible labels fresh
    // even without a new roster event; old persistent values are ignored.
    private final java.util.Map<String,SpeedNotice> recentSpeeds=new java.util.HashMap<>();
    private static final class SpeedCaption {
        final String key,base;final boolean compact;
        SpeedCaption(String key,String base,boolean compact){this.key=key;this.base=base;this.compact=compact;}
    }
    private final java.util.WeakHashMap<TextView,SpeedCaption> speedCaptions=new java.util.WeakHashMap<>();
    private final Runnable speedExpiry=this::refreshSpeedCaptions;
    private String recentSpeedText(String key,boolean compact){
        SpeedNotice notice=recentSpeeds.get(key);
        if(notice==null || !notice.active(android.os.SystemClock.elapsedRealtime()))return "";
        return compact?notice.shortText():"上次 "+notice.text;
    }
    private void bindSpeedCaption(TextView view,String key,String base,boolean compact){
        SpeedCaption binding=new SpeedCaption(key,base,compact);
        speedCaptions.put(view,binding);updateSpeedCaption(view,binding);
    }
    private void updateSpeedCaption(TextView view,SpeedCaption binding){
        String speed=recentSpeedText(binding.key,binding.compact);
        view.setText(speed.isEmpty()?binding.base:binding.base.isEmpty()?speed:binding.base+" · "+speed);
        view.setVisibility(binding.base.isEmpty() && speed.isEmpty()?View.GONE:View.VISIBLE);
    }
    private void refreshSpeedCaptions(){
        sessionTimer.removeCallbacks(speedExpiry);
        long now=android.os.SystemClock.elapsedRealtime(),next=Long.MAX_VALUE;
        java.util.Iterator<SpeedNotice> it=recentSpeeds.values().iterator();
        while(it.hasNext()){
            SpeedNotice n=it.next();
            if(!n.active(now))it.remove();else next=Math.min(next,n.remaining(now));
        }
        for(java.util.Map.Entry<TextView,SpeedCaption> entry:speedCaptions.entrySet()){
            TextView view=entry.getKey();if(view!=null)updateSpeedCaption(view,entry.getValue());
        }
        if(next!=Long.MAX_VALUE)sessionTimer.postDelayed(speedExpiry,Math.max(1,next));
    }
    private boolean available(String key) {
        if(connState!=1) {
            toast("正在等待服务器连接，请稍后重试");
            return false;
        }
        for(int i=0;i<peers.length();i++){
            JSONObject d=peers.optJSONObject(i);
            if(d!=null && !key.equals(localKey) && key.equals(d.optString("id")) && d.optBoolean("online") && !d.optBoolean("controllerOnly")) return true;
        }
        toast(accountReady?"设备已离线或不可用":"正在更新设备列表，请稍后重试");
        return false;
    }
    private String toolName;
    private void speedResult(String key,String name,String result) {
        recentSpeeds.put(key,new SpeedNotice(result,android.os.SystemClock.elapsedRealtime()));
        prefs.edit().remove("speed"+key).apply();
        refreshSpeedCaptions();restart();
        guidePanel.removeAllViews();
        detail("测速完成",guidePanel);
        LinearLayout card=lightCard(guidePanel);
        label(card,name,19,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
        label(card,"上传速度  ·  4 MiB",14,SUB);
        String[] fields=result.split("·",2);
        label(card,fields[0].trim(),30,BLUE).setTypeface(Typeface.DEFAULT_BOLD);
        if(fields.length==2) label(card,"往返延迟  "+fields[1].trim(),16,TEXT);
        lightButton(card,"重新测速",()->openTool(key,"Benchmark",name));
        lightButton(card,"返回设备列表",()->showTab(0));
    }
    private void openTool(String key,String kind,String name) {
        if(!available(key)) return;
        if("Tcp".equals(kind) && android.os.Build.VERSION.SDK_INT>=33
                && checkSelfPermission("android.permission.POST_NOTIFICATIONS")!=android.content.pm.PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"},31);
        }
        toolName=name;
        showTab(0);
        peer=key;
        work.open(kind,name,key);
        showHome(false);
        startRequest(kind,"{}");
    }
    private void startRequest(String kind,String options) {
        command(session,"open ["+JSONObject.quote(peer)+","+JSONObject.quote(PATHS[connectionChoice(peer,"route",PATHS,0)])+
                ","+JSONObject.quote(kind)+","+options+"]");
    }
    void sendTool(String message) {if (peer!=null && work.active()) command(session,message);}
    private Updates updateControl;
    @Override protected void onActivityResult(int request,int result,Intent data) {
        super.onActivityResult(request,result,data);
        if(request==Updates.INSTALL_SETTINGS) { if(updateControl!=null) updateControl.afterInstallPermission(); return; }
        if(work!=null) work.picked(request,result,data);
    }

    private static final int ONLINE_DEVICES=0, LOCAL_DEVICE=1, OFFLINE_DEVICES=2, CONTROLLER_ONLY=3;
    private static final String[] DEVICE_SECTIONS={"可远程连接","本机","离线设备","不支持远程设备"};

    void renderPeers() {
        refreshDeviceConnectionStatus();
        devices.removeAllViews();
        if(tab==1) {findTarget();return;}
        if(tab==2 || inDetail) return;
        if(accountReady && user==0 && peers.length()==0){lightButton(devices,"登录 GDesk · 关联设备",this::openAccount);}
        String query=search.getText().toString().trim().toLowerCase(java.util.Locale.ROOT);
        java.util.Map<String,java.util.List<JSONObject>> groups=new java.util.LinkedHashMap<>();
        for(int i=0;i<peers.length();i++) {
            JSONObject d=peers.optJSONObject(i);
            if(d==null || d.optString("id").equals(localKey)) continue;
            String machine=d.isNull("machine")?"":d.optString("machine");
            if(machine.isEmpty()) machine=d.optString("id");
            groups.computeIfAbsent(machine,k->new java.util.ArrayList<>()).add(d);
        }
        String localId=localKey;
        if(!localId.isEmpty()) {
            java.util.Map<String,Object> info=new java.util.HashMap<>();
            info.put("id",localId);
            info.put("name",android.os.Build.MODEL);
            info.put("controllerOnly",true);
            info.put("online",accountReady);
            groups.put(localId,java.util.Collections.singletonList(new JSONObject(info)));
        }
        int total=0;
        for(int section=0;section<DEVICE_SECTIONS.length;section++) {
            int count=0;
            TextView heading=null;
            for(int priority=0;priority<4;priority++) {
                for(java.util.Map.Entry<String,java.util.List<JSONObject>> entry:groups.entrySet()) {
                    String machine=entry.getKey();
                    java.util.List<JSONObject> members=entry.getValue();
                    boolean pinned=prefs.getBoolean("pin"+machine,false), matches=false;
                    int best=-1;
                    JSONObject selected=null;
                    for(JSONObject d:members) {
                        String id=d.optString("id");
                        pinned|=prefs.getBoolean("pin"+id,false);
                        matches|=(id.equals(localId) && "本机".contains(query)) || (d.optString("name")+" "+id+" "+machine).toLowerCase(java.util.Locale.ROOT).contains(query);
                        int score=(d.optBoolean("online")?16:0)+(!d.optBoolean("controllerOnly")?8:0)+("svc".equals(d.optString("role"))?4:0);
                        if(score>best) {best=score;selected=d;}
                    }
                    int group=selected==null?OFFLINE_DEVICES:
                            selected.optString("id").equals(localId)?LOCAL_DEVICE:
                            selected.optBoolean("controllerOnly")?CONTROLLER_ONLY:
                            selected.optBoolean("online")?ONLINE_DEVICES:OFFLINE_DEVICES;
                    if(!matches || ((selected!=null && selected.optBoolean("controllerOnly")?2:0)+(pinned?0:1))!=priority || group!=section) continue;
                    if((scope==1 && (group==LOCAL_DEVICE || !selected.optBoolean("online"))) || (scope==2 && !pinned)) continue;
                    if(heading==null) {
                        LinearLayout divider=row(devices);
                        divider.setPadding(dp(2),dp(total==0?6:10),dp(2),dp(10));
                        heading=label(divider,"",13,SUB);
                        heading.setTypeface(Typeface.DEFAULT_BOLD);
                        heading.setPadding(0,0,dp(10),0);
                        View rule=new View(this);
                        rule.setBackgroundColor(LINE);
                        divider.addView(rule,new LinearLayout.LayoutParams(0,dp(1),1));
                    }
                    heading.setText(DEVICE_SECTIONS[section]+(section==LOCAL_DEVICE?"":"  "+(++count)));
                    deviceCard(machine,members,selected,pinned);
                    total++;
                }
            }
        }
        if (total==0 && connState==1) {
            label(devices,groups.isEmpty()?"还没有可控电脑":"没有匹配的设备",17,TEXT);
            label(devices,groups.isEmpty()?"请在电脑登录同一账号。此设备仅可发起连接。":"请检查设备状态、筛选条件或搜索内容。",14,SUB);
        }
    }

    private void choose(String title, String[] items, java.util.function.IntConsumer selected) {
        choose(title,items,-1,selected);
    }
    private void choose(String title, String[] items,int current,java.util.function.IntConsumer selected) {
        dialog=AppLibrary.choices(this,title,"",items,current,remote.isShown(),selected,null);
    }

    private void connect(String key, boolean only) {
        connect(key,only,false);
    }

    private void connect(String key, boolean only, boolean byAssistId) {
        connect(key,only,byAssistId,false,"");
    }

    private void connectApp(String key,String application){
        connect(key,true,false,true,application);
    }

    private void openAppLibrary(String key) {
        dialog=appLibrary.library(key,application->connectApp(key,application),
                ()->scanAppCatalog(key));
    }

    private boolean appHandoffAllowed() {
        return peer!=null && accountReady && user!=0 && (singleApp
                ?appOpened && appAccount==user
                :ownerDesktop && desktopApp!=null && desktopApp.account==user && peer.equals(desktopApp.peer));
    }

    private void recoverAppFocus() {
        if(!singleApp || !appHandoffAllowed() || !appFocusRecovery || !appInteractive
                || viewOnly || !blocked || !foreground || !resumed)return;
        long now=android.os.SystemClock.uptimeMillis();
        if(now<nextRecoveryAt)return;
        nextRecoveryAt=now+1200;
        pad.release();
        keyboard.stopRepeat();
        command(session,"app-recover "+System.currentTimeMillis());
        toast("已请求恢复所选窗口控制");
    }

    private void openWindowPicker() {
        if(!hotSwitch || peer==null || viewOnly || parkingApp || !accountReady || !foreground
                || privacyPending || lockPending || hotPicker!=null)return;
        releaseHardwareKeys();pad.release();keyboard.close();
        hotPicker=appLibrary.new HotPicker(selectedWindow,selectedPid,this::requestPicker,
                this::switchWindow,this::switchCatalogApplication,this::endPicker,
                singleApp?()->switchWindow(null):null);
        dialog=hotPicker.dialog();
        requestPicker(false);
    }

    private void requestPicker(boolean apps){
        if(hotPicker==null || peer==null || !hotSwitch || viewOnly || parkingApp || !foreground)return;
        pickerId=PickerRequest.next(pickerId,apps);
        pickerShowingApps=apps;pickerPending=true;
        final long request=pickerId,current=session;
        hotPicker.load(apps);
        if(apps && singleApp && !appCatalogSwitch){
            pickerPending=false;
            hotPicker.fail("被控端暂不支持单应用之间启动 APP，请更新被控端。");return;
        }
        command(session,"list-windows "+PickerRequest.wire(request));
        sessionTimer.postDelayed(()->{
            if(session==current && hotPicker!=null && pickerPending && request==pickerId){
                pickerPending=false;pickerId=PickerRequest.next(pickerId,false);
                hotPicker.fail(apps?"获取 APP 列表超时，请重试。":"获取窗口超时，请重试。");
            }
        },apps?12000:8000);
    }

    private void closeHotPicker(){
        pickerPending=pickerShowingApps=false;
        pickerId=PickerRequest.next(pickerId,false);
        if(hotPicker!=null){
            AppLibrary.HotPicker closing=hotPicker;hotPicker=null;
            if(dialog==closing.dialog())dialog=null;
            closing.dismiss();
        }
    }
    private void endPicker(){
        closeHotPicker();
        if(peer!=null)command(session,"list-windows 0");
    }

    private boolean canHotSwitch(boolean returningToDesktop){
        return hotSwitch && peer!=null && accountReady && foreground && resumed
                && (!viewOnly || returningToDesktop) && !parkingApp && !privacyPending && !lockPending;
    }
    private void beginHotSwitch(){
        releaseHardwareKeys();pad.release();keyboard.close();
        returnWatch=viewOnly;parkingApp=true;switchingViewport=appViewport();
        foldRail();
    }
    private void switchWindow(JSONObject window){
        endPicker();
        if(!canHotSwitch(window==null))return;
        beginHotSwitch();
        pendingPickerLaunch=window==null?null:"";
        String choice="null";
        if(window!=null){
            selectedWindow=window.optLong("id");selectedPid=window.optLong("pid");
            String key=selectedPid+":"+selectedWindow;
            recentWindows.remove(key);recentWindows.add(0,key);
            if(recentWindows.size()>128)recentWindows.remove(128);
            choice="{\"id\":"+selectedWindow+",\"pid\":"+selectedPid+"}";
        }
        command(session,"switch-window {\"selection\":"+choice+",\"viewport\":"+switchingViewport
                +",\"privacy\":"+privacyActive+",\"lock_after\":"+lockActive+"}");
    }
    private void switchCatalogApplication(JSONObject entry){
        String app=entry.optString("id");
        if(!canHotSwitch(false) || !pickerShowingApps || pickerPending || hotPicker==null
                || !app.matches("[a-f0-9]{64}") || (singleApp && !appCatalogSwitch))return;
        endPicker();beginHotSwitch();pendingPickerLaunch=app;
        command(session,"switch-app {\"app_launch\":"+JSONObject.quote(app)+",\"viewport\":"+switchingViewport
                +",\"privacy\":"+privacyActive+",\"lock_after\":"+lockActive+"}");
    }

    private void confirmAppHandoff(boolean back) {
        if(hotSwitch && !back){switchWindow(null);return;}
        if(!appHandoffAllowed() || singleApp==back)return;
        AppReturn target=back?desktopApp:new AppReturn(peer,appLaunch,appTitle,appAccount,selectedWindow,selectedPid);
        final boolean only=viewOnly;
        final long current=session;
        dialog=new android.app.AlertDialog.Builder(this)
                .setTitle(back?"返回远程应用？":"切换到完整桌面？")
                .setMessage(back?"将返回原远程应用。"
                        :"将临时切换到完整桌面，其他窗口也会显示。")
                .setNegativeButton("取消",null).setPositiveButton(back?"返回应用":"切换桌面",(d,n)->{
                    if(session!=current || !appHandoffAllowed() || !foreground || !resumed)return;
                    restart(true);
                    switchingApp=target;
                    switchingBack=back;
                    switchingWatch=only;
                    sessionTimer.postDelayed(handoffTimeout,10000);
                    toast("正在切换会话…");
                }).show();
    }

    private void promptAppUnlock() {
        if(!singleApp || peer==null || !accountReady || user==0 || !foreground)return;
        AppReturn target=new AppReturn(peer,appCatalogScan?"":appLaunch,"",
                user,selectedWindow,selectedPid);
        target.unlock=true;
        target.scan=appCatalogScan;
        target.origin=peer;
        restart(true);
        long current=session;
        dialog=new android.app.AlertDialog.Builder(this)
                .setTitle("远端已锁屏")
                .setMessage("临时显示远程桌面，解锁后自动返回远程应用。")
                .setNegativeButton("取消",null)
                .setPositiveButton("去解锁",(d,n)->{
                    if(session!=current || !foreground || !resumed || peer!=null)return;
                    switchingApp=target;
                    switchingBack=switchingWatch=false;
                    sessionTimer.postDelayed(handoffTimeout,10000);
                    continueAppHandoff();
                }).show();
    }

    private void resumeUnlockedApp() {
        if(!unlockReady || parkingApp || desktopApp==null || !desktopApp.unlock ||
                !foreground || !resumed || !accountReady || viewOnly || !appHandoffAllowed())return;
        releaseHardwareKeys();
        pad.release();
        keyboard.close();
        foldRail();
        parkingApp=true;
        unlockCover.setVisibility(View.VISIBLE);
        command(session,"app-continue");
    }

    private void clearAppHandoff() {
        switchingApp=null;
        sessionTimer.removeCallbacks(handoffTimeout);
    }

    private void continueAppHandoff() {
        AppReturn target=switchingApp;
        if(target==null || !freshPeers || !accountReady || !foreground || !resumed)return;
        boolean back=switchingBack, only=switchingWatch;
        clearAppHandoff();
        if(user!=target.account || peer!=null){
            toast("账号或连接已变化，未切换会话");
            return;
        }
        if(target.unlock && !target.peer.equals(target.origin)){
            toast("设备状态已变化，请重新打开应用");
            return;
        }
        if(!available(target.peer))return;
        if(back){
            connectApp(target.peer,target.catalog);
            selectedWindow=target.window;
            selectedPid=target.pid;
            returnWatch=only;
        } else {
            connect(target.peer,only,false,false,"",target);
        }
    }

    private void scanAppCatalog(String key) {
        if(peer!=null || !accountReady || user==0 || !available(key))return;
        clearRetry();
        assistCode=null;
        ownerDesktop=false;
        singleApp=true;
        appCatalogScan=true;
        appAccount=user;
        peer=key;
        requested=true;
        quality=connectionChoice(key,"quality",QUALITY,1);
        resolution=savedResolution(key);
        matchRemoteDisplay=false;
        final long scanSession=session;
        Runnable cancel=()->{if(session==scanSession && appCatalogScan)restart(true);};
        dialog=new android.app.AlertDialog.Builder(this).setTitle("正在查找远端应用")
                .setMessage("扫描已安装应用，不会共享桌面或打开应用。")
                .setNegativeButton("取消",(d,n)->cancel.run()).setOnCancelListener(d->cancel.run()).show();
        String options=settings();
        startRequest("Desktop",options.substring(0,options.length()-1)+",\"single_app\":true,\"app_catalog\":true}");
    }

    private void connect(String key, boolean only, boolean byAssistId, boolean oneApp,String application) {
        connect(key,only,byAssistId,oneApp,application,null);
    }

    private void connect(String key, boolean only, boolean byAssistId, boolean oneApp,String application,AppReturn temporaryDesktop) {
        if(temporaryDesktop!=null && (!accountReady || temporaryDesktop.account!=user || !key.equals(temporaryDesktop.peer)
                || byAssistId || oneApp || assistCode!=null))return;
        if((!byAssistId || key.length()!=12) && !available(key)) {assistCode=null;return;}
        if(oneApp && (!accountReady || user==0 || byAssistId)) return;
        if(oneApp) assistCode=null;
        releaseHardwareKeys();
        keyboardPassthrough=desktopTextInput=remoteLocked=false;
        lockPrompt.reset();
        singleApp=oneApp;
        appCatalogScan=false;
        appLaunch=oneApp?application:"";
        appInteractive=appTextInput=appFocusRecovery=appOpened=false;
        appAccount=oneApp?user:0;
        selectedWindow=selectedPid=nextRecoveryAt=appFrameEpoch=minimumAppEpoch=videoGeneration=0;
        returnWatch=false;
        desktopApp=temporaryDesktop;
        parkingApp=unlockReady=appViewportUpdates=false;
        sentAppViewport="";
        appViewportOrientation=getResources().getConfiguration().orientation;
        appDpi=96;
        appTitle="";
        crossAssistRequest=byAssistId;
        assistanceConnection=byAssistId || assistCode!=null;
        ownerDesktop=!oneApp && !byAssistId && assistCode==null;
        privacyAllowed=privacyActive=privacyPending=lockSupported=lockActive=lockPending=false;
        privacyPreferenceApplied=lockPreferenceApplied=false;
        if(inDetail) showTab(0);
        getSystemService(android.view.inputmethod.InputMethodManager.class).hideSoftInputFromWindow(home.getWindowToken(),0);
        clearRetry();
        peer = key;
        activeDensityChoice=displayDensityChoice(key);
        metrics = new SessionMetrics();
        route = delay = issue = "";
        mediaEnabled = mediaBulk = mediaBusy = mediaDiscard = mediaPreparing = paused = blocked = hasFrame = mac = waitingCopy = false;
        boolean androidTarget=false;windowsHost=false;
        for(int i=0;i<peers.length();i++) {
            JSONObject device=peers.optJSONObject(i);
            if(device!=null && key.equals(device.optString("id"))) {
                androidTarget=AndroidHostController.hostRole(device.optString("role"));
                mac=Artwork.Platform.from(device.optString("role"),false,false)==Artwork.Platform.MAC;
                String role=device.optString("role");
                windowsHost=!androidTarget && ("svc".equals(role)||"host".equals(role)||"windows".equals(role));
                break;
            }
        }
        if(!androidTarget && !assistanceConnection && temporaryDesktop==null){
            if(oneApp)returnWatch=connectionToggle(key,"viewOnly",false);
            else only=only || connectionToggle(key,"viewOnly",false);
        }
        androidPeer.begin(androidTarget,byAssistId,!only);
        if(androidTarget) ownerDesktop=false;
        autoRead=false;
        updateClipAction();
        tools.setVisibility(View.VISIBLE);
        screens = new JSONArray();screenModeCapability=false;expandedScreen=-1;
        confirmedScreen=requestedScreen=-1;manualDisplayIDs.clear();
        if(sessionScroll!=null)sessionScroll.scrollTo(0,0);
        quality = connectionChoice(key,"quality",QUALITY,1);
        resolution = savedResolution(key);
        matchRemoteDisplay = androidPeer.desktop() && !singleApp && desktopApp==null && savedDisplayMatch(key);
        sentVideoMode = "";
        color = connectionChoice(key,"color",COLORS,0);
        pad.pointer.direct = singleApp?connectionToggle(key,"appDirect",true):connectionToggle(key,"direct",androidTarget);
        listening = androidPeer.desktop() && connectionToggle(key,"sound",true);
        audioBoth=connectionToggle(key,"sound_both",false);audioPlayback=false;
        pad.pointer.x = pad.pointer.y = .5f;
        expandRail();
        cancelHomePortraitLock();
        boolean followSystem=!androidPeer.desktop() || singleApp || (desktopApp!=null && desktopApp.unlock);
        // The retry kept the requested direction through the waiting page.
        // Do not overwrite it with the default while the new peer opens.
        if(!retryOpening || tablet())applyDirection(SessionOrientationPolicy.entry(tablet(),landscape(),followSystem,false));
        setWatch(only);
        if(singleApp) foldRail();
        coverVideo();
        pixelExact=connectionToggle(key,"pixelExact",false);portraitAutoCover=false;autoCoverApplied=false;resetZoom();
        path.setText("正在连接…");
        waiting.setText(singleApp?"正在获取远端窗口…":androidTarget?"等待安卓设备允许本次共享…":"正在连接远程桌面…");
        waiting.setVisibility(View.VISIBLE);
        showHome(false);
        remote.setVisibility(View.VISIBLE);
        updatePerformanceHUD();
        setRemoteInsets(true);
        remote.setKeepScreenOn(true);
        immersive();
        if(hasAppViewport()) awaitAppViewportLayout();
        requestDesktop();
    }

    private boolean hasAppViewport() {
        return singleApp || (desktopApp!=null && desktopApp.unlock);
    }

    private String appViewport() {
        // The host display follows the safe session window, not a transient local
        // input surface. The stage may briefly be one pixel smaller even for a
        // floating phone IME (its invisible InputConnection still has a view).
        int width=remote.getWidth(), height=remote.getHeight();
        if(stage.getWidth()<=0 || stage.getHeight()<=0 || width<=0 || height<=0) return null;
        android.util.DisplayMetrics m=getResources().getDisplayMetrics();
        int dpi=effectiveRemoteDpi();
        return GestureMotion.viewportJson(width,height,dpi/160f,dpi);
    }

    private void clearAppViewportLayout() {
        if(appViewportLayout!=null) {
            stage.getViewTreeObserver().removeOnPreDrawListener(appViewportLayout);
            appViewportLayout=null;
        }
        appViewportLayoutReady=false;
    }

    private void awaitAppViewportLayout() {
        // A reused SurfaceView or stage can still have the previous session's
        // bounds until the first traversal of the visible remote page.
        clearAppViewportLayout();
        appViewportLayout=()->{
            if(!hasAppViewport() || peer==null || !remote.isShown()) {
                clearAppViewportLayout();
                return true;
            }
            if(appViewport()==null) return true;
            clearAppViewportLayout();
            appViewportLayoutReady=true;
            fit();
            syncAppFrame();
            requestDesktop();
            stage.removeCallbacks(updateViewportMode);
            // This is the first measured traversal after a rotation. Avoid a
            // second quarter-second debounce after the layout has settled.
            if(surfaceNeedsRefresh) refreshSurfaceIfNeeded();
            else stage.postOnAnimation(updateViewportMode);
            return true;
        };
        stage.getViewTreeObserver().addOnPreDrawListener(appViewportLayout);
        stage.invalidate();
    }

    private void refreshSurfaceIfNeeded() {
        if(!surfaceNeedsRefresh || !foreground || !requested || peer==null
                || surface==null || !surface.isValid()) return;
        if(singleApp && appOpened && appViewportUpdates) {
            // Rotation can recreate the surface before the destination is
            // measured. Let that traversal request a single matching IDR.
            if(!appViewportLayoutReady && appViewportLayout!=null) return;
            updateViewportMode.run();
            if(!surfaceNeedsRefresh) return;
        }
        surfaceNeedsRefresh=false;
        command(session,"\"Refresh\"");
    }

    // A SurfaceView can already have a live surface while its parent is hidden.
    private boolean requested;
    private void requestDesktop() {
        if (requested || peer==null || work.active() || surface==null || !surface.isValid()) return;
        boolean appSession=hasAppViewport();
        String viewport=appSession && appViewportLayoutReady?appViewport():null;
        if(appSession && viewport==null) return;
        requested=true;
        String options=settings();
        sentVideoMode=options;
        if(!appSession && !androidPeer.desktop()) options=options.substring(0,options.length()-1)+",\"android_access\":"+JSONObject.quote(androidPeer.requestedMode())+"}";
        if(appSession) {
            String launch=singleApp?appLaunch:desktopApp.catalog;
            sentAppViewport=viewport;
            String app="\"viewport\":"+sentAppViewport
                    +(launch.isEmpty()?"":",\"app_launch\":"+JSONObject.quote(launch));
            if(!singleApp && desktopApp.scan)app+=",\"app_catalog\":true";
            String request=singleApp?"\"single_app\":true,"+app:"\"unlock_app\":{"+app+"}";
            startRequest("Desktop",options.substring(0,options.length()-1)+","+request+"}");
        }
        else if (crossAssistRequest) startRequest("Assist",options);
        else if (assistCode==null) startRequest("Desktop",options);
        else {
            startRequest("Assist",options.substring(0,options.length()-1)+",\"code\":"+JSONObject.quote(assistCode)+"}");
            assistCode=null;
        }
        path.setText("正在建立会话…");
    }

    private void setWatch(boolean only) {
        only=only || !androidPeer.inputsAllowed() || (singleApp && !appInteractive);
        if (only) { releaseHardwareKeys(); keyboardPassthrough=false; pad.release(); keyboard.close(); }
        viewOnly = only;
        if(only)cancelClipboard();
        waitingCopy = false;
        updateControls();
        pad.invalidate();
    }

    private void toggleWatch() {
        if(androidPeer.desktop()) {
            boolean desired=!viewOnly;setWatch(desired);
            if(peer!=null && !assistanceConnection && (!singleApp || appInteractive)){
                prefs.edit().putBoolean("viewOnly"+peer,desired).apply();
                if(singleApp)returnWatch=desired;
            }
            showStatus(); return;
        }
        if(!androidPeer.request(viewOnly && !androidPeer.pending())) return;
        setWatch(true);
        command(session,"{\"AndroidAccess\":"+JSONObject.quote(androidPeer.requestedMode())+"}");
        showStatus();
    }

    private void reconcileAccess(boolean androidHeader,String mode) {
        boolean unknown=!androidPeer.desktop() && !androidPeer.android();
        if(!androidPeer.screens(androidHeader,mode)) return;
        if(androidPeer.android()) {
            ownerDesktop=hotSwitch=listening=matchRemoteDisplay=windowsHost=false;
            if(unknown) pad.pointer.direct=connectionToggle(peer,"direct",true);
        } else if(unknown) {
            // A host role learned after the first frame must not rotate the controller.
            if(!tablet() && !retryOpening && getRequestedOrientation()==ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED)
                applyDirection(SessionOrientationPolicy.entry(false,landscape(),false,false));
            listening=connectionToggle(null,"sound",true);
        }
        setWatch(!androidPeer.wantsControl() || !androidPeer.inputsAllowed());
    }

    private void androidNav(String action) {
        if(androidPeer.android() && androidPeer.inputsAllowed() && canInput()) {
            foldRail();
            sendInput("{\"AndroidNavigation\":"+JSONObject.quote(action)+"}");
        }
    }

    private void coverVideo() {
        retainAppFrame=false;
        videoCurtain.setVisibility(View.VISIBLE);
    }

    private void revealFrame() {
        hasFrame=true;
        retainAppFrame=singleApp && hotSwitch;
        mediaRecoveryAttempts=0;
        sessionTimer.removeCallbacks(mediaRecoveryTimeout);
        videoCurtain.setVisibility(View.GONE);
    }

    // A stream can arrive after the next rotation. Its decode ACK only
    // releases encoder backpressure. Keep input and the surface gated together.
    private void syncAppFrame() {
        if(!singleApp || !framePresented || frameAreaWidth==0) return;
        boolean matches=GestureMotion.matchesViewport(appViewportLayoutReady,
                remote.getWidth(),remote.getHeight(),effectiveRemoteDpi(),
                frameAreaWidth,frameAreaHeight,frameDensity);
        if(!matches && hasFrame) {
            pad.release();
            keyboard.stopRepeat();
        }
        if(matches) revealFrame();
        else {
            hasFrame=false;
            if(!retainAppFrame)coverVideo();
        }
        showStatus();
    }

    private void showStatus() {
        ready = hasFrame && !paused;
        applyInitialProtectionPreferences();
        maybeOpenLockKeyboard();
        if(!ready || blocked) releaseHardwareKeys();
        waiting.setVisibility(ready?View.GONE:View.VISIBLE);
        if(ready && singleApp && appOpened) unlockCover.setVisibility(View.GONE);
        if(singleApp && appOpened && !ready){
            if(paused)waiting.setText(issue.isEmpty()?"画面暂停":issue);
            else waiting.setText(retainAppFrame?"正在调整应用画面…":"正在接收应用画面…");
        } else if (paused) waiting.setText(issue.isEmpty()?"画面暂停":issue);
        String state = paused ? (issue.isEmpty() ? "画面暂停" : issue) :
                !hasFrame ? "等待画面" : width+"×"+height+delay;
        if(desktopApp!=null && desktopApp.unlock)state="解锁后自动打开应用";
        path.setText((appTitle.isEmpty()?"":appTitle+" · ")+route+"  "+state
                +(androidPeer.android() ? (!androidPeer.identified() || androidPeer.pending() ? " · 等待对方确认" : viewOnly ? " · 仅查看" : " · 可控制")
                : viewOnly ? " · 观看" : blocked ? " · 输入受限" : ""));
        updateAppActions();
        pad.invalidate();
    }

    private LinearLayout panel, sessionInputActions, androidNavigation;
    private LinearLayout sessionHub,displayRows;
    private String displayRowsKey="";
    private final java.util.LinkedHashMap<String,LinearLayout> sessionPages=new java.util.LinkedHashMap<>();
    private TextView sessionPanelTitle;
    private Button sessionPanelBack;
    private String sessionPage="more";
    private Button[] qualityTiles,resolutionTiles,densityTiles,colorTiles;
    private View hubSound,hubClipboard,hubInput,hubDisplay,hubLayout,hubRotate,hubQuality,hubDiagnostic;
    private final java.util.ArrayList<View> hubTiles=new java.util.ArrayList<>();
    private int hubMask=-1;
    private void reflowHubTiles(){
        if(sessionHub==null || hubTiles.isEmpty())return;
        int mask=0;for(int i=0;i<hubTiles.size();i++)if(hubTiles.get(i).getVisibility()==View.VISIBLE)mask|=1<<i;
        if(mask==hubMask)return;hubMask=mask;
        for(View tile:hubTiles)if(tile.getParent() instanceof ViewGroup)((ViewGroup)tile.getParent()).removeView(tile);
        sessionHub.removeAllViews();
        int count=0;LinearLayout line=null;
        for(View tile:hubTiles)if(tile.getVisibility()==View.VISIBLE){
            if(count%3==0)line=row(sessionHub);
            line.addView(tile);count++;
        }
        if(line!=null)while(count%3!=0){line.addView(new View(this),new LinearLayout.LayoutParams(0,1,1));count++;}
    }
    private static final String[] PIN_TITLES={"远端显示器","画质","布局","声音","性能与连接"};
    private static final String[] PIN_PAGES={"display","quality","layout","audio","diagnostic"};
    private static final Symbol.Kind[] PIN_ICONS={Symbol.Kind.DISPLAY,Symbol.Kind.IMAGE,Symbol.Kind.FIT,Symbol.Kind.SOUND,Symbol.Kind.ROUTE};
    private int toolbarPin(){return Math.max(0,Math.min(PIN_PAGES.length-1,prefs.getInt("sessionToolbarPin",0)));}
    private Button[] pinTiles;
    private void updateToolbarPin(){
        if(sessionDisplayRail==null)return;
        int pin=toolbarPin();
        boolean hasDisplay=androidPeer.desktop(),hasQuality=androidPeer.desktop()||androidPeer.android(),hasAudio=audioModeRow!=null&&audioModeRow.getVisibility()==View.VISIBLE;
        boolean available=pin==0?hasDisplay:pin==1?hasQuality:pin==3?hasAudio:true;
        sessionDisplayRail.setGlyph(PIN_ICONS[pin]);sessionDisplayRail.setContentDescription(PIN_TITLES[pin]);sessionDisplayRail.setTooltipText(PIN_TITLES[pin]);sessionDisplayRail.setVisibility(available?View.VISIBLE:View.GONE);
        if(hubDisplay!=null)hubDisplay.setVisibility(hasDisplay&&pin!=0?View.VISIBLE:View.GONE);
        if(hubQuality!=null)hubQuality.setVisibility(hasQuality&&pin!=1?View.VISIBLE:View.GONE);
        if(hubLayout!=null)hubLayout.setVisibility(pin!=2?View.VISIBLE:View.GONE);
        if(hubSound!=null)hubSound.setVisibility(hasAudio&&pin!=3?View.VISIBLE:View.GONE);
        if(hubDiagnostic!=null)hubDiagnostic.setVisibility(pin!=4?View.VISIBLE:View.GONE);
        if(pinTiles!=null)selectSegment(pinTiles,pin,true);
        reflowHubTiles();
    }

    private View menuBackdrop;
    private Button sessionDockFallback, sessionRotateFallback, advancedPictureToggle;
    private LinearLayout advancedPicturePanel;
    private TextView manualDisplayHint, nextConnectionHint;
    private ScrollView sessionScroll;
    private LinearLayout rail;
    private RailHandle handle;
    private RailButton sessionInputMode, sessionKeyboard, sessionFold, sessionDock, sessionDisplayRail, sessionRotate;
    private Button sessionWatch;
    private Button[] layoutOptions, audioOptions, accessOptions;
    private LinearLayout audioModeRow, accessModeRow;
    private Button sessionDisplays, sessionRemoteDisplay;
    private LinearLayout sessionQuality, sessionResolution, sessionDensity, sessionColor;
    private RateControl sessionBitrate;
    private int draftQuality,draftResolution,draftGPU;
    private View appReading, refreshScreen, blackScreenHelp;
    private LinearLayout appActions;
    private View recoverControl, openFullDesktop;
    private Button returnToApp;
    private TextView appActionHint;
    private static final int TILE=0xff303d50, ACTIVE=0xff3279f6;

    // Draw the glyph at the exact centre of a bounded hit target. A blank
    // TextView with a top compound drawable still reserves font ascent and
    // leaves gaps, especially under Android's font and display scaling.
    private final class RailButton extends Button {
        private Symbol glyph;
        private int glyphColor=0xfff1f5f9;
        RailButton(String title,Symbol.Kind kind,Runnable action) {
            super(Main.this);
            setText(""); setAllCaps(false); setMinWidth(0); setMinimumWidth(0);
            setMinHeight(0); setMinimumHeight(0); setPadding(0,0,0,0);
            setStateListAnimator(null); setGravity(Gravity.CENTER);
            setContentDescription(title);setTooltipText(title);setOnClickListener(v->action.run());
            android.graphics.drawable.StateListDrawable fill=new android.graphics.drawable.StateListDrawable();
            fill.addState(new int[]{android.R.attr.state_selected},shape(0x334b8df8,18));
            fill.addState(new int[]{},shape(Color.TRANSPARENT,18));
            setBackground(new android.graphics.drawable.RippleDrawable(
                android.content.res.ColorStateList.valueOf(0x38ffffff),fill,shape(Color.WHITE,18)));
            setGlyph(kind);
        }
        void setGlyph(Symbol.Kind kind) {
            glyph=new Symbol(kind,dp(21));
            glyph.setColorFilter(new PorterDuffColorFilter(glyphColor,PorterDuff.Mode.SRC_IN));
            invalidate();
        }
        void tint(int color) {glyphColor=color;if(glyph!=null)glyph.setColorFilter(new PorterDuffColorFilter(color,PorterDuff.Mode.SRC_IN));invalidate();}
        @Override protected void onDraw(Canvas canvas) {
            if(glyph==null)return;
            int size=Math.min(dp(21),Math.min(getWidth(),getHeight()));
            int x=(getWidth()-size)/2,y=(getHeight()-size)/2;
            glyph.setBounds(x,y,x+size,y+size);glyph.draw(canvas);
        }
    }
    private RailButton railButton(String title,Symbol.Kind icon,Runnable action) {
        RailButton b=new RailButton(title,icon,action);
        rail.addView(b,new LinearLayout.LayoutParams(0,-1,1));
        return b;
    }
    private Button tile(LinearLayout row,String title,Symbol.Kind icon,Runnable action) {
        Button b=button(row,title,action);
        b.setTextSize(11); b.setTextColor(Color.WHITE); b.setGravity(Gravity.CENTER);
        b.setPadding(0,dp(10),0,dp(6));
        b.setCompoundDrawablePadding(dp(4));
        b.setCompoundDrawables(null,new Symbol(icon,dp(21)),null,null);
        style(b,TILE,10);
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(0,dp(66),1);
        lp.setMargins(dp(2),dp(2),dp(2),dp(2));row.updateViewLayout(b,lp);
        return b;
    }

    private Button sessionRow(LinearLayout group,String title,Symbol.Kind icon,Runnable action) {
        Button b=button(group,title,action);
        b.setTextColor(Color.WHITE);
        b.setTextSize(14);
        b.setGravity(Gravity.CENTER_VERTICAL|Gravity.START);
        b.setMinimumHeight(dp(46));
        b.setPadding(dp(12),dp(5),dp(10),dp(5));
        b.setCompoundDrawablePadding(dp(10));
        b.setCompoundDrawables(new Symbol(icon,dp(18)),null,null,null);
        style(b,TILE,10);
        b.getLayoutParams().width=-1;
        return b;
    }

    private void sessionHeading(LinearLayout group,String title) {
        TextView heading=label(group,title,12,0xffccd9ed);
        heading.setPadding(dp(5),dp(12),0,dp(4));
    }

    Button[] segments(LinearLayout parent,String[] titles,int selected,boolean dark,java.util.function.IntConsumer change){
        LinearLayout group=row(parent);group.setPadding(dp(2),dp(2),dp(2),dp(2));
        group.setBackground(shape(dark?0x33222222:HOME_SOFT,20));
        Button[] buttons=new Button[titles.length];
        for(int i=0;i<titles.length;i++){final int ix=i;Button b=new Button(this);b.setText(titles[i]);b.setTextSize(13);b.setAllCaps(false);b.setMinWidth(0);b.setMinimumWidth(0);b.setMinHeight(0);b.setMinimumHeight(0);b.setPadding(dp(3),0,dp(3),0);b.setStateListAnimator(null);group.addView(b,new LinearLayout.LayoutParams(0,dp(38),1));buttons[i]=b;b.setOnClickListener(v->{change.accept(ix);});}
        selectSegment(buttons,selected,dark);return buttons;
    }
    void selectSegment(Button[] buttons,int selected,boolean dark){
        if(buttons==null)return;
        for(int i=0;i<buttons.length;i++){Button b=buttons[i];b.setSelected(i==selected);b.setTextColor(i==selected?Color.WHITE:dark?0xffe2e8f0:TEXT);style(b,i==selected?ACTIVE:Color.TRANSPARENT,18);}
    }
    private final class RateControl extends LinearLayout {
        final Switch automatic;final SeekBar slider;final TextView value;final boolean dark;final java.util.function.Supplier<String> key;final Runnable changed;
        boolean syncing,dragging,draftMode; int localRate;
        void storeRate(int rate){if(draftMode)localRate=rate;else saveBitrate(key.get(),rate);}
        RateControl(boolean dark,java.util.function.Supplier<String> key,Runnable changed){super(Main.this);this.dark=dark;this.key=key;this.changed=changed;setOrientation(VERTICAL);setPadding(dp(3),dp(4),dp(3),dp(4));
            LinearLayout line=row(this);TextView title=label(line,"码率上限",14,dark?Color.WHITE:TEXT);line.updateViewLayout(title,new LinearLayout.LayoutParams(0,-2,1));
            automatic=new Switch(Main.this);automatic.setText("自动");automatic.setTextColor(dark?Color.WHITE:TEXT);line.addView(automatic);
            value=label(this,"",13,dark?0xffcdd9ee:SUB);slider=new SeekBar(Main.this);slider.setMax(1000);addView(slider,new LinearLayout.LayoutParams(-1,dp(40)));
            automatic.setOnCheckedChangeListener((v,on)->{if(syncing)return;int selected=on?0:GestureMotion.bitrateAt(slider.getProgress());storeRate(selected);refresh();changed.run();});
            slider.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener(){public void onStartTrackingTouch(SeekBar v){dragging=true;}public void onProgressChanged(SeekBar v,int progress,boolean fromUser){if(syncing)return;value.setText(GestureMotion.bitrateAt(progress)+" Mbps");if(fromUser&&!dragging&&!automatic.isChecked()){storeRate(GestureMotion.bitrateAt(progress));changed.run();}}public void onStopTrackingTouch(SeekBar v){dragging=false;if(!automatic.isChecked()){storeRate(GestureMotion.bitrateAt(v.getProgress()));changed.run();}}});refresh();
        }
        void refresh(){if(dragging)return;syncing=true;int rate=draftMode?localRate:bitrateLimit(key.get());automatic.setChecked(rate==0);slider.setEnabled(rate!=0);slider.setProgress(GestureMotion.bitratePosition(rate==0?6:rate));value.setText(rate==0?"自动 · 拥塞时降低码率":rate+" Mbps");syncing=false;}
    }
    private void selectLocalLayout(int choice){pixelExact=choice==0;if(peer!=null)prefs.edit().putBoolean("pixelExact"+peer,pixelExact).apply();autoRead=portraitAutoCover=autoCoverApplied=false;pad.release();resetZoom();selectSegment(layoutOptions,choice,true);}
    private void selectAudioMode(int choice){if(peer==null)return;boolean on=choice!=0;audioBoth=choice==2;listening=on;prefs.edit().putBoolean("sound"+peer,on).putBoolean("sound_both"+peer,audioBoth).apply();sendAudio(on);updateControls();}

    private void updateControls() {
        boolean direct=pad.pointer.direct;
        if(direct!=sessionInputMode.isSelected()) {
            sessionInputMode.setSelected(direct);
            sessionInputMode.setGlyph(direct?Symbol.Kind.TOUCH:Symbol.Kind.MOUSE);
        }
        sessionInputMode.setContentDescription(direct?"触控模式，切换到鼠标":"鼠标模式，切换到触控");
        sessionInputMode.setTooltipText(sessionInputMode.getContentDescription());
        sessionInputMode.setEnabled(!viewOnly);
        boolean dockAllowed=mac && direct && ownerDesktop && !singleApp;
        boolean dockOnRail=false;
        sessionDock.setVisibility(dockOnRail ? View.VISIBLE:View.GONE);
        if(sessionDockFallback!=null)sessionDockFallback.setVisibility(dockAllowed && !dockOnRail && !viewOnly?View.VISIBLE:View.GONE);
        sessionDock.setEnabled(!viewOnly);
        sessionKeyboard.setEnabled(!viewOnly);
        sessionInputMode.setAlpha(viewOnly?.45f:1f);
        sessionKeyboard.setAlpha(viewOnly?.45f:1f);
        boolean android=androidPeer.android();
        boolean mayChange=androidPeer.desktop() || (android && androidPeer.identified());
        sessionWatch.setText(android ? (!mayChange?"等待确认":androidPeer.pending()?"取消控制请求":viewOnly?"请求控制":"改为仅查看") : viewOnly?"恢复控制":"仅观看");
        sessionWatch.setEnabled(mayChange);
        sessionWatch.setAlpha(mayChange?1f:.5f);
        androidNavigation.setVisibility(android && !viewOnly?View.VISIBLE:View.GONE);
        systemShortcut.setVisibility(mac || ownerDesktop?View.VISIBLE:View.GONE);
        systemShortcut.setText(mac?"强制退出应用…  ⌥⌘Esc":"发送 Ctrl+Alt+Del");
        style(sessionWatch,viewOnly?ACTIVE:TILE,10);
        accessModeRow.setVisibility(android?View.GONE:(!singleApp || appInteractive?View.VISIBLE:View.GONE));
        selectSegment(accessOptions,viewOnly?1:0,true);
        selectSegment(audioOptions,!listening?0:audioBoth?2:1,true);
        selectSegment(layoutOptions,pixelExact?0:1,true);
        if(cursorModeGroup!=null){
            cursorModeGroup.setVisibility(mac && androidPeer.desktop()?View.VISIBLE:View.GONE);
            selectSegment(cursorModeOptions,connectionToggle(peer,"rawCursor",false)?1:0,true);
        }
        sessionInputActions.setVisibility(!androidPeer.desktop() || viewOnly || singleApp?View.GONE:View.VISIBLE);
        audioModeRow.setVisibility(androidPeer.desktop() && (!singleApp || audioPlayback)?View.VISIBLE:View.GONE);
        audioOptions[2].setVisibility(audioPlayback?View.VISIBLE:View.GONE);
        sessionWatch.setVisibility(android?View.VISIBLE:View.GONE);
        for(View option:new View[]{sessionQuality,sessionResolution,sessionRemoteDisplay,
                sessionColor,refreshScreen,blackScreenHelp})
            option.setVisibility(singleApp?View.GONE:View.VISIBLE);
        boolean pictureSupported=androidPeer.desktop() || androidPeer.android();
        sessionQuality.setVisibility(pictureSupported?View.VISIBLE:View.GONE);
        sessionBitrate.setVisibility(pictureSupported?View.VISIBLE:View.GONE);
        sessionResolution.setVisibility(pictureSupported?View.VISIBLE:View.GONE);
        advancedPictureToggle.setVisibility(pictureSupported?View.VISIBLE:View.GONE);
        if(!pictureSupported)advancedPicturePanel.setVisibility(View.GONE);
        nextConnectionHint.setVisibility(singleApp && !appLiveMode?View.VISIBLE:View.GONE);
        sessionRemoteDisplay.setVisibility(!androidPeer.desktop() || singleApp || desktopApp!=null?View.GONE:View.VISIBLE);
        sessionDensity.setVisibility(androidPeer.desktop() && (singleApp || matchRemoteDisplay)?View.VISIBLE:View.GONE);

        if(android) {
            sessionColor.setVisibility(View.GONE);
            blackScreenHelp.setVisibility(View.GONE);
        }
        clipAction.setVisibility(View.GONE);
        appReading.setVisibility(View.GONE);
        updateAppActions();
        updatePrivacyActions();
        if("display".equals(sessionPage))refreshDisplayRows();
        updateToolbarPin();
        sessionDisplayRail.setEnabled(true);
        sessionDisplayRail.setAlpha(1f);
        selectSegment(qualityTiles,draftQuality,true);
        selectSegment(resolutionTiles,draftResolution,true);
        selectSegment(densityTiles,displayDensityChoice(peer),true);
        selectSegment(colorTiles,color,true);
        manualDisplayHint.setVisibility(manualDisplayIDs.isEmpty()?View.GONE:View.VISIBLE);
        sessionBitrate.refresh();
        ((Switch)sessionRemoteDisplay).setChecked(matchRemoteDisplay);

        if(hubClipboard!=null)hubClipboard.setVisibility(androidPeer.desktop() && !singleApp && !viewOnly && desktopApp==null?View.VISIBLE:View.GONE);

        if(hubInput!=null)hubInput.setVisibility(androidPeer.desktop() && !viewOnly?View.VISIBLE:View.GONE);
        if(hubRotate!=null)hubRotate.setVisibility(tablet()?View.GONE:View.VISIBLE);
        reflowHubTiles();
        if(stage.getWidth()>0 && stage.getHeight()>0) layoutSessionControls(stage.getWidth(),stage.getHeight());
    }

    private void updateAppActions() {
        // Keep all seven touch targets stable as the peer advertises its capabilities.
        boolean canSwitch=hotSwitch && !viewOnly && (singleApp || desktopApp==null);
        sessionWindows.setEnabled(canSwitch);
        sessionWindows.setAlpha(canSwitch?1f:.45f);
        boolean available=appHandoffAllowed(), recover=available && singleApp && appInteractive
                && !viewOnly && blocked;
        appActions.setVisibility(available?View.VISIBLE:View.GONE);
        appActionHint.setVisibility(recover?View.VISIBLE:View.GONE);
        appActionHint.setText(appFocusRecovery?"输入暂停。可尝试重新聚焦所选窗口。"
                :"输入暂停。请在远端电脑切回所选窗口。");
        recoverControl.setVisibility(recover && appFocusRecovery?View.VISIBLE:View.GONE);
        openFullDesktop.setVisibility(available && singleApp?View.VISIBLE:View.GONE);
        returnToApp.setText(desktopApp==null || desktopApp.title.isEmpty()?"返回远程应用":"返回 · "+desktopApp.title);
        returnToApp.setVisibility(available && !singleApp && !desktopApp.unlock?View.VISIBLE:View.GONE);
    }

    private void toggleInput() {
        pad.release();
        pad.pointer.direct=!pad.pointer.direct;
        if(singleApp && mac && autoRead && !pad.pointer.direct) {
            anchorReading();
            fit();
        }
        if(peer!=null) prefs.edit().putBoolean((singleApp?"appDirect":"direct")+peer,pad.pointer.direct).apply();
        updateControls();
        pad.invalidate();
    }

    private android.animation.Animator reveal;
    private static final int RAIL_VISUAL_DP=36;
    private static final int RAIL_BACKGROUND=0xc01c1c1c;
    private boolean railLeft;
    private float railFraction=GestureMotion.DEFAULT_RAIL_FRACTION;
    private int controlsWidth, controlsHeight, controlsCount;
    private final Runnable hideRailWhenIdle=()->{
        if(rail.getVisibility()==View.VISIBLE && !panel.isShown()) foldRail();
    };

    private void armRailTimer() {
        sessionTimer.removeCallbacks(hideRailWhenIdle);
        if(rail.getVisibility()==View.VISIBLE) sessionTimer.postDelayed(hideRailWhenIdle,4000);
    }

    private void expandRail() {
        panel.setVisibility(View.GONE);
        if(menuBackdrop!=null)menuBackdrop.setVisibility(View.GONE);
        // The HUD is independent of the tools panel. Keep its sampler alive.
        updatePerformanceHUD();
        handle.setVisibility(View.GONE);
        rail.setVisibility(View.VISIBLE);
        dockRail();
        if(rail.isShown() && rail.isAttachedToWindow() && stage.getWidth()>0) {
            // Reveal in place so the disconnect target never slides under a second tap.
            int w=rail.getLayoutParams().width, h=rail.getLayoutParams().height;
            reveal=ViewAnimationUtils.createCircularReveal(rail,railLeft?0:w,h/2,0,(float)Math.hypot(w,h/2f));
            reveal.setDuration(180);
            reveal.start();
        }
        armRailTimer();
    }

    private void layoutSessionControls(int width,int height) {
        boolean dockAllowed=mac && pad.pointer.direct && ownerDesktop && !singleApp && !viewOnly;
        boolean dockOnRail=false;
        sessionDock.setVisibility(dockOnRail?View.VISIBLE:View.GONE);
        if(sessionDockFallback!=null)sessionDockFallback.setVisibility(dockAllowed && !dockOnRail?View.VISIBLE:View.GONE);
        boolean rotationOnRail=false;
        if(sessionRotate!=null)sessionRotate.setVisibility(rotationOnRail?View.VISIBLE:View.GONE);
        if(sessionRotateFallback!=null)sessionRotateFallback.setVisibility(View.GONE);
        int count=0;for(int i=0;i<rail.getChildCount();i++)if(rail.getChildAt(i).getVisibility()!=View.GONE)count++;
        if(width==controlsWidth && height==controlsHeight && count==controlsCount) return;
        controlsWidth=width; controlsHeight=height; controlsCount=count;
        int length=Math.min(dp(44)*Math.max(1,count)+dp(6),Math.max(1,width-dp(8)));
        int thickness=Math.min(dp(44),height);
        rail.setLayoutParams(new FrameLayout.LayoutParams(length,thickness,Gravity.LEFT|Gravity.TOP));
        dockRail();
    }

    private void dockRail() {
        int w=stage.getWidth(), h=stage.getHeight();
        if(w<=0 || h<=0)return;
        int hit=dp(44);
        handle.setX(railLeft?0:Math.max(0,w-hit));
        int hh=handle.getLayoutParams().height;
        handle.setY(GestureMotion.railTop(railFraction,h,hh));
        handle.setSide(railLeft);
        int rw=rail.getLayoutParams().width, rh=rail.getLayoutParams().height;
        if(reveal!=null){reveal.cancel();reveal=null;}
        int margin=Math.min(dp(6),Math.max(0,(w-rw)/2));
        rail.setX(railLeft?margin:Math.max(0,w-rw-margin));
        rail.setY(Math.max(0,Math.min(h-rh,handle.getY()+hh/2f-rh/2f)));
        sessionFold.setGlyph(railLeft?Symbol.Kind.COLLAPSE_LEFT:Symbol.Kind.COLLAPSE_RIGHT);
    }

    private final View.OnTouchListener dragRail=new View.OnTouchListener(){
        float x,y,left,top;
        boolean moved;
        @Override public boolean onTouch(View v,MotionEvent event){
            float dx=event.getRawX()-x,dy=event.getRawY()-y;
            switch(event.getActionMasked()){
                case MotionEvent.ACTION_DOWN:
                    x=event.getRawX();y=event.getRawY();
                    left=v.getX();top=v.getY();moved=false;
                    return true;
                case MotionEvent.ACTION_MOVE:
                    if(!moved && Math.hypot(dx,dy)<ViewConfiguration.get(Main.this).getScaledTouchSlop())return true;
                    moved=true;
                    v.setX(Math.max(0,Math.min(stage.getWidth()-v.getWidth(),left+dx)));
                    v.setY(Math.max(0,Math.min(stage.getHeight()-v.getHeight(),top+dy)));
                    return true;
                case MotionEvent.ACTION_UP:
                    if(!moved){v.performClick();return true;}
                    railLeft=v.getX()+v.getWidth()/2f<stage.getWidth()/2f;
                    railFraction=GestureMotion.railCenterFraction(v.getY(),stage.getHeight(),v.getHeight());
                    prefs.edit().putBoolean("remoteRailLeft",railLeft).putFloat("remoteRailCenter",railFraction).apply();
                    dockRail();
                    return true;
                case MotionEvent.ACTION_CANCEL:
                    dockRail();
                    return true;
                default:return true;
            }
        }
    };

    private void updatePerformanceHUD(){
        if(performanceHUD==null)return;
        boolean enabled=peer!=null && connectionToggle(peer,"performanceHUD",false);
        if(performanceHUDToggle!=null){syncingPerformanceHUD=true;performanceHUDToggle.setChecked(enabled);if(nativeGPUChoice!=null){nativeGPUChoice.setText("Windows GPU 编码 · "+NATIVE_GPU_CHOICES[draftGPU]);nativeGPUChoice.setVisibility(windowsHost && androidPeer.desktop() && !singleApp ? View.VISIBLE:View.GONE);}syncingPerformanceHUD=false;}
        performanceHUD.setVisibility(enabled?View.VISIBLE:View.GONE);
        sessionTimer.removeCallbacks(refreshStats);refreshStats.run();
    }

    // Use a symmetric vector chevron instead of a font glyph: text baseline
    // metrics introduce optical shifts on different Android system fonts.
    private final class RailHandle extends View {
        private final Paint ink=new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Path arrow=new Path();
        private boolean leftSide;
        RailHandle(){super(Main.this);setFocusable(true);}
        void setSide(boolean value){if(leftSide!=value){leftSide=value;invalidate();}}
        @Override protected void onDraw(Canvas c){
            super.onDraw(c);
            float cy=getHeight()/2f, radius=Math.min(cy,dp(RAIL_VISUAL_DP)/2f);
            float edge=leftSide?0:getWidth(), direction=leftSide?1:-1;
            ink.setStyle(Paint.Style.FILL);ink.setColor(RAIL_BACKGROUND);
            c.drawCircle(edge,cy,radius,ink);
            ink.setStyle(Paint.Style.STROKE);
            float cx=edge+direction*radius*.50f, halfW=2.6f*getResources().getDisplayMetrics().density, halfH=dp(5);
            arrow.reset();arrow.moveTo(cx-direction*halfW,cy-halfH);arrow.lineTo(cx+direction*halfW,cy);arrow.lineTo(cx-direction*halfW,cy+halfH);
            ink.setColor(0xf2ffffff);ink.setStrokeWidth(Math.max(1f,1.8f*getResources().getDisplayMetrics().density));ink.setStrokeCap(Paint.Cap.ROUND);ink.setStrokeJoin(Paint.Join.ROUND);
            c.drawPath(arrow,ink);
        }
    }

    private void sessionMenu() {
        railLeft=prefs.getBoolean("remoteRailLeft",false);
        railFraction=GestureMotion.validRailFraction(prefs.getFloat("remoteRailCenter",GestureMotion.DEFAULT_RAIL_FRACTION));
        controlsWidth=controlsHeight=controlsCount=0;
        rail=new LinearLayout(this){
            @Override public boolean dispatchTouchEvent(MotionEvent event){
                if(event.getActionMasked()==MotionEvent.ACTION_DOWN)sessionTimer.removeCallbacks(hideRailWhenIdle);
                boolean handled=super.dispatchTouchEvent(event);
                if(event.getActionMasked()==MotionEvent.ACTION_UP || event.getActionMasked()==MotionEvent.ACTION_CANCEL)
                    armRailTimer();
                return handled;
            }
        };
        rail.setOrientation(LinearLayout.HORIZONTAL);
        rail.setLayoutDirection(View.LAYOUT_DIRECTION_LTR);
        rail.setClickable(true);
        rail.setBackground(new android.graphics.drawable.InsetDrawable(shape(RAIL_BACKGROUND,RAIL_VISUAL_DP/2),0,dp(4),0,dp(4)));
        rail.setElevation(0);
        rail.setPadding(dp(2),0,dp(2),0);
        stage.addView(rail,new FrameLayout.LayoutParams(dp(300),dp(44),Gravity.LEFT|Gravity.TOP));
        sessionWindows=railButton("应用",Symbol.Kind.WINDOWS,this::openWindowPicker);
        sessionWindows.setContentDescription("选择远程应用窗口");
        sessionKeyboard=railButton("键盘",Symbol.Kind.KEYBOARD,this::keyboardTap);
        sessionKeyboard.setTooltipText("点击打开键盘，开启后再点切换类型");
        sessionKeyboard.setOnLongClickListener(v->{
            keyboard();
            return true;
        });
        sessionInputMode=railButton("鼠标",Symbol.Kind.MOUSE,this::toggleInput);
        sessionDock=railButton("Dock",Symbol.Kind.DOCK,()->chord(18,91,68));
        sessionDock.setVisibility(View.GONE);
        sessionDisplayRail=railButton("远端显示器",Symbol.Kind.DISPLAY,()->showSessionPanel(PIN_PAGES[toolbarPin()]));
        sessionDisplayRail.setVisibility(View.GONE);
        railButton("更多",Symbol.Kind.MORE,()->showSessionPanel("more"));
        sessionRotate=null;
        if(!tablet())sessionRotate=railButton("旋转",Symbol.Kind.ROTATE,()->{
            foldRail();
            applyDirection(landscape()?SessionOrientationPolicy.Direction.PORTRAIT:SessionOrientationPolicy.Direction.LANDSCAPE);
        });
        RailButton disconnect=railButton("断开连接",Symbol.Kind.EXIT,this::disconnectByUser);
        disconnect.tint(0xffff9399);
        sessionFold=railButton("收起工具栏",Symbol.Kind.COLLAPSE_RIGHT,this::foldRail);
        handle=new RailHandle();
        handle.setContentDescription("展开远控工具");
        handle.setOnClickListener(v->expandRail());
        handle.setOnTouchListener(dragRail);
        // The actual handle overlaps Android's edge Back gesture. Exclude
        // only its small hit rectangle (not the remote viewport or the edge
        // around it), so dragging it never disconnects the active session.
        if(android.os.Build.VERSION.SDK_INT>=29) {
            handle.addOnLayoutChangeListener((v,l,t,r,b,ol,ot,or,ob)->{
                if(r>l && b>t) v.setSystemGestureExclusionRects(
                        java.util.Collections.singletonList(new Rect(0,0,r-l,b-t)));
            });
        }
        // Preserve a comfortable 44dp invisible hit target around the 36dp artwork.
        stage.addView(handle,new FrameLayout.LayoutParams(dp(44),dp(44),Gravity.LEFT|Gravity.TOP));
        handle.setVisibility(View.GONE);

        menuBackdrop=new View(this);
        menuBackdrop.setBackgroundColor(0x22000000);
        menuBackdrop.setClickable(true);menuBackdrop.setContentDescription("关闭会话设置");
        menuBackdrop.setOnClickListener(v->expandRail());
        stage.addView(menuBackdrop,new FrameLayout.LayoutParams(-1,-1));
        menuBackdrop.setVisibility(View.GONE);
        panel=column();
        panel.setElevation(dp(7));
        panel.setBackground(shape(0xfb202b3c,16));
        panel.setClickable(true);
        panel.setPadding(dp(10),dp(6),dp(10),dp(8));
        FrameLayout.LayoutParams layout=new FrameLayout.LayoutParams(dp(304),-1,Gravity.END);
        layout.setMarginEnd(dp(8));
        stage.addView(panel,layout);
        panel.setVisibility(View.GONE);
        LinearLayout head=row(panel);
        sessionPanelBack=button(head,"‹",()->selectSessionPage("more"));
        sessionPanelBack.setTextColor(Color.WHITE);style(sessionPanelBack,TILE,10);
        sessionPanelBack.setVisibility(View.GONE);
        sessionPanelTitle=label(head,"更多",17,Color.WHITE);
        head.updateViewLayout(sessionPanelTitle,new LinearLayout.LayoutParams(0,-2,1));
        Button close=button(head,"完成",this::expandRail);
        close.setTextColor(Color.WHITE);
        style(close,TILE,10);

        sessionScroll=new ScrollView(this);
        sessionScroll.setFillViewport(false);
        panel.addView(sessionScroll,new LinearLayout.LayoutParams(-1,0,1));
        LinearLayout content=column();
        sessionScroll.addView(content);
        tools=column();content.addView(tools);
        sessionPages.clear();hubTiles.clear();hubMask=-1;
        sessionHub=newSessionPage("more");
        LinearLayout protection=newSessionPage("privacy");
        LinearLayout quick=row(protection);
        sessionWatch=tile(quick,"仅观看",Symbol.Kind.EYE,this::toggleWatch);
        audioModeRow=column();newSessionPage("audio").addView(audioModeRow,new LinearLayout.LayoutParams(-1,-2));
        audioOptions=segments(audioModeRow,new String[]{"关闭","仅主控","两端播放"},1,true,this::selectAudioMode);
        accessModeRow=column();protection.addView(accessModeRow);accessOptions=segments(accessModeRow,new String[]{"远程控制","仅观看"},0,true,n->{if((n==1)!=viewOnly)toggleWatch();});
        LinearLayout diagnostic=newSessionPage("diagnostic");
        path=label(diagnostic,"",13,0xffcdd9ee);path.setGravity(Gravity.CENTER);
        LinearLayout inputPage=newSessionPage("input");
        appActions=column();inputPage.addView(appActions,-1,-2);
        sessionHeading(appActions,"远程应用");
        appActionHint=label(appActions,"",12,0xffcdd9ee);
        recoverControl=sessionRow(appActions,"恢复窗口控制",Symbol.Kind.REFRESH,this::recoverAppFocus);
        openFullDesktop=sessionRow(appActions,"切换到完整桌面",Symbol.Kind.DESKTOP,()->confirmAppHandoff(false));
        returnToApp=sessionRow(appActions,"返回远程应用",Symbol.Kind.WINDOWS,()->confirmAppHandoff(true));
        appActions.setVisibility(View.GONE);
        toolbar(tools);
        LinearLayout first=row(sessionHub);
        hubQuality=menuTile(first,"画质",Symbol.Kind.IMAGE,()->selectSessionPage("quality"));
        hubLayout=menuTile(first,"布局",Symbol.Kind.FIT,()->selectSessionPage("layout"));
        hubSound=menuTile(first,"声音",Symbol.Kind.SOUND,()->selectSessionPage("audio"));
        LinearLayout second=row(sessionHub);
        hubClipboard=menuTile(second,"剪贴板",Symbol.Kind.CLIP,()->{expandRail();clipboard();});
        hubInput=menuTile(second,"输入",Symbol.Kind.KEYBOARD,()->selectSessionPage("input"));
        menuTile(second,"操作与隐私",Symbol.Kind.EYE,()->selectSessionPage("privacy"));
        LinearLayout third=row(sessionHub);
        hubDiagnostic=menuTile(third,"性能与连接",Symbol.Kind.ROUTE,()->selectSessionPage("diagnostic"));
        menuTile(third,"刷新",Symbol.Kind.REFRESH,()->command(session,"\"Refresh\""));
        hubRotate=menuTile(third,"旋转",Symbol.Kind.ROTATE,()->{
            foldRail();applyDirection(landscape()?SessionOrientationPolicy.Direction.PORTRAIT:SessionOrientationPolicy.Direction.LANDSCAPE);
        });
        LinearLayout fourth=row(sessionHub);
        hubDisplay=menuTile(fourth,"远端显示器",Symbol.Kind.DISPLAY,()->selectSessionPage("display"));
        menuTile(fourth,"工具栏",Symbol.Kind.MORE,()->selectSessionPage("toolbar"));
        LinearLayout customize=newSessionPage("toolbar");
        pinTiles=menuChoices(customize,"常驻工具",PIN_TITLES,2,toolbarPin(),n->{prefs.edit().putInt("sessionToolbarPin",n).apply();updateToolbarPin();});
        sessionRow(customize,"恢复默认工具栏",Symbol.Kind.REFRESH,()->{prefs.edit().putInt("sessionToolbarPin",0).apply();updateToolbarPin();});

        // Display has a first-level toolbar button; the fallback tile is
        // reserved for narrow/capability-dependent variants.
        updateToolbarPin();
        selectSessionPage("more");
    }

    private LinearLayout newSessionPage(String key){
        LinearLayout pane=column();tools.addView(pane,new LinearLayout.LayoutParams(-1,-2));sessionPages.put(key,pane);
        return pane;
    }
    private LinearLayout sessionPane(String key){
        LinearLayout pane=sessionPages.get(key);return pane!=null?pane:newSessionPage(key);
    }
    private View menuTile(LinearLayout row,String text,Symbol.Kind symbol,Runnable action){
        LinearLayout tile=column();
        LinearLayout.LayoutParams params=new LinearLayout.LayoutParams(0,dp(78),1);
        params.setMargins(dp(3),dp(4),dp(3),dp(4));row.addView(tile,params);
        tile.setGravity(Gravity.CENTER);tile.setBackground(shape(TILE,12));tile.setClickable(true);tile.setFocusable(true);
        android.widget.ImageView glyph=new android.widget.ImageView(this);
        glyph.setImageDrawable(new Symbol(symbol,dp(24)));glyph.setColorFilter(0xffbad3ef);
        tile.addView(glyph,new LinearLayout.LayoutParams(dp(24),dp(24)));
        TextView title=label(tile,text,12,Color.WHITE);title.setGravity(Gravity.CENTER);title.setPadding(0,dp(5),0,0);
        tile.setContentDescription(text);tile.setOnClickListener(v->action.run());hubTiles.add(tile);
        return tile;
    }
    private void showSessionPanel(String page){
        releaseHardwareKeys();pad.release();rail.setVisibility(View.GONE);handle.setVisibility(View.GONE);
        selectSessionPage(page);menuBackdrop.setVisibility(View.VISIBLE);panel.setVisibility(View.VISIBLE);
        positionSessionPanel(stage.getWidth(),stage.getHeight());
        sessionTimer.removeCallbacks(refreshStats);refreshStats.run();
    }
    private void selectSessionPage(String page){
        if(!"display".equals(page)){expandedScreen=-1;screenModePanel=null;screenModeArrow=null;screenBadges.clear();displayRowsKey="";++screenModeRequest;}
        if("quality".equals(page) && sessionBitrate!=null){draftQuality=quality;draftResolution=resolution;draftGPU=nativeGPUChoice(peer);sessionBitrate.localRate=bitrateLimit(peer);sessionBitrate.refresh();selectSegment(qualityTiles,draftQuality,true);selectSegment(resolutionTiles,draftResolution,true);updatePerformanceHUD();}
        sessionPage=page;
        if("display".equals(page))refreshDisplayRows();
        sessionPages.forEach((key,pane)->pane.setVisibility(key.equals(page)?View.VISIBLE:View.GONE));
        String title="更多";
        switch(page){case "quality":title="传输画质";break;case "layout":title="画面布局";break;case "display":title="远端显示器";break;case "audio":title="声音";break;case "input":title="输入与快捷键";break;case "privacy":title="操作与隐私";break;case "diagnostic":title="性能与连接";break;case "toolbar":title="自定义工具栏";break;}

        sessionPanelTitle.setText(title);sessionPanelBack.setVisibility("more".equals(page)?View.GONE:View.VISIBLE);
        if(sessionScroll!=null)sessionScroll.scrollTo(0,0);
        if(stage!=null)positionSessionPanel(stage.getWidth(),stage.getHeight());
    }
    private Button[] menuChoices(LinearLayout pane,String title,String[] labels,int perRow,int selected,java.util.function.IntConsumer change){
        label(pane,title,14,0xffdce7f5);
        Button[] result=new Button[labels.length];
        for(int first=0;first<labels.length;first+=perRow){
            final int base=first;
            String[] part=java.util.Arrays.copyOfRange(labels,first,Math.min(labels.length,first+perRow));
            Button[] current=segments(pane,part,selected>=first && selected<first+part.length?selected-first:-1,true,i->{
                change.accept(base+i);selectSegment(result,base+i,true);
            });
            System.arraycopy(current,0,result,first,current.length);
        }
        selectSegment(result,selected,true);return result;
    }

    private void pickSessionDisplay() {showSessionPanel("display");}
    private void refreshDisplayRows(){
        if(displayRows==null)return;
        String key=singleApp?"single":screens.toString()+"|"+screenModeCapability+"|"+ownerDesktop+"|"+viewOnly;
        if(key.equals(displayRowsKey)){refreshScreenBadges();return;}
        displayRowsKey=key;displayRows.removeAllViews();
        expandedScreen=-1;screenModePanel=null;screenModeArrow=null;screenBadges.clear();++screenModeRequest;
        if(singleApp)return;
        if(screens.length()==0){label(displayRows,"正在获取显示器…",14,0xffb8c7dd);return;}
        final long active=session;
        for(int i=0;i<screens.length();i++){
            JSONArray item=screens.optJSONArray(i);if(item==null)continue;
            long id=item.optLong(0,-1);if(id<0)continue;
            LinearLayout row=row(displayRows);
            Button displayButton=new Button(this);displayButton.setText(item.optString(1));displayButton.setTextColor(Color.WHITE);displayButton.setTextSize(14);displayButton.setAllCaps(false);
            displayButton.setGravity(Gravity.CENTER_VERTICAL|Gravity.START);displayButton.setPadding(dp(10),0,dp(7),0);style(displayButton,TILE,10);
            displayButton.setCompoundDrawablePadding(dp(6));displayButton.setCompoundDrawables(new Symbol(Symbol.Kind.DISPLAY,dp(18)),null,null,null);
            row.addView(displayButton,new LinearLayout.LayoutParams(0,dp(44),1));
            displayButton.setOnClickListener(v->{
                if(active!=session)return;
                if(id==confirmedScreen)return;
                pad.release();resetZoom();
                if(command(session,"{\"Screen\":"+id+"}")) {requestedScreen=id;refreshScreenBadges();}
                else toast("切屏请求未送出");
            });
            TextView badge=new TextView(this);badge.setTextColor(Color.WHITE);badge.setTextSize(12);
            badge.setGravity(Gravity.CENTER);row.addView(badge,new LinearLayout.LayoutParams(dp(52),dp(44)));
            screenBadges.put(id,badge);refreshScreenBadges();
            LinearLayout details=column();
            details.setBackground(shape(0xff29364a,12));
            details.setPadding(dp(12),dp(4),dp(12),dp(8));
            if(screenModeCapability && ownerDesktop && !viewOnly && !singleApp){
                Button arrow=new Button(this);
                arrow.setText("›");arrow.setAllCaps(false);arrow.setTextSize(22);
                arrow.setTextColor(Color.WHITE);arrow.setPadding(0,0,0,0);
                arrow.setMinWidth(0);arrow.setMinimumWidth(0);arrow.setMinHeight(0);arrow.setMinimumHeight(0);
                arrow.setStateListAnimator(null);style(arrow,0xff3b4a61,10);
                arrow.setContentDescription("展开 "+item.optString(1)+" 设置");
                row.addView(arrow,new LinearLayout.LayoutParams(dp(44),dp(44)));
                arrow.setOnClickListener(v->{
                    if(active!=session)return;
                    if(expandedScreen==id){
                        details.setVisibility(View.GONE);arrow.setText("›");
                        expandedScreen=-1;screenModePanel=null;screenModeArrow=null;++screenModeRequest;return;
                    }
                    if(screenModePanel!=null)screenModePanel.setVisibility(View.GONE);
                    if(screenModeArrow!=null)screenModeArrow.setText("›");
                    expandedScreen=id;screenModePanel=details;screenModeArrow=arrow;
                    arrow.setText("⌄");details.setVisibility(View.VISIBLE);
                    requestScreenModes(id);
                });
            }
            LinearLayout.LayoutParams params=new LinearLayout.LayoutParams(-1,-2);
            params.bottomMargin=dp(6);displayRows.addView(details,params);details.setVisibility(View.GONE);
        }
    }

    private void refreshScreenBadges() {
        screenBadges.forEach((id,badge)->{
            badge.setText(id==confirmedScreen?"✓":id==requestedScreen?"已请求":"");
            badge.setContentDescription(id==confirmedScreen?"当前显示器":id==requestedScreen?"已请求切屏":"");
        });
    }

    private Button screenModeButton(LinearLayout panel,String text,Runnable action,boolean primary){
        Button b=lightButton(panel,text,action);
        b.setTextSize(14);b.setTextColor(Color.WHITE);
        b.setMinHeight(dp(44));b.setMinimumHeight(dp(44));
        style(b,primary?ACTIVE:0xff3b4a61,10);
        return b;
    }

    private void disableScreenModeTree(View view){
        view.setEnabled(false);
        if(view instanceof ViewGroup){
            ViewGroup group=(ViewGroup)view;
            for(int i=0;i<group.getChildCount();i++)disableScreenModeTree(group.getChildAt(i));
        }
    }
    private void screenModeWaiting(String text){
        if(screenModePanel==null)return;
        final LinearLayout waitingPanel=screenModePanel;
        for(int i=0;i<waitingPanel.getChildCount();i++)disableScreenModeTree(waitingPanel.getChildAt(i));
        final TextView progress=label(waitingPanel,text,14,0xffb8c7dd);
        final int request=++screenModeRequest;
        final long active=session;
        screenModePanel.postDelayed(()->{
            if(active==session && request==screenModeRequest && screenModePanel!=null && expandedScreen>=0){
                progress.setText("显示器查询超时，请重试");
                final Button[] retry={null};
                retry[0]=screenModeButton(waitingPanel,"重新查询",()->{
                    waitingPanel.removeView(progress);
                    waitingPanel.removeView(retry[0]);
                    requestScreenModes(expandedScreen);
                },false);
            }
        },6000);
    }
    private void requestScreenModes(long id){
        if(!screenModeCapability || screenModePanel==null || id<0)return;
        if(command(session,"{\"DisplayOptions\":"+id+"}"))screenModeWaiting("正在读取显示器模式…");
        else toast("显示器查询未送出");
    }
    private void applyScreenMode(long id,String target){
        if(id!=expandedScreen || !ownerDesktop || viewOnly || singleApp)return;
        pad.release();resetZoom();
        if(command(session,"{\"SetDisplayMode\":{\"index\":"+id+",\"target\":"+target+"}}")){
            manualDisplayIDs.add(id);requestedScreen=id;refreshScreenBadges();
            if(manualDisplayHint!=null)manualDisplayHint.setVisibility(View.VISIBLE);
            screenModeWaiting("正在应用显示设置…");
        }else toast("显示设置请求未送出");
    }
    private void showScreenModes(JSONObject info){
        long id=info.optLong("index",-1);
        if(screenModePanel==null || panel==null || panel.getVisibility()!=View.VISIBLE || !"display".equals(sessionPage) || id!=expandedScreen)return;
        ++screenModeRequest;
        LinearLayout panel=screenModePanel;panel.removeAllViews();
        JSONArray current=info.optJSONArray("current"), modes=info.optJSONArray("modes");
        if(current!=null && current.length()==3)label(panel,"当前 "+current.optInt(0)+"×"+current.optInt(1)+" · "+current.optInt(2)+"%",13,0xffb8c7dd);
        JSONArray original=info.optJSONArray("initial");
        if(original!=null && original.length()==3)label(panel,"会话前 "+original.optInt(0)+"×"+original.optInt(1)+" · "+original.optInt(2)+"%",13,0xffb8c7dd);
        String msg=info.optString("message","");
        if(!msg.isEmpty() && !"null".equals(msg))label(panel,msg,13,0xffb8c7dd);
        java.util.LinkedHashMap<String,java.util.ArrayList<Integer>> byResolution=new java.util.LinkedHashMap<>();
        if(modes!=null)for(int i=0;i<modes.length();i++){
            JSONArray m=modes.optJSONArray(i);if(m==null || m.length()!=3)continue;
            int w=m.optInt(0),h=m.optInt(1),pct=m.optInt(2);
            if(w<320||h<240||pct<1)continue;
            java.util.ArrayList<Integer> scales=byResolution.computeIfAbsent(w+"×"+h,k->new java.util.ArrayList<>());
            if(!scales.contains(pct))scales.add(pct);
        }
        if(byResolution.isEmpty()){screenModeButton(panel,"重新查询",()->requestScreenModes(id),false);return;}
        String[] sizes=byResolution.keySet().toArray(new String[0]);
        Spinner resolution=new Spinner(this), scale=new Spinner(this);
        resolution.setContentDescription("显示器分辨率");scale.setContentDescription("显示器缩放");
        LinearLayout resolutionRow=row(panel);
        TextView resolutionLabel=label(resolutionRow,"分辨率",14,0xffb8c7dd);
        resolutionLabel.setLayoutParams(new LinearLayout.LayoutParams(dp(80),-2));
        resolutionRow.addView(resolution,new LinearLayout.LayoutParams(0,dp(44),1));
        LinearLayout scaleRow=row(panel);
        TextView scaleLabel=label(scaleRow,"缩放比例",14,0xffb8c7dd);
        scaleLabel.setLayoutParams(new LinearLayout.LayoutParams(dp(80),-2));
        scaleRow.addView(scale,new LinearLayout.LayoutParams(0,dp(44),1));
        ArrayAdapter<String> ra=new ArrayAdapter<>(this,android.R.layout.simple_spinner_item,sizes);
        ra.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);resolution.setAdapter(ra);
        String actual=current==null?"":current.optInt(0)+"×"+current.optInt(1);
        int initial=java.util.Arrays.asList(sizes).indexOf(actual);
        int currentScale=current==null?100:current.optInt(2,100);
        java.util.function.IntConsumer setScales=n->{
            if(n<0||n>=sizes.length)return;
            java.util.ArrayList<Integer> values=byResolution.get(sizes[n]);
            String[] labels=new String[values.size()];
            int closest=0;for(int j=0;j<values.size();j++){labels[j]=values.get(j)+"%";if(Math.abs(values.get(j)-currentScale)<Math.abs(values.get(closest)-currentScale))closest=j;}
            ArrayAdapter<String> adapter=new ArrayAdapter<>(this,android.R.layout.simple_spinner_item,labels);
            adapter.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item);scale.setAdapter(adapter);scale.setSelection(closest);
        };
        resolution.setSelection(Math.max(0,initial));setScales.accept(Math.max(0,initial));
        resolution.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener(){
            public void onItemSelected(AdapterView<?> p,View v,int n,long unused){setScales.accept(n);}
            public void onNothingSelected(AdapterView<?> p){}
        });
        LinearLayout actions=row(panel);
        screenModeButton(actions,"应用",()->{
            int n=resolution.getSelectedItemPosition(),k=scale.getSelectedItemPosition();
            if(n<0||n>=sizes.length||k<0||k>=byResolution.get(sizes[n]).size())return;
            String[] wh=sizes[n].split("×");
            applyScreenMode(id,"["+wh[0]+","+wh[1]+","+byResolution.get(sizes[n]).get(k)+"]");
        },true);
        screenModeButton(actions,"恢复会话前",()->applyScreenMode(id,"null"),false);
    }

    private void toolbar(LinearLayout bar) {
        LinearLayout layout=sessionPane("layout"),display=sessionPane("display"),picture=sessionPane("quality"),input=sessionPane("input"),privacy=sessionPane("privacy"),diagnostic=sessionPane("diagnostic");
        displayRows=column();display.addView(displayRows);
        sessionDisplays=sessionRow(displayRows,"正在获取显示器…",Symbol.Kind.DISPLAY,()->refreshDisplayRows());
        sessionDisplays.setEnabled(false);
        displayRowsKey="";
        appReading=new Button(this);appReading.setVisibility(View.GONE); // retired legacy control
        layoutOptions=segments(layout,new String[]{"1:1","适应屏幕"},1,true,this::selectLocalLayout);
        cursorModeGroup=column();input.addView(cursorModeGroup,-1,-2);
        label(cursorModeGroup,"鼠标指针",13,0xffb8c7dd);
        cursorModeOptions=segments(cursorModeGroup,new String[]{"智能","原始"},0,true,n->{
            if(peer==null)return;
            prefs.edit().putBoolean("rawCursor"+peer,n==1).apply();
            applyVideoMode();updateControls();
        });
        cursorModeGroup.setVisibility(View.GONE);
        nextConnectionHint=label(picture,"此应用暂不支持实时调整，下次连接生效。",12,0xffb8c7dd);
        nextConnectionHint.setVisibility(View.GONE);
        sessionQuality=column();picture.addView(sessionQuality);
        qualityTiles=menuChoices(sessionQuality,"画质预设",new String[]{"流畅","标准","高清","高帧率","超清"},3,quality,n->{
            draftQuality=n;
        });
        sessionResolution=column();picture.addView(sessionResolution);
        resolutionTiles=menuChoices(sessionResolution,"传输分辨率",new String[]{"自动","768p","1080p","2K","4K"},3,resolution,n->{
            draftResolution=n;
        });
        sessionBitrate=new RateControl(true,()->peer,()->{});sessionBitrate.draftMode=true;sessionBitrate.localRate=bitrateLimit(peer);picture.addView(sessionBitrate);
        LinearLayout advancedPicture=column();advancedPicture.setVisibility(View.GONE);advancedPicturePanel=advancedPicture;
        advancedPictureToggle=sessionRow(picture,"高级编码与色彩  ›",Symbol.Kind.IMAGE,()->{
            boolean visible=advancedPicture.getVisibility()!=View.VISIBLE;
            advancedPicture.setVisibility(visible?View.VISIBLE:View.GONE);
            advancedPictureToggle.setText(visible?"高级编码与色彩  ⌄":"高级编码与色彩  ›");positionSessionPanel(stage.getWidth(),stage.getHeight());
        });picture.addView(advancedPicture);
        Switch matchSwitch=new Switch(this);matchSwitch.setText("匹配本机分辨率");matchSwitch.setTextColor(Color.WHITE);matchSwitch.setMinHeight(dp(44));display.addView(matchSwitch);sessionRemoteDisplay=matchSwitch;
        matchSwitch.setOnClickListener(v->{matchRemoteDisplay=matchSwitch.isChecked();prefs.edit().putBoolean("matchRemoteDisplay"+peer,matchRemoteDisplay).apply();applyVideoMode();updateControls();});
        manualDisplayHint=label(display,"本次手动显示模式优先，下次连接恢复匹配设置。",12,0xffb8c7dd);
        manualDisplayHint.setVisibility(View.GONE);
        sessionDensity=column();display.addView(sessionDensity);
        densityTiles=menuChoices(sessionDensity,"远端显示缩放",new String[]{"自动","100%","125%","150%","175%","200%","250%","300%"},4,displayDensityChoice(peer),n->{
            if(peer==null)return;
            prefs.edit().putInt("displayDensity"+peer,n).apply();
            if(!singleApp || appViewportUpdates) {
                activeDensityChoice=n;
                if(singleApp && appViewportLayoutReady)updateViewportMode.run();
                else if(!singleApp)applyVideoMode();
            }else toast("显示缩放将在下次连接生效");
            updateControls();
        });
        sessionColor=column();advancedPicture.addView(sessionColor);
        colorTiles=menuChoices(sessionColor,"色彩",COLORS,4,color,n->{color=n;prefs.edit().putInt("color"+peer,n).apply();sendColor();updateControls();});
        androidNavigation=column();
        privacy.addView(androidNavigation,new LinearLayout.LayoutParams(-1,-2));
        sessionHeading(androidNavigation,"安卓导航");
        LinearLayout nav=row(androidNavigation);
        tile(nav,"返回",Symbol.Kind.BACK,()->androidNav("back"));
        tile(nav,"主页",Symbol.Kind.HOME,()->androidNav("home"));
        tile(nav,"最近任务",Symbol.Kind.RECENTS,()->androidNav("recents"));
        androidNavigation.setVisibility(View.GONE);
        sessionInputActions=column();
        input.addView(sessionInputActions,new LinearLayout.LayoutParams(-1,-2));
        sessionHeading(sessionInputActions,"操作");
        systemShortcut=sessionRow(sessionInputActions,"发送 Ctrl+Alt+Del",Symbol.Kind.KEYBOARD,()->{
            if(singleApp || viewOnly || !androidPeer.desktop())return;
            if(mac)chord(18,91,27);
            else if(ownerDesktop && canInput())sendInput("\"CtrlAltDel\"");
            foldRail();
        });
        clipAction=sessionRow(sessionInputActions,"剪贴板",Symbol.Kind.CLIP,()->{expandRail();clipboard();});
        sessionDockFallback=sessionRow(sessionInputActions,"显示/隐藏 Dock",Symbol.Kind.DOCK,()->chord(18,91,68));
        sessionRotateFallback=sessionRow(layout,"旋转屏幕",Symbol.Kind.ROTATE,()->{
            foldRail();
            applyDirection(landscape()?SessionOrientationPolicy.Direction.PORTRAIT:SessionOrientationPolicy.Direction.LANDSCAPE);
        });
        sessionRotateFallback.setVisibility(View.GONE);
        sessionRow(sessionInputActions,"显示桌面",Symbol.Kind.DESKTOP,()->{
            if(mac) chord(122); else chord(91,68);
        });
        sessionRow(sessionInputActions,"所有窗口",Symbol.Kind.WINDOWS,()->{
            if(mac) chord(17,38); else chord(91,9);
        });
        securityActions=column();
        privacy.addView(securityActions,new LinearLayout.LayoutParams(-1,-2));
        sessionHeading(securityActions,"安全");
        privacyAction=protectionSwitch(securityActions,"隐私屏",true);
        lockAction=protectionSwitch(securityActions,"断开时锁屏",false);
        updatePrivacyActions();
        sessionHeading(diagnostic,"诊断");
        performanceHUDToggle=new android.widget.Switch(this);
        performanceHUDToggle.setText("性能浮窗");performanceHUDToggle.setTextColor(Color.WHITE);
        performanceHUDToggle.setMinHeight(dp(44));performanceHUDToggle.setPadding(dp(8),dp(4),dp(8),dp(4));
        diagnostic.addView(performanceHUDToggle,new LinearLayout.LayoutParams(-1,-2));
        performanceHUDToggle.setOnCheckedChangeListener((v,on)->{
            if(syncingPerformanceHUD || peer==null)return;
            prefs.edit().putBoolean("performanceHUD"+peer,on).apply();updatePerformanceHUD();
        });
        nativeGPUChoice=sessionRow(advancedPicture,"Windows GPU 编码 · "+NATIVE_GPU_CHOICES[nativeGPUChoice(peer)],Symbol.Kind.CHIP,()->{
            if(peer==null || !windowsHost || singleApp)return;
            final String target=peer;
            dialog=new android.app.AlertDialog.Builder(this)
                .setTitle("Windows GPU 编码")
                .setSingleChoiceItems(NATIVE_GPU_CHOICES,draftGPU,(d,n)->{
                    d.dismiss();
                    if(target.equals(peer)){draftGPU=n;updatePerformanceHUD();}
                }).setNegativeButton("取消",null).show();
        });
        nativeGPUChoice.setVisibility(windowsHost && androidPeer.desktop() && !singleApp ? View.VISIBLE:View.GONE);
        sessionRow(picture,"应用画质",Symbol.Kind.IMAGE,()->{
            if(peer==null)return;
            boolean changed=false;
            if(quality!=draftQuality){quality=draftQuality;prefs.edit().putInt("quality"+peer,quality).apply();changed=true;}
            if(resolution!=draftResolution){resolution=draftResolution;saveResolution(peer,resolution);changed=true;}
            if(bitrateLimit(peer)!=sessionBitrate.localRate){saveBitrate(peer,sessionBitrate.localRate);changed=true;}
            if(windowsHost && !singleApp && nativeGPUChoice(peer)!=draftGPU){prefs.edit().putInt("nativeGPUPolicy"+peer,draftGPU).apply();changed=true;}
            if(changed)applyVideoMode();
            updateControls();
        });
        statistics=label(diagnostic,"正在统计视频…",12,MUTED);
        refreshScreen=sessionRow(diagnostic,"刷新画面",Symbol.Kind.REFRESH,()->command(session,"\"Refresh\""));
        blackScreenHelp=sessionRow(diagnostic,"黑屏帮助",Symbol.Kind.HELP,()->dialog=new android.app.AlertDialog.Builder(this)
            .setTitle("已连接但画面全黑？")
            .setMessage("远端显示器可能已休眠。切换到「鼠标指针」，轻滑唤醒；也可以刷新画面或切换远端显示器。")
            .setPositiveButton("知道了",null).show());
    }

    private Switch protectionSwitch(LinearLayout group,String label,boolean privacy){
        Switch control=new Switch(this);control.setText(label);control.setTextColor(Color.WHITE);
        control.setMinHeight(dp(44));control.setPadding(dp(8),0,dp(8),0);
        group.addView(control,-1,-2);
        // Render checked state from the host acknowledgement, not a local guess.
        control.setOnClickListener(v->{requestPrivacySetting(privacy);updatePrivacyActions();});
        return control;
    }

    private void sendColor() { command(session,"{\"Color\":\""+COLOR_IDS[color]+"\"}"); }
    private void copy(String text) {
        getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText("GDesk",text));
    }
    void toast(String text) { Toast.makeText(this,text,Toast.LENGTH_SHORT).show(); }
    private void maybeOpenLockKeyboard() {
        if(lockPrompt.take(peer!=null && remoteLocked && ownerDesktop && !singleApp &&
                keyboard!=null && foreground && resumed && hasWindowFocus() &&
                ready && !blocked && !viewOnly && !parkingApp)) openKeyboard(2);
    }

    private boolean canInput() {
        if (!foreground || parkingApp) return false;
        if (viewOnly || !ready || blocked) {
            toast(viewOnly ? "仅观看模式下无法输入" : blocked ? "远端限制了输入" : "请等待画面恢复");
            return false;
        }
        return true;
    }
    boolean directTextAvailable() {
        return singleApp?appTextInput:desktopTextInput && !remoteLocked;
    }

    private long lastImeUnavailable;
    private boolean imeDeliveryReady() {
        return foreground && resumed && hasWindowFocus() && peer!=null && session!=0
                && !viewOnly && ready && !blocked && !paused && !parkingApp && directTextAvailable()
                && androidPeer.inputsAllowed() && (!singleApp || appFrameEpoch!=0);
    }
    // A temporarily blocked frame must never be reported as a successful IME
    // commit. Keep the local composition; let the user retry without replaying
    // text into a different window or after a session changes.
    boolean sendImeCommit(String value) {
        if(value.isEmpty())return true;
        if(!imeDeliveryReady()) {
            long now=android.os.SystemClock.elapsedRealtime();
            if(now-lastImeUnavailable>1500 || lastImeUnavailable==0){lastImeUnavailable=now;toast("暂时无法输入，请等待画面恢复后重试");}
            return false;
        }
        java.util.ArrayList<String> actions=new java.util.ArrayList<>();
        ImeCommit.deliver(value,text->actions.add(textAction(text)),key->{
            if(!androidPeer.android() || key==13 || key==8 || key==46){actions.add(keyAction(key,true));actions.add(keyAction(key,false));}
        });
        boolean accepted=queueInputActions(actions);
        if(!accepted)toast("输入暂未发送，连接繁忙，请重试");
        return accepted;
    }
    boolean sendDirectText(String text) {
        if(!imeDeliveryReady()) return false;
        if(text.isEmpty()) return false;
        if(text.length()>256 || text.codePoints().anyMatch(Character::isISOControl)) {
            toast("请输入 1 至 256 个字符，不含换行或控制字符");
            return false;
        }
        return queueInputActions(java.util.Collections.singletonList(textAction(text)));
    }

    boolean sendText(String text, boolean paste) {
        if (!canInput()) return false;
        if (singleApp || androidPeer.android()) return sendDirectText(text);
        if (text.isEmpty() || text.length()>100000) {toast("请发送 1 至 10 万字符的文本"); return false;}
        command(session,"{\"Clipboard\":"+JSONObject.quote(text)+"}");
        if (paste) chord(mac ? 91 : 17,86);
        return true;
    }
    private boolean clipboardEnabled() {
        return androidPeer.desktop() && !singleApp && desktopApp==null && peer!=null && connectionToggle(peer,"syncClipboard",true);
    }

    private long clipboardStamp() {
        ClipDescription d=getSystemService(ClipboardManager.class).getPrimaryClipDescription();
        return d==null?0:d.getTimestamp();
    }

    private void clearStagedClipboard() {
        java.util.List<java.io.File> files=stagedClipboard.getAndSet(null);
        if(files!=null) CLIPS.execute(()->{for(java.io.File f:files) f.delete();});
    }

    private void cancelClipboard() {
        pasteIntent.cancel();
        waitingCopy=false;
        if (!mediaBusy) return;
        mediaDiscard=true;
        if (mediaBulk && !mediaPreparing) command(session,"clip-cancel");
        updateClipAction();
    }

    private void updateClipAction() {
        if (clipAction==null) return;
        clipAction.setText(!mediaBusy?"剪贴板":mediaDiscard?"正在结束传输…":
                mediaPreparing?"正在准备文件…":String.format(java.util.Locale.ROOT,
                        "剪贴板传输 · %.1f MiB",clipBytes/(1024.0*1024.0)));
    }

    private void finishClipboard(long id,String result,ClipData value) {
        if (id!=session || !mediaBusy) return;
        pasteIntent.cancel();
        boolean valid=foreground && hasWindowFocus() && !viewOnly && !mediaDiscard && clipboardEnabled();
        mediaBusy=mediaPreparing=mediaDiscard=false;
        clearStagedClipboard();
        updateClipAction();
        if (!valid) return;
        if (value==null) {if(result!=null) toast(result);return;}
        if (clipboardStamp()!=clipFetchStamp) {toast("手机剪贴板已改变，没有覆盖");return;}
        try {
            getSystemService(ClipboardManager.class).setPrimaryClip(value);
            toast("已写入手机剪贴板");
        } catch(Exception ex) {toast("剪贴板写入失败");}
    }

    private void beginClipboard(boolean prepare) {
        pasteIntent.cancel();
        clipBytes=0;
        mediaDiscard=false;
        mediaPreparing=prepare;
        mediaBusy=true;
        updateClipAction();
    }

    private void clipboard() {
        if (mediaBusy) {
            if (!mediaDiscard) choose("剪贴板传输",new String[]{mediaBulk?"取消传输":"忽略本次结果"},n->cancelClipboard());
            return;
        }
        if (!canInput()) return;
        if (!clipboardEnabled()) {
            choose("剪贴板",new String[]{"开启同步剪贴板"},n->prefs.edit().putBoolean("syncClipboard"+peer,true).apply());
            return;
        }
        long id=session;
        String[] actions=mediaBulk?new String[]{"粘贴到电脑","复制电脑剪贴板到手机","输入文字并粘贴",
                "关闭同步剪贴板","按原文件粘贴到电脑","只发送，不粘贴"}:
                new String[]{mediaEnabled?"发送到电脑剪贴板":"发送手机文本","复制电脑剪贴板到手机","输入文字并粘贴","关闭同步剪贴板"};
        choose("剪贴板",actions,i->
                sessionTimer.postDelayed(()->{if(id==session) clipboardChoice(id,i);},120));
    }

    private void clipboardChoice(long id,int choice) {
        if(mediaBusy || !canInput()) return;
        if(choice==3) {
            prefs.edit().putBoolean("syncClipboard"+peer,false).apply();
            cancelClipboard();
            return;
        }
        if(choice==2){openKeyboard(0);return;}
        if(!hasWindowFocus()){toast("请在前台操作剪贴板");return;}
        if(choice==1){
            clipFetchStamp=clipboardStamp();
            if(mediaEnabled){
                beginClipboard(false);
                if(mediaBulk){
                    byte[] root=ClipFiles.bulkRoot(this).getAbsolutePath().getBytes(java.nio.charset.StandardCharsets.UTF_8);
                    if(!queueClipboardBulk(id,0,root))finishClipboard(id,"剪贴板暂不可用",null);
                }else command(id,"clip-fetch");
            }else{
                waitingCopy=true;
                command(id,"\"Copy\"");
                pad.postDelayed(()->{
                    if(session==id && waitingCopy){waitingCopy=false;toast("未收到远端文本");}
                },5000);
            }
            return;
        }
        ClipData data=getSystemService(ClipboardManager.class).getPrimaryClip();
        if(data==null || data.getItemCount()==0){toast("手机剪贴板为空");return;}
        CharSequence text=data.getItemAt(0).getText();
        android.net.Uri uri=data.getItemAt(0).getUri();
        boolean paste=mediaBulk && (choice==0 || choice==4);
        if(!mediaEnabled || uri==null){
            if(choice==4){toast("请先复制图片或文件");return;}
            if(text==null){toast("没有可发送的文本");return;}
            if(paste) {
                byte[] utf8=text.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8);
                if(utf8.length==0 || utf8.length>256*1024){toast("文本须为 1 至 256 KiB");return;}
                beginClipboard(false);
                pasteIntent.arm(id,clipboardStamp());
                if(!queueClipboardBulk(id,1,utf8))finishClipboard(id,"剪贴板暂不可用",null);
            } else sendText(text.toString(),false);
            return;
        }
        if(!"content".equals(uri.getScheme())){toast("不支持此文件来源");return;}
        boolean bulk=mediaBulk;
        if(!bulk && data.getItemCount()!=1){toast("对方版本仅支持一次发送一个文件");return;}
        beginClipboard(true);
        if(paste) pasteIntent.arm(id,clipboardStamp());
        CLIPS.execute(()->{
            java.util.List<java.io.File> files=new java.util.ArrayList<>();
            try {
                boolean image=choice!=4 && data.getItemCount()==1 && ClipFiles.image(this,uri);
                byte[] payload=bulk && !image?ClipFiles.stageBulk(this,data,files,
                        ()->id!=session || mediaDiscard):ClipFiles.read(this,uri,image);
                runOnUiThread(()->{
                    if(id!=session || mediaDiscard || !mediaBusy){
                        CLIPS.execute(()->{for(java.io.File f:files) f.delete();});
                        finishClipboard(id,null,null);
                        return;
                    }
                    stagedClipboard.set(files);
                    mediaPreparing=false;
                    boolean queued=bulk?queueClipboardBulk(id,image?2:32,payload):sendMedia(id,image?2:32,payload);
                    if(!queued)finishClipboard(id,"剪贴板暂不可用",null);
                    else updateClipAction();
                });
            }catch(Exception ignored){
                for(java.io.File f:files) f.delete();
                runOnUiThread(()->finishClipboard(id,bulk?"发送失败：检查文件权限、大小或剩余空间":
                        "发送失败：旧版对端的上限为 8 MiB",null));
            }
        });
    }
    private String scopeInput(String event) {
        if(singleApp && appFrameEpoch!=0)
            return "{\"AppScoped\":{\"epoch\":"+Long.toUnsignedString(appFrameEpoch)+",\"action\":"+event+"}}";
        return event;
    }
    private String textAction(String text){return "{"+JSONObject.quote(androidPeer.android()?"AndroidText":"AppText")+":"+JSONObject.quote(text)+"}";}
    private String keyAction(int key,boolean down){return "{\"Key\":["+key+","+down+"]}";}
    private boolean queueInputActions(java.util.List<String> events){
        if(events.isEmpty())return true;
        if(!androidPeer.inputsAllowed()||session==0||(singleApp&&appFrameEpoch==0))return false;
        JSONArray batch=new JSONArray();for(String event:events)batch.put(scopeInput(event));
        return queueInput(session,batch.toString());
    }
    private boolean sendInput(String event) {
        return androidPeer.inputsAllowed() && command(session,scopeInput(event));
    }
    boolean chord(int... keys) {
        pasteIntent.cancel();
        if (!canInput()) return false;
        if(androidPeer.android() && (keys.length!=1 || (keys[0]!=8 && keys[0]!=46 && keys[0]!=13))) return false;
        java.util.ArrayList<String> actions=new java.util.ArrayList<>();
        for (int k:keys) actions.add(keyAction(k,true));
        for (int i=keys.length-1;i>=0;i--) actions.add(keyAction(keys[i],false));
        return queueInputActions(actions);
    }
    boolean repeatKey(int key) {
        if(!androidPeer.desktop()) return false;
        if(!foreground || !resumed || !hasWindowFocus() || peer==null || !ready || viewOnly || blocked || paused)
            return false;
        return command(session,"repeat-key "+System.currentTimeMillis()+" "+key+" "+Long.toUnsignedString(singleApp?appFrameEpoch:0));
    }
    private void sendHardwareKey(int key,boolean down) {
        if(down) pasteIntent.cancel();
        if(session!=0 && peer!=null && !sendInput(keyAction(key,down)) && !down)sendInput("\"Release\"");
    }

    private void releaseHardwareKeys() {
        // Key-up must still be attempted when a frame is blocked or focus is gone.
        hardwareKeys.release(this::sendHardwareKey);
    }

    @Override public boolean dispatchKeyEvent(KeyEvent event) {
        InputDevice device=event.getDevice();
        if(!keyboardPassthrough || device==null || device.isVirtual()
                || event.getDeviceId()<0 || (event.getFlags()&KeyEvent.FLAG_SOFT_KEYBOARD)!=0
                || !event.isFromSource(InputDevice.SOURCE_KEYBOARD)) return super.dispatchKeyEvent(event);
        if(!resumed || !foreground || !hasWindowFocus() || remote==null || !remote.isShown()
                || panel.isShown()) return super.dispatchKeyEvent(event);
        int code=event.getKeyCode();
        int key=HardwareKeys.virtualKey(code,mac);
        if(key==0) return super.dispatchKeyEvent(event);
        if(peer==null || !ready || viewOnly || blocked || paused || parkingApp) {
            releaseHardwareKeys();
            return true;
        }
        if(event.getAction()==KeyEvent.ACTION_DOWN || event.getAction()==KeyEvent.ACTION_UP)
            hardwareKeys.event(event.getDeviceId(),code,key,event.getAction()==KeyEvent.ACTION_DOWN,
                    event.getRepeatCount(),this::sendHardwareKey);
        return true;
    }

    private void keyboardTap() {
        if(viewOnly || !resumed || !foreground) return;
        if(androidPeer.android()) { if(keyboard.isShown()) keyboard.close(); else openKeyboard(3); return; }
        if(keyboardPassthrough || keyboard.isShown()) { keyboard(); return; }
        int page=savedKeyboardType(peer);
        if(page<0 || page>4) page=1;
        openKeyboard(page);
    }

    private void keyboard() {
        if(viewOnly) return;
        if(androidPeer.android()) { keyboardTap(); return; }
        pad.release();
        boolean shown=keyboard.isShown();
        boolean canText=directTextAvailable();
        boolean floating=savedFloatingKeyboard();
        int active=keyboardPassthrough?4:shown?keyboard.type():-1;
        PopupMenu menu=new PopupMenu(this,sessionKeyboard,railLeft?Gravity.START:Gravity.END);
        if(canText) menu.getMenu().add(1,13,0,"手机输入法");
        menu.getMenu().add(1,14,1,"外接键盘直通");
        menu.getMenu().add(1,11,2,"快捷键");
        menu.getMenu().add(1,12,3,"电脑键盘");
        if(!singleApp) menu.getMenu().add(1,10,4,"剪贴板粘贴");
        menu.getMenu().setGroupCheckable(1,true,true);
        if(active>=0 && menu.getMenu().findItem(10+active)!=null)
            menu.getMenu().findItem(10+active).setChecked(true);
        menu.getMenu().add(2,20,3,"悬浮 GDesk 键盘").setCheckable(true).setChecked(floating);
        if(shown || keyboardPassthrough) menu.getMenu().add(2,21,6,keyboardPassthrough?"关闭键盘直通":"收起键盘");
        if(keyboard.imeRecoveryFailed()) menu.getMenu().add(2,22,7,"切换系统输入法");
        menu.setOnMenuItemClickListener(item->{
            int id=item.getItemId();
            if(id==22) { getSystemService(android.view.inputmethod.InputMethodManager.class).showInputMethodPicker(); return true; }
            if(id==21) { releaseHardwareKeys(); keyboardPassthrough=false; keyboard.close(); return true; }
            if(id==20) {
                prefs.edit().putBoolean(peer==null?CONNECTION_DEFAULTS+"floatingKeyboard":"floatingKeyboard"+peer,!floating).apply();
                if(shown && !keyboard.phoneIme()) placeKeyboard(!floating);
                return true;
            }
            // Apply after the popup leaves the window so the phone IME can focus.
            prefs.edit().putInt(peer==null?CONNECTION_DEFAULTS+"sessionKeyboardType":"sessionKeyboardType"+peer,id-10).apply();
            stage.post(()->openKeyboard(id-10));
            return true;
        });
        menu.show();
    }

    void attachDirectEditor(DirectInput editor) {
        if(editor.getParent()==stage)return;
        if(editor.getParent() instanceof ViewGroup)((ViewGroup)editor.getParent()).removeView(editor);
        // Real editor geometry, behind video/pointer, outside the keyboard
        // deck's measured height. The editor never consumes remote space.
        FrameLayout.LayoutParams lp=new FrameLayout.LayoutParams(dp(160),dp(48),Gravity.TOP|Gravity.LEFT);
        stage.addView(editor,0,lp);
    }

    void closePhoneKeyboard() { if(keyboard!=null && keyboard.phoneIme()) keyboard.close(); }

    private boolean savedFloatingKeyboard(){
        return savedFloatingKeyboard(peer);
    }

    private void placeKeyboard(boolean floating) {
        if(keyboard.floating()==floating) return;
        ((ViewGroup)keyboard.getParent()).removeView(keyboard);
        keyboard.setFloating(floating);
        if(floating) {
            FrameLayout.LayoutParams lp=new FrameLayout.LayoutParams(-1,-2,Gravity.BOTTOM|Gravity.CENTER_HORIZONTAL);
            lp.setMargins(dp(8),0,dp(8),dp(8));
            // Above the video and pointer surface, behind the session toolbar.
            stage.addView(keyboard,stage.indexOfChild(rail),lp);
        } else remote.addView(keyboard,new LinearLayout.LayoutParams(-1,-2));
        stage.post(this::fit);
    }

    private void foldRail() {
        sessionTimer.removeCallbacks(hideRailWhenIdle);
        panel.setVisibility(View.GONE);
        if(menuBackdrop!=null)menuBackdrop.setVisibility(View.GONE);
        updatePerformanceHUD();
        rail.setVisibility(View.GONE);
        handle.setVisibility(View.VISIBLE);
        dockRail();
    }

    void switchKeyboardMode(int page) {
        prefs.edit().putInt(peer==null?CONNECTION_DEFAULTS+"sessionKeyboardType":"sessionKeyboardType"+peer, page).apply();
        stage.post(() -> openKeyboard(page));
    }

    private void openKeyboard(int page) {
        // Drafting locally is safe during viewport renegotiation. sendText
        // still requires an unblocked, decoded frame before it can send.
        boolean draft=singleApp && page==0 && appTextInput && !viewOnly && foreground
                && resumed && appOpened && !parkingApp;
        if (!draft && !canInput()) return;
        releaseHardwareKeys();
        pad.release();
        foldRail();
        if(remoteLocked && !singleApp && androidPeer.desktop()) page=2;
        if(androidPeer.android()) page=3;
        keyboardPassthrough=page==4;
        if(keyboardPassthrough) {
            keyboard.close();
            toast("外接键盘直通已开启");
            return;
        }
        if(page==3 && !directTextAvailable()) {
            toast("请更新远端 GDesk 以使用手机输入法");
            return;
        }
        if(singleApp && page==0) page=appTextInput?3:2;
        placeKeyboard(page!=0 && page!=3 && savedFloatingKeyboard());
        clearRemoteFocus();
        stage.removeCallbacks(focusPoll);
        keyboard.open(mac,page);
        if(keyboard.phoneIme())stage.post(focusPoll);
    }

    void keyboardClosed() {
        stage.removeCallbacks(focusPoll);
        clearRemoteFocus();
        keyboardPanY=Float.NaN;
        fit();
        foldRail();
        immersive();
    }

    private void immersive() {
        if (!remote.isShown()) return;
        if (android.os.Build.VERSION.SDK_INT>=30) {
            WindowInsetsController c=getWindow().getInsetsController();
            if(c!=null) {
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                c.hide(WindowInsets.Type.systemBars());
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_FULLSCREEN |
                View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY |
                View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN |
                View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
    }

    private void setRemoteInsets(boolean active) {
        if(remoteInsets==active)return;
        remoteInsets=active;
        if(android.os.Build.VERSION.SDK_INT>=30) {
            // Draw into the full window. Only our local viewport moves above
            // docked keyboards; Android must not also shrink the host viewport.
            getWindow().setDecorFitsSystemWindows(!active);
        }
        getWindow().setSoftInputMode(active ? WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING
                : WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        if(!active) {remote.setPadding(0,0,0,0);keyboardPanY=Float.NaN;clearRemoteFocus();stage.removeCallbacks(focusPoll);}
        ((View)remote.getParent()).requestApplyInsets();
    }

    // API 28/29 have no typed IME insets. Some OEMs update the visible frame
    // on IME animation without dispatching a fresh set of system insets.
    private final Rect legacyVisibleFrame=new Rect();
    private final int[] legacyRootOnScreen=new int[2];
    private void applyLegacyIme(View root,WindowInsets i) {
        root.getWindowVisibleDisplayFrame(legacyVisibleFrame);
        root.getLocationOnScreen(legacyRootOnScreen);
        int inset=Math.max(0,i.getSystemWindowInsetBottom()-i.getStableInsetBottom());
        int visibleGap=Math.max(0,legacyRootOnScreen[1]+root.getHeight()-legacyVisibleFrame.bottom);
        int covered=Math.max(inset,Math.max(0,visibleGap-i.getStableInsetBottom()));
        boolean visible=covered>dp(50);
        int bottom=visible?Math.max(0,Math.max(i.getSystemWindowInsetBottom(),visibleGap)-root.getPaddingBottom()):0;
        if(remote.getPaddingBottom()!=bottom) remote.setPadding(0,0,0,bottom);
        keyboard.systemImeVisibility(visible,covered);
    }

    // Some OEMs do not dispatch a useful typed IME inset with ADJUST_NOTHING.
    // A floating keyboard has zero edge occlusion; only a large bottom gap
    // while the phone editor is open counts as a docked keyboard.
    private void applyModernIme(View root,WindowInsets i) {
        android.graphics.Insets ime=i.getInsets(WindowInsets.Type.ime());
        boolean visible=i.isVisible(WindowInsets.Type.ime());
        int left=Math.max(0,ime.left-root.getPaddingLeft()),top=Math.max(0,ime.top-root.getPaddingTop());
        int right=Math.max(0,ime.right-root.getPaddingRight()),bottom=Math.max(0,ime.bottom-root.getPaddingBottom());
        if(bottom==0 && keyboard!=null && keyboard.isShown() && keyboard.phoneIme()) {
            root.getWindowVisibleDisplayFrame(legacyVisibleFrame);
            root.getLocationOnScreen(legacyRootOnScreen);
            int gap=Math.max(0,legacyRootOnScreen[1]+root.getHeight()-legacyVisibleFrame.bottom-root.getPaddingBottom());
            if(gap>dp(50)){bottom=gap;visible=true;}
        }
        if(remote.getPaddingLeft()!=left || remote.getPaddingTop()!=top || remote.getPaddingRight()!=right || remote.getPaddingBottom()!=bottom) {
            if(remote.getPaddingBottom()!=bottom) keyboardPanY=Float.NaN;
            remote.setPadding(left,top,right,bottom);
        }
        if(keyboard!=null)keyboard.systemImeVisibility(visible,Math.max(Math.max(ime.left,ime.right),Math.max(ime.top,Math.max(ime.bottom,bottom))));
    }

    private void anchorReading() {
        // In trackpad mode a tap clicks the pointer, even when it would
        // otherwise be outside the newly magnified viewport.
        boolean track=mac && !pad.pointer.direct && !viewOnly;
        centerX=track?pad.pointer.x:0;
        centerY=track?pad.pointer.y:0;
    }

    private void resetZoom() {
        manuallyZoomed=false;
        zoom=1;
        centerX=centerY=.5f;
        keyboardPanY=Float.NaN;focusPanX=focusPanY=Float.NaN;
        fit();
    }

    private final android.hardware.input.InputManager.InputDeviceListener keyboardDevices=
            new android.hardware.input.InputManager.InputDeviceListener() {
        @Override public void onInputDeviceAdded(int id) {}
        @Override public void onInputDeviceChanged(int id) { releaseHardwareKeys(); }
        @Override public void onInputDeviceRemoved(int id) { releaseHardwareKeys(); }
    };

    @Override public void onCreate(Bundle saved) {
        prefs = getSharedPreferences("identity", MODE_PRIVATE);
        applyThemeBeforeViews();
        super.onCreate(saved);
        getSystemService(android.hardware.input.InputManager.class).registerInputDeviceListener(
                keyboardDevices,new android.os.Handler(getMainLooper()));
        String stored = prefs.getString("seed", null);
        if (stored == null) {
            seed = new byte[32];
            new SecureRandom().nextBytes(seed);
            if (!prefs.edit().putString("seed", Base64.encodeToString(seed, Base64.NO_WRAP)).commit()) {
                throw new IllegalStateException("无法保存设备身份");
            }
        } else seed = Base64.decode(stored, Base64.NO_WRAP);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(BG);
        root.setOnApplyWindowInsetsListener((v, i) -> {
            if(remoteInsets) {
                DisplayCutout cut=i.getDisplayCutout();
                int left=cut==null?0:cut.getSafeInsetLeft(), top=cut==null?0:cut.getSafeInsetTop(),
                        right=cut==null?0:cut.getSafeInsetRight(), bottom=cut==null?0:cut.getSafeInsetBottom();
                v.setPadding(left,top,right,bottom);
                if(android.os.Build.VERSION.SDK_INT>=30) {
                    applyModernIme(v,i);
                    if(!i.isVisible(WindowInsets.Type.ime()) && i.isVisible(WindowInsets.Type.navigationBars())) v.post(this::immersive);
                } else {
                    applyLegacyIme(v,i);
                }
            } else {
                int bottom=i.getSystemWindowInsetBottom();
                if(android.os.Build.VERSION.SDK_INT>=30) bottom=Math.max(bottom,i.getInsets(WindowInsets.Type.ime()).bottom);
                v.setPadding(i.getSystemWindowInsetLeft(),i.getSystemWindowInsetTop(),i.getSystemWindowInsetRight(),bottom);
            }
            return i;
        });
        home = column();
        root.addView(home);
        scroll = new ScrollView(this);
        home.addView(scroll,new LinearLayout.LayoutParams(-1,0,1));
        LinearLayout list = column();
        scroll.addView(list);
        list.setPadding(dp(16), dp(9), dp(16), dp(10));
        buildHome(list);
        work=new Workbench(this,root);
        remote = column();
        remote.setVisibility(View.GONE);
        root.addView(remote);
        pad = new Pad();
        stage = new FrameLayout(this) {
            @Override protected void onMeasure(int widthSpec,int heightSpec) {
                // IME docking changes the stage in this very layout pass. A
                // posted fit leaves a too-large SurfaceView (and hit map) for
                // one or more frames; apply its bounds before measuring it.
                int w=View.MeasureSpec.getSize(widthSpec), h=View.MeasureSpec.getSize(heightSpec);
                if(w>0 && h>0 && video!=null && video.getParent()==this && keyboard!=null
                        && View.MeasureSpec.getMode(widthSpec)==View.MeasureSpec.EXACTLY
                        && View.MeasureSpec.getMode(heightSpec)==View.MeasureSpec.EXACTLY) {
                    fitVideo(w,h,true);
                }
                super.onMeasure(widthSpec,heightSpec);
            }
        };
        stage.setBackgroundColor(Color.BLACK);
        remote.addView(stage, new LinearLayout.LayoutParams(-1,0,1));
        video = new SurfaceView(this);
        if(android.os.Build.VERSION.SDK_INT>=34)
            video.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT);
        if (android.os.Build.VERSION.SDK_INT >= 34) {
            video.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT);
        }
        stage.addView(video);
        videoCurtain=new View(this);
        videoCurtain.setBackgroundColor(Color.BLACK);
        stage.addView(videoCurtain,new FrameLayout.LayoutParams(-1,-1));
        stage.addView(pad,new FrameLayout.LayoutParams(-1,-1));
        video.addOnLayoutChangeListener((v,l,t,r,b,ol,ot,or,ob)->{
            if(or>ol && (r-l!=or-ol || b-t!=ob-ot) && !pad.twoFingers) pad.release();
            pad.invalidate();
        });
        waiting=new TextView(this);
        waiting.setGravity(Gravity.CENTER);
        waiting.setTextColor(MUTED);
        waiting.setTextSize(15);
        stage.addView(waiting,new FrameLayout.LayoutParams(-1,-2,Gravity.CENTER));
        restoreFitHint=new TextView(this);
        restoreFitHint.setText("恢复默认屏幕比例");
        restoreFitHint.setTextColor(0xff65adff);
        restoreFitHint.setTextSize(13);
        restoreFitHint.setGravity(Gravity.CENTER);
        restoreFitHint.setPadding(dp(14),dp(9),dp(14),dp(9));
        restoreFitHint.setBackground(shape(0xe6202b3c,20));
        restoreFitHint.setElevation(dp(3));
        restoreFitHint.setVisibility(View.GONE);
        restoreFitHint.setOnClickListener(v->{pad.release();autoRead=false;portraitAutoCover=false;autoCoverApplied=false;resetZoom();});
        FrameLayout.LayoutParams resetParams=new FrameLayout.LayoutParams(-2,-2,Gravity.BOTTOM|Gravity.CENTER_HORIZONTAL);
        resetParams.bottomMargin=dp(14);
        stage.addView(restoreFitHint,resetParams);
        TextView cover=new TextView(this);
        cover.setText("正在打开远程应用…");
        cover.setTextColor(Color.WHITE);
        cover.setGravity(Gravity.CENTER);
        cover.setBackgroundColor(Color.BLACK);
        cover.setClickable(true);
        cover.setVisibility(View.GONE);
        unlockCover=cover;
        stage.addView(cover,new FrameLayout.LayoutParams(-1,-1));
        performanceHUD=new TextView(this);
        performanceHUD.setTextSize(10);performanceHUD.setTextColor(0xe6ffffff);
        performanceHUD.setTypeface(Typeface.MONOSPACE);performanceHUD.setIncludeFontPadding(false);
        performanceHUD.setPadding(dp(6),dp(3),dp(6),dp(3));performanceHUD.setGravity(Gravity.END);
        performanceHUD.setBackground(shape(0x99000000,6));performanceHUD.setVisibility(View.GONE);
        performanceHUD.setClickable(false);performanceHUD.setFocusable(false);
        FrameLayout.LayoutParams hudParams=new FrameLayout.LayoutParams(-2,-2,Gravity.BOTTOM|Gravity.END);
        hudParams.setMarginEnd(dp(8));hudParams.bottomMargin=dp(8);stage.addView(performanceHUD,hudParams);
        sessionMenu();
        keyboard=new RemoteKeyboard(this);
        remote.addView(keyboard,new LinearLayout.LayoutParams(-1,-2));
        root.getViewTreeObserver().addOnGlobalLayoutListener(()->{
            WindowInsets i=root.getRootWindowInsets();
            if(remoteInsets && i!=null) {
                if(android.os.Build.VERSION.SDK_INT>=30) applyModernIme(root,i);
                else applyLegacyIme(root,i);
            }
        });
        stage.addOnLayoutChangeListener((v,l,t,r,b,ol,ot,or,ob) -> {
            if(r-l!=or-ol || b-t!=ob-ot) {
                syncAppFrame();
                stage.post(this::fit);
                stage.post(this::requestDesktop);
                stage.removeCallbacks(updateViewportMode);
                stage.postDelayed(updateViewportMode, 250);
            }
        });
        video.getHolder().addCallback(new SurfaceHolder.Callback() {
            public void surfaceCreated(SurfaceHolder h) {
                surface = h.getSurface();
                if(surfaceNeedsRefresh) refreshSurfaceIfNeeded();
                else requestDesktop();
            }
            public void surfaceChanged(SurfaceHolder h, int f, int w, int y) {}
            public void surfaceDestroyed(SurfaceHolder h) {
                surface = null;
                closeDecoderAsync();
                // Surface recreation (background, rotation, system overlay) is
                // video rendering loss, not a deliberate disconnect.
                if (peer!=null && requested && !work.active()) {
                    surfaceNeedsRefresh=true;framePresented=hasFrame=ready=false;
                    pad.release();releaseHardwareKeys();
                    coverVideo();
                }
            }
        });
        setContentView(root);
        if(saved!=null)showTab(Math.max(0,Math.min(2,saved.getInt("appearanceTab",0))));
        showHome(true);
    }

    @Override protected void onSaveInstanceState(Bundle out){super.onSaveInstanceState(out);out.putInt("appearanceTab",tab);}

    private void fit() {
        int sw=stage.getWidth(), sh=stage.getHeight();
        if(sw<=0 || sh<=0) return;
        layoutSessionControls(sw,sh);
        positionSessionPanel(sw,sh);
        fitVideo(sw,sh,false);
        if(restoreFitHint!=null) {
            boolean show=manuallyZoomed && Math.abs(zoom-defaultTouchZoom())>.005f;
            if(!show)manuallyZoomed=false;
            restoreFitHint.setVisibility(show?View.VISIBLE:View.GONE);
        }
        pad.invalidate();
    }

    private void positionSessionPanel(int sw,int sh) {
        if(sw<=0 || sh<=0 || panel==null)return;
        boolean narrow=sw<dp(480) && sh>sw;
        int panelWidth=narrow?Math.max(1,sw-dp(12)):Math.min(dp(348),Math.max(1,sw-dp(12)));
        int ideal=490;
        switch(sessionPage){case "more":ideal=390;break;case "audio":ideal=126;break;case "layout":ideal=150;break;case "display":ideal=500;break;case "privacy":ideal=390;break;case "diagnostic":ideal=310;break;}
        int panelHeight=Math.min(sh-dp(8),dp(ideal));
        panelHeight=Math.max(1,panelHeight);
        int gravity=Gravity.TOP|(narrow?Gravity.CENTER_HORIZONTAL:railLeft?Gravity.LEFT:Gravity.RIGHT);
        int side=narrow?0:dp(6);
        int top=narrow?Math.max(0,sh-panelHeight-dp(4)):Math.max(0,Math.min(sh-panelHeight,Math.round(handle.getY()+handle.getHeight()/2f-panelHeight/2f)));
        FrameLayout.LayoutParams menu=(FrameLayout.LayoutParams)panel.getLayoutParams();
        if(menu.width!=panelWidth || menu.height!=panelHeight || menu.gravity!=gravity || menu.leftMargin!=(railLeft?side:0) || menu.rightMargin!=(railLeft?0:side) || menu.topMargin!=top) {
            menu.width=panelWidth;
            menu.height=panelHeight;
            menu.gravity=gravity;
            menu.leftMargin=railLeft?side:0;
            menu.rightMargin=railLeft?0:side;
            menu.topMargin=top;
            panel.setLayoutParams(menu);
        }
    }

    // The stage is clipped above a docked keyboard. The video continues to
    // use its unobstructed canvas (including dock space) for uniform scaling.
    private int canvasHeight(int visible) {
        int dock=keyboard!=null && keyboard.isShown() && !keyboard.phoneIme() && !keyboard.floating()
                ?keyboard.getMeasuredHeight():0;
        return visible+remote.getPaddingBottom()+dock;
    }

    private float defaultTouchZoom() {
        return defaultTouchZoom(stage.getWidth(),canvasHeight(stage.getHeight()));
    }
    private float defaultTouchZoom(int sw,int sh){
        return pixelExact?GestureMotion.nativePixelZoom(width,height,displayWidth,displayHeight,sw,sh):1;
    }

    private void fitVideo(int sw,int sh,boolean measuring) {
        int canvas=canvasHeight(sh);
        float scale=GestureMotion.fitScale(displayWidth,displayHeight,sw,canvas);
        if (scale <= 0) return;
        if(!manuallyZoomed)zoom=defaultTouchZoom(sw,canvas);
        else if(singleApp)zoom=Math.min(zoom,Math.max(defaultTouchZoom(sw,canvas),GestureMotion.maxZoom(displayWidth,displayHeight,sw,canvas)));
        int w=Math.round(displayWidth*scale*zoom), h=Math.round(displayHeight*scale*zoom);
        offsetX=GestureMotion.offset(centerX,w,sw);
        if(canvas<=sh)keyboardPanY=Float.NaN;
        offsetY=canvas>sh && Float.isFinite(keyboardPanY) && h>sh
                ?GestureMotion.clampOffset(keyboardPanY,h,sh):GestureMotion.keyboardOffset(centerY,h,sh,canvas);
        if(remoteFocusRect!=null && keyboard.isShown() && keyboard.phoneIme() &&
                focusGeneration==videoGeneration && focusEpoch==(singleApp?appFrameEpoch:0)) {
            if(focusStageWidth!=sw || focusStageHeight!=sh || focusContentWidth!=w || focusContentHeight!=h){
                focusPanX=focusPanY=Float.NaN;
                focusStageWidth=sw;focusStageHeight=sh;focusContentWidth=w;focusContentHeight=h;
            }
            float originalX=GestureMotion.offset(centerX,w,sw);
            float originalY=(canvas-sh)/2f+GestureMotion.offset(centerY,h,canvas);
            if(focusDirty || !Float.isFinite(focusPanX))focusPanX=GestureMotion.focusOffset(remoteFocusRect[0],remoteFocusRect[2],w,sw,originalX,Float.isFinite(focusPanX)?focusPanX:originalX,dp(12));
            if(focusDirty || !Float.isFinite(focusPanY)){
                boolean broad=(remoteFocusRect[3]-remoteFocusRect[1])*h>Math.max(0,sh-dp(24));
                float baseY=broad?offsetY:(Float.isFinite(focusPanY)?focusPanY:originalY);
                focusPanY=GestureMotion.focusOffset(remoteFocusRect[1],remoteFocusRect[3],h,sh,originalY,baseY,dp(12));
            }
            focusDirty=false;offsetX=focusPanX;offsetY=focusPanY;
        }
        FrameLayout.LayoutParams layout=(FrameLayout.LayoutParams)video.getLayoutParams();
        if(layout.width!=w || layout.height!=h || layout.gravity!=Gravity.CENTER) {
            layout.width=w;
            layout.height=h;
            layout.gravity=Gravity.CENTER;
            if(!measuring)video.setLayoutParams(layout);
        }
        video.setTranslationX(offsetX);
        // The tiny, transparent phone-IME editor is not a dock. In particular
        // a floating IME should leave every pixel of the video where it was.
        video.setTranslationY(offsetY);
    }

    private void positionViewport(float x,float y,float nextZoom,boolean changeX,boolean changeY) {
        if(Math.abs(zoom-nextZoom)>.001f){autoRead=false;autoCoverApplied=false;manuallyZoomed=true;}
        zoom=nextZoom;
        float scale=GestureMotion.fitScale(displayWidth,displayHeight,stage.getWidth(),canvasHeight(stage.getHeight()));
        if(scale<=0) return;
        if(remoteFocusRect!=null && keyboard.isShown() && keyboard.phoneIme()){
            int cw=Math.round(displayWidth*scale*zoom),ch=Math.round(displayHeight*scale*zoom);
            int sw=stage.getWidth(),sh=stage.getHeight();
            if(changeX)focusPanX=GestureMotion.clampOffset(x,cw,sw);
            if(changeY)focusPanY=GestureMotion.clampOffset(y,ch,sh);
            focusStageWidth=sw;focusStageHeight=sh;focusContentWidth=cw;focusContentHeight=ch;
            fit();return;
        }
        if(changeX) centerX=GestureMotion.center(x,Math.round(displayWidth*scale*zoom),stage.getWidth());
        if(changeY) {
            int contentHeight=Math.round(displayHeight*scale*zoom),visible=stage.getHeight();
            if(canvasHeight(visible)>visible && contentHeight>visible) keyboardPanY=GestureMotion.clampOffset(y,contentHeight,visible);
            else centerY=GestureMotion.center(y,contentHeight,visible);
        }
        fit();
    }

    private boolean protectedDesktop() {
        return privacyActive || privacyPending || lockActive || lockPending;
    }

    @Override protected void onStart() {
        super.onStart();
        discardStaleSessionNotice();
        if(backgroundedAt>0 && android.os.SystemClock.elapsedRealtime()-backgroundedAt>=BACKGROUND_GRACE_MS){
            if(peer!=null)restart(true);
            else if(retryPeer!=null)endDesktopRetry();
        }
        backgroundedAt=0;
        foreground = true;
        sessionTimer.removeCallbacks(backgroundExpiry);
        if (session==0) {
            if(retryPeer!=null) restartPreservingRetry();
            else restart(pendingSessionNotice!=null);
        }
        refreshSurfaceIfNeeded();
        if(retryPeer!=null){sessionTimer.removeCallbacks(retryPoll);retryPoll.run();}
        else if (peer!=null && backgroundSound) {
            backgroundSound=false;
            listening=true;
            sendAudio(true);
            updateControls();
        }
        sessionTimer.removeCallbacks(refreshStats);
        refreshStats.run();
    }

    @Override protected void onResume() {
        super.onResume();
        resumed=true;
        activateHomePortraitListener();
        refreshSpeedCaptions();
        continueAppHandoff();
        resumeUnlockedApp();
        showSessionNotice();
        maybeOpenLockKeyboard();
        applyPendingTheme();
    }

    @Override public void onConfigurationChanged(android.content.res.Configuration config) {
        super.onConfigurationChanged(config);
        applyPendingTheme();
        maybeReleaseHomePortrait();
        releaseHardwareKeys();
        if(pad!=null) pad.release();
        if(keyboard!=null) keyboard.resetModifiers();
        if(peer!=null && hasAppViewport() && config.orientation!=appViewportOrientation) {
            appViewportOrientation=config.orientation;
            if(singleApp) {
                if(!mac) autoRead=false;
                zoom=1;
                centerX=centerY=.5f;
            }
            awaitAppViewportLayout();
            syncAppFrame();
        }
    }

    @Override protected void onPause() {
        pasteIntent.cancel();
        releaseHardwareKeys();
        resumed=false;
        if(homePortraitListener!=null)homePortraitListener.disable();
        clearAppHandoff();
        if(pad!=null) pad.release();
        if(keyboard!=null) keyboard.resetModifiers();
        super.onPause();
    }

    @Override protected void onStop() {
        if(hotPicker!=null)endPicker();
        foreground = false;
        backgroundedAt=android.os.SystemClock.elapsedRealtime();
        sessionTimer.removeCallbacks(refreshStats);
        android.os.PowerManager power=getSystemService(android.os.PowerManager.class);
        android.app.KeyguardManager keyguard=getSystemService(android.app.KeyguardManager.class);
        boolean canKeep = !isFinishing() && !isChangingConfigurations()
                && power!=null && power.isInteractive() && keyguard!=null && !keyguard.isKeyguardLocked()
                // Keep only the already accepted connection. Expiry or network loss still requires fresh assistance consent.
                && !mediaBusy && desktopApp==null && requested && peer!=null && !protectedDesktop()
                && !appCatalogScan;
        if (!isFinishing() && HostSession.retain(this)) {
            // Preserve the authenticated incoming offer while the local system consent UI is open,
            // and the current socket while the projection foreground service shares other apps.
        } else if (canKeep) {
            keyboard.close();
            waitingCopy=mediaBusy=false;
            backgroundSound=listening;
            listening=false;
            if (backgroundSound) sendAudio(false);
            sessionTimer.postDelayed(backgroundExpiry,BACKGROUND_GRACE_MS);
        } else if(!isFinishing() && retryPeer!=null){
            // A planned reconnection waits for foreground, without copying stale input.
        } else if (!work.keepAliveInBackground() || isFinishing()) restart();
        super.onStop();
    }

    @Override protected void onDestroy() {
        cancelHomePortraitLock();
        HostSession.reset(this);
        sessionTimer.removeCallbacksAndMessages(null);
        clearAppViewportLayout();
        if (stage != null) stage.removeCallbacks(updateViewportMode);
        releaseHardwareKeys();
        getSystemService(android.hardware.input.InputManager.class).unregisterInputDeviceListener(keyboardDevices);
        if (dialog != null) { dialog.dismiss(); dialog = null; }
        TunnelService.onStopRequested = null;
        if (work != null) work.close();
        if (session!=0) {
            command(session,"stop");
            session=0;
        }
        closeDecoderAsync();
        mediaBusy=mediaPreparing=mediaDiscard=false;
        clearStagedClipboard();
        super.onDestroy();
    }
    @Override public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (!focus) { pasteIntent.cancel(); releaseHardwareKeys(); if(pad!=null) pad.release(); }
        if (focus && remote!=null && remote.isShown()) {
            immersive();
            if(keyboard!=null)keyboard.hostFocusRegained();
            maybeOpenLockKeyboard();
        }
    }
    @Override public void onBackPressed() {
        if (switchingApp!=null) {clearAppHandoff(); return;}
        if (panel.isShown()) {expandRail(); return;}
        if (keyboard.isShown()) {keyboard.close(); return;}
        if (work.active() && work.up()) return;
        if (peer != null && remote.isShown()) disconnectByUser();
        else if (peer != null) disconnectByUser();
        else if(inDetail) showTab(tab);
        else if(tab!=0) showTab(0);
        else super.onBackPressed();
    }

    private void showHome(boolean show) {
        if(show) setRemoteInsets(false);
        if(show && android.os.Build.VERSION.SDK_INT>=30 && getWindow().getInsetsController()!=null)
            getWindow().getInsetsController().show(WindowInsets.Type.systemBars());
        home.setVisibility(show?View.VISIBLE:View.GONE);
        boolean chrome=show || (work!=null && work.active());
        ((View)home.getParent()).setBackgroundColor(chrome?PAPER:Color.BLACK);
        getWindow().getDecorView().setSystemUiVisibility(chrome && !themeDark?
            View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR:0);
        getWindow().setStatusBarColor(chrome?PAPER:BG);
        getWindow().setNavigationBarColor(chrome?PAPER:BG);
        if(show && stage!=null)stage.post(this::applyPendingTheme);
    }

    private void reset(){reset(false);}
    private void reset(boolean retainDirection) {
        boolean hadRemote=peer!=null || retryPeer!=null;
        HostSession.reset(this);
        sessionTimer.removeCallbacks(backgroundExpiry);
        sessionTimer.removeCallbacks(hideRailWhenIdle);
        sessionTimer.removeCallbacks(refreshStats);
        backgroundSound=false;surfaceNeedsRefresh=false;assistanceConnection=false;mediaRecoveryAttempts=0;sessionTimer.removeCallbacks(mediaRecoveryTimeout);
        clearAppHandoff();
        clearRetry();
        clearAppViewportLayout();
        stage.removeCallbacks(updateViewportMode);
        releaseHardwareKeys();
        keyboardPassthrough=desktopTextInput=false;
        keyboard.close();
        pad.release();
        coverVideo();
        framePresented=hasFrame=false;
        remoteCursor="Default";nativeCursor=false;
        frameAreaWidth=frameAreaHeight=frameDensity=0;
        if (dialog!=null) {dialog.dismiss(); dialog=null;}
        listening=false;
        assistCode=null;
        crossAssistRequest=false;
        hotSwitch=appCatalogSwitch=false;
        closeHotPicker();pendingPickerLaunch=null;
        recentWindows.clear();
        singleApp=appInteractive=appTextInput=appCatalogScan=appOpened=appFocusRecovery=false;
        appAccount=selectedWindow=selectedPid=nextRecoveryAt=appFrameEpoch=minimumAppEpoch=videoGeneration=0;
        freshPeers=returnWatch=false;
        switchingViewport="";
        desktopApp=null;
        parkingApp=unlockReady=appViewportUpdates=autoRead=false;
        unlockCover.setVisibility(View.GONE);
        appTitle=appLaunch="";
        ownerDesktop=privacyAllowed=privacyActive=privacyPending=lockSupported=lockActive=lockPending=false;
        crossAssistSupported=false;
        work.close();
        accountReady=false;
        auditSupported=false;
        feishuToggleSupported=false;
        connectionAudit=null;
        feishuConfigured=null;
        feishuPrefs=null;
        refreshAccount();
        renderConnectionAudit();
        peers=new JSONArray();
        command(session, "stop");
        session = 0;
        closeDecoderAsync();
        mediaBusy=mediaPreparing=mediaDiscard=false;
        clearStagedClipboard();
        ready = false;
        peer = null;
        windowsHost=false;
        androidPeer.begin(false,true,false); // discard all grants before a new connection
        viewOnly=true;
        requested=false;
        remote.setVisibility(View.GONE);
        remote.setKeepScreenOn(false);
        if(SessionOrientationPolicy.reset(tablet(),hadRemote,retainDirection)!=SessionOrientationPolicy.Direction.KEEP)
            restoreHomePortrait();
        showHome(true);
        devices.removeAllViews();
    }
    void restart() { restart(false); }

    private void restart(boolean keepDeviceList) {restart(keepDeviceList,false);}
    private void restart(boolean keepDeviceList,boolean retainDirection) {
        JSONArray previous=peers;
        reset(retainDirection);
        connState = 0;
        connError = "";
        if(keepDeviceList) {
            peers=previous;
            renderPeers();
        }
        if (!foreground) return;
        updateConnBanner();
        refreshAccount();
        renderConnectionAudit();
        final long id = session = NEXT.incrementAndGet();
        NETWORK.execute(() -> {
            if (id != session) return;
            try { runClient(id, seed, getResources().getConfiguration().smallestScreenWidthDp>=600); }
            finally {
                closeDecoderAsync();
                if (audio!=null) {audio.close(); audio=null;}
                fail(id, "连接已断开");
            }
        });
    }
    private void clearRetry() {
        retryPeer=null;
        retryFailure=null;retryApplication=null;retrySingleApp=false;retryNotBefore=0;
        sessionTimer.removeCallbacks(retryExpiry);sessionTimer.removeCallbacks(retryPoll);
    }

    private void endDesktopRetry() {
        String reason=retryFailure;
        clearRetry();
        restoreHomePortrait();
        updateConnBanner();
        if(reason!=null) notifySessionEnded(reason);
    }

    private void notifySessionEnded(String reason) {
        pendingSessionNotice=reason;
        pendingSessionNoticeAt=android.os.SystemClock.elapsedRealtime();
        discardStaleSessionNotice();
        showSessionNotice();
    }

    private void disconnectByUser() {
        if(peer==null)return;
        if(assistanceConnection){
            long id=session;
            new android.app.AlertDialog.Builder(this).setTitle("结束远程协助？")
                .setMessage("断开后再次控制需要对方重新授权。")
                .setNegativeButton("继续协助",null)
                .setPositiveButton("断开连接",(d,n)->{if(session==id){restart(true);toast("远程协助已断开");}}).show();
            return;
        }
        restart(true);
        toast("远程连接已断开");
    }

    private void discardStaleSessionNotice(){
        if(pendingSessionNotice!=null && SessionNoticePolicy.suppress(android.os.SystemClock.elapsedRealtime(),backgroundedAt,pendingSessionNoticeAt)){
            pendingSessionNotice=null;pendingSessionNoticeAt=0;
        }
    }

    private void showSessionNotice() {
        discardStaleSessionNotice();
        if(!resumed || isFinishing() || isDestroyed() || pendingSessionNotice==null) return;
        String reason=pendingSessionNotice;
        pendingSessionNotice=null;pendingSessionNoticeAt=0;
        toast("连接已断开".equals(reason)?"远程连接已断开":"远程连接已断开："+reason);
    }

    private boolean canResumeDesktop(){
        return peer!=null && user!=0 && androidPeer.desktop() && !assistanceConnection
            && desktopApp==null && !appCatalogScan && !protectedDesktop() && !mediaBusy
            && (ownerDesktop || (singleApp && appAccount==user && appOpened))
            && requested && (ready || hasFrame || framePresented || videoGeneration>0);
    }

    private void queueDesktopRetry(String message,boolean updating){
        String dest=peer,application=appLaunch;long account=user,now=android.os.SystemClock.elapsedRealtime();
        boolean only=viewOnly,app=singleApp && !application.isEmpty();
        retainRetryDirection();
        restart(true,true);
        retryPeer=dest;retryAccount=account;retryFailure=message;retryViewOnly=only;
        retryApplication=application;retrySingleApp=app;
        retryNotBefore=now+(updating?10_000:1000);retryUntil=(backgroundedAt>0?Math.min(now,backgroundedAt):now)+RETRY_WINDOW_MS;
        sessionTimer.postDelayed(retryExpiry,Math.max(0,retryUntil-now));
        sessionTimer.postDelayed(retryPoll,1000);
        updateConnBanner();
    }

    private void restartPreservingRetry(){
        String dest=retryPeer,reason=retryFailure,app=retryApplication;
        long account=retryAccount,until=retryUntil,earliest=retryNotBefore;
        boolean watch=retryViewOnly,one=retrySingleApp;
        restart(true,true);
        retryPeer=dest;retryFailure=reason;retryApplication=app;retrySingleApp=one;
        retryAccount=account;retryUntil=until;retryNotBefore=earliest;retryViewOnly=watch;
        sessionTimer.postDelayed(retryExpiry,Math.max(0,until-android.os.SystemClock.elapsedRealtime()));
    }

    private void resumeRetriedDesktop() {
        if (retryPeer==null) return;
        long now=android.os.SystemClock.elapsedRealtime();
        if (now>=retryUntil || (accountReady && user!=retryAccount)) {
            endDesktopRetry();
            return;
        }
        if (!foreground || now<retryNotBefore || !accountReady || connState!=1) return;
        for (int i=0;i<peers.length();i++) {
            JSONObject d=peers.optJSONObject(i);
            if (d==null || !retryPeer.equals(d.optString("id")) || !d.optBoolean("online")
                    || d.optBoolean("controllerOnly")) continue;
            String key=retryPeer,app=retryApplication;boolean one=retrySingleApp,only=retryViewOnly;
            clearRetry();updateConnBanner();
            retryOpening=true;
            try{if(one){connectApp(key,app);returnWatch=only;}else connect(key,only);}
            finally{retryOpening=false;}
            if(peer==null)restoreHomePortrait();
            else toast("远端已上线，正在重连");
            return;
        }
    }

    private void fail(long id,String reason) { fail(id,reason,false); }

    private void fail(long id,String reason,boolean revoked) {
        runOnUiThread(() -> {
            if (session != id) return;
            if (!revoked && work != null && work.active() && work.retainedNotice) return;
            String message=reason==null || reason.trim().isEmpty()?"连接已断开":reason.trim();
            long now=android.os.SystemClock.elapsedRealtime();
            boolean transientNetwork="网络中断，远程连接超时".equals(reason)
                    || "当前网络不可用，请检查 Wi-Fi 或移动数据".equals(reason)
                    || "与服务器的连接已中断".equals(reason)
                    || "协调连接已关闭".equals(reason) || "协调服务超时".equals(reason);
            boolean updating="被控端正在更新，等待重新连接".equals(message);
            if(!revoked && canResumeDesktop() && (updating || (!foreground && transientNetwork) || (transientNetwork && now>=nextRetryAllowed))){
                nextRetryAllowed=now+RETRY_COOLDOWN_MS;
                queueDesktopRetry(updating?message:"网络中断，等待重新连接",updating);
                return;
            }
            if(!revoked && retryPeer!=null && transientNetwork && now<retryUntil){
                connState=2;updateConnBanner();
                sessionTimer.postDelayed(()->{
                    if(session==id && retryPeer!=null && android.os.SystemClock.elapsedRealtime()<retryUntil)
                        restartPreservingRetry();
                },1000);
                return;
            }
            if (!revoked && peer!=null) {
                restart(true);
                notifySessionEnded(message);
                return;
            }
            String interrupted=retryFailure;
            boolean endedRemote=revoked && peer!=null;
            reset();
            connState = 2;
            connError = message;
            updateConnBanner();
            refreshAccount();
            renderConnectionAudit();
            if(interrupted!=null) notifySessionEnded(interrupted);
            else if(endedRemote) notifySessionEnded(message);
        });
    }

    // Called synchronously by JNI on NETWORK. Never send access units to the UI thread.
    private void event(long id, String message, byte[] data) {
        if (session != id) { command(id, "stop"); return; }
        try {
            if(message.equals("app-parked")){
                closeDecoderAsync();
            }
            if(message.startsWith("clip-progress ")){
                long completed=Long.parseLong(message.substring(14));
                runOnUiThread(()->{
                    if(id==session && mediaBusy && !mediaDiscard){
                        clipBytes=completed;
                        updateClipAction();
                    }
                });
            } else if(message.equals("clip-written")){
                // Typed native acknowledgement, never infer a successful write from a translated status string.
                runOnUiThread(()->{
                    if(id!=session || !mediaBusy) return;
                    boolean targetReady=!mediaDiscard && clipboardEnabled() && foreground && resumed
                            && hasWindowFocus() && ready && !blocked && !paused && !parkingApp && !viewOnly
                            && !singleApp && desktopApp==null;
                    boolean paste=pasteIntent.take(id,targetReady?clipboardStamp():0,targetReady);
                    finishClipboard(id,paste?"已发送粘贴快捷键":"已写入电脑剪贴板",null);
                    if(paste) chord(mac?91:17,86);
                });
            } else if(message.startsWith("media ")){
                int kind=Integer.parseInt(message.substring(6));
                if(!mediaBusy && kind!=41) return;
                CLIPS.execute(()->{
                    try{
                        ClipData clip=kind==6?null:kind==41?ClipFiles.receiveBulk(this,data):ClipFiles.receive(this,kind,data);
                        runOnUiThread(()->{
                            if(kind==41 && (id!=session || !mediaBusy || mediaDiscard || !foreground
                                    || !hasWindowFocus() || clipboardStamp()!=clipFetchStamp))
                                CLIPS.execute(()->ClipFiles.discardBulk(this,data));
                            finishClipboard(id,clip==null?new String(data,java.nio.charset.StandardCharsets.UTF_8):null,clip);
                        });
                    }catch(Exception ex){
                        if(kind==41)ClipFiles.discardBulk(this,data);
                        runOnUiThread(()->finishClipboard(id,"剪贴板读取失败",null));
                    }
                });
            } else if (message.equals("audio")) {
                if (!listening) return;
                try {
                    if (audio==null) audio=new Sound();
                    audio.push(data);
                } catch (Exception ex) {
                    listening=false;
                    sendAudio(false);
                    if (audio!=null) {audio.close(); audio=null;}
                    runOnUiThread(()->{
                        if (session==id) {updateControls(); toast("音频解码失败");}
                    });
                }
            } else if (message.startsWith("video ")) {
                String[] parts = message.split(" ");
                int w = Integer.parseInt(parts[2]), h = Integer.parseInt(parts[3]);
                int sw = parts.length >= 6 ? Integer.parseInt(parts[4]) : w;
                int sh = parts.length >= 6 ? Integer.parseInt(parts[5]) : h;
                long generation=Long.parseLong(parts[1]), epoch=parts.length>=7?Long.parseUnsignedLong(parts[6]):0;
                long dg = decodeGen.incrementAndGet();
                runOnUiThread(() -> {
                    if (session != id || decodeGen.get()!=dg) return;
                    releaseHardwareKeys();
                    pad.release();
                    if (!retainAppFrame && (!hasFrame || singleApp && !hotSwitch)) coverVideo();
                    framePresented = hasFrame = ready = false;
                    frameAreaWidth=parts.length>=11?Integer.parseInt(parts[8]):0;
                    frameAreaHeight=parts.length>=11?Integer.parseInt(parts[9]):0;
                    frameDensity=parts.length>=11?Integer.parseInt(parts[10]):0;
                    appFrameEpoch=0;
                    clearRemoteFocus();
                    videoGeneration=generation;
                    nativeCursor=false;
                    keyboard.stopRepeat();
                    width = w;
                    height = h;
                    if(singleApp && autoRead) anchorReading();
                    appDpi=parts.length>=8?Integer.parseInt(parts[7]):96;
                    displayWidth = sw;
                    displayHeight = sh;
                    fit();
                });
                SessionMetrics current = metrics;
                current.streamChanged();
                final String ackTag = parts[1];
                final byte[] configData = data;
                DECODE.execute(() -> {
                    if (session != id || decodeGen.get() != dg) return;
                    Decoder previous = decoder;
                    decoder = null;
                    Surface s = surface;
                    if (s == null || !s.isValid()) {
                        if (previous != null) previous.close();
                        return;
                    }
                    if (previous != null && !(singleApp && hotSwitch && epoch != 0)) {
                        previous.close();
                        previous = null;
                    }
                    try {
                        decoder = new Decoder(s, w, h, configData, () -> {
                            current.decoded();
                            command(id, "ack " + ackTag);
                        }, () -> {
                            if (id != session || decodeGen.get()!=dg || videoGeneration!=generation) return;
                            if(singleApp && Long.compareUnsigned(epoch,minimumAppEpoch)<0) return;
                            appFrameEpoch=epoch;
                            framePresented=true;
                            if(singleApp && frameAreaWidth!=0) {
                                syncAppFrame();
                                return;
                            }
                            revealFrame();
                            showStatus();
                        }, ns -> {if(session==id && decodeGen.get()==dg)current.rendered(ns);}, ex -> {if(decodeGen.get()==dg)recoverMedia(id,"解码失败 "+ex);}, previous);
                    } catch (Exception ex) {
                        if (previous != null) previous.close();
                        if (session == id && decodeGen.get() == dg && !surfaceNeedsRefresh && foreground) {
                            recoverMedia(id,"视频错误 "+ex);
                        }
                    }
                });
            } else if (message.equals("frame")) {
                metrics.receive(data.length);
                final long dg = decodeGen.get();
                final byte[] frameData = data;
                DECODE.execute(() -> {
                    if (session != id || decodeGen.get() != dg || decoder == null) return;
                    try {
                        decoder.push(frameData, () -> session == id && decodeGen.get() == dg);
                    } catch (Exception ex) {
                        if (session == id && decodeGen.get() == dg && !surfaceNeedsRefresh && foreground) {
                            recoverMedia(id,"视频错误 "+ex);
                        }
                    }
                });
            } else if (message.startsWith("termScreen ")) {
                byte[] copy = data == null ? new byte[0] : data;
                String tabStr = message.substring(11);
                runOnUiThread(() -> {
                    if (session == id && work != null) work.onTermScreen(tabStr, copy);
                });
            } else runOnUiThread(() -> {
                if (id != session) return;
                try { update(id, message); }
                catch (JSONException ex) { fail(id, "设备信息无效"); }
            });
        } catch (Exception ex) {
            command(id, "stop");
            fail(id, "视频错误 " + ex);
        }
    }

    private void update(long id, String s) throws JSONException {
        if(s.startsWith("current-screen ")){
            String[] parts=s.split(" ");
            if(parts.length==3 && Long.parseLong(parts[1])==videoGeneration){
                confirmedScreen=Long.parseLong(parts[2]);requestedScreen=-1;
                refreshScreenBadges();
            }
            return;
        }
        if(s.startsWith("cursor-media ")){
            String[] p=s.split(" ");
            if(p.length==3 && Long.parseLong(p[1])==videoGeneration){nativeCursor="1".equals(p[2]);pad.invalidate();}
            return;
        }
        if(s.startsWith("host ")) {HostSession.handle(this,id,new JSONObject(s.substring(5)));return;}
        if(s.equals("auditSupported") || s.equals("auditUnsupported")){
            auditSupported=s.equals("auditSupported");
            connectionAudit=null;
            feishuConfigured=null;
            feishuToggleSupported=false;
            feishuPrefs=null;
            renderConnectionAudit();
            return;
        }
        if(s.equals("feishuToggleSupported")){
            feishuToggleSupported=true;
            renderConnectionAudit();
            return;
        }
        if(s.equals("crossAssistSupported")){
            crossAssistSupported=true;
            return;
        }
        if(s.equals("permsSupported")){
            return;
        }
        if(s.startsWith("account-feishu ")){
            JSONObject reply=new JSONObject(s.substring("account-feishu ".length()));
            if(user!=0 && feishuToggleSupported && user==reply.getLong("user")){
                feishuPrefs=reply.getJSONObject("state");
                renderConnectionAudit();
            }
            return;
        }
        if(s.startsWith("account-feishu-error ")){
            JSONObject reply=new JSONObject(s.substring("account-feishu-error ".length()));
            if(user!=0 && feishuToggleSupported && user==reply.getLong("user")){
                toast(reply.getString("message"));
                renderConnectionAudit();
            }
            return;
        }
        if(s.startsWith("connection-audit ")){
            if(user!=0 && auditSupported){
                JSONObject audit=new JSONObject(s.substring(17));
                connectionAudit=audit.getJSONArray("records");
                feishuConfigured=audit.getBoolean("feishu");
                renderConnectionAudit();
            }
            return;
        }
        if(s.startsWith("feishu-status ")){
            if(user!=0 && auditSupported){
                JSONObject reply=new JSONObject(s.substring(14));
                if(!reply.isNull("configured"))feishuConfigured=reply.getBoolean("configured");
                toast(!reply.isNull("error")?reply.getString("error"):
                    (Boolean.TRUE.equals(feishuConfigured)?"已保存飞书通知":"已关闭飞书通知"));
                renderConnectionAudit();
            }
            return;
        }
        if(s.startsWith("account ")){
            JSONObject account=new JSONObject(s.substring(8));
            long next=account.optLong("user",0);
            if(next!=user){connectionAudit=null;feishuConfigured=null;feishuPrefs=null;}
            user=next;
            renderConnectionAudit();
            providers=account.getJSONArray("providers");
            accountReady=true;
            if(confirming){
                confirming=false;
                prefs.edit().remove("authorizationUntil").apply();
                toast(user==0?"已注销账号":"账号已验证");
                if(user!=0) showTab(0);
            }
            refreshAccount();
            renderPeers();
            continueAppHandoff();
            resumeRetriedDesktop();
            return;
        }
        if(s.startsWith("authError ")){
            confirming=false;
            toast(s.substring(10));
            return;
        }
        if(s.startsWith("auth https://gdeskapi.gblg.fun/auth/start/")){
            prefs.edit().putLong("authorizationUntil",System.currentTimeMillis()+600000L).apply();
            refreshAccount();
            try {startActivity(new Intent(Intent.ACTION_VIEW,android.net.Uri.parse(s.substring(5))));}
            catch(ActivityNotFoundException e){toast("请安装浏览器");}
            return;
        }
        if (s.startsWith("id ")) {
            localKey=s.substring(3);
            if(localIdentityValue!=null) localIdentityValue.setText(localKey);
            renderPeers();
        }
        if (s.startsWith("error ")) {fail(id,s.substring(6));return;}
        if (s.equals("revoked")) {fail(id,"本机权限已撤销，请联系管理员",true);return;}
        if (s.startsWith("speed ") && work.active()) {
            speedResult(peer,toolName,s.substring(6));
            return;
        }
        if (work.active() && work.update(s)) return;
        if (s.startsWith("path ")) {
            if(appCatalogScan)return;
            route = s.substring(5);
            path.setText(route + " · 等待画面");
            waiting.setText("已建立连接，等待远端响应\n如电脑弹出授权请求，请在电脑上确认");
        }

        if (s.startsWith("conflict ")) {
            JSONArray affected = new JSONArray(s.substring(9));
            StringBuilder names = new StringBuilder();
            for (int i=0;i<affected.length();i++) names.append(affected.getJSONArray(i).getString(1)).append('\n');
            dialog = new android.app.AlertDialog.Builder(this).setTitle("切换桌面连接？")
                    .setMessage("将断开以下连接，失败后不会自动恢复。\n\n"+names)
                    .setPositiveButton("断开并连接",(d,i)->{if (session==id) command(id,"confirm");})
                    .setNegativeButton("取消",(d,i)->restart()).setOnCancelListener(d->restart()).show();
        }
        if(s.equals("app-wait-unlock")) {
            if(!singleApp || peer==null || appAccount!=user || !accountReady || !foreground){
                restart(true);
                return;
            }
            waiting.setText("等待远端解锁…");
            dialog=new android.app.AlertDialog.Builder(this)
                    .setTitle("远端已锁屏")
                    .setMessage("在电脑上解锁后将自动继续。也可以临时显示远程桌面解锁。")
                    .setNegativeButton("取消",(d,n)->restart(true))
                    .setOnCancelListener(d->restart(true))
                    .setPositiveButton("远程解锁",(d,n)->{
                        if(session==id && foreground && resumed && singleApp && user==appAccount && accountReady)
                            command(id,"app-unlock");
                    }).show();
            return;
        }
        if(s.equals("app-unlocked") || s.equals("app-unlock-desktop")){
            if(hotPicker!=null)endPicker();
            if(dialog!=null){dialog.dismiss();dialog=null;}
            if(!singleApp || peer==null || user!=appAccount || !accountReady || !foreground){
                restart(true);
                return;
            }
            if(s.equals("app-unlock-desktop")){
                desktopApp=new AppReturn(peer,appLaunch,"",user,selectedWindow,selectedPid);
                desktopApp.origin=peer;
                desktopApp.unlock=true;
                singleApp=autoRead=false;
                ownerDesktop=true;
                setWatch(false);
                resetZoom();
                expandRail();
                waiting.setText("正在进入解锁界面…");
            }else waiting.setText("已解锁，正在打开应用…");
            return;
        }
        if(s.equals("app-locked")) {
            promptAppUnlock();
            return;
        }
        if(s.startsWith("picker ")){
            String[] parts=s.split(" ",3);
            if(parts.length!=3 || !PickerRequest.matches(pickerId,parts[1]) || hotPicker==null
                    || !hotSwitch || !foreground)return;
            if(parts[2].equals("\"Unavailable\"")){
                pickerPending=false;hotPicker.fail(pickerShowingApps
                        ?"暂时无法获取 APP 列表，请确认被控端已解锁并更新。":"请确认被控端桌面已解锁");return;
            }
            JSONObject data=new JSONObject(parts[2]);
            JSONArray list=data.optJSONArray("Windows"),catalog=data.optJSONArray("Catalog");
            if(pickerShowingApps){
                if(catalog!=null && pickerPending){pickerPending=false;hotPicker.result(catalog);}
                else if(list!=null && pickerPending){pickerPending=false;hotPicker.fail("被控端版本不支持 APP 列表，请更新后重试。");}
            }else if(list!=null && pickerPending){
                pickerPending=false;
                java.util.ArrayList<JSONObject> rows=new java.util.ArrayList<>();
                for(int i=0;i<list.length();i++)rows.add(list.getJSONObject(i));
                rows.sort(java.util.Comparator.comparingInt(w->{
                    int n=recentWindows.indexOf(w.optLong("pid")+":"+w.optLong("id"));
                    return n<0?Integer.MAX_VALUE:n;
                }));
                hotPicker.result(new JSONArray(rows));
            }else if(!pickerShowingApps && data.has("Art"))hotPicker.addArt(data.getJSONArray("Art"));
            return;
        }
        if(s.startsWith("switch-failed ")){
            pendingPickerLaunch=null;
            toast("未能切换到单应用，正在返回完整桌面。"+s.substring("switch-failed ".length()));
            return;
        }
        if(s.equals("switch-denied")){
            pendingPickerLaunch=null;
            switchingViewport="";
            parkingApp=false;
            toast("窗口或桌面已不可用，请重新选择");
            return;
        }
        if(s.equals("hot-app") || s.equals("hot-desktop")){
            closeHotPicker();
            if(dialog!=null){dialog.dismiss();dialog=null;}
            releaseHardwareKeys();
            pad.release();
            keyboard.close();
            cancelClipboard();
            sessionTimer.removeCallbacks(mediaRecoveryTimeout);
            mediaRecoveryAttempts=0;
            coverVideo();
            singleApp=s.equals("hot-app");
            if(!singleApp)pendingPickerLaunch=null;
            appCatalogSwitch=false;
            remoteCursor="Default";nativeCursor=false;
            appAccount=singleApp?user:0;
            ownerDesktop=!singleApp;
            desktopApp=null;
            appFrameEpoch=minimumAppEpoch=0;
            videoGeneration=-1;
            appLaunch=appTitle="";
            // SwitchWindow already transmitted this viewport. A genuine rotation
            // between selection and first frame is still sent as an update.
            sentAppViewport=singleApp && switchingViewport!=null?switchingViewport:"";
            switchingViewport="";
            appOpened=appInteractive=appFocusRecovery=appTextInput=desktopTextInput=false;
            appViewportUpdates=framePresented=hasFrame=ready=paused=autoRead=false;
            audioPlayback=appLiveMode=false;
            blocked=singleApp;
            parkingApp=singleApp;
            screens=new JSONArray();
            mediaEnabled=mediaBulk=false;
            keyboardPassthrough=false;
            pad.pointer.direct=singleApp?connectionToggle(peer,"appDirect",true):connectionToggle(peer,"direct",false);
            matchRemoteDisplay=!singleApp && savedDisplayMatch(peer);
            // Hot-switch stays in the current user-selected orientation.
            if(singleApp)awaitAppViewportLayout();
            else clearAppViewportLayout();
            resetZoom();
            updateControls();
            return;
        }
        if(s.equals("app-parked")) {
            if(!parkingApp || !appHandoffAllowed() || desktopApp==null || !desktopApp.unlock){
                restart(true);
                return;
            }
            AppReturn target=desktopApp;
            desktopApp=null;
            releaseHardwareKeys();
            desktopTextInput=false;
            singleApp=true;
            autoRead=false;
            appCatalogScan=target.scan;
            appAccount=target.account;
            appLaunch=target.catalog;
            selectedWindow=target.window;
            selectedPid=target.pid;
            if(target.scan)peer=target.origin;
            appFrameEpoch=minimumAppEpoch=0;
            videoGeneration=-1;
            coverVideo();
            framePresented=ownerDesktop=hasFrame=ready=paused=parkingApp=unlockReady=false;
            mediaEnabled=mediaBulk=privacyAllowed=lockSupported=false;
            screens=new JSONArray();
            blocked=true;
            pad.pointer.direct=connectionToggle(target.origin,"appDirect",true);
            setWatch(true);
            foldRail();
            resetZoom();
            return;
        }
        if(s.startsWith("app-catalog ")) {
            if(!appCatalogScan || peer==null)return;
            String appPeer=peer;
            JSONObject result=new JSONObject(s.substring("app-catalog ".length()));
            JSONArray entries=result.getJSONArray("apps");
            boolean truncated=result.optBoolean("truncated");
            restart(true);
            dialog=appLibrary.catalog(appPeer,entries,truncated,()->{
                openAppLibrary(appPeer);
            });
            return;
        }
        if(s.startsWith("app-art ")){
            if(singleApp && !appOpened)appLibrary.updateArt(new JSONArray(s.substring(8)));
            return;
        }
        if (s.startsWith("app-windows ")) {
            if(!singleApp || peer==null) return;
            JSONArray windows=new JSONArray(s.substring("app-windows ".length()));
            waiting.setText("选择要连接的窗口");
            dialog=appLibrary.windowPicker(windows,selectedWindow,selectedPid,index->{
                if(session!=id || !singleApp) return;
                JSONObject window=windows.optJSONObject(index);
                selectedWindow=window.optLong("id");
                selectedPid=window.optLong("pid");
                command(id,"app-select {\"id\":"+selectedWindow+",\"pid\":"+selectedPid+"}");
                waiting.setText("正在打开应用窗口…");
            },()->{if(session==id)restart(true);});
            return;
        }
        if (s.startsWith("app-ready ")) {
            if(!singleApp || peer==null) return;
            JSONObject info=new JSONObject(s.substring("app-ready ".length()));
            hotSwitch=info.optBoolean("hot_switch");
            appCatalogSwitch=info.optBoolean("catalog_switch");
            if(pendingPickerLaunch!=null){
                appLaunch=pendingPickerLaunch;
                if(!appLaunch.isEmpty())selectedWindow=selectedPid=0;
                pendingPickerLaunch=null;
            }
            parkingApp=false;
            if(appOpened){
                pad.release();
                keyboard.stopRepeat();
                resetZoom();
                blocked=true;
                // A late app-ready can follow the new video header, so
                // invalidate only a picture from an older window.
                long epoch=info.optLong("epoch",0);
                if(Long.compareUnsigned(epoch,minimumAppEpoch)>0) minimumAppEpoch=epoch;
                if(Long.compareUnsigned(appFrameEpoch,minimumAppEpoch)<0) {
                    framePresented=hasFrame=ready=false;
                    appFrameEpoch=0;
                }
            }
            appTitle=info.optString("title").replaceAll("[\\p{Cntrl}\\p{Cf}]"," ").trim();
            if(info.optBoolean("virtual_display")) appTitle+=" · 虚拟屏";
            appInteractive=info.getBoolean("interactive");
            appTextInput=appInteractive && info.optBoolean("text_input");
            appFocusRecovery=appInteractive && info.optBoolean("focus_recovery");
            appOpened=true;
            if(!appInteractive) toast("当前仅可观看，请在被控端「诊断」检查辅助功能和输入权限");
            appViewportUpdates=info.optBoolean("viewport_updates");appLiveMode=info.optBoolean("live_mode");
            audioPlayback=info.optBoolean("audio_playback");
            if(listening && foreground && audioPlayback)sendAudio(true);
            updateControls();
            stage.post(updateViewportMode);
            setWatch(!appInteractive || returnWatch);
            waiting.setText("正在接收应用画面…");
            tools.setVisibility(View.VISIBLE);
            showStatus();
            return;
        }
        if (s.startsWith("screens ")) {
            if(singleApp) return;
            waiting.setText("正在接收桌面画面…");
            Object info = new JSONTokener(s.substring(8)).nextValue();
            JSONObject header=info instanceof JSONObject?(JSONObject)info:null;
            reconcileAccess(header!=null && header.optBoolean("android_host"),header==null?"view":header.optString("android_access","view"));
            audioPlayback=header!=null && header.optBoolean("audio_playback");
            if (header!=null) {
                JSONObject obj = header;
                hotSwitch=ownerDesktop && obj.optBoolean("hot_switch");
                screens=obj.getJSONArray("screens");
                screenModeCapability=ownerDesktop && obj.optBoolean("display_options");
                if(obj.has("mac")){mac=obj.optBoolean("mac");windowsHost=androidPeer.desktop() && !mac;}
                if(!androidPeer.desktop())windowsHost=false;
                desktopTextInput=obj.optBoolean("desktop_text_input");
                mediaBulk=androidPeer.desktop() && desktopApp==null && obj.optBoolean("clipboard_bulk");
                mediaEnabled=mediaBulk || (androidPeer.desktop() && obj.optBoolean("clip_files"));
                privacyAllowed=ownerDesktop && obj.optBoolean("privacy_screen_supported") && obj.optBoolean("privacy_screen_allowed");
                lockSupported=ownerDesktop && obj.optBoolean("lock_on_disconnect_supported");
            } else {screens=new JSONArray(s.substring(8));screenModeCapability=false;}
            confirmedScreen=requestedScreen=-1;manualDisplayIDs.clear();
            tools.setVisibility(View.VISIBLE);
            updateControls();
            if (color!=0 && androidPeer.desktop()) sendColor();
            if(listening && foreground) sendAudio(true);
            applyInitialProtectionPreferences();
        }
        if (s.startsWith("status ")) {
            JSONObject v = new JSONObject(s.substring(7));
            if(v.optJSONObject("InputFocus")!=null){receiveRemoteFocus(v.optJSONObject("InputFocus"));return;}
            if(v.optJSONObject("DisplayOptions")!=null)showScreenModes(v.optJSONObject("DisplayOptions"));
            if(androidPeer.android() && v.has("AndroidAccess")) {
                androidPeer.status(v.optString("AndroidAccess","view"));
                setWatch(!androidPeer.inputsAllowed());
                toast(viewOnly?"本次连接仅查看":"对方已允许控制");
            }
            if(ownerDesktop && v.has("DesktopState")){
                boolean locked="locked".equals(v.optString("DesktopState"));
                if(locked!=remoteLocked){
                    remoteLocked=locked;
                    lockPrompt.update(locked);
                    updatePrivacyActions();
                    if(!locked && keyboard.isShown())keyboard.close();
                }
            }
            if(desktopApp!=null && desktopApp.unlock && v.has("DesktopState")){
                unlockReady="ready".equals(v.optString("DesktopState"));
                resumeUnlockedApp();
            }
            if(v.has("SasDispatched") && ownerDesktop && !mac)
                toast(v.optBoolean("SasDispatched")?"已请求 Windows 安全屏幕":"请在被控电脑「诊断」中允许服务发送 Ctrl+Alt+Del");
            JSONObject privacy=v.optJSONObject("PrivacyScreen");
            if (ownerDesktop && privacy!=null) {
                privacyAllowed=privacy.optBoolean("allowed");
                privacyActive=privacy.optBoolean("active");
                privacyPending=privacy.optBoolean("pending");
                String error=privacy.isNull("error")?"":privacy.optString("error","");
                if (!error.isEmpty()) toast(error);
                // Pending is routine and must not interrupt login; the settings row
                // shows the actual state until the host confirms protection.
                else if(!privacyPending)toast(privacyActive?"隐私屏已开启":"隐私屏已关闭");
                updatePrivacyActions();
            }
            if (ownerDesktop && lockSupported && v.opt("LockOnDisconnect") instanceof Boolean) {
                lockActive=v.getBoolean("LockOnDisconnect");
                lockPending=false;
                toast(lockActive?"已开启本次会话断开时锁屏":"已关闭本次会话断开时锁屏");
                updatePrivacyActions();
            }
            if (v.has("Paused")) {
                paused=v.getBoolean("Paused");
                if (paused) pad.release();
                else issue="";
            }
            if (v.has("CaptureIssue")) {
                switch(v.optString("CaptureIssue")) {
                    case "DesktopAccess": issue="无法访问桌面"; break;
                    case "DesktopChanged": issue="正在切换桌面"; break;
                    default: issue="采集异常，正在重试";
                }
            }
            if(v.has("Cursor")){remoteCursor=v.optString("Cursor","Default");pad.invalidate();}
            if (v.has("Blocked")) {
                blocked=v.getBoolean("Blocked");
                if(blocked) pad.release();
            }
            if (singleApp && appTextInput && !viewOnly && !blocked && ready && !parkingApp
                    && foreground && resumed && hasWindowFocus() && !keyboard.isShown() && !keyboardPassthrough
                    && appFrameEpoch!=0 && v.optLong("AppKeyboard",0)==appFrameEpoch) {
                openKeyboard(3);
            }
            if (v.has("Delay")) delay=" · "+v.optLong("Delay")+" ms";
            if (v.has("Clipboard") && waitingCopy && !viewOnly) {
                waitingCopy=false;
                if(!foreground || !hasWindowFocus() || !clipboardEnabled() || clipboardStamp()!=clipFetchStamp) return;
                String text=v.getString("Clipboard");
                if (text.isEmpty() || text.length()>100000) toast("远端剪贴板为空或超过 10 万字符");
                else { copy(text); toast("已复制远端文本"); }
            }
            showStatus();
        }
        if (s.startsWith("peers ")) {
            peers = new JSONArray(s.substring(6));
            freshPeers=true;
            connState = 1;
            connError = "";
            updateConnBanner();
            if(accountReady && prefs.getLong("authorizationUntil",0)<=System.currentTimeMillis()) refreshAccount();
            renderPeers();
            continueAppHandoff();
            resumeRetriedDesktop();
        }
    }

    private final class Pad extends View {
        final Pointer pointer = new Pointer(Main.this::sendInput,
                ViewConfiguration.get(Main.this).getScaledTouchSlop(), dp(36));
        final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint ripplePaint=new Paint(Paint.ANTI_ALIAS_FLAG);
        private long rippleStart=-1;
        private float rippleX,rippleY;
        private boolean mouseSecondaryDown,mouseSecondarySequence;
        final Runnable hold = () -> pointer.hold();
        final GestureMotion fingers=new GestureMotion(
                ViewConfiguration.get(Main.this).getScaledTouchSlop(),dp(12));
        final ViewConfiguration touchConfig=ViewConfiguration.get(Main.this);
        final MultiFinger shortcuts=new MultiFinger(touchConfig.getScaledTouchSlop(),dp(42),dp(20),280,180);
        float span,midX,midY;
        GestureMotion.Translation translation=GestureMotion.Translation.UNDECIDED;
        boolean twoFingers;
        long panTime;
        final Runnable edgePan=new Runnable() {
            @Override public void run() {
                long now=android.os.SystemClock.uptimeMillis();
                float dt=panTime==0 ? .016f : Math.min(.032f,(now-panTime)/1000f);
                panTime=0;
                if(!acceptsInput() || !pointer.isDragging() || zoom<=1) return;
                float screenX=videoLeft()+pointer.x*video.getWidth();
                float screenY=videoTop()+pointer.y*video.getHeight();
                float dx=dt*GestureMotion.edgeVelocity(screenX,stage.getWidth(),dp(46),dp(475));
                float dy=dt*GestureMotion.edgeVelocity(screenY,stage.getHeight(),dp(46),dp(475));
                float oldX=offsetX,oldY=offsetY;
                float nx=GestureMotion.clampOffset(oldX+dx,video.getWidth(),stage.getWidth());
                float ny=GestureMotion.clampOffset(oldY+dy,video.getHeight(),stage.getHeight());
                if(nx==oldX && ny==oldY) return;
                positionViewport(nx,ny,zoom,nx!=oldX,ny!=oldY);
                pointer.followPan(offsetX-oldX,offsetY-oldY,video.getWidth(),video.getHeight());
                invalidate();
                panTime=now;
                postOnAnimation(this);
            }
        };
        final Path arrow=new Path();
        Pad() {
            super(Main.this);
            arrow.moveTo(0,0);
            arrow.lineTo(1,18);
            arrow.lineTo(5,14);
            arrow.lineTo(9,21);
            arrow.lineTo(12,19);
            arrow.lineTo(8,12);
            arrow.lineTo(15,12);
            arrow.close();
            paint.setStrokeJoin(Paint.Join.ROUND);
            pointer.rightClickFeedback=this::showRightClick;
        }
        private void showRightClick(float x,float y,boolean touch){
            if(!acceptsInput() || !androidPeer.inputsAllowed())return;
            if(touch)performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
            rippleX=x;rippleY=y;rippleStart=android.os.SystemClock.uptimeMillis();
            invalidate();
        }
        private void drawRightClick(Canvas c){
            if(rippleStart<0)return;
            float t=(android.os.SystemClock.uptimeMillis()-rippleStart)/380f;
            if(t>=1 || !acceptsInput()){rippleStart=-1;return;}
            float x=videoLeft()+rippleX*video.getWidth(),y=videoTop()+rippleY*video.getHeight();
            float radius=dp(8)+(float)(1-Math.pow(1-t,2))*dp(19);
            ripplePaint.setStyle(Paint.Style.STROKE);
            ripplePaint.setStrokeWidth(dp(4));ripplePaint.setColor(Color.BLACK);
            ripplePaint.setAlpha((int)(150*(1-t)));c.drawCircle(x,y,radius,ripplePaint);
            ripplePaint.setStrokeWidth(dp(2));ripplePaint.setColor(0xff72b8ff);
            ripplePaint.setAlpha((int)(255*(1-t)));c.drawCircle(x,y,radius,ripplePaint);
            postInvalidateOnAnimation();
        }
        private float videoLeft() { return video.getLeft()+video.getTranslationX(); }
        private float videoTop() { return video.getTop()+video.getTranslationY(); }
        private boolean acceptsInput() {
            return foreground && resumed && ready && !viewOnly && !blocked && !paused && !parkingApp;
        }
        private void stopPan() {
            panTime=0;
            removeCallbacks(edgePan);
        }
        private void revealRelativePointer(float previousX,float previousY) {
            if(pointer.direct || (video.getWidth()<=stage.getWidth() && video.getHeight()<=stage.getHeight())
                    || (pointer.x==previousX && pointer.y==previousY)) return;
            float nx=GestureMotion.revealOffset(pointer.x,video.getWidth(),stage.getWidth(),offsetX,dp(12));
            float ny=GestureMotion.revealOffset(pointer.y,video.getHeight(),stage.getHeight(),offsetY,dp(12));
            if(nx!=offsetX || ny!=offsetY)
                positionViewport(nx,ny,zoom,nx!=offsetX,ny!=offsetY);
        }
        private void startPan() {
            if(zoom>1 && pointer.isDragging() && panTime==0) {
                panTime=android.os.SystemClock.uptimeMillis();
                postOnAnimation(edgePan);
            }
        }
        void release() {
            rippleStart=-1;mouseSecondaryDown=mouseSecondarySequence=false;invalidate();
            twoFingers=false;
            shortcuts.cancel();
            removeCallbacks(hold);
            stopPan();
            if (peer != null) pointer.cancel();
        }
        @Override protected void onSizeChanged(int w, int h, int oldW, int oldH) {
            if(oldW>0 && !twoFingers) release();
        }
        @Override protected void onDraw(Canvas c) {
            drawRightClick(c);
            if (!ready || viewOnly || pointer.direct || nativeCursor || "Hidden".equals(remoteCursor)) return;
            float x=videoLeft()+pointer.x*video.getWidth(), y=videoTop()+pointer.y*video.getHeight();
            // All cursor shapes use local dp; only the hotspot follows the video.
            float density=getResources().getDisplayMetrics().density;
            c.save();
            c.translate(x,y);
            if(!"Default".equals(remoteCursor) && drawCursorShape(c,Pointer.cursorShapeScale(density))){c.restore();return;}
            float scale=Pointer.cursorArrowScale(density);
            c.scale(Pointer.cursorArrowDirection(x,getWidth(),15,scale),
                    Pointer.cursorArrowDirection(y,getHeight(),21,scale));
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(1.5f);
            paint.setColor(0xff101723);
            c.drawPath(arrow,paint);
            paint.setStyle(Paint.Style.FILL);
            paint.setColor(Color.WHITE);
            c.drawPath(arrow,paint);
            c.restore();
        }
        private final Path cursorPath=new Path();
        private void cursorLine(float x,float y,float a,float b){cursorPath.moveTo(x,y);cursorPath.lineTo(a,b);}
        private void cursorAxis(float x,float y){
            cursorLine(-x,-y,x,y);
            float k=(float)Math.hypot(x,y);if(k==0)return;
            float dx=x/k,dy=y/k;
            for(int sign:new int[]{-1,1}){float ex=sign*x,ey=sign*y;
                cursorLine(ex,ey,ex-sign*dx*5-dy*3,ey-sign*dy*5+dx*3);
                cursorLine(ex,ey,ex-sign*dx*5+dy*3,ey-sign*dy*5-dx*3);
            }
        }
        private boolean drawCursorShape(Canvas c,float unit){
            cursorPath.rewind();boolean filled=false;
            switch(remoteCursor){
                case "Text":cursorLine(0,-10,0,10);cursorLine(-4,-10,4,-10);cursorLine(-4,10,4,10);break;
                case "Crosshair":cursorLine(-10,0,10,0);cursorLine(0,-10,0,10);break;
                case "ResizeHorizontal":cursorAxis(10,0);break;
                case "ResizeVertical":cursorAxis(0,10);break;
                case "ResizeNwSe":cursorAxis(8,8);break;
                case "ResizeNeSw":cursorAxis(8,-8);break;
                case "Move":cursorAxis(10,0);cursorAxis(0,10);break;
                case "PointingHand":
                    cursorPath.moveTo(-3,5);cursorPath.lineTo(-3,-7);cursorPath.quadTo(-3,-10,0,-10);cursorPath.quadTo(3,-10,3,-7);cursorPath.lineTo(3,0);cursorPath.lineTo(6,-2);cursorPath.quadTo(11,-2,11,4);cursorPath.lineTo(10,11);cursorPath.quadTo(4,15,-1,11);cursorPath.lineTo(-7,5);cursorPath.quadTo(-9,0,-5,2);cursorPath.close();filled=true;break;
                case "Wait":case "Progress":cursorPath.addCircle(0,0,9,Path.Direction.CW);cursorLine(0,0,0,-6);cursorLine(0,0,4,3);break;
                case "NotAllowed":cursorPath.addCircle(0,0,9,Path.Direction.CW);cursorLine(-6,-6,6,6);break;
                case "Help":cursorPath.addCircle(0,0,9,Path.Direction.CW);cursorPath.moveTo(-3,-3);cursorPath.quadTo(-3,-7,1,-6);cursorPath.quadTo(6,-5,0,1);cursorLine(0,4,0,5);break;
                default:return false;
            }
            if("PointingHand".equals(remoteCursor)){
                // The index fingertip is the click hotspot, not the center of the palm.
                unit*=20f/25f;
                c.scale(unit,unit);c.translate(0,10);
            }else c.scale(unit,unit);
            paint.setStyle(Paint.Style.STROKE);paint.setStrokeWidth(3f);paint.setColor(0xff101723);c.drawPath(cursorPath,paint);
            paint.setStyle(filled?Paint.Style.FILL:Paint.Style.STROKE);paint.setStrokeWidth(1.5f);paint.setColor(Color.WHITE);c.drawPath(cursorPath,paint);return true;
        }
        private boolean secondaryMouse(MotionEvent e){
            if(!e.isFromSource(InputDevice.SOURCE_MOUSE))return false;
            int action=e.getActionMasked();
            boolean secondary=(e.getButtonState()&MotionEvent.BUTTON_SECONDARY)!=0;
            if(action==MotionEvent.ACTION_DOWN && !secondary){mouseSecondarySequence=false;return false;}
            if((action==MotionEvent.ACTION_BUTTON_PRESS && e.getActionButton()==MotionEvent.BUTTON_SECONDARY)
                    || (action==MotionEvent.ACTION_DOWN && secondary)){
                mouseSecondarySequence=true;
                if(!mouseSecondaryDown){
                    mouseSecondaryDown=true;
                    if(acceptsInput()){
                        if(pointer.isDragging())pointer.cancel();
                        removeCallbacks(hold);shortcuts.cancel();stopPan();
                        pointer.hardwareRightClick(e.getX()-videoLeft(),e.getY()-videoTop(),video.getWidth(),video.getHeight());
                    }
                }
                return true;
            }
            if(action==MotionEvent.ACTION_BUTTON_RELEASE && e.getActionButton()==MotionEvent.BUTTON_SECONDARY){
                mouseSecondaryDown=false;return true;
            }
            if(mouseSecondarySequence){
                if(action==MotionEvent.ACTION_UP || action==MotionEvent.ACTION_CANCEL){
                    mouseSecondarySequence=mouseSecondaryDown=false;
                }
                return true;
            }
            return false;
        }
        @Override public boolean onGenericMotionEvent(MotionEvent e){
            return secondaryMouse(e) || super.onGenericMotionEvent(e);
        }
        @Override public boolean onTouchEvent(MotionEvent e) {
            if(secondaryMouse(e))return true;
            int action=e.getActionMasked();
            if(action==MotionEvent.ACTION_CANCEL) {
                release();
                return true;
            }
            boolean remoteInput=acceptsInput();
            boolean localOnly=(singleApp || androidPeer.android()) && foreground && resumed && ready && !paused && !remoteInput;
            if((singleApp && (!appViewportLayoutReady || video.isLayoutRequested())) || (!remoteInput && !localOnly)) {
                if(action==MotionEvent.ACTION_UP || action==MotionEvent.ACTION_POINTER_UP) release();
                return true;
            }
            float px=e.getX(),py=e.getY();
            float x=px-videoLeft(),y=py-videoTop();
            switch(e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    pasteIntent.cancel();
                    twoFingers=false;
                    shortcuts.begin(e.getEventTime());
                    if(remoteInput) {
                        pointer.down(px,py,x,y,video.getWidth(),video.getHeight(),e.getEventTime(),
                                ViewConfiguration.getDoubleTapTimeout(),touchConfig.getScaledDoubleTapSlop());
                        postDelayed(hold,ViewConfiguration.getLongPressTimeout());
                    }
                    break;
                case MotionEvent.ACTION_POINTER_DOWN:
                    removeCallbacks(hold);
                    stopPan();
                    if(e.getPointerCount()==2) {
                        float bx=e.getX(1),by=e.getY(1);
                        span=GestureMotion.span(px,py,bx,by);
                        midX=(px+bx)/2;
                        midY=(py+by)/2;
                        fingers.begin(px,py,bx,by);
                        twoFingers=true;
                        translation=GestureMotion.Translation.UNDECIDED;
                        shortcuts.second(px,py,bx,by,e.getEventTime(),remoteInput && pointer.multitapEligible());
                        if(remoteInput) pointer.second(midX,midY);
                    } else if(e.getPointerCount()==3) {
                        shortcuts.third(px,py,e.getX(1),e.getY(1),e.getX(2),e.getY(2),
                                e.getEventTime(),remoteInput && twoFingers);
                        twoFingers=false;
                    } else release();
                    break;
                case MotionEvent.ACTION_MOVE:
                    if(twoFingers && e.getPointerCount()==2) {
                        float bx=e.getX(1),by=e.getY(1);
                        float cx=(px+bx)/2,cy=(py+by)/2;
                        GestureMotion.Intent intent=fingers.update(px,py,bx,by);
                        shortcuts.observeTwo(px,py,bx,by,intent!=GestureMotion.Intent.UNDECIDED);
                        switch(intent) {
                            case TRANSLATE:
                                if(translation==GestureMotion.Translation.UNDECIDED) {
                                    translation=GestureMotion.translation(cx-midX,cy-midY,
                                            zoom>1 && video.getWidth()>stage.getWidth(),
                                            zoom>1 && video.getHeight()>stage.getHeight(),remoteInput,
                                            pointer.direct && (manuallyZoomed || autoRead) && Math.abs(zoom-defaultTouchZoom())>.005f);
                                }
                                if(translation==GestureMotion.Translation.PAN) {
                                    positionViewport(offsetX+cx-midX,offsetY+cy-midY,zoom,cx!=midX,cy!=midY);
                                } else if(remoteInput) {
                                    pointer.wheel(cx,cy,translation==GestureMotion.Translation.SCROLL_X,mac);
                                }
                                break;
                            case PINCH:
                                float nextSpan=GestureMotion.span(px,py,bx,by);
                                float limit=singleApp?GestureMotion.maxZoom(displayWidth,displayHeight,
                                        stage.getWidth(),stage.getHeight()):4;
                                float base=defaultTouchZoom();float next=Math.max(Math.min(1,base),Math.min(Math.max(limit,base),zoom*nextSpan/span));
                                float nx=offsetX+cx-midX+(midX-stage.getWidth()/2f-offsetX)*(1-next/zoom);
                                float ny=offsetY+cy-midY+(midY-stage.getHeight()/2f-offsetY)*(1-next/zoom);
                                positionViewport(nx,ny,next,true,true);
                                span=nextSpan;
                                break;
                            default:
                                // Keep the original anchor until a gesture wins.
                                invalidate();
                                return true;
                        }
                        midX=cx;
                        midY=cy;
                    } else if(e.getPointerCount()==3) {
                        shortcuts.observeThree(px,py,e.getX(1),e.getY(1),e.getX(2),e.getY(2));
                    } else if(e.getPointerCount()==1 && remoteInput) {
                        shortcuts.observeRemaining(px,py);
                        float previousX=pointer.x, previousY=pointer.y;
                        pointer.move(px,py,x,y,video.getWidth(),video.getHeight(),androidPeer.desktop(),mac,getResources().getDisplayMetrics().density);
                        revealRelativePointer(previousX,previousY);
                        startPan();
                    }
                    break;
                case MotionEvent.ACTION_POINTER_UP:
                    if(twoFingers && e.getPointerCount()==2)
                        shortcuts.observeTwo(px,py,e.getX(1),e.getY(1),false);
                    else if(e.getPointerCount()==3)
                        shortcuts.observeThree(px,py,e.getX(1),e.getY(1),e.getX(2),e.getY(2));
                    int survivor=e.getActionIndex()==0?1:0;
                    shortcuts.firstLift(e.getX(survivor),e.getY(survivor));
                    twoFingers=false;
                    break;
                case MotionEvent.ACTION_UP:
                    removeCallbacks(hold);
                    stopPan();
                    shortcuts.observeRemaining(px,py);
                    MultiFinger.Action gesture=shortcuts.finish(e.getEventTime());
                    if(remoteInput) {
                        float previousX=pointer.x, previousY=pointer.y;
                        pointer.move(px,py,x,y,video.getWidth(),video.getHeight());
                        revealRelativePointer(previousX,previousY);
                        pointer.up(e.getEventTime());
                        if(gesture==MultiFinger.Action.RIGHT_CLICK)
                            pointer.rightClick(shortcuts.midpointX()-videoLeft(),shortcuts.midpointY()-videoTop(),
                                    video.getWidth(),video.getHeight());
                        else if(androidPeer.android()) {
                            if(gesture==MultiFinger.Action.BACK) androidNav("back");
                            else if(gesture==MultiFinger.Action.TASKS) androidNav("recents");
                        } else {
                            int[] keys=MultiFinger.shortcut(gesture,mac,singleApp);
                            if(keys!=null) chord(keys);
                        }
                    }
                    twoFingers=false;
                    break;
            }
            invalidate();
            return true;
        }
    }
}
