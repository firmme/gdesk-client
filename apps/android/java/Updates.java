package fun.gblg.udphole;

import android.app.AlertDialog;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.Signature;
import android.net.Uri;
import android.provider.Settings;
import android.widget.*;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Arrays;
import org.json.*;

final class Updates {
    static final String APK="GDesk-Android-arm64.apk";
    static final int INSTALL_SETTINGS=7219;
    private static final long MAX_APK=64L*1024*1024;
    private static final String API="https://api.github.com/repos/firmme/gdesk-client/releases/latest";
    private static final String DOWNLOAD="https://github.com/firmme/gdesk-client/releases/download/";
    private static final String MIRROR_HOST="github.212900.xyz";
    private static final String MIRROR_API="https://github.212900.xyz/repos/firmme/gdesk-client/releases/latest";
    private static final String MIRROR_DOWNLOAD="https://github.212900.xyz/firmme/gdesk-client/releases/download/";
    private final SharedPreferences prefs;
    private final Button sourceSelector;
    private final ProgressBar progress;
    private AlertDialog downloadDialog;
    private ProgressBar dialogProgress;
    private TextView dialogStatus;
    private long checkGeneration;
    private final Main app;
    private final TextView status;
    private final String version;
    private boolean checking, downloading, ready;
    private enum CheckSource { STARTUP, PAGE, MANUAL }

    private static final class Release {
        final String tag, digest;
        final long size; final boolean mirror;
        Release(String tag,String digest,long size,boolean mirror) {
            this.tag=tag; this.digest=digest; this.size=size; this.mirror=mirror;
        }
    }

    Updates(Main app,LinearLayout parent,SharedPreferences prefs,String version) {
        this.app=app;
        this.version=version;
        this.prefs=prefs;
        Switch automatic=new Switch(app);
        automatic.setMinHeight(app.dp(52));
        automatic.setTrackTintList(android.content.res.ColorStateList.valueOf(0xffcadcf2));
        automatic.setThumbTintList(new android.content.res.ColorStateList(
            new int[][]{new int[]{android.R.attr.state_checked},new int[]{}},new int[]{Main.BLUE,0xff8999aa}));
        automatic.setText("启动时自动检查更新");
        automatic.setTextColor(Main.TEXT);
        automatic.setChecked(prefs.getBoolean("autoUpdate",true));
        automatic.setOnCheckedChangeListener((v,on)->prefs.edit().putBoolean("autoUpdate",on).apply());
        parent.addView(automatic);
        LinearLayout channelRow=new LinearLayout(app);
        channelRow.setOrientation(LinearLayout.HORIZONTAL);
        channelRow.setGravity(android.view.Gravity.CENTER_VERTICAL);
        TextView sourceLabel=new TextView(app); sourceLabel.setText("更新渠道"); sourceLabel.setTextColor(Main.TEXT); sourceLabel.setTextSize(14);
        channelRow.addView(sourceLabel,new LinearLayout.LayoutParams(0,app.dp(48),1));
        sourceSelector=new Button(app);
        sourceSelector.setAllCaps(false);
        sourceSelector.setTextColor(Main.BLUE);
        app.style(sourceSelector,0xffeaf3ff,12);
        sourceSelector.setStateListAnimator(null);
        sourceSelector.setPadding(app.dp(10),0,app.dp(10),0);
        sourceSelector.setText(channelName());
        sourceSelector.setContentDescription("更新渠道");
        channelRow.addView(sourceSelector,new LinearLayout.LayoutParams(app.dp(160),app.dp(48)));
        parent.addView(channelRow);
        app.lightButton(parent,"检查更新",()->check(CheckSource.MANUAL));
        progress=new ProgressBar(app,null,android.R.attr.progressBarStyleHorizontal);
        progress.setProgressTintList(android.content.res.ColorStateList.valueOf(Main.BLUE));
        progress.setMax(100);progress.setVisibility(android.view.View.GONE);
        parent.addView(progress,new LinearLayout.LayoutParams(-1,app.dp(8)));
        status=app.label(parent,"",14,Main.SUB);
        sourceSelector.setOnClickListener(v->new AlertDialog.Builder(app,android.R.style.Theme_Material_Light_Dialog_Alert).setTitle("更新渠道")
            .setSingleChoiceItems(new String[]{"GitHub","Cloudflare"},prefs.getBoolean("updateViaCloudflare",false)?1:0,(dialog,position)->{
                dialog.dismiss();
                if(downloading)return;
                boolean chosen=position==1;
                if(chosen==prefs.getBoolean("updateViaCloudflare",false))return;
                prefs.edit().putBoolean("updateViaCloudflare",chosen).apply();
                sourceSelector.setText(channelName());
                ready=false;check(CheckSource.PAGE);
            }).setNegativeButton("取消",null).show());
        cleanOldApks();
        if(automatic.isChecked()) check(CheckSource.STARTUP);
    }

    private void cleanOldApks() {
        final File cacheDir = app.getCacheDir();
        final String pkg = app.getPackageName();
        new Thread(() -> {
            try {
                File[] files = cacheDir.listFiles();
                if (files != null) {
                    long cutoff = System.currentTimeMillis() - 86_400_000L;
                    for (File f : files) {
                        String n = f.getName();
                        if (n.startsWith("gdesk-update-") && n.endsWith(".apk") && f.lastModified() < cutoff) {
                            f.delete();
                        }
                    }
                }
                File cached = new File(cacheDir, APK);
                if (cached.isFile()) {
                    PackageManager pm = app.getPackageManager();
                    PackageInfo installed = pm.getPackageInfo(pkg, 0);
                    PackageInfo next = pm.getPackageArchiveInfo(cached.getAbsolutePath(), 0);
                    if (next == null || next.getLongVersionCode() <= installed.getLongVersionCode()) {
                        cached.delete();
                    }
                }
            } catch (Throwable ignored) {}
        }, "GDesk-update-clean").start();
    }

    private boolean alive() { return !app.isFinishing() && !app.isDestroyed(); }
    private String channelName(){return prefs.getBoolean("updateViaCloudflare",false)?"Cloudflare  ▾":"GitHub  ▾";}

    void onPageOpened() { if(!checking && !downloading && !ready)check(CheckSource.PAGE); }

    private void check(CheckSource source) {
        if(downloading) { if(source==CheckSource.MANUAL) app.toast("正在下载更新"); return; }
        if(checking && source==CheckSource.MANUAL) app.toast("正在检查所选渠道…");
        // A slow GitHub request must never hold the channel selector hostage.
        // Ignore callbacks from the previous source even if they arrive later.
        final long generation=++checkGeneration;
        checking=true;ready=false;
        final boolean mirror=prefs.getBoolean("updateViaCloudflare",false);
        status.setOnClickListener(null);
        status.setText("正在检查 "+(mirror?"Cloudflare":"GitHub")+"…");
        new Thread(()->{
            try {
                Release release=latest(mirror);
                app.runOnUiThread(()->finishCheck(generation,release,release==null?"已是最新版本":"发现新版本 "+release.tag,source));
            } catch(Exception e) {
                app.runOnUiThread(()->finishCheck(generation,null,"检查失败，请切换渠道或稍后重试",source));
            }
        },"GDesk-update").start();
    }

    private void finishCheck(long generation,Release release,String text,CheckSource source) {
        if(generation!=checkGeneration || downloading || !alive())return;
        checking=false;
        status.setOnClickListener(null);
        status.setText(text);
        if(release==null) { if(source==CheckSource.MANUAL) app.toast(text); return; }
        status.setText(text+" · 点击更新");
        status.setOnClickListener(v->download(release));
        if(source==CheckSource.MANUAL || (source==CheckSource.STARTUP && app.isForeground())) new AlertDialog.Builder(app,android.R.style.Theme_Material_Light_Dialog_Alert).setTitle(text)
            .setMessage("通过 "+(release.mirror?"Cloudflare":"GitHub")+" 下载并验证 APK，随后打开系统安装确认。")
            .setPositiveButton("下载并安装",(d,i)->download(release)).setNegativeButton("稍后",null).show();
    }

    private void showDownloadProgress(String text,int percent){
        if(!alive())return;
        progress.setVisibility(android.view.View.VISIBLE);
        progress.setProgress(percent);status.setText(text);
        if(dialogProgress!=null)dialogProgress.setProgress(percent);
        if(dialogStatus!=null)dialogStatus.setText(text);
    }
    private void openDownloadProgress(){
        if(!alive() || !app.isForeground())return;
        LinearLayout body=new LinearLayout(app);body.setOrientation(LinearLayout.VERTICAL);
        body.setPadding(app.dp(24),app.dp(12),app.dp(24),app.dp(12));
        dialogProgress=new ProgressBar(app,null,android.R.attr.progressBarStyleHorizontal);dialogProgress.setMax(100);
        dialogProgress.setProgressTintList(android.content.res.ColorStateList.valueOf(Main.BLUE));
        body.addView(dialogProgress,new LinearLayout.LayoutParams(-1,app.dp(12)));
        dialogStatus=app.label(body,"正在连接下载源…",14,Main.SUB);
        downloadDialog=new AlertDialog.Builder(app,android.R.style.Theme_Material_Light_Dialog_Alert).setTitle("下载 GDesk 更新").setView(body)
            .setNegativeButton("后台下载",null).create();
        downloadDialog.setOnDismissListener(d->{downloadDialog=null;dialogProgress=null;dialogStatus=null;});
        downloadDialog.show();
    }
    private void finishDownload(){
        downloading=false;sourceSelector.setEnabled(true);
        if(downloadDialog!=null)downloadDialog.dismiss();
        progress.setVisibility(android.view.View.GONE);
    }
    private void download(Release release) {
        if(downloading)return;
        if(release.mirror!=prefs.getBoolean("updateViaCloudflare",false)){check(CheckSource.PAGE);return;}
        ++checkGeneration;checking=false;downloading=true;sourceSelector.setEnabled(false);
        ready=false;status.setOnClickListener(null);
        openDownloadProgress();showDownloadProgress("正在连接下载源…",0);
        new Thread(()->{
            try {
                stage(release);
                app.runOnUiThread(()->{
                    if(!alive())return;
                    finishDownload();ready=true;
                    status.setText("更新已校验 · 点击安装");
                    status.setOnClickListener(v->install());
                    if(app.isForeground()) install();
                });
            } catch(Exception e) {
                app.runOnUiThread(()->{
                    if(!alive())return;
                    finishDownload();
                    status.setText("下载或验证失败 · 点击重试");
                    status.setOnClickListener(v->download(release));
                });
            }
        },"GDesk-download").start();
    }

    void afterInstallPermission() {
        if(ready && app.getPackageManager().canRequestPackageInstalls()) install();
    }

    private void install() {
        if(!alive() || !ready) return;
        if(!app.getPackageManager().canRequestPackageInstalls()) {
            new AlertDialog.Builder(app,android.R.style.Theme_Material_Light_Dialog_Alert).setTitle("允许 GDesk 安装更新")
                .setMessage("Android 要求在系统设置里允许 GDesk 安装应用。返回后仍由你确认安装。")
                .setPositiveButton("打开设置",(d,i)->{
                    try {
                        app.startActivityForResult(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:"+app.getPackageName())),INSTALL_SETTINGS);
                    } catch(android.content.ActivityNotFoundException e) {
                        app.toast("请在系统设置中允许 GDesk 安装未知应用");
                    }
                }).setNegativeButton("稍后",null).show();
            return;
        }
        Uri uri=Uri.parse("content://"+app.getPackageName()+".update/"+APK);
        Intent intent=new Intent(Intent.ACTION_INSTALL_PACKAGE).setDataAndType(uri,"application/vnd.android.package-archive");
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {app.startActivity(intent);}
        catch(android.content.ActivityNotFoundException e) {app.toast("系统安装器不可用");}
        catch(SecurityException e) {app.toast("Android 未允许 GDesk 安装更新");}
    }

    static boolean newer(String tag,String current) {
        if(!tag.matches("v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)")) return false;
        String[] a=tag.substring(1).split("\\."),b=current.split("\\.");
        if(b.length!=3) return false;
        try {
            for(int i=0;i<3;i++){
                int cmp=Integer.compare(Integer.parseInt(a[i]),Integer.parseInt(b[i]));
                if(cmp!=0) return cmp>0;
            }
        } catch(NumberFormatException e) { return false; }
        return false;
    }

    static boolean trusted(URL u,boolean mirror) {
        String host=u.getHost();
        return "https".equals(u.getProtocol()) && u.getUserInfo()==null && (u.getPort()==-1 || u.getPort()==443)
            && (mirror ? MIRROR_HOST.equals(host) : ("github.com".equals(host) || "api.github.com".equals(host)
            || "release-assets.githubusercontent.com".equals(host) || "objects.githubusercontent.com".equals(host)));
    }

    private HttpURLConnection open(String url,boolean mirror) throws IOException {
        URL u=new URL(url);
        for(int i=0;i<=5;i++) {
            if(!trusted(u,mirror)) throw new IOException("Untrusted update redirect");
            HttpURLConnection c=(HttpURLConnection)u.openConnection();
            c.setInstanceFollowRedirects(false);
            c.setConnectTimeout(12000);
            c.setReadTimeout(20000);
            c.setRequestProperty("User-Agent","GDesk/"+version);
            int response=c.getResponseCode();
            if(response==200) return c;
            String location=c.getHeaderField("Location");
            c.disconnect();
            if(response<300 || response>=400 || location==null) throw new IOException("Update HTTP "+response);
            u=new URL(u,location);
        }
        throw new IOException("Too many update redirects");
    }

    private Release latest(boolean mirror) throws Exception {
        HttpURLConnection c=open(mirror?MIRROR_API:API,mirror);
        try(InputStream in=c.getInputStream(); ByteArrayOutputStream body=new ByteArrayOutputStream()) {
            byte[] buf=new byte[8192];
            for(int count;(count=in.read(buf))!=-1;) {
                if(body.size()+count>2097152) throw new IOException("Oversized metadata");
                body.write(buf,0,count);
            }
            JSONObject release=new JSONObject(new String(body.toByteArray(),StandardCharsets.UTF_8));
            String tag=release.getString("tag_name");
            if(release.getBoolean("draft") || release.getBoolean("prerelease") || !newer(tag,version)) return null;
            JSONArray assets=release.getJSONArray("assets");
            Release result=null;
            for(int i=0;i<assets.length();i++) {
                JSONObject asset=assets.getJSONObject(i);
                if(!APK.equals(asset.getString("name"))) continue;
                long size=asset.getLong("size");
                String digest=asset.getString("digest");
                if(result!=null || size<1 || size>MAX_APK || !digest.matches("sha256:[0-9a-f]{64}"))
                    throw new IOException("Invalid release asset");
                result=new Release(tag,digest.substring(7),size,mirror);
            }
            if(result==null) throw new IOException("Missing APK");
            return result;
        } finally {c.disconnect();}
    }

    private void stage(Release release) throws Exception {
        File part=File.createTempFile("gdesk-update-", ".apk",app.getCacheDir());
        try {
            HttpURLConnection c=open((release.mirror?MIRROR_DOWNLOAD:DOWNLOAD)+release.tag+"/"+APK,release.mirror);
            long size=0, lastReport=0, start=android.os.SystemClock.elapsedRealtime();
            MessageDigest digest=MessageDigest.getInstance("SHA-256");
            try(InputStream in=c.getInputStream();FileOutputStream out=new FileOutputStream(part)) {
                byte[] buf=new byte[65536];
                for(int n;(n=in.read(buf))!=-1;) {
                    size+=n;
                    if(size>release.size) throw new IOException("Oversized update");
                    digest.update(buf,0,n);
                    out.write(buf,0,n);
                    long now=android.os.SystemClock.elapsedRealtime();
                    if(now-lastReport>=200 || size==release.size){
                        lastReport=now;
                        final int percent=(int)(size*100/release.size);
                        final String text=String.format(java.util.Locale.ROOT,"%d%% · %.1f / %.1f MB · %.1f MB/s",
                            percent,size/1048576.0,release.size/1048576.0,size/1048576.0*1000/Math.max(1,now-start));
                        app.runOnUiThread(()->{if(downloading)showDownloadProgress(text,percent);});
                    }
                }
                out.getFD().sync();
            } finally {c.disconnect();}
            app.runOnUiThread(()->{if(downloading)showDownloadProgress("下载完成，正在校验签名和完整性…",100);});
            StringBuilder hex=new StringBuilder();
            for(byte b:digest.digest()) hex.append(String.format(java.util.Locale.ROOT,"%02x",b&255));
            if(size!=release.size || !release.digest.contentEquals(hex)) throw new IOException("APK SHA-256 mismatch");
            PackageManager pm=app.getPackageManager();
            int flag=PackageManager.GET_SIGNING_CERTIFICATES;
            PackageInfo installed=pm.getPackageInfo(app.getPackageName(),flag);
            PackageInfo next=pm.getPackageArchiveInfo(part.getAbsolutePath(),flag);
            if(next==null || !installed.packageName.equals(next.packageName)
                || !release.tag.substring(1).equals(next.versionName)
                || next.getLongVersionCode()<=installed.getLongVersionCode()
                || !sameSigner(installed,next)) throw new IOException("APK signer, version or package mismatch");
            android.system.Os.rename(part.getAbsolutePath(),new File(app.getCacheDir(),APK).getAbsolutePath());
        } finally {if(part.exists()) part.delete();}
    }

    private static boolean sameSigner(PackageInfo a,PackageInfo b) {
        if(a.signingInfo==null || b.signingInfo==null) return false;
        Signature[] xs=a.signingInfo.getApkContentsSigners(), ys=b.signingInfo.getApkContentsSigners();
        return xs!=null && ys!=null && xs.length==1 && Arrays.equals(xs,ys);
    }
}
