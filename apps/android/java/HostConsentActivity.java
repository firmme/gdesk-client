package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Typeface;
import android.media.projection.*;
import android.os.*;
import android.provider.Settings;
import android.view.*;
import android.widget.*;

/** Non-exported and addressed to one live local offer. Neither this UI, permission
 * settings nor the system capture consent dialog are valid remote input targets. */
public final class HostConsentActivity extends Activity {
    private static final int CAPTURE=41,NOTIFY=42;
    private HostSession host;
    private boolean deciding,waitingSystem,noticesAsked,wantControl;
    private LinearLayout content;
    private ThemePalette palette;
    @Override protected void onCreate(Bundle saved){
        palette=new ThemePalette(ThemePalette.isDark(getSharedPreferences("identity",MODE_PRIVATE).getInt(ThemePalette.PREF,ThemePalette.AUTO),Main.systemDark(getResources().getConfiguration())));
        setTheme(palette.dark?android.R.style.Theme_Material_NoActionBar:android.R.style.Theme_Material_Light_NoActionBar);
        super.onCreate(saved);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        host=HostSession.promptFor(getIntent());
        if(host==null){finish();return;}
        host.attachPrompt(this);
        if(saved!=null){
            waitingSystem=saved.getBoolean("system");wantControl=saved.getBoolean("control");
            noticesAsked=saved.getBoolean("notices");deciding=saved.getBoolean("deciding");
        }
        ScrollView scroll=new ScrollView(this);scroll.setFillViewport(true);scroll.setBackgroundColor(palette.paper);
        content=new LinearLayout(this);content.setOrientation(LinearLayout.VERTICAL);content.setGravity(Gravity.CENTER_VERTICAL);
        int pad=dp(24);content.setPadding(pad,pad,pad,pad);scroll.addView(content);setContentView(scroll);
        render();
    }
    @Override protected void onSaveInstanceState(Bundle out){
        super.onSaveInstanceState(out);out.putBoolean("control",wantControl);out.putBoolean("notices",noticesAsked);
        out.putBoolean("system",waitingSystem);out.putBoolean("deciding",deciding);
    }
    private int dp(float v){return Math.round(v*getResources().getDisplayMetrics().density);}
    private void text(String msg,int size,boolean bold){
        TextView v=new TextView(this);v.setText(msg);v.setTextSize(size);v.setTextColor(bold?palette.text:palette.sub);
        if(bold)v.setTypeface(Typeface.DEFAULT,Typeface.BOLD);v.setPadding(0,dp(4),0,dp(8));content.addView(v);
    }
    private void button(String label,Runnable action) {
        Button b=new Button(this);b.setText(label);b.setAllCaps(false);b.setFilterTouchesWhenObscured(true);
        b.setOnClickListener(v->{if(isFinishing()||host==null||!host.same()||!hasWindowFocus()||!HostSession.unlocked(this))return;action.run();});
        content.addView(b,new LinearLayout.LayoutParams(-1,-2));
    }
    @Override protected void onResume(){super.onResume();if(content!=null)render();}
    private void render(){
        if(host==null||!host.same()||!HostSession.unlocked(this)){finish();return;}
        content.removeAllViews();
        text("GDesk  /  远程协助",14,true);
        if(waitingSystem||deciding||host.policy.phase==HostPolicy.Phase.STARTING){
            text("等待系统确认",24,true);text("屏幕录制授权只用于这一次连接。",16,false);
            button("取消共享",()->host.finish(true,"已取消共享"));return;
        }
        boolean upgrade=host.policy.upgrade;
        boolean control=upgrade||host.policy.requestedControl;
        if(!upgrade&&host.policy.phase!=HostPolicy.Phase.OFFER){finish();return;}
        text(upgrade?"允许对方操作手机？":control?"允许这次远程协助？":"共享手机画面？",26,true);
        text("发起设备："+host.displayName(),17,true);
        text("已认证设备标识："+host.identity(),13,false);
        text(control?"允许控制后，对方可以查看屏幕、点击和输入。你可以随时从系统通知停止共享。":"仅查看只传输画面。对方不能点击、输入或操作这台手机。",16,false);
        if(control && HostAccessibility.available()){
            button("本次允许控制",()->{if(upgrade)host.grantUpgrade();else choose(true);});
        }else if(control){
            text("要允许远程操作，请在系统辅助功能中手动开启「GDesk · 远程协助控制」；仅查看无需开启。",15,false);
            button("前往辅助功能设置",()->{
                try{startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS));}
                catch(ActivityNotFoundException e){Toast.makeText(this,"请在系统设置中打开辅助功能",Toast.LENGTH_SHORT).show();}
            });
        }
        if(upgrade)button("保持仅查看",host::declineUpgrade);
        else {button("本次仅查看",()->choose(false));button("拒绝",()->host.finish(true,"已拒绝协助"));}
    }
    private void choose(boolean control){
        if(deciding||waitingSystem)return;
        wantControl=control;
        if(!HostSession.liveNotice(this)){
            if(Build.VERSION.SDK_INT>=33 && !noticesAsked && checkSelfPermission("android.permission.POST_NOTIFICATIONS")!=PackageManager.PERMISSION_GRANTED){
                noticesAsked=true;deciding=true;requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"},NOTIFY);return;
            }
            new AlertDialog.Builder(this).setTitle("共享时需要显示通知").setMessage("请允许 GDesk 显示「正在共享屏幕」通知，以便随时停止共享。")
              .setPositiveButton("通知设置",(d,n)->startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE,getPackageName())))
              .setNegativeButton("取消",null).show();return;
        }
        startSystem();
    }
    @Override public void onRequestPermissionsResult(int request,String[] permissions,int[] grants){
        super.onRequestPermissionsResult(request,permissions,grants);
        if(request==NOTIFY){deciding=false;if(host==null || !host.same()){finish();return;}
            if(HostSession.liveNotice(this))startSystem();else render();}
    }
    private void startSystem(){
        if(!host.approveSystem(wantControl)){render();return;}
        try{
            MediaProjectionManager manager=getSystemService(MediaProjectionManager.class);
            // Controllers operate the display, not an arbitrary cropped app selection.
            Intent i=Build.VERSION.SDK_INT>=34 ? manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
                                               : manager.createScreenCaptureIntent();
            waitingSystem=true;startActivityForResult(i,CAPTURE);
        }catch(RuntimeException ex){host.finish(true,"系统不支持屏幕共享");}
    }
    @Override protected void onActivityResult(int request,int result,Intent data){
        super.onActivityResult(request,result,data);
        if(request!=CAPTURE)return;
        waitingSystem=false;
        if(host!=null && host.same())host.startCapture(this,result,data);
        finish();
    }
    @Override public void onBackPressed(){
        if(host!=null && host.same()) {
            if(host.policy.upgrade)host.declineUpgrade();else host.finish(true,"已取消请求");
        }
        finish();
    }
    @Override protected void onDestroy(){if(host!=null)host.detachPrompt(this);super.onDestroy();}
}
