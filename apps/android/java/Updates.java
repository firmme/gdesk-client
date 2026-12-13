package fun.gblg.udphole;

import android.app.AlertDialog;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.widget.*;
import java.io.*;
import java.net.*;
import org.json.*;

final class Updates {
    private static final String APK="GDesk-Android-arm64.apk";
    private static final String API="https://api.github.com/repos/firmme/gdesk-client/releases/latest";
    private final Main app;
    private final TextView status;
    private final String version;
    private boolean checking;

    Updates(Main app,LinearLayout parent,SharedPreferences prefs,String version) {
        this.app=app;
        this.version=version;
        CheckBox automatic=new CheckBox(app);
        automatic.setText("启动时自动检查更新");
        automatic.setTextColor(Main.MUTED);
        automatic.setChecked(prefs.getBoolean("autoUpdate",true));
        automatic.setOnCheckedChangeListener((v,on)->prefs.edit().putBoolean("autoUpdate",on).apply());
        parent.addView(automatic);
        app.button(parent,"检查更新",()->check(true));
        status=app.label(parent,"当前版本 v"+version,13,Main.MUTED);
        if(automatic.isChecked()) check(false);
    }
    private void check(boolean manual) {
        if(checking){if(manual) app.toast("正在检查更新");return;}
        checking=true;
        status.setText("正在检查更新…");
        new Thread(()->{
            try {
                String tag=latest();
                app.runOnUiThread(()->finish(tag,tag==null?"已是最新版本":"发现新版本 "+tag,manual));
            } catch(Exception e) {
                app.runOnUiThread(()->finish(null,"检查失败，请检查网络或稍后重试",manual));
            }
        },"GDesk-update").start();
    }
    private void finish(String tag,String text,boolean manual) {
        checking=false;
        if(app.isFinishing() || app.isDestroyed()) return;
        status.setOnClickListener(null);
        status.setText(text);
        if(tag==null) {if(manual) app.toast(text);return;}
        Runnable download=()->{
            try {
                app.startActivity(new Intent(Intent.ACTION_VIEW,Uri.parse(
                    "https://github.com/firmme/gdesk-client/releases/download/"+tag+"/"+APK)));
            } catch(android.content.ActivityNotFoundException e){app.toast("请安装浏览器");}
        };
        status.setText(text+" · 点击下载");
        status.setOnClickListener(v->download.run());
        if(app.isForeground() || manual) new AlertDialog.Builder(app).setTitle(text)
            .setMessage("在浏览器下载 APK 后，打开文件确认安装。")
            .setPositiveButton("下载更新",(d,i)->download.run()).setNegativeButton("稍后",null).show();
    }
    static boolean newer(String tag,String current) {
        if(!tag.matches("v[0-9]+\\.[0-9]+\\.[0-9]+")) return false;
        String[] a=tag.substring(1).split("\\."),b=current.split("\\.");
        for(int i=0;i<3;i++){
            int cmp=Integer.compare(Integer.parseInt(a[i]),Integer.parseInt(b[i]));
            if(cmp!=0) return cmp>0;
        }
        return false;
    }
    private String latest() throws Exception {
        HttpURLConnection c=(HttpURLConnection)new URL(API).openConnection();
        c.setConnectTimeout(8000);
        c.setReadTimeout(10000);
        c.setRequestProperty("User-Agent","GDesk/"+version);
        try(BufferedReader reader=new BufferedReader(new InputStreamReader(c.getInputStream(),"UTF-8"))){
            StringBuilder json=new StringBuilder();
            String line;
            while((line=reader.readLine())!=null) json.append(line);
            JSONObject release=new JSONObject(json.toString());
            String tag=release.getString("tag_name");
            if(release.getBoolean("draft") || release.getBoolean("prerelease") || !newer(tag,version)) return null;
            JSONArray assets=release.getJSONArray("assets");
            for(int i=0;i<assets.length();i++)
                if(APK.equals(assets.getJSONObject(i).getString("name"))) return tag;
            throw new IOException("Missing APK");
        } finally {c.disconnect();}
    }
}
