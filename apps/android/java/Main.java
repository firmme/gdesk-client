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
    private native void runClient(long session, byte[] seed);
    private native boolean sendMedia(long id,int kind,byte[] data);
    private static final ExecutorService CLIPS = Executors.newSingleThreadExecutor();
    private boolean mediaEnabled;
    private volatile boolean mediaBusy;
    private native void command(long session, String message);
    private static final ExecutorService NETWORK = Executors.newSingleThreadExecutor();
    private static final AtomicLong NEXT = new AtomicLong();
    private volatile long session;
    private volatile Surface surface;
    private Decoder decoder;
    private LinearLayout home, remote, devices, statusBox;
    private TextView statusTitle, statusDetail, identity, path, waiting;
    private Button statusRetry;
    private int connState; // 0 = connecting, 1 = connected, 2 = failed
    private String connError = "";
    private Button mode;
    private FrameLayout stage;
    private SurfaceView video;
    private Pad pad;
    private RemoteKeyboard keyboard;
    private byte[] seed;
    private String peer, route;
    private boolean foreground, ready;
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
    private static final String[] RESOLUTIONS = {"跟随画质", "768p", "1080p", "2K（1440p）", "4K（2160p）"};
    private static final String[] DISPLAY_MATCH = {"不改变远端显示器", "让远端显示器匹配本机"};
    private static final String[] ROUTES = {"自动选择", "仅直连", "UDP 中继", "WebSocket 中继"};
    private static final String[] PATHS = {"auto", "direct", "udp", "ws"};
    private static final String[] COLORS = {"真彩", "高彩", "256 色", "黑白"};
    private static final String[] COLOR_IDS = {"True", "High", "Indexed", "Gray"};
    private SharedPreferences prefs;
    private JSONArray peers = new JSONArray(), screens = new JSONArray();
    private EditText search;
    android.app.AlertDialog dialog;
    private Button watch, soundButton;
    private LinearLayout tools;
    private boolean viewOnly, mac, paused, blocked, hasFrame, waitingCopy;
    private volatile boolean listening;
    private Sound audio;
    private int quality, color, resolution;
    private boolean matchRemoteDisplay;
    private String sentVideoMode = "";
    private String delay = "", issue = "";
    private float zoom = 1, offsetX, offsetY;

    private int savedResolution(String key) {
        int value=prefs.getInt("resolution"+key,0);
        return value>=0 && value<RESOLUTIONS.length ? value : 0;
    }

    private boolean savedDisplayMatch(String key) {
        return prefs.getBoolean("matchRemoteDisplay"+key,prefs.getInt("resolution"+key,0)==5);
    }

    private void saveResolution(String key,int value) {
        prefs.edit().putBoolean("matchRemoteDisplay"+key,savedDisplayMatch(key))
            .putInt("resolution"+key,value).apply();
    }

    private String settings() {
        int[] m = new int[][]{{1,24,2},{2,30,3},{5,30,6},{5,60,12},{8,30,16}}[quality];
        int index=m[0], w=new int[]{640,960,1280,1360,1600,1920,2048,2304,2560}[index],
            h=new int[]{360,540,720,768,900,1080,1152,1296,1440}[index];
        String monitor="";
        if(resolution>0) {
            index=new int[]{0,3,5,8,11}[resolution];
            w=new int[]{0,1360,1920,2560,3840}[resolution];
            h=new int[]{0,768,1080,1440,2160}[resolution];
        }
        if(matchRemoteDisplay) {
            android.util.DisplayMetrics metrics=new android.util.DisplayMetrics();
            getWindowManager().getDefaultDisplay().getRealMetrics(metrics);
            monitor=",\"monitor\":["+metrics.widthPixels+","+metrics.heightPixels+","+
                Math.round(metrics.density*100)+"]";
        }
        String fit=",\"fit\":{\"width\":"+w+",\"height\":"+h+",\"follow_source\":true}";
        return "{\"size\":"+index+",\"fps\":"+m[1]+",\"rate\":"+m[2]+",\"hevc\":false"+fit+monitor+"}";
    }

    private void applyVideoMode() {
        if(peer==null || work.active() || !requested) return;
        String settings=settings();
        if(!settings.equals(sentVideoMode)) {
            sentVideoMode=settings;
            command(session,"{\"Mode\":"+settings+"}");
        }
    }

    private final Runnable updateViewportMode = () -> {
        if(matchRemoteDisplay) applyVideoMode();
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
    void primary(Button b) {style(b,GREEN,28); b.setTextColor(INK);}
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
    static final int PAPER=0xffeef3f7, BLUE=0xff1079ec, TEXT=0xff172332, SUB=0xff596b7c;
    private LinearLayout info,header,nav;
    private TextView heading,filter,detailTitle;
    private ScrollView scroll;
    private int tab,scope;
    private static final String[] FILTERS={"全部设备","仅在线","仅置顶"};

    private void buildHome(LinearLayout list) {
        home.setBackgroundColor(PAPER);
        header=row(list);
        heading=label(header,"我的设备",22,TEXT);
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
        style(filter,0xffe0e8ee,20);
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
        statusRetry=button(statusBox,"重新连接",this::restart);
        style(statusRetry,BLUE,12);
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
        search.setBackground(shape(Color.WHITE,14));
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
            label(updatePanel,"GDesk  v"+version,19,TEXT).setTypeface(Typeface.DEFAULT_BOLD);
            updateControl=new Updates(this,updatePanel,prefs,version);
        } catch(android.content.pm.PackageManager.NameNotFoundException ignored) {}
        nav=row(home);
        nav.setBackgroundColor(0xfff9fcfe);
        showTab(0);
        if(prefs.getLong("authorizationUntil",0)>System.currentTimeMillis()) openAccount();
    }

    private LinearLayout accountPanel,updatePanel,guidePanel,detailPage;
    private boolean inDetail;
    LinearLayout lightCard(LinearLayout parent) {
        LinearLayout panel=card(parent);
        panel.setBackground(shape(Color.WHITE,20));
        return panel;
    }
    Button lightButton(LinearLayout parent,String text,Runnable action) {
        Button b=button(parent,text,action);
        style(b,0xffeaf3ff,13);
        b.setTextColor(0xff105cbb);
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
            statusBox.setBackground(shape(0xffeaf3ff, 14));
            statusBox.setPadding(dp(14), dp(10), dp(14), dp(10));
            statusTitle.setText("正在连接服务器…");
            statusTitle.setTextSize(14);
            statusTitle.setTextColor(0xff105cbb);
            statusDetail.setVisibility(View.GONE);
            statusRetry.setVisibility(View.GONE);
            return;
        }
        String reason = (connError == null || connError.isEmpty()) ? "无法连接服务器，请检查网络" : connError;
        statusBox.setVisibility(View.VISIBLE);
        if (tab == 0) {
            statusBox.setBackground(shape(Color.WHITE, 18));
            statusBox.setPadding(dp(18), dp(16), dp(18), dp(16));
            statusTitle.setText("暂未连接到服务器");
            statusTitle.setTextSize(16);
            statusTitle.setTextColor(0xffc93b2b);
            statusDetail.setText(reason);
            statusDetail.setMaxLines(2);
            statusDetail.setEllipsize(android.text.TextUtils.TruncateAt.END);
            statusDetail.setVisibility(View.VISIBLE);
            statusRetry.setVisibility(View.VISIBLE);
        } else {
            statusBox.setBackground(shape(0xfffdf0ee, 12));
            statusBox.setPadding(dp(14), dp(9), dp(14), dp(9));
            statusTitle.setText("未连接服务器 · 点此重试");
            statusTitle.setTextSize(13);
            statusTitle.setTextColor(0xffc93b2b);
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
            label(guidePanel,"暂未连接到服务器",16,0xffc93b2b).setTypeface(Typeface.DEFAULT_BOLD);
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
        style(refresh,0xffeaf3ff,13);
        refresh.setTextColor(0xff105cbb);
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
        label(panel,"每次成功打开远程、文件、终端或端口映射时发送一次。",13,SUB);
        final long account=user;
        if(feishuToggleSupported){
            label(panel,"同一账号的设备共享此设置。关闭后保留 Webhook。",13,SUB);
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
    private void refreshAccount(){
        accountPanel.removeAllViews();
        if(!accountReady){
            if(connState==2){
                label(accountPanel,"暂未连接到服务器",16,0xffc93b2b).setTypeface(Typeface.DEFAULT_BOLD);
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
            if(providers.toString().contains(p)) label(accountPanel,"已关联 "+name,14,0xff08775f);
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
                names[i]=peer.optString("name")+(peer.optBoolean("controllerOnly")?" · 仅主控":"svc".equals(peer.optString("role"))?" · 服务":"")+" · "+peer.optString("id").substring(0,8);
            }
            new android.app.AlertDialog.Builder(this).setTitle("选择要移除的设备").setItems(names,(d,i)->
                confirmAction("移除 "+names[i]+" 并断开其会话？",()->command(session,"remove "+list.optJSONObject(i).optString("id")))).show();
        });
        LinearLayout line=row(accountPanel);
        lightButton(line,"退出登录",()->confirmAction("退出本机并断开会话？",()->command(session,"logout")));
        lightButton(line,"注销账号",()->confirmAction("重新授权并输入确认码后将永久注销账号，解除所有登录关联并断开全部设备。",()->
            command(session,"delete "+providers.optString(0))));
    }

    private void buildProfile() {
        LinearLayout hero=card(info);
        android.graphics.drawable.GradientDrawable gradient=new android.graphics.drawable.GradientDrawable(
                android.graphics.drawable.GradientDrawable.Orientation.TL_BR,new int[]{0xff1156bc,0xff147ecf});
        gradient.setCornerRadius(dp(22));
        hero.setBackground(gradient);
        LinearLayout top=row(hero);
        Artwork avatar=new Artwork(this,Artwork.Icon.DEVICES,Color.WHITE);
        avatar.setBackground(shape(0x30ffffff,18));
        avatar.setPadding(dp(11),dp(11),dp(11),dp(11));
        top.addView(avatar,dp(54),dp(54));
        LinearLayout details=column();
        details.setPadding(dp(14),0,0,0);
        top.addView(details,new LinearLayout.LayoutParams(0,-2,1));
        label(details,android.os.Build.MODEL,21,Color.WHITE).setTypeface(Typeface.DEFAULT_BOLD);
        label(details,"Android "+android.os.Build.VERSION.RELEASE+"  ·  仅发起连接",13,0xffe2efff)
                .setPadding(0,0,0,dp(6));
        label(hero,"本机公钥",13,0xffe2efff).setPadding(0,dp(20),0,dp(6));
        identity=label(hero,"",14,Color.WHITE);
        identity.setTypeface(Typeface.MONOSPACE);
        identity.setTextIsSelectable(true);
        identity.setHint("正在获取本机身份…");
        identity.setHintTextColor(0xffdbeaff);
        identity.setPadding(0,0,0,dp(12));
        Button copyKey=button(hero,"复制本机公钥",()->{
            if(identity.length()==0){toast("正在获取本机身份");return;}
            copy(identity.getText().toString());
            toast("已复制本机公钥");
        });
        copyKey.setLayoutParams(new LinearLayout.LayoutParams(-1,dp(44)));
        style(copyKey,Color.WHITE,13);
        copyKey.setTextColor(0xff125fc3);
        LinearLayout actions=card(info);
        actions.setBackground(shape(Color.WHITE,20));
        actions.setPadding(dp(6),dp(4),dp(6),dp(4));
        profileAction(actions,Symbol.Kind.USER,"账号与设备","登录、关联和管理设备",this::openAccount);
        profileAction(actions,Symbol.Kind.REFRESH,"软件更新","版本与自动检查",()->detail("软件更新",updatePanel));
        profileAction(actions,Symbol.Kind.SETTINGS,"连接日志","本账号最近的连接与状态",this::openConnectionAudit);
        profileAction(actions,Symbol.Kind.HELP,"手势指南","指针、触屏与缩放",()->guide("手势指南",
            "滑动鼠标","单指滑动移动指针，轻点左击，按住后滑动拖拽。",
            "触屏","轻点定位，单指滑动拖拽，长按右击。",
            "滚动与缩放","双指上下滚动，捏合缩放。放大后双指平移。"));
        profileAction(actions,Symbol.Kind.KEYBOARD,"键盘使用","输入法与快捷键",()->guide("键盘使用",
            "输入法","点选电脑上的输入位置，再打开手机键盘。粘贴会覆盖电脑剪贴板。",
            "快捷键","轻点快捷键即可发送完整组合键。",
            "电脑键盘","先选 Ctrl、Shift 等修饰键，再点目标键。发送后自动取消选中。"));
        profileAction(actions,Symbol.Kind.ROTATE,"重新连接","刷新设备列表",this::restart);
    }

    private void profileAction(LinearLayout parent,Symbol.Kind icon,String title,String hint,Runnable action) {
        LinearLayout line=row(parent);
        style(line,Color.TRANSPARENT,14);
        line.setOnClickListener(v->action.run());
        line.setPadding(dp(10),dp(12),dp(10),dp(12));
        ImageView image=new ImageView(this);
        image.setImageDrawable(new Symbol(icon,dp(20)));
        image.setBackground(shape(0xffeaf3ff,12));
        image.setColorFilter(BLUE);
        image.setPadding(dp(9),dp(9),dp(9),dp(9));
        line.addView(image,dp(38),dp(38));
        LinearLayout text=column();
        text.setPadding(dp(12),0,dp(4),0);
        line.addView(text,new LinearLayout.LayoutParams(0,-2,1));
        label(text,title,16,TEXT).setPadding(0,0,0,dp(3));
        if(!hint.isEmpty()) label(text,hint,12,SUB).setPadding(0,0,0,0);
        line.addView(new Artwork(this,Artwork.Icon.NEXT,SUB),dp(18),dp(18));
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
        heading.setText(new String[]{"我的设备","远程协助","我的"}[tab]);
        nav.removeAllViews();
        for(int i=0;i<3;i++) {
            final int n=i;
            int tint=i==tab?BLUE:SUB;
            LinearLayout item=column();
            item.setGravity(Gravity.CENTER);
            item.addView(new Artwork(this,Artwork.Icon.values()[i],tint),dp(23),dp(23));
            TextView caption=label(item,new String[]{"我的设备","远程协助","我的"}[i],11,tint);
            caption.setGravity(Gravity.CENTER);
            caption.setPadding(0,dp(3),0,0);
            item.setOnClickListener(v->showTab(n));
            item.setSelected(i==tab);
            nav.addView(item,new LinearLayout.LayoutParams(0,dp(62),1));
        }
        renderPeers();
        updateConnBanner();
    }

    private void deviceCard(String machine,java.util.List<JSONObject> members,JSONObject d,boolean pinned,int index) {
        String key=d.optString("id"),name=d.optString("name"),role=d.optString("role");
        boolean online=d.optBoolean("online"), service="svc".equals(role);
        LinearLayout box=row(devices);
        style(box,Color.WHITE,13);
        box.setClipToOutline(true);
        LinearLayout.LayoutParams lp=(LinearLayout.LayoutParams)box.getLayoutParams();
        lp.height=dp(78);
        lp.bottomMargin=dp(10);
        FrameLayout cover=new FrameLayout(this);
        box.addView(cover,dp(121),-1);
        cover.addView(new Artwork(this,machine,index));
        TextView badge=new TextView(this);
        boolean local=key.equals(identity.getText().toString());
        boolean mobile=d.optBoolean("controllerOnly");
        badge.setText(local?"本机":online?"在线":"离线");
        badge.setTextSize(10);
        badge.setTextColor(Color.WHITE);
        badge.setBackground(shape(0x990e1724,12));
        badge.setPadding(dp(6),dp(2),dp(7),dp(2));
        android.graphics.drawable.GradientDrawable dot=shape(online?0xff30eb87:0xffced6df,5);
        dot.setSize(dp(6),dp(6));
        badge.setCompoundDrawablesWithIntrinsicBounds(dot,null,null,null);
        badge.setCompoundDrawablePadding(dp(4));
        FrameLayout.LayoutParams tag=new FrameLayout.LayoutParams(-2,-2);
        tag.setMargins(dp(6),dp(5),0,0);
        cover.addView(badge,tag);
        LinearLayout body=column();
        grow(body);
        box.addView(body);
        body.setPadding(dp(14),0,0,0);
        TextView title=label(body,(pinned?"★  ":"")+name,16,TEXT);
        title.setSingleLine();
        title.setEllipsize(android.text.TextUtils.TruncateAt.END);
        title.setPadding(0,0,0,dp(5));
        LinearLayout detail=row(body);
        detail.addView(new Artwork(this,service || "win".equals(role)?Artwork.Icon.WINDOWS:Artwork.Icon.DEVICES,BLUE),dp(18),dp(18));
        String platform=mobile?"移动端":service || "win".equals(role)?"Windows":"mac".equals(role)?"macOS":"客户端";
        String meta=platform+(members.size()>1?(service?" · 服务":" · 前台"):"");
        if(prefs.contains("speed"+key)) meta+=" · "+prefs.getString("speed"+key,"").split("  ")[0];
        TextView caption=label(detail,"  "+meta,11,SUB);
        caption.setSingleLine();
        caption.setPadding(0,0,0,0);
        Artwork more=new Artwork(this,Artwork.Icon.MORE,SUB);
        more.setPadding(dp(11),0,dp(11),0);
        more.setContentDescription(name+" 更多");
        box.addView(more,dp(46),dp(48));
        if(local || mobile) {
            more.setOnClickListener(v->{
                guidePanel.removeAllViews();
                detail(local?"本机 · 设备信息":"移动端 · 设备信息",guidePanel);
                label(guidePanel,name+"  ·  "+(online?"在线":"离线"),17,TEXT);
                label(guidePanel,"移动端仅可发起连接",14,SUB);
                showOfflinePresence(guidePanel,d);
                label(guidePanel,"设备公钥",14,SUB);
                label(guidePanel,key,14,TEXT).setTextIsSelectable(true);
            });
            box.setOnClickListener(v->more.performClick());
            return;
        }
        more.setOnClickListener(v->{
            guidePanel.removeAllViews();
            detail(name,guidePanel);
            label(guidePanel,platform+"  ·  "+(service?"后台服务":"前台客户端")+"  ·  "+(online?"在线":"离线"),14,SUB);
            showOfflinePresence(guidePanel,d);
            if(online) {
                LinearLayout tools=menuCard();
                profileAction(tools,Symbol.Kind.DESKTOP,"连接桌面","",()->connect(key,false));
                profileAction(tools,Symbol.Kind.EYE,"仅观看","",()->connect(key,true));
                JSONObject perms=d.optJSONObject("permissions");
                boolean allowFiles=perms==null || perms.optBoolean("files",true);
                boolean allowTerm=perms==null || perms.optBoolean("terminal",true);
                boolean allowTcp=perms==null || perms.optBoolean("tcp",true);
                profileAction(tools,Symbol.Kind.FOLDER,"文件管理",allowFiles?"":"未开放权限",()->{
                    if(!allowFiles){toast("目标设备未开放文件管理权限");return;}
                    openTool(key,"Files",name);
                });
                profileAction(tools,Symbol.Kind.TERMINAL,"终端",allowTerm?"":"未开放权限",()->{
                    if(!allowTerm){toast("目标设备未开放终端权限");return;}
                    openTool(key,"Terminal",name);
                });
                profileAction(tools,Symbol.Kind.ROUTE,"端口映射",allowTcp?"":"未开放权限",()->{
                    if(!allowTcp){toast("目标设备未开放端口映射权限");return;}
                    openTool(key,"Tcp",name);
                });
                profileAction(tools,Symbol.Kind.SPEED,"上传测速",lastSpeed(key),()->openTool(key,"Benchmark",name));
                for(JSONObject item:members) {
                    if(item.optBoolean("online") && item.has("number")) {
                        profileAction(tools,Symbol.Kind.HELP,"发起远程协助","",()->{
                            showTab(1);
                            number.setText(item.optString("number"));
                        });
                        break;
                    }
                }
            } else if(prefs.contains("speed"+key)) {
                label(guidePanel,lastSpeed(key),15,TEXT);
            }
            LinearLayout options=menuCard();
            if(members.size()>1) {
                for(JSONObject item:members) {
                    String id=item.optString("id");
                    if(id.equals(key) || !item.optBoolean("online")) continue;
                    profileAction(options,Symbol.Kind.ROTATE,"切换到"+("svc".equals(item.optString("role"))?"后台服务":"前台客户端"),id.substring(0,Math.min(id.length(),8)),()->{
                        prefs.edit().putString("endpoint"+machine,id).apply();
                        showTab(0);
                    });
                }
            }
            profileAction(options,Symbol.Kind.IMAGE,"传输分辨率",RESOLUTIONS[savedResolution(key)],()->{
                choose("传输画质，不改变远端显示器",RESOLUTIONS,n->{
                    saveResolution(key,n);
                    showTab(0);
                });
            });
            profileAction(options,Symbol.Kind.DISPLAY,"远端显示器",DISPLAY_MATCH[savedDisplayMatch(key)?1:0],()->{
                choose("临时更改远端系统分辨率和缩放",DISPLAY_MATCH,n->{
                    prefs.edit().putBoolean("matchRemoteDisplay"+key,n==1).apply();
                    showTab(0);
                });
            });
            profileAction(options,Symbol.Kind.SETTINGS,"连接线路",ROUTES[prefs.getInt("route"+key,0)],()->{
                guidePanel.removeAllViews();
                detail("连接线路",guidePanel);
                LinearLayout routes=menuCard();
                for(int i=0;i<ROUTES.length;i++){
                    final int routeIndex=i;
                    profileAction(routes,Symbol.Kind.SETTINGS,ROUTES[i],i==prefs.getInt("route"+key,0)?"当前线路":"",()->{
                        prefs.edit().putInt("route"+key,routeIndex).apply();
                        showTab(0);
                        toast("已选择"+ROUTES[routeIndex]);
                    });
                }
            });
            profileAction(options,Symbol.Kind.PIN,pinned?"取消置顶":"置顶设备","",()->{
                SharedPreferences.Editor edit=prefs.edit();
                for(JSONObject item:members) edit.remove("pin"+item.optString("id"));
                edit.putBoolean("pin"+machine,!pinned).apply();
                showTab(0);
            });
            profileAction(options,Symbol.Kind.CLIP,"复制公钥",key.substring(0,Math.min(key.length(),8))+"…",()->{copy(key);toast("已复制设备公钥");});
            profileAction(options,Symbol.Kind.REFRESH,"恢复连接默认值","画质、分辨率、色彩、触控与线路",()->{
                prefs.edit().remove("quality"+key).remove("resolution"+key).remove("matchRemoteDisplay"+key).remove("direct"+key).remove("color"+key).remove("route"+key).apply();
                showTab(0);
                toast("已恢复默认值");
            });
        });
        box.setOnClickListener(v->{
            if(!online) more.performClick();
            else connect(key,false);
        });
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
        field.setBackground(shape(Color.WHITE,12));
        field.setPadding(dp(16),0,dp(16),0);
        assistance.addView(field,-1,dp(54));
        return field;
    }

    private void buildAssistance(LinearLayout list) {
        assistance=column();
        list.addView(assistance);
        assistance.setPadding(0,dp(18),0,0);
        label(assistance,"远控伙伴设备",20,TEXT);
        number=inputField("伙伴的设备 ID","输入对方的 12 位设备 ID");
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
                if(!machine.matches("[A-F0-9]{12}") || !crossAssistSupported || user==0 || connState!=1) {
                    number.requestFocus();
                    return;
                }
                assistCode=null;
                connect(machine,false,true);
                return;
            }
            String key=target.optString("id");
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
        style(submit,BLUE,12);
        submit.setTextColor(Color.WHITE);
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(-1,dp(52));
        lp.topMargin=dp(24);
        submit.setLayoutParams(lp);
        label(assistance,"请在对方桌面端的「远程协助」中查看设备 ID。不同账号也能协助，由对方确认。",13,SUB);
    }

    private String assistNumber() {
        return number.getText().toString().trim().replace(" ","").toUpperCase(java.util.Locale.ROOT);
    }

    private JSONObject findTarget() {
        String value=assistNumber();
        match.setTextColor(SUB);
        if(!value.matches("[A-F0-9]{12}")) {
            match.setText(value.isEmpty()?"请输入对方电脑的设备 ID":"设备 ID 应为 12 位数字或 A–F 字母");
            return null;
        }
        JSONObject result=null;
        for(int i=0;i<peers.length();i++) {
            JSONObject d=peers.optJSONObject(i);
            if(d==null || d.optBoolean("controllerOnly") || !value.equals(d.optString("number")) || "svc".equals(d.optString("role"))) continue;
            if(result!=null) {match.setText("设备 ID 不唯一，请核对");return null;}
            result=d;
        }
        if(result==null) {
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
    private Workbench work;
    private LinearLayout menuCard() {
        LinearLayout box=lightCard(guidePanel);
        box.setPadding(dp(4),dp(4),dp(4),dp(4));
        return box;
    }
    private String lastSpeed(String key) {
        return prefs.contains("speed"+key)?"上次 "+prefs.getString("speed"+key,""):"4 MiB";
    }
    private boolean available(String key) {
        for(int i=0;i<peers.length();i++){
            JSONObject d=peers.optJSONObject(i);
            if(d!=null && !key.equals(identity.getText().toString()) && key.equals(d.optString("id")) && d.optBoolean("online") && !d.optBoolean("controllerOnly")) return true;
        }
        toast(accountReady?"设备已离线或不可用":"正在更新设备列表，请稍后重试");
        return false;
    }
    private String toolName;
    private void speedResult(String key,String name,String result) {
        prefs.edit().putString("speed"+key,result).apply();
        restart();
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
        command(session,"open ["+JSONObject.quote(peer)+","+JSONObject.quote(PATHS[prefs.getInt("route"+peer,0)])+
                ","+JSONObject.quote(kind)+","+options+"]");
    }
    void sendTool(String message) {if (peer!=null && work.active()) command(session,message);}
    private Updates updateControl;
    @Override protected void onActivityResult(int request,int result,Intent data) {
        super.onActivityResult(request,result,data);
        if(request==Updates.INSTALL_SETTINGS) { if(updateControl!=null) updateControl.afterInstallPermission(); return; }
        if(work!=null) work.picked(request,result,data);
    }

    private void renderPeers() {
        devices.removeAllViews();
        if(tab==1) {findTarget();return;}
        if(tab==2 || inDetail) return;
        if(accountReady && user==0 && peers.length()==0){lightButton(devices,"登录 GDesk · 关联设备",this::openAccount);}
        String query=search.getText().toString().trim().toLowerCase(java.util.Locale.ROOT);
        java.util.Map<String,java.util.List<JSONObject>> groups=new java.util.LinkedHashMap<>();
        for(int i=0;i<peers.length();i++) {
            JSONObject d=peers.optJSONObject(i);
            if(d==null || d.optString("id").equals(identity.getText().toString())) continue;
            String machine=d.isNull("machine")?"":d.optString("machine");
            if(machine.isEmpty()) machine=d.optString("id");
            groups.computeIfAbsent(machine,k->new java.util.ArrayList<>()).add(d);
        }
        String localId=identity.getText().toString();
        if(!localId.isEmpty()) {
            java.util.Map<String,Object> info=new java.util.HashMap<>();
            info.put("id",localId);
            info.put("name",android.os.Build.MODEL);
            info.put("controllerOnly",true);
            info.put("online",accountReady);
            groups.put(localId,java.util.Collections.singletonList(new JSONObject(info)));
        }
        int total=0;
        for(int section=0;section<2;section++) {
            int count=0;
            TextView heading=null;
            for(int priority=0;priority<2;priority++) {
                for(java.util.Map.Entry<String,java.util.List<JSONObject>> entry:groups.entrySet()) {
                    String machine=entry.getKey();
                    java.util.List<JSONObject> members=entry.getValue();
                    String preferred=prefs.getString("endpoint"+machine,"");
                    boolean pinned=prefs.getBoolean("pin"+machine,false), matches=false;
                    int best=-1;
                    JSONObject selected=null;
                    for(JSONObject d:members) {
                        String id=d.optString("id");
                        pinned|=prefs.getBoolean("pin"+id,false);
                        matches|=(id.equals(localId) && "本机".contains(query)) || (d.optString("name")+" "+id+" "+machine).toLowerCase(java.util.Locale.ROOT).contains(query);
                        int score=(d.optBoolean("online")?4:0)+(preferred.equals(id)?2:0)+("svc".equals(d.optString("role"))?1:0);
                        if(score>best) {best=score;selected=d;}
                    }
                    if(!matches || (pinned?0:1)!=priority || (best>=4?0:1)!=section) continue;
                    if(scope==1 && section==1 || scope==2 && !pinned) continue;
                    if(heading==null) {
                        heading=label(devices,"",13,SUB);
                        heading.setPadding(dp(2),dp(10),0,dp(12));
                    }
                    heading.setText((section==0?"在线设备  ":"离线设备  ")+(++count));
                    deviceCard(machine,members,selected,pinned,total++);
                }
            }
        }
        if (total==0 && connState==1) {
            label(devices,groups.isEmpty()?"还没有可控电脑":"没有匹配的设备",17,TEXT);
            label(devices,groups.isEmpty()?"请在电脑登录同一账号。移动端仅可发起连接。":"请检查设备状态、筛选条件或搜索内容。",14,SUB);
        }
    }

    private void choose(String title, String[] items, java.util.function.IntConsumer selected) {
        dialog = new android.app.AlertDialog.Builder(this).setTitle(title)
                .setItems(items,(d,i)->selected.accept(i)).show();
    }

    private void connect(String key, boolean only) {
        connect(key,only,false);
    }

    private void connect(String key, boolean only, boolean byAssistId) {
        if(!byAssistId && !available(key)) {assistCode=null;return;}
        crossAssistRequest=byAssistId;
        if(inDetail) showTab(0);
        getSystemService(android.view.inputmethod.InputMethodManager.class).hideSoftInputFromWindow(home.getWindowToken(),0);
        peer = key;
        route = delay = issue = "";
        mediaEnabled = mediaBusy = paused = blocked = hasFrame = mac = waitingCopy = false;
        tools.setVisibility(View.GONE);
        screens = new JSONArray();
        quality = Math.max(0, Math.min(QUALITY.length-1,prefs.getInt("quality"+key,1)));
        resolution = savedResolution(key);
        matchRemoteDisplay = savedDisplayMatch(key);
        sentVideoMode = "";
        color = prefs.getInt("color"+key,0);
        pad.pointer.direct = prefs.getBoolean("direct"+key,false);
        pad.pointer.x = pad.pointer.y = .5f;
        panel.setVisibility(View.GONE);
        handle.setVisibility(View.GONE);
        rail.setVisibility(View.VISIBLE);
        setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
        setWatch(only);
        resetZoom();
        path.setText("正在连接…");
        waiting.setText("正在连接远程桌面…");
        waiting.setVisibility(View.VISIBLE);
        showHome(false);
        remote.setVisibility(View.VISIBLE);
        remote.setKeepScreenOn(true);
        immersive();
        requestDesktop();
    }

    // A SurfaceView can already have a live surface while its parent is hidden.
    private boolean requested;
    private void requestDesktop() {
        if (requested || peer==null || work.active() || surface==null || !surface.isValid()) return;
        requested=true;
        String options=settings();
        sentVideoMode=options;
        if (crossAssistRequest) startRequest("Assist",options);
        else if (assistCode==null) startRequest("Desktop",options);
        else {
            startRequest("Assist",options.substring(0,options.length()-1)+",\"code\":"+JSONObject.quote(assistCode)+"}");
            assistCode=null;
        }
        path.setText("正在建立会话…");
    }

    private void setWatch(boolean only) {
        if (only) { pad.release(); keyboard.close(); }
        viewOnly = only;
        if(only)mediaBusy=false;
        waitingCopy = false;
        updateControls();
        pad.invalidate();
    }

    private void showStatus() {
        ready = hasFrame && !paused;
        waiting.setVisibility(ready?View.GONE:View.VISIBLE);
        if (paused) waiting.setText(issue.isEmpty()?"画面暂停":issue);
        String state = paused ? (issue.isEmpty() ? "画面暂停" : issue) :
                !hasFrame ? "等待画面" : width+"×"+height+delay;
        path.setText(route+"  "+state+(viewOnly ? " · 观看" : blocked ? " · 输入受限" : ""));
        pad.invalidate();
    }

    private ScrollView panel;
    private LinearLayout rail;
    private TextView handle;
    private Button mouse;
    private static final int TILE=0xff49515d, ACTIVE=0xff3279f6;

    private Button tile(LinearLayout row,String title,Symbol.Kind icon,Runnable action) {
        Button b=button(row,title,action);
        b.setTextSize(11);
        b.setTextColor(Color.WHITE);
        b.setGravity(Gravity.CENTER);
        b.setPadding(0,dp(10),0,dp(6));
        b.setCompoundDrawablePadding(dp(4));
        b.setCompoundDrawables(null,new Symbol(icon,dp(21)),null,null);
        style(b,row==rail?Color.TRANSPARENT:TILE,10);
        LinearLayout.LayoutParams lp=new LinearLayout.LayoutParams(row==rail?-1:0,row==rail?0:dp(66),1);
        lp.setMargins(dp(2),dp(2),dp(2),dp(2));
        row.updateViewLayout(b,lp);
        return b;
    }

    private void setting(LinearLayout group,String title,Symbol.Kind icon,Runnable action) {
        Button b=button(group,title,action);
        b.setTextColor(Color.WHITE);
        b.setTextSize(15);
        b.setGravity(Gravity.CENTER_VERTICAL|Gravity.START);
        b.setCompoundDrawablePadding(dp(12));
        b.setCompoundDrawables(new Symbol(icon,dp(21)),null,null,null);
        style(b,TILE,10);
        b.getLayoutParams().width=-1;
    }

    private void updateControls() {
        style(mode,pad.pointer.direct?ACTIVE:TILE,9);
        style(mouse,!pad.pointer.direct?ACTIVE:TILE,9);
        style(watch,viewOnly?ACTIVE:TILE,10);
        style(soundButton,listening?ACTIVE:TILE,10);
        mode.setEnabled(!viewOnly);
        mouse.setEnabled(!viewOnly);
    }

    private void toggleInput() {
        pad.release();
        pad.pointer.direct=!pad.pointer.direct;
        if(peer!=null) prefs.edit().putBoolean("direct"+peer,pad.pointer.direct).apply();
        updateControls();
        pad.invalidate();
    }

    private void sessionMenu() {
        rail=column();
        rail.setBackgroundColor(0xed080b10);
        stage.addView(rail,new FrameLayout.LayoutParams(dp(72),-1,Gravity.END));
        panel=new ScrollView(this);
        panel.setBackgroundColor(0xfa303844);
        panel.setClickable(true);
        FrameLayout.LayoutParams layout=new FrameLayout.LayoutParams(dp(304),-1,Gravity.END);
        layout.setMarginEnd(dp(72));
        stage.addView(panel,layout);
        panel.setVisibility(View.GONE);
        tile(rail,"操作",Symbol.Kind.SETTINGS,()->{
            panel.setVisibility(panel.isShown()?View.GONE:View.VISIBLE);
            panel.scrollTo(0,0);
        });
        tile(rail,"键盘",Symbol.Kind.KEYBOARD,this::keyboard);
        tile(rail,"显示桌面",Symbol.Kind.DESKTOP,()->{
            if(mac) chord(122); else chord(91,68);
        });
        tile(rail,"所有窗口",Symbol.Kind.WINDOWS,()->{
            if(mac) chord(17,38); else chord(91,9);
        });
        tile(rail,"收起 ›",Symbol.Kind.FIT,this::foldRail);
        handle=new TextView(this);
        handle.setText("‹");
        handle.setTextSize(30);
        handle.setContentDescription("展开远控工具");
        handle.setTextColor(Color.WHITE);
        handle.setGravity(Gravity.CENTER);
        style(handle,0xbb202733,12);
        handle.setOnClickListener(v->{
            handle.setVisibility(View.GONE);
            rail.setVisibility(View.VISIBLE);
        });
        stage.addView(handle,new FrameLayout.LayoutParams(dp(32),dp(74),Gravity.END|Gravity.CENTER_VERTICAL));
        handle.setVisibility(View.GONE);
        LinearLayout content=column();
        content.setPadding(dp(9),dp(8),dp(9),dp(12));
        panel.addView(content);
        LinearLayout quick=row(content);
        tile(quick,"退出远控",Symbol.Kind.EXIT,this::restart);
        tile(quick,"旋转屏幕",Symbol.Kind.ROTATE,()->{
            boolean landscape=remote.getWidth()>remote.getHeight();
            foldRail();
            setRequestedOrientation(landscape?ActivityInfo.SCREEN_ORIENTATION_PORTRAIT:ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
        });
        soundButton=tile(quick,"声音",Symbol.Kind.SOUND,()->{
            listening=!listening;
            updateControls();
            command(session,"{\"Sound\":"+listening+"}");
        });
        watch=tile(quick,"仅观看",Symbol.Kind.EYE,()->{setWatch(!viewOnly); showStatus();});
        path=label(content,"",13,0xffcdd9ee);
        path.setGravity(Gravity.CENTER);
        LinearLayout inputs=row(content);
        mode=button(inputs,"屏幕触控",this::toggleInput);
        mouse=button(inputs,"鼠标指针",this::toggleInput);
        for(Button b:new Button[]{mode,mouse}) {
            grow(b);
            b.setTextColor(Color.WHITE);
            b.setPadding(0,0,0,0);
        }
        mode.setOnClickListener(v->{if(!pad.pointer.direct) toggleInput();});
        mouse.setOnClickListener(v->{if(pad.pointer.direct) toggleInput();});
        tools=column();
        content.addView(tools);
        toolbar(tools);
    }

    private void toolbar(LinearLayout bar) {
        setting(bar,"剪贴板",Symbol.Kind.CLIP,this::clipboard);
        setting(bar,"画质",Symbol.Kind.IMAGE,()->choose(QUALITY[quality],QUALITY,n->{
            quality=n;
            prefs.edit().putInt("quality"+peer,n).apply();
            applyVideoMode();
        }));
        setting(bar,"传输分辨率",Symbol.Kind.DISPLAY,()->choose(
                "传输画质，不改变远端显示器",RESOLUTIONS,n->{
            resolution=n;
            saveResolution(peer,n);
            applyVideoMode();
        }));
        setting(bar,"远端显示器",Symbol.Kind.DISPLAY,()->choose(
                "临时更改远端系统分辨率和缩放",DISPLAY_MATCH,n->{
            matchRemoteDisplay=n==1;
            prefs.edit().putBoolean("matchRemoteDisplay"+peer,matchRemoteDisplay).apply();
            applyVideoMode();
        }));
        setting(bar,"屏幕",Symbol.Kind.DISPLAY,()->{
            String[] items=new String[screens.length()];
            for (int i=0;i<items.length;i++) items[i]=screens.optJSONArray(i).optString(1);
            choose("切换显示器",items,n->{
                pad.release();
                resetZoom();
                command(session,"{\"Screen\":"+screens.optJSONArray(n).optLong(0)+"}");
            });
        });
        setting(bar,"色彩",Symbol.Kind.COLOR,()->choose(COLORS[color],COLORS,n->{
            color=n;
            prefs.edit().putInt("color"+peer,n).apply();
            sendColor();
        }));
        setting(bar,"适应屏幕",Symbol.Kind.FIT,this::resetZoom);
        setting(bar,"刷新画面",Symbol.Kind.REFRESH,()->command(session,"\"Refresh\""));
        setting(bar,"黑屏帮助",Symbol.Kind.HELP,()->dialog=new android.app.AlertDialog.Builder(this)
            .setTitle("已连接但画面全黑？")
            .setMessage("远端显示器可能已休眠。在控制模式下选择「滑动鼠标」，单指轻滑尝试唤醒。也可以刷新画面或切换显示器。")
            .setPositiveButton("知道了",null).show());
    }

    private void sendColor() { command(session,"{\"Color\":\""+COLOR_IDS[color]+"\"}"); }
    private void copy(String text) {
        getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText("GDesk",text));
    }
    void toast(String text) { Toast.makeText(this,text,Toast.LENGTH_SHORT).show(); }
    private boolean canInput() {
        if (viewOnly || !ready || blocked) {
            toast(viewOnly ? "仅观看模式下无法输入" : blocked ? "远端限制了输入" : "请等待画面恢复");
            return false;
        }
        return true;
    }
    boolean sendText(String text, boolean paste) {
        if (!canInput()) return false;
        if (text.isEmpty() || text.length()>100000) {toast("请发送 1 至 10 万字符的文本"); return false;}
        command(session,"{\"Clipboard\":"+JSONObject.quote(text)+"}");
        if (paste) chord(mac ? 91 : 17,86);
        return true;
    }
    private void clipboard() {
        if (!canInput()) return;
        choose("剪贴板",new String[]{mediaEnabled?"发送手机文本、图片或文件":"发送手机文本","从电脑读取到手机","输入文字并粘贴"},i->{
            if(mediaBusy){toast("剪贴板传输中");return;}
            if (!canInput()) return;
            if (i==0) {
                ClipData data=getSystemService(ClipboardManager.class).getPrimaryClip();
                CharSequence text=data==null || data.getItemCount()==0 ? null : data.getItemAt(0).getText();
                if(mediaEnabled && data!=null && data.getItemCount()>0 && data.getItemAt(0).getUri()!=null){
                    if(data.getItemCount()!=1){toast("请一次发送一个文件");return;}
                    android.net.Uri uri=data.getItemAt(0).getUri();
                    if(!"content".equals(uri.getScheme())){toast("不支持此链接");return;}
                    long id=session;
                    mediaBusy=true;
                    CLIPS.execute(()->{
                        try{
                            boolean image=ClipFiles.image(this,uri);
                            byte[] payload=ClipFiles.read(this,uri,image);
                            if(id==session && mediaBusy && sendMedia(id,image?2:32,payload))return;
                        }catch(Exception ignored){}
                        runOnUiThread(()->{if(id==session){mediaBusy=false;toast("发送失败，请检查访问权限和大小（8 MiB 以内）");}});
                    });
                } else if (text==null) toast("手机剪贴板没有文本");
                else sendText(text.toString(),false);
            } else if (i==1) {
                if(mediaEnabled){mediaBusy=true;command(session,"clip-fetch");return;}
                waitingCopy=true;
                command(session,"\"Copy\"");
                long id=session;
                pad.postDelayed(()->{
                    if (session==id && waitingCopy) {waitingCopy=false; toast("未收到远端文本");}
                },5000);
            } else openKeyboard(0);
        });
    }
    void chord(int... keys) {
        if (!canInput()) return;
        for (int k:keys) command(session,"{\"Key\":["+k+",true]}");
        for (int i=keys.length-1;i>=0;i--) command(session,"{\"Key\":["+keys[i]+",false]}");
    }
    private void keyboard() { openKeyboard(1); }

    private void foldRail() {
        panel.setVisibility(View.GONE);
        rail.setVisibility(View.GONE);
        handle.setVisibility(View.VISIBLE);
    }

    private void openKeyboard(int page) {
        if (!canInput()) return;
        pad.release();
        foldRail();
        handle.setVisibility(View.GONE);
        keyboard.open(mac,page);
    }

    void keyboardClosed() {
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
                View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
        }
    }

    private void resetZoom() {
        zoom=1;
        offsetX=offsetY=0;
        fit();
    }

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        prefs = getSharedPreferences("identity", MODE_PRIVATE);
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
            v.setPadding(i.getSystemWindowInsetLeft(), i.getSystemWindowInsetTop(),
                    i.getSystemWindowInsetRight(), i.getSystemWindowInsetBottom());
            if(android.os.Build.VERSION.SDK_INT>=30 && remote.isShown()
                    && !i.isVisible(WindowInsets.Type.ime()) && i.isVisible(WindowInsets.Type.navigationBars()))
                v.post(this::immersive);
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
        stage = new FrameLayout(this);
        stage.setBackgroundColor(Color.BLACK);
        remote.addView(stage, new LinearLayout.LayoutParams(-1,0,1));
        video = new SurfaceView(this);
        stage.addView(video);
        stage.addView(pad);
        waiting=new TextView(this);
        waiting.setGravity(Gravity.CENTER);
        waiting.setTextColor(MUTED);
        waiting.setTextSize(15);
        stage.addView(waiting,new FrameLayout.LayoutParams(-1,-2,Gravity.CENTER));
        sessionMenu();
        keyboard=new RemoteKeyboard(this);
        remote.addView(keyboard,new LinearLayout.LayoutParams(-1,-2));
        stage.addOnLayoutChangeListener((v,l,t,r,b,ol,ot,or,ob) -> {
            if(r-l!=or-ol || b-t!=ob-ot) {
                stage.post(this::fit);
                stage.post(this::requestDesktop);
                stage.removeCallbacks(updateViewportMode);
                stage.postDelayed(updateViewportMode, 250);
            }
        });
        video.getHolder().addCallback(new SurfaceHolder.Callback() {
            public void surfaceCreated(SurfaceHolder h) {
                surface = h.getSurface();
                requestDesktop();
            }
            public void surfaceChanged(SurfaceHolder h, int f, int w, int y) {}
            public void surfaceDestroyed(SurfaceHolder h) {
                surface = null;
                if (peer != null && !work.active()) restart();
            }
        });
        setContentView(root);
    }

    private void fit() {
        int panelWidth=Math.min(dp(316),Math.max(dp(200),stage.getWidth()-dp(72)));
        if(panel.getLayoutParams().width!=panelWidth) {
            panel.getLayoutParams().width=panelWidth;
            panel.requestLayout();
        }
        float scale = Math.min(stage.getWidth()/(float)displayWidth, stage.getHeight()/(float)displayHeight);
        if (scale <= 0) return;
        int w = Math.round(displayWidth*scale*zoom), h = Math.round(displayHeight*scale*zoom);
        float dx=Math.max(0,(w-stage.getWidth())/2f), dy=Math.max(0,(h-stage.getHeight())/2f);
        offsetX=Math.max(-dx,Math.min(dx,offsetX));
        offsetY=Math.max(-dy,Math.min(dy,offsetY));
        for (View layer:new View[]{video,pad}) {
            ViewGroup.LayoutParams old=layer.getLayoutParams();
            if (old.width!=w || old.height!=h)
                layer.setLayoutParams(new FrameLayout.LayoutParams(w,h,Gravity.CENTER));
            layer.setTranslationX(offsetX);
            float dock=keyboard.isShown()?Math.max(0,(stage.getHeight()-h)/2f):0;
            layer.setTranslationY(offsetY+dock);
        }
    }

    @Override protected void onStart() {
        super.onStart();
        foreground = true;
        if (session==0) restart();
    }
    @Override protected void onStop() {
        foreground = false;
        if (!work.keepAliveInBackground() || isFinishing()) restart();
        super.onStop();
    }
    @Override public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (!focus && pad != null) pad.release();
        if (focus && remote!=null && remote.isShown()) immersive();
    }
    @Override public void onBackPressed() {
        if (keyboard.isShown()) {keyboard.close(); return;}
        if (panel.isShown()) {panel.setVisibility(View.GONE); return;}
        if (work.active() && work.up()) return;
        if (peer != null) restart();
        else if(inDetail) showTab(tab);
        else if(tab!=0) showTab(0);
        else super.onBackPressed();
    }

    private void showHome(boolean show) {
        if(show && android.os.Build.VERSION.SDK_INT>=30 && getWindow().getInsetsController()!=null)
            getWindow().getInsetsController().show(WindowInsets.Type.systemBars());
        home.setVisibility(show?View.VISIBLE:View.GONE);
        boolean light=show || work.active();
        ((View)home.getParent()).setBackgroundColor(light?PAPER:Color.BLACK);
        getWindow().getDecorView().setSystemUiVisibility(light?
            View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR:0);
        getWindow().setStatusBarColor(light?PAPER:BG);
        getWindow().setNavigationBarColor(light?PAPER:BG);
    }

    private void reset() {
        keyboard.close();
        pad.release();
        if (dialog!=null) {dialog.dismiss(); dialog=null;}
        listening=false;
        assistCode=null;
        crossAssistRequest=false;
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
        ready = false;
        peer = null;
        requested=false;
        remote.setVisibility(View.GONE);
        remote.setKeepScreenOn(false);
        setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
        showHome(true);
        devices.removeAllViews();
    }
    void restart() {
        reset();
        if (!foreground) return;
        connState = 0;
        connError = "";
        updateConnBanner();
        refreshAccount();
        renderConnectionAudit();
        final long id = session = NEXT.incrementAndGet();
        NETWORK.execute(() -> {
            if (id != session) return;
            try { runClient(id, seed); }
            finally {
                if (decoder != null) { decoder.close(); decoder = null; }
                if (audio!=null) {audio.close(); audio=null;}
                fail(id, "连接已断开");
            }
        });
    }
    private void fail(long id, String reason) {
        runOnUiThread(() -> {
            if (session != id) return;
            if (work != null && work.active() && work.retainedNotice) return;
            reset();
            connState = 2;
            connError = reason == null ? "连接已断开" : reason.trim();
            updateConnBanner();
            refreshAccount();
            renderConnectionAudit();
        });
    }

    // Called synchronously by JNI on NETWORK. Never send access units to the UI thread.
    private void event(long id, String message, byte[] data) {
        if (session != id) { command(id, "stop"); return; }
        try {
            if(message.startsWith("media ")){
                if(!mediaBusy)return;
                int kind=Integer.parseInt(message.substring(6));
                CLIPS.execute(()->{
                    try{
                        ClipData clip=kind==6?null:ClipFiles.receive(this,kind,data);
                        runOnUiThread(()->{
                            if(id!=session || !mediaBusy)return;
                            mediaBusy=false;
                            if(viewOnly || !foreground)return;
                            if(clip==null)toast(new String(data,java.nio.charset.StandardCharsets.UTF_8));
                            else try{
                                getSystemService(ClipboardManager.class).setPrimaryClip(clip);
                                toast("已写入手机剪贴板");
                            }catch(Exception ex){toast("剪贴板写入失败");}
                        });
                    }catch(Exception ex){
                        runOnUiThread(()->{if(id==session){mediaBusy=false;toast("剪贴板读取失败");}});
                    }
                });
            } else if (message.equals("audio")) {
                if (!listening) return;
                try {
                    if (audio==null) audio=new Sound();
                    audio.push(data);
                } catch (Exception ex) {
                    listening=false;
                    command(id,"{\"Sound\":false}");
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
                if (decoder != null) { decoder.close(); decoder = null; }
                runOnUiThread(() -> {
                    if (session != id) return;
                    pad.release();
                    hasFrame = ready = false;
                    width = w;
                    height = h;
                    displayWidth = sw;
                    displayHeight = sh;
                    fit();
                });
                decoder = new Decoder(surface, w, h, data, new Runnable() {
                    boolean first = true;
                    public void run() {
                        command(id, "ack " + parts[1]);
                        if (first) {
                            first = false;
                            runOnUiThread(() -> {
                                if (id != session) return;
                                hasFrame=true;
                                showStatus();
                            });
                        }
                    }
                }, ex -> fail(id, "解码失败 " + ex));
            } else if (message.equals("frame")) decoder.push(data);
            else if (message.startsWith("termScreen ")) {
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
        if (s.startsWith("id ")) {identity.setText(s.substring(3));renderPeers();}
        if (s.startsWith("error ")) fail(id, s.substring(6));
        if (s.equals("revoked")) fail(id, "本机权限已撤销，请联系管理员");
        if (s.startsWith("speed ") && work.active()) {
            speedResult(peer,toolName,s.substring(6));
            return;
        }
        if (work.active() && work.update(s)) return;
        if (s.startsWith("path ")) {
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
        if (s.startsWith("screens ")) {
            waiting.setText("正在接收桌面画面…");
            Object info = new JSONTokener(s.substring(8)).nextValue();
            if (info instanceof JSONObject) {
                JSONObject obj = (JSONObject)info;
                screens=obj.getJSONArray("screens");
                mac=obj.optBoolean("mac");
                mediaEnabled=obj.optBoolean("clip_files");
            } else screens=new JSONArray(s.substring(8));
            tools.setVisibility(View.VISIBLE);
            if (color!=0) sendColor();
        }
        if (s.startsWith("status ")) {
            JSONObject v = new JSONObject(s.substring(7));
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
            if (v.has("Blocked")) blocked=v.getBoolean("Blocked");
            if (v.has("Delay")) delay=" · "+v.optLong("Delay")+" ms";
            if (v.has("Clipboard") && waitingCopy && !viewOnly) {
                waitingCopy=false;
                String text=v.getString("Clipboard");
                if (text.isEmpty() || text.length()>100000) toast("远端剪贴板为空或超过 10 万字符");
                else { copy(text); toast("已复制远端文本"); }
            }
            showStatus();
        }
        if (s.startsWith("peers ")) {
            peers = new JSONArray(s.substring(6));
            connState = 1;
            connError = "";
            updateConnBanner();
            if(accountReady && prefs.getLong("authorizationUntil",0)<=System.currentTimeMillis()) refreshAccount();
            renderPeers();
        }
    }

    private final class Pad extends View {
        final Pointer pointer = new Pointer(s -> command(session, s),
                ViewConfiguration.get(Main.this).getScaledTouchSlop(), dp(36));
        final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        final Runnable hold = () -> pointer.hold();
        float span, midX, midY;
        boolean scaling;
        final Path arrow=new Path();
        Pad() {
            super(Main.this);
            arrow.moveTo(0,0);
            arrow.lineTo(1,23);
            arrow.lineTo(7,17);
            arrow.lineTo(12,27);
            arrow.lineTo(17,24.5f);
            arrow.lineTo(12,15);
            arrow.lineTo(21,15);
            arrow.close();
            paint.setStrokeJoin(Paint.Join.ROUND);
        }
        void release() {
            removeCallbacks(hold);
            if (peer != null) pointer.cancel();
        }
        @Override protected void onSizeChanged(int w, int h, int oldW, int oldH) {
            if (oldW > 0 && !scaling) release();
        }
        @Override protected void onDraw(Canvas c) {
            if (!ready || viewOnly) return;
            float x = pointer.x*getWidth(), y = pointer.y*getHeight();
            // Keep the tip at the actual click coordinate, including at the edges.
            float unit=getResources().getDisplayMetrics().density;
            c.save();
            c.translate(x,y);
            c.scale(x+22*unit>getWidth()?-unit:unit,y+28*unit>getHeight()?-unit:unit);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(3.5f);
            paint.setColor(0x66000000);
            c.drawPath(arrow,paint);
            paint.setStrokeWidth(2.4f);
            paint.setColor(0xff101723);
            c.drawPath(arrow,paint);
            paint.setStyle(Paint.Style.FILL);
            paint.setColor(Color.WHITE);
            c.drawPath(arrow,paint);
            c.restore();
        }
        @Override public boolean onTouchEvent(MotionEvent e) {
            if (!ready || viewOnly) return true;
            float x=e.getX(), y=e.getY();
            switch(e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    scaling=false;
                    pointer.down(x,y,getWidth(),getHeight());
                    postDelayed(hold, ViewConfiguration.getLongPressTimeout());
                    break;
                case MotionEvent.ACTION_POINTER_DOWN:
                    removeCallbacks(hold);
                    if (e.getPointerCount()==2) {
                        span=Math.max(1,(float)Math.hypot(x-e.getX(1),y-e.getY(1)));
                        midX=(x+e.getX(1))/2+getLeft()+getTranslationX();
                        midY=(y+e.getY(1))/2+getTop()+getTranslationY();
                        scaling=zoom>1;
                        pointer.second((y+e.getY(1))/2);
                    }
                    else release();
                    break;
                case MotionEvent.ACTION_MOVE:
                    if (e.getPointerCount()==2) {
                        float distance=Math.max(1,(float)Math.hypot(x-e.getX(1),y-e.getY(1)));
                        float cx=(x+e.getX(1))/2+getLeft()+getTranslationX();
                        float cy=(y+e.getY(1))/2+getTop()+getTranslationY();
                        if (Math.abs(distance-span)>dp(12)) scaling=true;
                        if (scaling) {
                            float next=Math.max(1,Math.min(4,zoom*distance/span));
                            offsetX+=cx-midX+(midX-stage.getWidth()/2f-offsetX)*(1-next/zoom);
                            offsetY+=cy-midY+(midY-stage.getHeight()/2f-offsetY)*(1-next/zoom);
                            zoom=next;
                            span=distance;
                            fit();
                        } else pointer.wheel((y+e.getY(1))/2);
                        midX=cx;
                        midY=cy;
                    }
                    else pointer.move(x,y,getWidth(),getHeight());
                    break;
                case MotionEvent.ACTION_UP:
                    removeCallbacks(hold);
                    pointer.move(x,y,getWidth(),getHeight());
                    pointer.up();
                    break;
                case MotionEvent.ACTION_CANCEL: release(); break;
            }
            invalidate();
            return true;
        }
    }
}
