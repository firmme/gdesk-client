package fun.gblg.udphole;

import android.graphics.*;
import android.view.*;
import android.view.inputmethod.InputMethodManager;
import android.widget.*;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashSet;

// Modifier selections stay local until the next key, so hiding the panel cannot
// leave a modifier held on the remote machine.
final class RemoteKeyboard extends LinearLayout {
    private static final int ACCENT=0xff428aff, KEY=0xff303642, DIM=0xffbac7dc;
    private final Main host;
    private final LinearLayout tabs, body;
    private final ScrollView scroll;
    private final EditText field;
    private final LinkedHashSet<Integer> modifiers=new LinkedHashSet<>();
    private final HashMap<Integer,ArrayList<TextView>> modifierKeys=new HashMap<>();
    private final TextView quickCtrl;
    private boolean mac, wide;
    private int page=1;

    RemoteKeyboard(Main host) {
        super(host);
        this.host=host;
        setOrientation(VERTICAL);
        setVisibility(GONE);
        setBackgroundColor(0xff101319);
        tabs=host.row(this);
        tabs.setBackgroundColor(0xff202631);
        String[] titles={"输入法","快捷键","电脑键盘","×"};
        for(int i=0;i<titles.length;i++) {
            int index=i;
            TextView t=key(tabs,titles[i],1,44,0,()->{
                if(index==3) close(); else select(index);
            });
            t.setTextSize(i==3?24:15);
            if(i==3) {
                t.setContentDescription("关闭键盘");
                t.setLayoutParams(new LayoutParams(dp(44),dp(44)));
            }
        }
        LinearLayout quick=host.row(this);
        quick.setPadding(dp(4),0,dp(4),0);
        key(quick,"Esc",1.25f,33,KEY,()->press(27)).setContentDescription("Esc 退出键");
        key(quick,"Tab",1.25f,33,KEY,()->press(9)).setContentDescription("Tab 制表键");
        quickCtrl=key(quick,"Ctrl",1.25f,33,0xff3c4b63,()->toggleModifier(17));
        quickCtrl.setContentDescription("Ctrl，仅作用于下一键");
        String[] arrows={"←","↑","↓","→"};
        String[] directions={"向左","向上","向下","向右"};
        int[] codes={37,38,40,39};
        for(int i=0;i<codes.length;i++) {
            int code=codes[i];
            key(quick,arrows[i],1,33,KEY,()->press(code)).setContentDescription(directions[i]+"方向键");
        }
        scroll=new ScrollView(host);
        addView(scroll,new LayoutParams(-1,-2));
        body=host.column();
        body.setPadding(dp(4),dp(3),dp(4),dp(4));
        scroll.addView(body);
        field=new EditText(host);
        field.setSingleLine();
        field.setTextSize(15);
        field.setTextColor(Color.WHITE);
        field.setHintTextColor(DIM);
        field.setHint("粘贴会覆盖电脑剪贴板");
        field.setBackground(host.shape(KEY,9));
        field.setPadding(dp(10),0,dp(10),0);
        field.setImeOptions(android.view.inputmethod.EditorInfo.IME_ACTION_SEND |
                android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                android.view.inputmethod.EditorInfo.IME_FLAG_NO_FULLSCREEN);
        field.setOnEditorActionListener((v,id,e)->{paste(); return true;});
    }

    private int dp(int n) { return host.dp(n); }

    @Override protected void onMeasure(int w,int h) {
        int available=MeasureSpec.getSize(h);
        int cap=page==0 ? available : Math.min(dp(392),Math.round(available*.52f));
        super.onMeasure(w,MeasureSpec.makeMeasureSpec(cap,MeasureSpec.AT_MOST));
    }

    void open(boolean isMac,int index) {
        mac=isMac;
        wide=((View)getParent()).getWidth()>=dp(560);
        setVisibility(VISIBLE);
        select(index);
    }

    private void hideIme() {
        field.clearFocus();
        host.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(getWindowToken(),0);
    }

    void close() {
        if(getVisibility()!=VISIBLE) return;
        if(page==0) hideIme();
        field.setText("");
        resetModifiers();
        setVisibility(GONE);
        host.keyboardClosed();
    }

    private void select(int index) {
        if(page==0 && index!=0) hideIme();
        page=index;
        resetModifiers();
        modifierKeys.clear();
        modifierKeys.computeIfAbsent(17,k->new ArrayList<>()).add(quickCtrl);
        body.removeAllViews();
        scroll.scrollTo(0,0);
        for(int i=0;i<3;i++) {
            TextView t=(TextView)tabs.getChildAt(i);
            t.setSelected(i==page);
            t.setTextColor(i==page?0xff87bbff:DIM);
            host.style(t,i==page?0xff294266:Color.TRANSPARENT,9);
        }
        if(page==0) {
            LinearLayout line=host.row(body);
            if(field.getParent()!=null) ((ViewGroup)field.getParent()).removeView(field);
            line.addView(field,new LayoutParams(0,dp(44),3));
            key(line,"粘贴",1,44,ACCENT,this::paste);
            field.requestFocus();
            field.post(()->{
                if(field.isShown()) host.getSystemService(InputMethodManager.class).showSoftInput(field,0);
            });
        } else if(page==1) shortcuts();
        else computer();
    }

    private void paste() {
        resetModifiers();
        if(host.sendText(field.getText().toString(),true)) field.setText("");
    }

    private TextView key(LinearLayout line,String text,float weight,int height,int color,Runnable action) {
        TextView t=new TextView(host);
        t.setGravity(Gravity.CENTER);
        t.setTextColor(Color.WHITE);
        t.setText(text);
        t.setTextSize(15);
        t.setIncludeFontPadding(false);
        host.style(t,color,7);
        t.setOnClickListener(v->action.run());
        LayoutParams lp=new LayoutParams(0,dp(height),weight);
        int gap=dp(page==2?1:3);
        lp.setMargins(gap,gap,gap,gap);
        line.addView(t,lp);
        return t;
    }

    private void shortcuts() {
        int mod=mac?91:17;
        String prefix=mac?"⌘":"Ctrl+";
        String[] names={"C","V","X","A","Z","S","F","W","N"};
        String[] captions={"复制","粘贴","剪切","全选","撤销","保存","查找","关闭窗口","新建",
                "切换应用",mac?"所有窗口":"显示桌面",mac?"搜索":"开始菜单"};
        int cols=wide?6:3;
        LinearLayout line=null;
        for(int i=0;i<captions.length;i++) {
            if(i%cols==0) line=host.row(body);
            String title;
            int[] codes;
            if(i<names.length) {
                title=prefix+names[i];
                codes=new int[]{mod,names[i].charAt(0)};
            } else if(i==9) {
                title=mac?"⌘Tab":"Alt+Tab";
                codes=new int[]{mac?91:18,9};
            } else if(i==10) {
                title=mac?"Ctrl+↑":"Win+D";
                codes=mac?new int[]{17,38}:new int[]{91,68};
            } else {
                title=mac?"⌘Space":"Win";
                codes=mac?new int[]{91,32}:new int[]{91};
            }
            android.text.SpannableString label=new android.text.SpannableString(title+"\n"+captions[i]);
            label.setSpan(new android.text.style.ForegroundColorSpan(DIM),title.length()+1,label.length(),0);
            label.setSpan(new android.text.style.RelativeSizeSpan(.83f),title.length()+1,label.length(),0);
            TextView t=key(line,title,1,wide?56:66,KEY,()->press(codes));
            t.setText(label);
            t.setLineSpacing(dp(2),1);
        }
    }

    private void computer() {
        keys("Esc 1 2 3 4 5 6 7 8 9 0 - = ⌫",27,49,50,51,52,53,54,55,56,57,48,189,187,8);
        keys("Tab Q W E R T Y U I O P [ ] \\",9,81,87,69,82,84,89,85,73,79,80,219,221,220);
        // The macOS receiver does not map the Windows Caps Lock code.
        keys((mac?"Ctrl":"Caps")+" A S D F G H J K L ; ' Enter",mac?17:20,65,83,68,70,71,72,74,75,76,186,222,13);
        keys("Shift Z X C V B N M , . / ↑ Del",16,90,88,67,86,66,78,77,188,190,191,38,46);
        if(mac) keys("Opt ⌘ ` 空格 ← ↓ →",18,91,192,32,37,40,39);
        else keys("Ctrl Win Alt ` 空格 ← ↓ →",17,91,18,192,32,37,40,39);
        keys("Home End PgUp PgDn",36,35,33,34);
    }

    private void keys(String labels,int... codes) {
        LinearLayout line=host.row(body);
        String[] names=labels.split(" ");
        for(int i=0;i<codes.length;i++) {
            int code=codes[i];
            String name=names[i];
            float weight=code==32?4:name.length()>1?1.65f:1;
            boolean mod=code==16 || code==17 || code==18 || code==91;
            TextView t=key(line,name,weight,wide?36:45,mod?0xff3c4b63:KEY,()->press(code));
            t.setAutoSizeTextTypeUniformWithConfiguration(9,16,1,android.util.TypedValue.COMPLEX_UNIT_SP);
            t.setSingleLine();
            t.setHorizontallyScrolling(false);
            if(mod) {
                modifierKeys.computeIfAbsent(code,k->new ArrayList<>()).add(t);
                t.setOnClickListener(v->toggleModifier(code));
            }
        }
    }

    private void setModifierStyle(int code,boolean active) {
        ArrayList<TextView> keys=modifierKeys.get(code);
        if(keys==null) return;
        for(TextView key:keys) {
            key.setSelected(active);
            host.style(key,active?ACCENT:0xff3c4b63,7);
        }
    }

    private void toggleModifier(int code) {
        boolean active=!modifiers.remove(code);
        if(active) modifiers.add(code);
        setModifierStyle(code,active);
    }

    void resetModifiers() {
        for(int code:modifiers) setModifierStyle(code,false);
        modifiers.clear();
    }

    private void press(int... codes) {
        LinkedHashSet<Integer> chord=new LinkedHashSet<>(modifiers);
        for(int code:codes) chord.add(code);
        int[] combo=new int[chord.size()];
        int i=0;
        for(int code:chord) combo[i++]=code;
        resetModifiers();
        host.chord(combo);
    }
}
