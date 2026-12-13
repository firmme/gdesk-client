package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.database.Cursor;
import android.graphics.*;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.view.*;
import android.widget.*;
import java.io.*;
import java.util.concurrent.*;
import org.json.*;

// One outbound tool at a time. Android owns document selection and the Rust
// client only sees a temporary file in this application's cache.
final class Workbench {
    private final Main app;
    private final LinearLayout page;
    private static final ExecutorService IO=Executors.newSingleThreadExecutor();
    private TextView status, output;
    private ListView list;
    private String kind, dir, selected;
    private boolean busy;
    boolean picking;
    private int generation;
    private File temp;
    private static final int UPLOAD=21, SAVE=22;
    private static final long LIMIT=64L*1024*1024;

    Workbench(Main a,FrameLayout root) {
        app=a;
        page=a.column();
        page.setPadding(a.dp(14),a.dp(8),a.dp(14),a.dp(8));
        page.setVisibility(View.GONE);
        root.addView(page);
    }
    boolean active(){return kind!=null;}
    void close() {
        generation++;
        cleanup();
        picking=busy=false;
        kind=dir=selected=null;
        page.setVisibility(View.GONE);
        page.setKeepScreenOn(false);
        page.removeAllViews();
        list=null;
        output=status=null;
    }
    private void cleanup() {
        if(temp!=null) temp.delete();
        temp=null;
    }
    void open(String tool,String name) {
        close();
        kind=tool;
        page.setVisibility(View.VISIBLE);
        page.setKeepScreenOn(true);
        LinearLayout top=app.row(page);
        app.button(top,"断开",app::restart);
        String title=tool.equals("Files")?"文件管理":tool.equals("Terminal")?"终端":"上传测速";
        app.grow(app.label(top,"  "+title+" · "+name,18,Color.WHITE));
        status=app.label(page,"正在建立连接…",14,Main.MUTED);
        if(tool.equals("Files")) files();
        else if(tool.equals("Terminal")) terminal();
        else {
            page.addView(new ProgressBar(app));
            app.label(page,"上传测试  ·  4 MiB",16,Main.MUTED);
        }
    }
    private LinearLayout strip() {
        HorizontalScrollView scroll=new HorizontalScrollView(app);
        LinearLayout buttons=new LinearLayout(app);
        scroll.addView(buttons);
        page.addView(scroll);
        return buttons;
    }
    private void terminal() {
        ScrollView scroll=new ScrollView(app);
        HorizontalScrollView horizontal=new HorizontalScrollView(app);
        output=new TextView(app);
        output.setTypeface(Typeface.MONOSPACE);
        output.setTextSize(13);
        output.setTextIsSelectable(true);
        output.setTextColor(0xffaff3d8);
        output.setPadding(12,12,12,12);
        horizontal.addView(output);
        scroll.addView(horizontal);
        scroll.setBackground(app.shape(0xff090e10,12));
        page.addView(scroll,new LinearLayout.LayoutParams(-1,0,1));
        LinearLayout keys=strip();
        String[] names={"Ctrl+C","Tab","Esc","↑","↓","←","→","退格"};
        String[] keysIn={"\003","\t","\033","\033[A","\033[B","\033[D","\033[C","\b"};
        for(int i=0;i<names.length;i++){
            String input=keysIn[i];
            app.button(keys,names[i],()->app.sendTool(input));
        }
        LinearLayout row=app.row(page);
        EditText line=new EditText(app);
        line.setSingleLine();
        line.setHint("输入命令");
        line.setTextColor(Color.WHITE);
        line.setHintTextColor(Main.MUTED);
        line.setInputType(android.text.InputType.TYPE_CLASS_TEXT|android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        line.setImeOptions(android.view.inputmethod.EditorInfo.IME_ACTION_SEND);
        row.addView(line);
        app.grow(line);
        Button send=app.button(row,"发送",()->{
            app.sendTool(line.getText().toString()+"\r");
            line.setText("");
        });
        app.primary(send);
        line.setOnEditorActionListener((v,action,e)->{
            if(e==null || e.getAction()==KeyEvent.ACTION_DOWN) send.performClick();
            return true;
        });
    }
    private void files() {
        busy=true;
        LinearLayout buttons=strip();
        app.button(buttons,"上一级",this::up);
        app.button(buttons,"刷新",()->request("List",dir));
        app.button(buttons,"前往",()->prompt("打开目录",dir,false));
        app.button(buttons,"新建文件夹",()->prompt("新建文件夹","",true));
        app.primary(app.button(buttons,"上传",()->{
            if(!busy) pick(new Intent(Intent.ACTION_OPEN_DOCUMENT),UPLOAD);
        }));
        output=app.label(page,"等待目录…",15,Color.WHITE);
        output.setTextIsSelectable(true);
        list=new ListView(app);
        list.setDividerHeight(0);
        page.addView(list,new LinearLayout.LayoutParams(-1,0,1));
    }
    private void prompt(String title,String initial,boolean create) {
        if(busy) return;
        EditText field=new EditText(app);
        field.setSingleLine();
        field.setText(initial);
        app.dialog=new AlertDialog.Builder(app).setTitle(title).setView(field)
                .setPositiveButton("确定",(d,i)->{
                    String value=field.getText().toString();
                    if(create) {
                        if(valid(value)) request("Create",join(value));
                        else app.toast("请输入有效文件夹名");
                    } else if(!value.isEmpty()) request("List",value);
                }).setNegativeButton("取消",null).show();
    }
    boolean up() {
        if(!"Files".equals(kind) || dir==null || busy) return false;
        String sep=dir.startsWith("/")?"/":"\\";
        String path=dir.endsWith(sep)?dir.substring(0,dir.length()-1):dir;
        int i=path.lastIndexOf(sep);
        if(i<0) return false;
        request("List",path.substring(0,i==0 || (!dir.startsWith("/") && i==2)?i+1:i));
        return true;
    }
    private String join(String name) {
        String sep=dir.startsWith("/")?"/":"\\";
        return dir+(dir.endsWith(sep)?"":sep)+name;
    }
    private boolean valid(String name) {
        return name!=null && !name.isEmpty() && !name.equals(".") && !name.equals("..")
                && name.indexOf('/')<0 && name.indexOf('\\')<0 && name.indexOf(':')<0 && name.indexOf(0)<0;
    }
    private void request(String op,String path) {
        if(busy || path==null) return;
        busy=true;
        status.setText("正在处理…");
        app.sendTool(new JSONArray().put(op).put(path).put(temp==null?"":temp.getAbsolutePath()).toString());
    }
    private void entries(JSONArray contents) throws JSONException {
        dir=contents.getString(0);
        JSONArray items=contents.getJSONArray(1);
        busy=false;
        status.setText(items.length()+" 项  ·  单个文件上限 64 MiB");
        output.setText(dir);
        String[] labels=new String[items.length()];
        for(int i=0;i<items.length();i++){
            JSONArray entry=items.getJSONArray(i);
            labels[i]=entry.getBoolean(1)?"▸   "+entry.getString(0)+" /":
                    entry.getString(0)+"   ·   "+android.text.format.Formatter.formatFileSize(app,entry.getLong(2));
        }
        list.setAdapter(new ArrayAdapter<String>(app,android.R.layout.simple_list_item_1,labels));
        list.setOnItemClickListener((p,v,i,id)->{
            if(busy) return;
            JSONArray entry=items.optJSONArray(i);
            String name=entry.optString(0);
            if(!valid(name)){app.toast("暂不支持此名称");return;}
            if(entry.optBoolean(1)) request("List",join(name));
            else if(entry.optLong(2)>LIMIT) app.toast("文件超过 64 MiB");
            else app.dialog=new AlertDialog.Builder(app).setTitle("下载文件？").setMessage(name)
                .setPositiveButton("下载",(d,n)->{
                    try {
                        selected=name;
                        temp=File.createTempFile("transfer-",".tmp",app.getCacheDir());
                        request("Get",join(name));
                    } catch(IOException e){failed(e);}
                }).setNegativeButton("取消",null).show();
        });
    }
    private void pick(Intent intent,int request) {
        picking=true;
        busy=true;
        try {
            app.startActivityForResult(intent.addCategory(Intent.CATEGORY_OPENABLE).setType("*/*"),request);
        } catch(ActivityNotFoundException e){failed(e);}
    }
    private void failed(Exception e) {
        busy=picking=false;
        cleanup();
        status.setText("操作失败 · "+e.getMessage());
    }
    private static void copy(InputStream in,OutputStream out) throws IOException {
        if(in==null || out==null) throw new IOException("无法打开文件");
        byte[] buf=new byte[65536];
        long count=0;
        int n;
        while((n=in.read(buf))!=-1){
            count+=n;
            if(count>LIMIT) throw new IOException("文件超过 64 MiB");
            out.write(buf,0,n);
        }
    }
    void picked(int request,int result,Intent data) {
        if(!picking || (request!=UPLOAD && request!=SAVE)) return;
        picking=false;
        if(result!=Activity.RESULT_OK || data==null || data.getData()==null){
            busy=false;
            cleanup();
            status.setText("已取消");
            return;
        }
        Uri uri=data.getData();
        final int id=generation;
        final File source=temp;
        status.setText("正在处理本地文件…");
        IO.execute(()->{
            ContentResolver resolver=app.getContentResolver();
            File staging=null;
            try {
                if(!"content".equals(uri.getScheme())) throw new IOException("无效的文件地址");
                if(request==SAVE) {
                    try(InputStream in=new FileInputStream(source);OutputStream out=resolver.openOutputStream(uri,"wt")){
                        copy(in,out);
                    }
                    app.runOnUiThread(()->{
                        if(id!=generation)return;
                        cleanup();
                        busy=false;
                        status.setText("已校验并保存 · "+selected);
                    });
                }else{
                    String name;
                    try(Cursor c=resolver.query(uri,new String[]{OpenableColumns.DISPLAY_NAME},null,null,null)){
                        if(c==null || !c.moveToFirst()) throw new IOException("无法读取文件名");
                        name=c.getString(0);
                    }
                    if(!valid(name))throw new IOException("不支持此文件名");
                    staging=File.createTempFile("transfer-",".tmp",app.getCacheDir());
                    try(InputStream in=resolver.openInputStream(uri);OutputStream out=new FileOutputStream(staging)){
                        copy(in,out);
                    }
                    final File ready=staging;
                    app.runOnUiThread(()->{
                        if(id!=generation){ready.delete();return;}
                        busy=false;
                        temp=ready;
                        request("Put",join(name));
                    });
                }
            }catch(Exception e){
                if(staging!=null) staging.delete();
                app.runOnUiThread(()->{if(id==generation)failed(e);});
            }
        });
    }
    boolean update(String s) throws JSONException {
        if(s.startsWith("path ")) status.setText(s.substring(5)+("Benchmark".equals(kind)?" · 正在测速":" · 已连接，等待电脑响应"));
        else if(s.startsWith("terminal ") && "Terminal".equals(kind)) {
            output.setText(s.substring(9));
            ScrollView scroll=(ScrollView)output.getParent().getParent();
            scroll.post(()->scroll.fullScroll(View.FOCUS_DOWN));
        }
        else if(s.startsWith("entries ")) entries(new JSONArray(s.substring(8)));
        else if(s.startsWith("progress ")) status.setText("传输中 · "+s.substring(9));
        else if(s.startsWith("fileError ")) failed(new IOException(s.substring(10)));
        else if(s.equals("downloaded")) pick(new Intent(Intent.ACTION_CREATE_DOCUMENT).putExtra(Intent.EXTRA_TITLE,selected),SAVE);
        else if(s.equals("uploaded") || s.equals("created")){
            cleanup();
            busy=false;
            app.toast(s.equals("uploaded")?"上传完成":"目录已创建");
            request("List",dir);
        }else return false;
        return true;
    }
}
