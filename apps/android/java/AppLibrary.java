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
    private static final int MAX_SCAN=1024, PAGE=72;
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
        host.renderPeers();
    }

    private Bitmap icon(JSONObject item){
        String value=item.optString("icon_png","");
        Bitmap cached=icons.get(value);
        if(cached!=null)return cached;
        Bitmap bitmap=decodePng(value,4096,96,96);
        if(bitmap!=null)icons.put(value,bitmap);
        return bitmap;
    }

    private static Bitmap decodePng(String value,int maxHex,int maxWidth,int maxHeight){
        if(value.length()<16 || value.length()>maxHex || value.length()%2!=0
                || !value.startsWith("89504e470d0a1a0a"))return null;
        byte[] bytes=new byte[value.length()/2];
        for(int n=0;n<bytes.length;n++){
            int hi=Character.digit(value.charAt(2*n),16),lo=Character.digit(value.charAt(2*n+1),16);
            if(hi<0 || lo<0)return null;
            bytes[n]=(byte)((hi<<4)|lo);
        }
        BitmapFactory.Options opt=new BitmapFactory.Options();
        opt.inJustDecodeBounds=true;
        BitmapFactory.decodeByteArray(bytes,0,bytes.length,opt);
        if(opt.outWidth<1 || opt.outHeight<1 || opt.outWidth>maxWidth || opt.outHeight>maxHeight)return null;
        opt.inJustDecodeBounds=false;
        return BitmapFactory.decodeByteArray(bytes,0,bytes.length,opt);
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

    void addShortcuts(LinearLayout body,String peer,Runnable library,Consumer<String> open){
        HorizontalScrollView shelf=new HorizontalScrollView(host);
        shelf.setHorizontalScrollBarEnabled(true);
        shelf.setFillViewport(false);
        LinearLayout strip=new LinearLayout(host);
        strip.setOrientation(LinearLayout.HORIZONTAL);
        shelf.addView(strip,new android.widget.FrameLayout.LayoutParams(-2,-2));
        body.addView(shelf,-1,-2);
        shortcut(strip,null,"应用",library);
        JSONArray pinned=saved(peer);
        Set<String> added=new HashSet<>();
        for(int i=0;i<Math.min(MAX,pinned.length());i++){
            JSONObject item=pinned.optJSONObject(i);
            if(item==null)continue;
            String id=item.optString("id"), name=clean(item.optString("name"));
            if(!name.isEmpty() && id.matches("[a-f0-9]{64}") && added.add(id))
                shortcut(strip,item,name,()->open.accept(id));
        }
    }

    private void shortcut(LinearLayout strip,JSONObject app,String name,Runnable open){
        LinearLayout tile=host.column();
        tile.setGravity(Gravity.CENTER);
        tile.setMinimumHeight(host.dp(68));
        tile.setPadding(host.dp(4),host.dp(6),host.dp(4),host.dp(6));
        host.style(tile,app==null?Main.ACCENT_BG:Main.PAPER,12);
        tile.setFocusable(true);
        tile.setContentDescription(name);
        tile.setOnClickListener(v->open.run());
        tile.addView(glyph(app,Symbol.Kind.WINDOWS),host.dp(27),host.dp(27));
        TextView title=host.label(tile,name,12,app==null?Main.BLUE:Main.TEXT);
        title.setGravity(Gravity.CENTER);
        title.setSingleLine();
        title.setEllipsize(android.text.TextUtils.TruncateAt.END);
        title.setPadding(0,host.dp(4),0,0);
        title.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        LinearLayout.LayoutParams cell=new LinearLayout.LayoutParams(host.dp(76),-2);
        if(strip.getChildCount()!=0)cell.setMarginStart(host.dp(8));
        strip.addView(tile,cell);
    }

    Dialog library(String peer,Consumer<String> open,Runnable scan){
        Sheet sheet=new Sheet(host,"远程应用","只显示和操作选中的远端窗口",false);
        host.lightButton(sheet.header,"选择运行中的窗口",()->{
            sheet.dialog.dismiss();open.accept("");
        });
        renderLibrary(sheet,peer,open,scan);
        host.lightButton(sheet.shell,"关闭",sheet.dialog::dismiss);
        sheet.show(null);
        return sheet.dialog;
    }

    private void renderLibrary(Sheet sheet,String peer,Consumer<String> open,Runnable scan){
        sheet.body.removeAllViews();
        if(saved(peer).length()==0)
            host.label(sheet.body,"还没有添加应用。点「添加应用」从远端电脑选择。",14,Main.SUB);
        render(sheet.body,peer,id->{sheet.dialog.dismiss();open.accept(id);},
                ()->{sheet.dialog.dismiss();scan.run();},()->renderLibrary(sheet,peer,open,scan));
    }

    private void render(LinearLayout body,String peer,Consumer<String> open,Runnable scan,Runnable refresh){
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
        tile.setBackground(host.shape(Main.ACCENT_BG,12));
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
        for(int i=0;i<Math.min(MAX_SCAN,entries.length());i++){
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
                ?"远端只返回了部分应用，搜索范围为当前扫描结果"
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
        int[] limit={PAGE};
        TextView resultCount=host.label(sheet.header,"",12,Main.SUB);
        Consumer<String> display=new Consumer<String>(){
            @Override public void accept(String query){
                sheet.body.removeAllViews();
                Grid grid=new Grid(92,100,5);
                sheet.body.addView(grid,-1,-2);
                int matched=0;
                String q=query.trim().toLowerCase(Locale.ROOT);
                for(Map.Entry<String,JSONObject> item:found.entrySet()){
                    String id=item.getKey(), name=clean(item.getValue().optString("name"));
                    if(!name.toLowerCase(Locale.ROOT).contains(q))continue;
                    if(++matched>limit[0])continue;
                    boolean already=existing.contains(id);
                    FrameLayout cell=new FrameLayout(host);
                    LinearLayout card=host.column();
                    card.setGravity(Gravity.CENTER);
                    card.setBackground(host.shape(Main.ACCENT_BG,12));
                    card.setPadding(host.dp(5),host.dp(12),host.dp(5),host.dp(5));
                    card.addView(glyph(item.getValue(),Symbol.Kind.WINDOWS),host.dp(30),host.dp(30));
                    TextView title=host.label(card,name,11,Main.TEXT);
                    title.setGravity(Gravity.CENTER);
                    title.setMaxLines(2);
                    title.setEllipsize(android.text.TextUtils.TruncateAt.END);
                    title.setPadding(0,host.dp(3),0,0);
                    cell.addView(card,new FrameLayout.LayoutParams(-1,-1));
                    CheckBox check=new CheckBox(host);
                    check.setButtonTintList(ColorStateList.valueOf(Main.BLUE));
                    check.setContentDescription((already?"已添加 ":"选择 ")+name);
                    check.setEnabled(!already);
                    check.setChecked(already||selected.contains(id));
                    check.setOnCheckedChangeListener((view,checked)->{
                        if(checked && existing.size()+selected.size()>=MAX){
                            check.setChecked(false);
                            return;
                        }
                        if(checked)selected.add(id);else selected.remove(id);
                        card.setBackground(host.shape(checked?Main.HOME_SOFT:Main.ACCENT_BG,12));
                        add.setEnabled(!selected.isEmpty());
                        add.setText(selected.isEmpty()?"添加所选":"添加所选（"+selected.size()+"）");
                    });
                    if(check.isChecked())card.setBackground(host.shape(Main.HOME_SOFT,12));
                    cell.addView(check,new FrameLayout.LayoutParams(host.dp(36),host.dp(36),Gravity.TOP|Gravity.END));
                    card.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
                    if(!already)card.setOnClickListener(v->check.toggle());
                    grid.addView(cell);
                }
                resultCount.setText("找到 "+matched+" 个应用");
                if(matched==0)host.label(sheet.body,found.isEmpty()?"远端未找到可启动的应用":"没有匹配的应用",14,Main.SUB);
                else if(matched>limit[0])host.lightButton(sheet.body,"显示更多",()->{
                    limit[0]+=PAGE;
                    accept(query);
                });
            }
        };
        search.addTextChangedListener(new TextWatcher(){
            public void beforeTextChanged(CharSequence s,int start,int count,int after){}
            public void onTextChanged(CharSequence s,int start,int before,int count){limit[0]=PAGE;display.accept(s.toString());sheet.scroll.scrollTo(0,0);}
            public void afterTextChanged(Editable value){}
        });
        display.accept("");
        sheet.show(null);
        return sheet.dialog;
    }

    Dialog windowPicker(JSONArray windows,long lastWindow,long lastPid,IntConsumer select,Runnable cancel){
        return windowPicker(windows,lastWindow,lastPid,select,cancel,null);
    }

    private final Map<String,Consumer<JSONObject>> thumbnails=new HashMap<>();
    private static String windowKey(JSONObject w){return w.optLong("pid")+":"+w.optLong("id");}
    void updateArt(JSONArray art){
        for(int i=0;i<art.length();i++){
            JSONObject item=art.optJSONObject(i);
            if(item==null)continue;
            Consumer<JSONObject> apply=thumbnails.get(windowKey(item));
            if(apply!=null)apply.accept(item);
        }
    }

    Dialog windowPicker(JSONArray windows,long lastWindow,long lastPid,IntConsumer select,Runnable cancel,Runnable desktop){
        Sheet sheet=new Sheet(host,"选择远程窗口","",true);
        sheet.windowGrid=true;
        sheet.header.removeAllViews();
        sheet.shell.setPadding(host.dp(10),host.dp(10),host.dp(10),host.dp(10));
        LinearLayout top=host.row(sheet.header);
        thumbnails.clear();

        EditText search=new EditText(host);
        search.setSingleLine();
        search.setHint("搜索窗口 · "+windows.length());
        search.setContentDescription("选择远程窗口");
        search.setTextSize(14);
        search.setPadding(host.dp(12),0,host.dp(8),0);
        search.setBackground(host.shape(0xff121c2c,12));
        search.setHintTextColor(0xffa0b5d0);
        search.setTextColor(Color.WHITE);
        top.addView(search,new LinearLayout.LayoutParams(0,host.dp(42),1));
        if(desktop!=null)pickerAction(top,"完整桌面",()->{sheet.dialog.dismiss();desktop.run();});
        pickerAction(top,"取消",()->{sheet.dialog.dismiss();cancel.run();});
        ArrayList<View> cards=new ArrayList<>();
        Grid grid=new Grid(104,108,7);
        sheet.body.addView(grid,-1,-2);
        for(int i=0;i<windows.length();i++){
            JSONObject window=windows.optJSONObject(i);
            if(window==null)continue;
            final int index=i;
            LinearLayout card=windowCard(window,lastWindow,lastPid,()->{sheet.dialog.dismiss();select.accept(index);});
            cards.add(card);
            grid.addView(card);
        }
        TextView empty=host.label(sheet.body,"没有匹配的窗口",14,0xffb8c7dd);
        empty.setVisibility(cards.isEmpty()?View.VISIBLE:View.GONE);
        search.addTextChangedListener(new TextWatcher(){
            public void beforeTextChanged(CharSequence s,int start,int count,int after){}
            public void onTextChanged(CharSequence s,int start,int before,int count){
                String query=s.toString().trim().toLowerCase(Locale.ROOT);
                grid.removeAllViews();
                for(View card:cards)if(((String)card.getTag()).contains(query))grid.addView(card);
                empty.setVisibility(grid.getChildCount()==0?View.VISIBLE:View.GONE);
                sheet.scroll.scrollTo(0,0);
            }
            public void afterTextChanged(Editable value){}
        });
        sheet.dialog.setOnDismissListener(d->thumbnails.clear());
        sheet.show(cancel);
        return sheet.dialog;
    }

    private LinearLayout windowCard(JSONObject window,long lastWindow,long lastPid,Runnable select){
        String title=clean(window.optString("title"));
        if(title.isEmpty())title="无标题窗口";
        String size=window.optLong("width")+" × "+window.optLong("height");
        boolean previous=lastWindow!=0 && lastPid!=0
                && window.optLong("id")==lastWindow && window.optLong("pid")==lastPid;
        if(previous)size="上次所选 · "+size;
        LinearLayout card=host.column();
        card.setPadding(host.dp(5),host.dp(5),host.dp(5),host.dp(3));
        host.style(card,previous?0xff235698:0xff2a384b,12);
        card.setTooltipText(title+" · "+size);
        card.setFocusable(true);
        card.setContentDescription(title+"，"+size);
        card.setOnClickListener(v->select.run());
        FrameLayout previewFrame=new FrameLayout(host);
        previewFrame.setBackground(host.shape(0xff151e2c,8));
        card.addView(previewFrame,new LinearLayout.LayoutParams(-1,0,1));
        Bitmap preview=decodePng(window.optString("preview_png"),96*1024,128,80);
        ImageView illustration=preview==null?glyph(window,Symbol.Kind.WINDOWS):new ImageView(host);
        if(preview!=null)illustration.setImageBitmap(preview);
        else if(illustration.getColorFilter()!=null)illustration.setColorFilter(0xffa0b5d0);
        illustration.setScaleType(ImageView.ScaleType.FIT_CENTER);
        int extent=preview==null?host.dp(28):-1;
        previewFrame.addView(illustration,new FrameLayout.LayoutParams(extent,extent,Gravity.CENTER));
        LinearLayout details=host.row(card);
        details.setPadding(0,host.dp(4),0,0);
        ImageView appIcon=glyph(window,Symbol.Kind.WINDOWS);
        details.addView(appIcon,host.dp(18),host.dp(18));
        thumbnails.put(windowKey(window),item->{
            Bitmap image=decodePng(item.optString("preview_png"),96*1024,128,80);
            Bitmap badge=icon(item);
            if(badge!=null){
                appIcon.clearColorFilter();
                appIcon.setImageBitmap(badge);
            }
            if(image!=null || badge!=null){
                illustration.clearColorFilter();
                illustration.setImageBitmap(image!=null?image:badge);
                if(image!=null)illustration.setLayoutParams(new FrameLayout.LayoutParams(-1,-1,Gravity.CENTER));
            }
        });
        TextView heading=host.label(details,title,13,Color.WHITE);
        heading.setSingleLine();
        heading.setEllipsize(android.text.TextUtils.TruncateAt.END);
        heading.setPadding(host.dp(6),0,0,0);
        heading.setLayoutParams(new LinearLayout.LayoutParams(0,host.dp(24),1));
        if(previous) {
            TextView tag=new TextView(host);
            tag.setText("上次");tag.setTextSize(10);tag.setTextColor(Color.WHITE);
            tag.setPadding(host.dp(5),host.dp(2),host.dp(5),host.dp(2));
            tag.setBackground(host.shape(0xe32f71cf,6));
            previewFrame.addView(tag,new FrameLayout.LayoutParams(-2,-2,Gravity.TOP|Gravity.START));
        }
        details.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);

        card.setTag(title.toLowerCase(Locale.ROOT));
        return card;
    }

    // One dialog remains open through both catalog requests and asynchronous
    // window art. Switching tabs invalidates the previous wire request, not
    // the remote desktop or the user's viewport.
    final class HotPicker {
        final Sheet sheet;
        final EditText search;
        final Button[] tabs;
        final Consumer<Boolean> request;
        final Consumer<JSONObject> selectWindow,selectApp;
        final long lastWindow,lastPid;
        final Map<String,JSONObject> art=new HashMap<>();
        JSONArray rows;
        boolean apps,loading;
        String problem="";
        int limit=PAGE;
        HotPicker(long lastWindow,long lastPid,Consumer<Boolean> request,
                  Consumer<JSONObject> selectWindow,Consumer<JSONObject> selectApp,
                  Runnable cancel,Runnable desktop){
            this.lastWindow=lastWindow;this.lastPid=lastPid;this.request=request;
            this.selectWindow=selectWindow;this.selectApp=selectApp;
            sheet=new Sheet(host,"切换应用","",true);
            sheet.windowGrid=true;
            sheet.header.removeAllViews();
            sheet.shell.setPadding(host.dp(10),host.dp(10),host.dp(10),host.dp(10));
            LinearLayout top=host.row(sheet.header);
            search=new EditText(host);
            search.setSingleLine(true);
            search.setTextSize(14);
            search.setPadding(host.dp(12),0,host.dp(8),0);
            search.setBackground(host.shape(0xff121c2c,12));
            search.setHintTextColor(0xffa0b5d0);
            search.setTextColor(Color.WHITE);
            top.addView(search,new LinearLayout.LayoutParams(0,host.dp(42),1));
            if(desktop!=null)pickerAction(top,"完整桌面",desktop);
            pickerAction(top,"关闭",cancel);
            tabs=host.segments(sheet.header,new String[]{"窗口","APP 列表"},0,true,n->{
                if((n==1)!=apps)request.accept(n==1);
            });
            search.addTextChangedListener(new TextWatcher(){
                public void beforeTextChanged(CharSequence s,int start,int count,int after){}
                public void onTextChanged(CharSequence s,int start,int before,int count){
                    limit=PAGE;render();sheet.scroll.scrollTo(0,0);
                }
                public void afterTextChanged(Editable s){}
            });
            sheet.dialog.setOnDismissListener(d->{thumbnails.clear();art.clear();});
            sheet.show(cancel);
        }
        Dialog dialog(){return sheet.dialog;}
        void dismiss(){sheet.dialog.dismiss();}
        void load(boolean apps){
            this.apps=apps;loading=true;rows=null;problem="";limit=PAGE;
            art.clear();thumbnails.clear();
            host.selectSegment(tabs,apps?1:0,true);
            search.setHint(apps?"搜索应用":"搜索窗口");
            search.setContentDescription(apps?"搜索应用":"搜索窗口");
            search.setText("");render();sheet.scroll.scrollTo(0,0);
        }
        void result(JSONArray data){
            loading=false;problem="";rows=data;limit=PAGE;render();
        }
        void fail(String text){loading=false;problem=text;rows=null;render();}
        void addArt(JSONArray items){
            if(apps || rows==null)return;
            // Only keep art for the bounded, current authenticated window list.
            Set<String> allowed=new HashSet<>();
            for(int i=0;i<rows.length();i++){
                JSONObject row=rows.optJSONObject(i);
                if(row!=null)allowed.add(windowKey(row));
            }
            for(int i=0;i<items.length();i++){
                JSONObject item=items.optJSONObject(i);
                if(item!=null && allowed.contains(windowKey(item)))art.put(windowKey(item),item);
            }
            updateArt(items);
        }
        private void render(){
            sheet.body.removeAllViews();thumbnails.clear();
            if(loading){
                LinearLayout row=host.row(sheet.body);
                ProgressBar spin=new ProgressBar(host);row.addView(spin,host.dp(24),host.dp(24));
                TextView text=host.label(row,apps?"正在获取 APP 列表…":"正在获取窗口…",14,0xffb8c7dd);
                text.setPadding(host.dp(8),0,0,0);return;
            }
            if(!problem.isEmpty()){
                host.label(sheet.body,problem,14,0xffb8c7dd);
                pickerAction(host.row(sheet.body),"重试",()->request.accept(apps));return;
            }
            if(rows==null)return;
            String q=search.getText().toString().trim().toLowerCase(Locale.ROOT);
            Grid grid=new Grid(apps?92:104,apps?88:108,apps?5:7);
            sheet.body.addView(grid,-1,-2);
            int matched=0;Set<String> ids=new HashSet<>();
            int cap=apps?Math.min(MAX_SCAN,rows.length()):Math.min(128,rows.length());
            for(int i=0;i<cap;i++){
                JSONObject item=rows.optJSONObject(i);if(item==null)continue;
                String title=clean(item.optString(apps?"name":"title"));
                if(apps){
                    String id=item.optString("id");
                    if(!id.matches("[a-f0-9]{64}") || title.isEmpty() || !ids.add(id))continue;
                }else if(title.isEmpty())title="无标题窗口";
                if(!title.toLowerCase(Locale.ROOT).contains(q))continue;
                if(++matched>limit && apps)continue;
                if(apps){
                    LinearLayout cell=host.column();cell.setGravity(Gravity.CENTER);
                    host.style(cell,0xff2a384b,12);
                    cell.setFocusable(true);cell.setContentDescription(title);
                    cell.setOnClickListener(v->selectApp.accept(item));
                    ImageView badge=glyph(item,Symbol.Kind.WINDOWS);
                    if(badge.getColorFilter()!=null)badge.setColorFilter(0xffa0b5d0);
                    cell.addView(badge,host.dp(30),host.dp(30));
                    TextView name=host.label(cell,title,12,Color.WHITE);
                    name.setGravity(Gravity.CENTER);name.setMaxLines(2);
                    name.setEllipsize(android.text.TextUtils.TruncateAt.END);
                    name.setPadding(host.dp(4),host.dp(4),host.dp(4),0);
                    name.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
                    grid.addView(cell);
                }else{
                    grid.addView(windowCard(item,lastWindow,lastPid,()->selectWindow.accept(item)));
                    JSONObject cached=art.get(windowKey(item));
                    if(cached!=null){Consumer<JSONObject> apply=thumbnails.get(windowKey(item));if(apply!=null)apply.accept(cached);}
                }
            }
            if(matched==0)host.label(sheet.body,apps?"没有匹配的 APP":"没有匹配的窗口",14,0xffb8c7dd);
            else if(apps && matched>limit){pickerAction(host.row(sheet.body),"显示更多",()->{limit+=PAGE;render();});}
        }
    }

    static Dialog choices(Main host,String title,String hint,String[] items,int current,boolean dark,IntConsumer select,Runnable cancel){
        Sheet sheet=new Sheet(host,title,hint,dark);
        for(int i=0;i<items.length;i++){
            int index=i;
            LinearLayout row=sheet.entry(items[i],"",()->{sheet.dialog.dismiss();select.accept(index);});
            if(i==current){
                TextView check=new TextView(host);check.setText("✓");check.setTextColor(sheet.ink);
                check.setTextSize(20);check.setGravity(Gravity.CENTER);
                row.addView(check,new LinearLayout.LayoutParams(host.dp(28),host.dp(44)));
                row.setSelected(true);row.setContentDescription(items[i]+"，当前选择");
            }
        }
        Button close=host.lightButton(sheet.shell,"取消",()->{
            sheet.dialog.dismiss();
            if(cancel!=null)cancel.run();
        });
        if(sheet.dark){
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

    private void pickerAction(LinearLayout row,String title,Runnable click){
        Button action=host.button(row,title,click);
        action.setTextSize(14);
        action.setTextColor(0xffd5e7ff);
        action.setMinWidth(0);
        action.setMinimumWidth(0);
        action.setPadding(host.dp(9),0,host.dp(9),0);
        host.style(action,Color.TRANSPARENT,10);
        action.setLayoutParams(new LinearLayout.LayoutParams(-2,host.dp(44)));
    }

    private final class Grid extends ViewGroup {
        int cols,cell,gap;
        final int minCell,cellHeight,maxCols;
        Grid(){this(72,70,6);}
        Grid(int minCell,int height,int maxCols){
            super(host);
            this.minCell=minCell;this.cellHeight=height;this.maxCols=maxCols;
        }
        @Override protected void onMeasure(int width,int height){
            int w=MeasureSpec.getSize(width);
            gap=host.dp(6);
            cols=Math.max(1,Math.min(maxCols,(w+gap)/(host.dp(minCell)+gap)));
            cell=Math.max(1,(w-(cols-1)*gap)/cols);
            int h=host.dp(cellHeight);
            for(int i=0;i<getChildCount();i++)getChildAt(i).measure(
                MeasureSpec.makeMeasureSpec(cell,MeasureSpec.EXACTLY),MeasureSpec.makeMeasureSpec(h,MeasureSpec.EXACTLY));
            int rows=(getChildCount()+cols-1)/cols;
            setMeasuredDimension(w,rows*h+Math.max(0,rows-1)*gap);
        }
        @Override protected void onLayout(boolean changed,int l,int t,int r,int b){
            int h=host.dp(cellHeight);
            for(int i=0;i<getChildCount();i++){
                int x=(i%cols)*(cell+gap),y=(i/cols)*(h+gap);
                getChildAt(i).layout(x,y,x+cell,y+h);
            }
        }
    }

    static final class Sheet {
        final Main host;
        final Dialog dialog;
        final LinearLayout shell,header,body;
        final ScrollView scroll;
        boolean windowGrid;
        final boolean dark;
        final int ink,sub;
        Sheet(Main host,String title,String hint,boolean dark){
            this.host=host;dark=dark||host.darkTheme();this.dark=dark;
            ink=dark?Color.WHITE:Main.TEXT;
            sub=dark?0xffb8c7dd:Main.SUB;
            dialog=new Dialog(host);
            dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
            shell=host.column();
            shell.setFocusableInTouchMode(true);
            shell.setBackground(host.shape(dark?0xff202b3c:Main.SURFACE,22));
            shell.setPadding(host.dp(16),host.dp(10),host.dp(16),host.dp(12));
            header=host.column();
            shell.addView(header,-1,-2);
            TextView heading=host.label(header,title,20,ink);
            heading.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
            if(!hint.isEmpty())host.label(header,hint,13,sub);
            scroll=new ScrollView(host){
                @Override protected void onMeasure(int w,int h){
                    int height=host.getResources().getConfiguration().screenHeightDp;
                    int cap=windowGrid?Math.max(108,height-108):Math.min(480,(int)(height*.54));
                    super.onMeasure(w,MeasureSpec.makeMeasureSpec(Math.min(
                        host.dp(cap),MeasureSpec.getMode(h)==MeasureSpec.UNSPECIFIED?Integer.MAX_VALUE:MeasureSpec.getSize(h)),
                        MeasureSpec.AT_MOST));
                }
            };
            scroll.setVerticalScrollBarEnabled(true);
            scroll.setScrollbarFadingEnabled(false);
            scroll.setScrollBarStyle(View.SCROLLBARS_INSIDE_INSET);
            if(android.os.Build.VERSION.SDK_INT>=29)
                scroll.setVerticalScrollbarThumbDrawable(host.shape(dark?0xff8498b5:0xff7d9ec4,3));
            body=host.column();
            body.setPadding(0,host.dp(8),0,0);
            scroll.addView(body,-1,-2);
            shell.addView(scroll,-1,-2);
            dialog.setContentView(shell);
        }
        LinearLayout entry(String title,String hint,Runnable click){
            LinearLayout line=host.row(body);
            host.style(line,dark?0xff303d50:Main.HOME_SOFT,12);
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
            if(window!=null)window.setLayout(Math.min(host.getResources().getDisplayMetrics().widthPixels,host.dp(windowGrid?900:520)),-2);
        }
    }
}
