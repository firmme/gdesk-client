package fun.gblg.udphole;

import android.app.Dialog;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.*;
import android.widget.*;
import org.json.*;
import java.util.*;
import java.util.function.Consumer;
import java.util.function.IntConsumer;

final class AppLibrary {
    static final int MAX=96;
    final Main host;
    private final android.util.LruCache<String,Bitmap> icons=new android.util.LruCache<>(64);
    AppLibrary(Main host){this.host=host;}

    static String clean(String text){
        return text.substring(0,Math.min(text.length(),192)).replaceAll("[\\p{Cntrl}\\p{Cf}]"," ").trim();
    }

    JSONArray saved(String peer){
        try{return new JSONArray(host.getPreferences(0).getString("appPins:"+peer,"[]"));}
        catch(JSONException ignored){return new JSONArray();}
    }
    private void save(String peer,JSONArray data){
        host.getPreferences(0).edit().putString("appPins:"+peer,data.toString()).apply();
    }

    private Bitmap icon(JSONObject item){
        String value=item.optString("icon_png","");
        if(value.length()<16 || value.length()>4096 || value.length()%2!=0
                || !value.startsWith("89504e470d0a1a0a"))return null;
        Bitmap cached=icons.get(value);
        if(cached!=null)return cached;
        byte[] bytes=new byte[value.length()/2];
        for(int n=0;n<bytes.length;n++){
            int hi=Character.digit(value.charAt(2*n),16),lo=Character.digit(value.charAt(2*n+1),16);
            if(hi<0 || lo<0)return null;
            bytes[n]=(byte)((hi<<4)|lo);
        }
        BitmapFactory.Options opt=new BitmapFactory.Options();
        opt.inJustDecodeBounds=true;
        BitmapFactory.decodeByteArray(bytes,0,bytes.length,opt);
        if(opt.outWidth<1 || opt.outHeight<1 || opt.outWidth>96 || opt.outHeight>96)return null;
        opt.inJustDecodeBounds=false;
        Bitmap bitmap=BitmapFactory.decodeByteArray(bytes,0,bytes.length,opt);
        if(bitmap!=null)icons.put(value,bitmap);
        return bitmap;
    }
    private ImageView glyph(JSONObject app,Symbol.Kind fallback){
        ImageView view=new ImageView(host);
        Bitmap bitmap=app==null?null:icon(app);
        if(bitmap!=null)view.setImageBitmap(bitmap);
        else{
            view.setImageDrawable(new Symbol(fallback,host.dp(22)));
            view.setColorFilter(Main.BLUE);
        }
        return view;
    }

    void render(LinearLayout body,String peer,Consumer<String> open,Runnable scan,Runnable refresh){
        Grid grid=new Grid();
        body.addView(grid,-1,-2);
        JSONArray pinned=saved(peer);
        for(int i=0;i<Math.min(MAX,pinned.length());i++){
            JSONObject app=pinned.optJSONObject(i);
            if(app==null)continue;
            String id=app.optString("id"), name=clean(app.optString("name"));
            if(name.isEmpty() || !id.matches("[a-f0-9]{64}"))continue;
            LinearLayout tile=tile(grid,app,name,()->open.accept(id));
            tile.setOnLongClickListener(v->{
                new android.app.AlertDialog.Builder(host).setTitle("移除「"+name+"」？")
                    .setMessage("只移除本机快捷入口，不会卸载远端应用。")
                    .setPositiveButton("移除",(d,which)->{
                        JSONArray current=saved(peer), next=new JSONArray();
                        for(int j=0;j<current.length();j++){
                            JSONObject item=current.optJSONObject(j);
                            if(item!=null && !id.equals(item.optString("id")))next.put(item);
                        }
                        save(peer,next);
                        refresh.run();
                    }).setNegativeButton("取消",null).show();
                return true;
            });
        }
        tile(grid,null,"添加应用",scan);
    }

    private LinearLayout tile(Grid grid,JSONObject app,String name,Runnable action){
        LinearLayout tile=host.column();
        tile.setGravity(Gravity.CENTER);
        tile.setBackground(host.shape(0xffeef4ff,12));
        tile.setContentDescription(app==null?"添加远端应用":name+"，长按移除入口");
        tile.setFocusable(true);
        tile.setOnClickListener(v->action.run());
        if(app==null){
            TextView plus=host.label(tile,"＋",23,Main.BLUE);
            plus.setPadding(0,0,0,0);
            plus.setGravity(Gravity.CENTER);
            plus.setIncludeFontPadding(false);
            plus.setLayoutParams(new LinearLayout.LayoutParams(-1,host.dp(26)));
        }else tile.addView(glyph(app,Symbol.Kind.WINDOWS),host.dp(26),host.dp(26));
        TextView text=host.label(tile,name,11,Main.TEXT);
        text.setGravity(Gravity.CENTER);
        text.setMaxLines(2);
        text.setEllipsize(android.text.TextUtils.TruncateAt.END);
        text.setPadding(host.dp(4),host.dp(3),host.dp(4),0);
        text.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        grid.addView(tile);
        return tile;
    }

    Dialog catalog(String peer,JSONArray entries,boolean truncated,Runnable done){
        LinkedHashMap<String,JSONObject> found=new LinkedHashMap<>();
        for(int i=0;i<Math.min(MAX,entries.length());i++){
            JSONObject app=entries.optJSONObject(i);
            if(app!=null && app.optString("id").matches("[a-f0-9]{64}") && !clean(app.optString("name")).isEmpty())
                found.putIfAbsent(app.optString("id"),app);
        }
        LinkedHashSet<String> existing=new LinkedHashSet<>(), selected=new LinkedHashSet<>();
        JSONArray old=saved(peer);
        for(int i=0;i<old.length();i++){
            JSONObject app=old.optJSONObject(i);
            if(app!=null) existing.add(app.optString("id"));
        }
        Sheet sheet=new Sheet(host,"添加远端应用",truncated
                ?"仅显示远端列表的前 "+MAX+" 个应用，搜索仅限这些应用"
                :"选择常用应用，可一次添加多个",false);
        EditText search=new EditText(host);
        search.setSingleLine(true);
        search.setTextSize(15);
        search.setTextColor(Main.TEXT);
        search.setHintTextColor(Main.SUB);
        search.setHint("按应用名搜索");
        search.setPadding(host.dp(14),0,host.dp(14),0);
        search.setBackground(host.shape(Main.PAPER,12));
        sheet.header.addView(search,-1,host.dp(44));
        LinearLayout actions=host.row(sheet.shell);
        host.lightButton(actions,"取消",sheet.dialog::dismiss);
        Button add=host.lightButton(actions,"添加所选",()->{
            JSONArray saved=saved(peer);
            for(String id:selected)if(saved.length()<MAX && !existing.contains(id))saved.put(found.get(id));
            save(peer,saved);
            sheet.dialog.dismiss();
            done.run();
        });
        add.setEnabled(false);
        Consumer<String> display=query->{
            sheet.body.removeAllViews();
            boolean matched=false;
            String q=query.trim().toLowerCase(Locale.ROOT);
            for(Map.Entry<String,JSONObject> item:found.entrySet()){
                String id=item.getKey(), name=clean(item.getValue().optString("name"));
                if(!name.toLowerCase(Locale.ROOT).contains(q))continue;
                matched=true;
                boolean already=existing.contains(id);
                LinearLayout row=sheet.entry(name,already?"已添加":"",null);
                row.addView(glyph(item.getValue(),Symbol.Kind.WINDOWS),0,new LinearLayout.LayoutParams(host.dp(28),host.dp(28)));
                CheckBox check=new CheckBox(host);
                check.setButtonTintList(ColorStateList.valueOf(Main.BLUE));
                check.setContentDescription("选择 "+name);
                check.setEnabled(!already);
                check.setChecked(already||selected.contains(id));
                check.setOnCheckedChangeListener((view,checked)->{
                    if(checked)selected.add(id);else selected.remove(id);
                    add.setEnabled(!selected.isEmpty() && existing.size()<MAX);
                    add.setText(selected.isEmpty()?"添加所选":"添加所选（"+selected.size()+"）");
                });
                row.addView(check,host.dp(44),host.dp(44));
                if(!already)row.setOnClickListener(v->check.toggle());
            }
            if(!matched)host.label(sheet.body,found.isEmpty()?"远端未找到可启动的应用":"没有匹配的应用",14,Main.SUB);
        };
        search.addTextChangedListener(new TextWatcher(){
            public void beforeTextChanged(CharSequence s,int start,int count,int after){}
            public void onTextChanged(CharSequence s,int start,int before,int count){display.accept(s.toString());}
            public void afterTextChanged(Editable value){}
        });
        display.accept("");
        sheet.show(null);
        return sheet.dialog;
    }

    static Dialog choices(Main host,String title,String hint,String[] items,int current,boolean dark,IntConsumer select,Runnable cancel){
        Sheet sheet=new Sheet(host,title,hint,dark);
        for(int i=0;i<items.length;i++){
            int index=i;
            sheet.entry(items[i],i==current?"当前选择":"",()->{sheet.dialog.dismiss();select.accept(index);});
        }
        Button close=host.lightButton(sheet.shell,"取消",()->{
            sheet.dialog.dismiss();
            if(cancel!=null)cancel.run();
        });
        if(dark){
            host.style(close,0xff303d50,12);
            close.setTextColor(Color.WHITE);
        }
        sheet.show(cancel);
        return sheet.dialog;
    }

    static Dialog checklist(Main host,String title,String[] items,boolean[] initial,Consumer<boolean[]> apply){
        Sheet sheet=new Sheet(host,title,"",false);
        boolean[] checked=initial.clone();
        for(int i=0;i<items.length;i++){
            int index=i;
            LinearLayout row=sheet.entry(items[i],"",null);
            CheckBox check=new CheckBox(host);
            check.setButtonTintList(ColorStateList.valueOf(Main.BLUE));
            check.setContentDescription(items[i]);
            check.setChecked(checked[i]);
            check.setOnCheckedChangeListener((view,value)->checked[index]=value);
            row.setOnClickListener(v->check.toggle());
            row.addView(check,host.dp(44),host.dp(44));
        }
        LinearLayout actions=host.row(sheet.shell);
        host.lightButton(actions,"取消",sheet.dialog::dismiss);
        host.lightButton(actions,"确定",()->{sheet.dialog.dismiss();apply.accept(checked);});
        sheet.show(null);
        return sheet.dialog;
    }

    private final class Grid extends ViewGroup {
        int cols,cell,gap;
        Grid(){super(host);}
        @Override protected void onMeasure(int width,int height){
            int w=MeasureSpec.getSize(width);
            gap=host.dp(6);
            cols=Math.max(1,Math.min(6,(w+gap)/(host.dp(72)+gap)));
            cell=Math.max(1,(w-(cols-1)*gap)/cols);
            int h=host.dp(70);
            for(int i=0;i<getChildCount();i++)getChildAt(i).measure(
                MeasureSpec.makeMeasureSpec(cell,MeasureSpec.EXACTLY),MeasureSpec.makeMeasureSpec(h,MeasureSpec.EXACTLY));
            int rows=(getChildCount()+cols-1)/cols;
            setMeasuredDimension(w,rows*h+Math.max(0,rows-1)*gap);
        }
        @Override protected void onLayout(boolean changed,int l,int t,int r,int b){
            int h=host.dp(70);
            for(int i=0;i<getChildCount();i++){
                int x=(i%cols)*(cell+gap),y=(i/cols)*(h+gap);
                getChildAt(i).layout(x,y,x+cell,y+h);
            }
        }
    }

    private static final class Sheet {
        final Main host;
        final Dialog dialog;
        final LinearLayout shell,header,body;
        final boolean dark;
        final int ink,sub;
        Sheet(Main host,String title,String hint,boolean dark){
            this.host=host;this.dark=dark;
            ink=dark?Color.WHITE:Main.TEXT;
            sub=dark?0xffb8c7dd:Main.SUB;
            dialog=new Dialog(host);
            dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
            shell=host.column();
            shell.setFocusableInTouchMode(true);
            shell.setBackground(host.shape(dark?0xff202b3c:Color.WHITE,22));
            shell.setPadding(host.dp(16),host.dp(10),host.dp(16),host.dp(12));
            header=host.column();
            shell.addView(header,-1,-2);
            TextView heading=host.label(header,title,20,ink);
            heading.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
            if(!hint.isEmpty())host.label(header,hint,13,sub);
            ScrollView scroll=new ScrollView(host){
                @Override protected void onMeasure(int w,int h){
                    int height=host.getResources().getConfiguration().screenHeightDp;
                    int cap=Math.min(480,(int)(height*.54));
                    super.onMeasure(w,MeasureSpec.makeMeasureSpec(Math.min(
                        host.dp(cap),MeasureSpec.getMode(h)==MeasureSpec.UNSPECIFIED?Integer.MAX_VALUE:MeasureSpec.getSize(h)),
                        MeasureSpec.AT_MOST));
                }
            };
            body=host.column();
            body.setPadding(0,host.dp(8),0,0);
            scroll.addView(body,-1,-2);
            shell.addView(scroll,-1,-2);
            dialog.setContentView(shell);
        }
        LinearLayout entry(String title,String hint,Runnable click){
            LinearLayout line=host.row(body);
            host.style(line,dark?0xff303d50:0xfff2f6fb,12);
            line.setMinimumHeight(host.dp(50));
            line.setPadding(host.dp(12),host.dp(2),host.dp(8),host.dp(2));
            ((LinearLayout.LayoutParams)line.getLayoutParams()).bottomMargin=host.dp(6);
            LinearLayout group=host.column();
            group.setPadding(host.dp(6),0,host.dp(4),0);
            line.addView(group,new LinearLayout.LayoutParams(0,-2,1));
            host.label(group,title,15,ink).setMaxLines(2);
            if(!hint.isEmpty()){
                TextView caption=host.label(group,hint,12,sub);
                caption.setPadding(0,0,0,host.dp(4));
            }
            if(click!=null){
                line.setOnClickListener(v->click.run());
                line.setFocusable(true);
            }
            return line;
        }
        void show(Runnable cancel){
            if(cancel!=null)dialog.setOnCancelListener(d->cancel.run());
            Window window=dialog.getWindow();
            if(window!=null){
                window.setBackgroundDrawable(new android.graphics.drawable.ColorDrawable(Color.TRANSPARENT));
                window.setGravity(Gravity.BOTTOM);
                window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE|
                        WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN);
            }
            dialog.show();
            if(window!=null)window.setLayout(Math.min(host.getResources().getDisplayMetrics().widthPixels,host.dp(520)),-2);
        }
    }
}
