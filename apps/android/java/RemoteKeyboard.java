package fun.gblg.udphole;

import android.graphics.*;
import android.view.*;
import android.view.inputmethod.InputMethodManager;
import android.widget.*;
import java.util.HashMap;
import java.util.LinkedHashSet;

// Modifier selections stay local until the next key, so hiding the panel cannot
// leave a modifier held on the remote machine.
final class RemoteKeyboard extends LinearLayout {
    private static final int ACCENT=0xff428aff, KEY=0xff303642, DIM=0xffbac7dc;
    private final Main host;
    private final LinearLayout grip, tabs, body;
    private final ScrollView scroll;
    private final EditText field;
    private DirectInput direct;
    boolean phoneIme() { return page==0 || page==3; }
    private EditText editor() { return page==3?direct:field; }
    private final LinkedHashSet<Integer> modifiers=new LinkedHashSet<>();
    private final HashMap<Integer,java.util.List<TextView>> modifierKeys=new HashMap<>();
    private final android.os.Handler repeatTimer=new android.os.Handler(android.os.Looper.getMainLooper());
    private TextView heldKey;
    private int heldPointer=-1, heldCode;
    private boolean repeated;
    private final Runnable repeat=new Runnable(){
        @Override public void run(){
            if(heldKey==null || !isShown() || page!=2 || !modifiers.isEmpty()
                    || !repeatHeldKey()) return;
            repeated=true;
            repeatTimer.postDelayed(this,85);
        }
    };
    private boolean mac, wide, floating, functions;
    // macOS has no Caps Lock mapping in the legacy wire protocol. Latch Shift
    // for letters only, preserving punctuation and ordinary shortcut chords.
    private boolean macCaps;
    private float startRawX, startRawY, startX, startY;
    private int dragPointer=-1;
    private int page=1;
    private boolean awaitingIme, sawSystemIme, restartImeConnection;
    private boolean recoveringIme, imeRecoveryFailed;
    private int imeCoverage;
    private long imeActivityAtOpen;
    private final ImeOpenRecovery imeRecovery=new ImeOpenRecovery();
    private final Runnable showIme=this::requestIme;
    private final Runnable retryIme=this::reopenIme;
    private final Runnable checkImeOpen=this::verifyImeOpen;

    private void verifyImeOpen() {
        if(!isShown() || !phoneIme() || !hasWindowFocus() || android.os.Build.VERSION.SDK_INT<30)return;
        WindowInsets insets=getRootWindowInsets();
        if(insets==null)return;
        boolean visible=insets.isVisible(WindowInsets.Type.ime());
        android.graphics.Insets edge=insets.getInsets(WindowInsets.Type.ime());
        int coverage=Math.max(imeCoverage,Math.max(Math.max(edge.left,edge.right),Math.max(edge.top,edge.bottom)));
        // API 35 can describe a floating keyboard even if it covers no edge.
        // On OEMs without real bounds, only the specific positive 1px state
        // is suspect; zero occlusion alone is not a reason to reopen.
        if(visible && coverage==1 && android.os.Build.VERSION.SDK_INT>=35) {
            try {
                for(Rect rect:insets.getBoundingRects(WindowInsets.Type.ime())) {
                    if(rect.width()>1 && rect.height()>1) { coverage=2; break; }
                }
            } catch(RuntimeException | LinkageError ignored) { /* optional OEM data */ }
        }
        boolean started=page==3?direct.imeActivity()!=imeActivityAtOpen:field.length()>0;
        ImeOpenRecovery.Action action=imeRecovery.check(visible && editor().hasFocus(),coverage,started);
        if(action==ImeOpenRecovery.Action.RETRY) {
            // Some IMEs (including WeChat Keyboard on OriginOS) report visible
            // with a one-pixel window. A fresh editor and explicit show request
            // recover the local IME without touching the remote session.
            android.util.Log.i("GDeskIME","Recovery: visible="+visible+" edge="+coverage);
            recoveringIme=true;
            awaitingIme=true;
            sawSystemIme=false;
            removeCallbacks(showIme);
            host.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(editor().getWindowToken(),0);
            postDelayed(retryIme,260);
        } else if(action==ImeOpenRecovery.Action.FAILED) {
            imeRecoveryFailed=true;
            android.util.Log.w("GDeskIME","Local IME still unavailable after bounded retry");
            host.toast("输入法未正常显示，可在键盘菜单切换系统输入法");
            if(!visible) dismiss(false);
        } else if(visible) systemImeVisibility(true,coverage);
    }

    boolean imeRecoveryFailed() { return imeRecoveryFailed; }

    private void reopenIme() {
        if(!recoveringIme || !isShown() || !phoneIme() || !hasWindowFocus()) {
            recoveringIme=false;
            return;
        }
        if(page==3 && direct.getParent() instanceof ViewGroup) {
            ViewGroup parent=(ViewGroup)direct.getParent();
            int index=parent.indexOfChild(direct);
            ViewGroup.LayoutParams params=direct.getLayoutParams();
            direct.reset();
            parent.removeView(direct);
            direct=createDirectEditor();
            parent.addView(direct,index,params);
        }
        recoveringIme=false;
        sawSystemIme=false;
        awaitingIme=true;
        imeCoverage=0;
        restartImeConnection=true;
        imeActivityAtOpen=direct.imeActivity();
        editor().requestFocus();
        post(showIme);
        postDelayed(showIme,180);
        postDelayed(checkImeOpen,1800);
    }

    private void openIme(boolean restart) {
        removeCallbacks(showIme);
        removeCallbacks(retryIme);
        removeCallbacks(checkImeOpen);
        recoveringIme=false;
        imeRecoveryFailed=false;
        imeRecovery.begin();
        imeCoverage=0;
        imeActivityAtOpen=direct.imeActivity();
        awaitingIme=true;
        restartImeConnection=restart || !editor().hasFocus();
        // Switching between two local IME editors can keep the same visible
        // input method without a new inset callback.
        WindowInsets i=getRootWindowInsets();
        sawSystemIme=android.os.Build.VERSION.SDK_INT>=30 && i!=null && i.isVisible(WindowInsets.Type.ime());
        editor().requestFocus();
        post(showIme);
        postDelayed(showIme,180);
        postDelayed(checkImeOpen,1800);
    }

    // Observe the system, rather than treating an old EditText as evidence a
    // soft keyboard is still open. The intentional recovery hide is not a
    // user dismissal. A zero-inset floating keyboard remains valid.
    void systemImeVisibility(boolean visible,int coverage) {
        if(getVisibility()!=VISIBLE || !phoneIme() || recoveringIme || !hasWindowFocus())return;
        imeCoverage=visible?coverage:0;
        if(visible) {
            sawSystemIme=true;
            awaitingIme=false;
            if(coverage!=1) imeRecoveryFailed=false;
        } else if(sawSystemIme) dismiss(false);
    }

    void hostFocusRegained() {
        if(!isShown() || !phoneIme() || recoveringIme || !hasWindowFocus())return;
        // A system IME picker or popup can temporarily remove window focus
        // and report hidden insets. That is not an intentional keyboard close.
        WindowInsets i=getRootWindowInsets();
        boolean hidden=android.os.Build.VERSION.SDK_INT>=30 && i!=null && !i.isVisible(WindowInsets.Type.ime());
        if(!editor().hasFocus() || (hidden && (sawSystemIme || awaitingIme))) openIme(true);
    }

    @Override public boolean dispatchKeyEventPreIme(KeyEvent event) {
        // Older APIs have no isVisible(ime), notably for a floating keyboard.
        if(android.os.Build.VERSION.SDK_INT<30 && phoneIme() && isShown()
                && event.getKeyCode()==KeyEvent.KEYCODE_BACK && event.getAction()==KeyEvent.ACTION_UP
                && !event.isCanceled()) { close(); return true; }
        return super.dispatchKeyEventPreIme(event);
    }

    private void requestIme() {
        EditText field=editor();
        if((!awaitingIme && !restartImeConnection) || !field.isShown() || !field.hasWindowFocus()) return;
        field.requestFocus();
        if(!field.hasFocus()) return;
        InputMethodManager manager=host.getSystemService(InputMethodManager.class);
        // The invisible editor is reused. Some IMEs retain the old connection
        // after hide/reattach; its generation was invalidated on close. Give
        // every newly opened page a fresh InputConnection, even if an early
        // visibility callback already reported that the keyboard is visible.
        boolean restarting=restartImeConnection;
        if(restarting) {
            restartImeConnection=false;
            manager.restartInput(field);
        }
        if(!awaitingIme && !(restarting && imeRecovery.retried()))return;
        if(imeRecovery.retried()) {
            // Explicit IMM path complements the insets API used on the first
            // attempt. Do not request a forced keyboard or change global IME.
            manager.showSoftInput(field,0);
        }
        if(android.os.Build.VERSION.SDK_INT>=30 && field.getWindowInsetsController()!=null) {
            field.getWindowInsetsController().show(WindowInsets.Type.ime());
        } else if(manager.showSoftInput(field,InputMethodManager.SHOW_IMPLICIT)) awaitingIme=false;
    }

    RemoteKeyboard(Main host) {
        super(host);
        this.host=host;
        setOrientation(VERTICAL);
        setVisibility(GONE);
        setBackgroundColor(0xff101319);
        setClickable(true);
        grip=host.row(this);
        grip.setVisibility(GONE);
        TextView drag=key(grip,"⠿  拖动键盘",1,30,Color.TRANSPARENT,()->{});
        drag.setContentDescription("拖动悬浮键盘");
        drag.setTextColor(DIM);
        drag.setOnTouchListener((v,event)->dragFloating(event));
        TextView close=key(grip,"×",1,30,Color.TRANSPARENT,this::close);
        close.setLayoutParams(new LayoutParams(dp(40),dp(34)));
        close.setContentDescription("收起键盘");
        tabs=host.row(this);
        tabs.setPadding(dp(4),dp(3),dp(4),dp(1));
        scroll=new ScrollView(host);
        addView(scroll,new LayoutParams(-1,-2));
        body=host.column();
        body.setPadding(dp(4),dp(3),dp(4),dp(4));
        scroll.addView(body);
        direct=createDirectEditor();
        field=new EditText(host);
        field.setSingleLine();
        field.setFocusableInTouchMode(true);
        field.setTextSize(15);
        field.setTextColor(Color.WHITE);
        field.setHintTextColor(DIM);
        field.setHint("输入文字发送");
        field.setBackground(host.shape(KEY,9));
        field.setPadding(dp(10),0,dp(10),0);
        field.setImeOptions(android.view.inputmethod.EditorInfo.IME_ACTION_SEND |
                android.view.inputmethod.EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                android.view.inputmethod.EditorInfo.IME_FLAG_NO_FULLSCREEN);
        field.setOnEditorActionListener((v,id,e)->{paste(); return true;});
    }

    private DirectInput createDirectEditor() {
        DirectInput input=new DirectInput(host);
        input.setId(View.generateViewId());
        input.setTextSize(15);
        input.setPadding(0,0,0,0);
        return input;
    }

    private int dp(int n) { return host.dp(n); }

    @Override protected void onMeasure(int w,int h) {
        int available=MeasureSpec.getSize(h);
        int cap=phoneIme() ? available : Math.min(dp(392),Math.round(available*.52f));
        if(floating) w=MeasureSpec.makeMeasureSpec(Math.min(MeasureSpec.getSize(w),dp(650)),MeasureSpec.EXACTLY);
        if(page==2 && body.getChildCount()>0) {
            int rows=body.getChildCount();
            int fixed=(floating?dp(36):0)+(tabs.getVisibility()==VISIBLE?dp(38):0)+body.getPaddingTop()+body.getPaddingBottom()+rows*2*dp(1);
            int comfortable=fixed+rows*dp(32);
            cap=Math.min(dp(420),Math.min(Math.round(available*.74f),Math.max(cap,comfortable)));
            int normal=dp(MeasureSpec.getSize(w)>=dp(560)?38:46);
            int height=Math.max(dp(32),Math.min(normal,(cap-fixed)/rows));
            for(int i=0;i<rows;i++) {
                LinearLayout line=(LinearLayout)body.getChildAt(i);
                for(int j=0;j<line.getChildCount();j++) line.getChildAt(j).getLayoutParams().height=height;
            }
        }
        super.onMeasure(w,MeasureSpec.makeMeasureSpec(cap,MeasureSpec.AT_MOST));
    }

    int type() { return page; }

    boolean floating() { return floating; }

    void setFloating(boolean enabled) {
        floating=enabled;
        grip.setVisibility(enabled?VISIBLE:GONE);
        setBackground(enabled?host.shape(0xfa101319,14):host.shape(0xff101319,0));
        setTranslationX(0);
        setTranslationY(0);
    }

    private void moveFloating(float x,float y) {
        if(!floating || !(getParent() instanceof View)) return;
        View parent=(View)getParent();
        setTranslationX(Math.max(-getLeft(),Math.min(x,parent.getWidth()-getRight())));
        setTranslationY(Math.max(-getTop(),Math.min(y,parent.getHeight()-getBottom())));
    }

    private boolean dragFloating(MotionEvent event) {
        int index=event.getActionIndex();
        switch(event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                dragPointer=event.getPointerId(index);
                startRawX=event.getRawX();
                startRawY=event.getRawY();
                startX=getTranslationX();
                startY=getTranslationY();
                stopRepeat();
                break;
            case MotionEvent.ACTION_MOVE:
                if(dragPointer==event.getPointerId(0))
                    moveFloating(startX+event.getRawX()-startRawX,startY+event.getRawY()-startRawY);
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                dragPointer=-1;
                break;
            default:
                break;
        }
        return true;
    }

    @Override protected void onLayout(boolean changed,int l,int t,int r,int b) {
        super.onLayout(changed,l,t,r,b);
        if(floating) moveFloating(getTranslationX(),getTranslationY());
    }

    void open(boolean isMac,int index) {
        boolean oneApp=host.inSingleApp();
        int next=oneApp && !host.appTextInput()?2:index;
        boolean same=isShown() && mac==isMac && next==page;
        mac=isMac;
        wide=((View)getParent()).getWidth()>=dp(560);
        field.setHint(oneApp?"输入文字后发送":"输入文字粘贴到电脑");
        setVisibility(VISIBLE);
        renderTabs(next);
        if(!same) select(next);
        else if(phoneIme()) openIme(false);
    }

    private void hideIme(boolean requestHide) {
        awaitingIme=sawSystemIme=restartImeConnection=recoveringIme=false;
        removeCallbacks(showIme);
        removeCallbacks(retryIme);
        removeCallbacks(checkImeOpen);
        if(requestHide)host.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(getWindowToken(),0);
        direct.reset();
        editor().clearFocus();
        if(direct.getParent() instanceof ViewGroup)((ViewGroup)direct.getParent()).removeView(direct);
    }

    void close() { imeRecoveryFailed=false; dismiss(true); }

    private void dismiss(boolean requestHide) {
        if(getVisibility()!=VISIBLE) return;
        if(phoneIme()) hideIme(requestHide);
        field.setText("");
        macCaps=false;
        resetModifiers();
        setVisibility(GONE);
        host.keyboardClosed();
    }

    private void renderTabs(int active) {
        tabs.removeAllViews();
        boolean directOnly=active==3;
        tabs.setVisibility(directOnly || active==2?GONE:VISIBLE);
        body.setPadding(directOnly?0:dp(4),directOnly?0:dp(3),directOnly?0:dp(4),directOnly?0:dp(4));
        if(directOnly || active==2) return;
        int imePage = host.directTextAvailable() ? 3 : 0;
        if (!host.inSingleApp() || host.directTextAvailable()) {
            boolean sel = active == 0 || active == 3;
            TextView t = key(tabs, "输入法", 1, 32, sel ? ACCENT : 0xff1e242e, () -> host.switchKeyboardMode(imePage));
            t.setTextSize(12);
        }
        TextView sc = key(tabs, "快捷键", 1, 32, active == 1 ? ACCENT : 0xff1e242e, () -> host.switchKeyboardMode(1));
        sc.setTextSize(12);
        TextView pc = key(tabs, "电脑键盘", 1, 32, active == 2 ? ACCENT : 0xff1e242e, () -> host.switchKeyboardMode(2));
        pc.setTextSize(12);
        TextView hide = key(tabs, "收起", 0.7f, 32, 0xff252c38, this::close);
        hide.setTextSize(12);
    }

    private void select(int index) {
        if(phoneIme() && index!=page) hideIme(true);
        page=index;
        renderTabs(page);
        resetModifiers();
        modifierKeys.clear();
        body.removeAllViews();
        scroll.scrollTo(0,0);
        if(phoneIme()) {
            EditText field=editor();
            if(field.getParent()!=null) ((ViewGroup)field.getParent()).removeView(field);
            if(page==3) host.attachDirectEditor(direct);
            else {
                LinearLayout line=host.row(body);
                line.addView(field,new LayoutParams(0,dp(44),3));
                key(line,"粘贴",1,44,ACCENT,this::paste);
            }
            openIme(true);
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
        keyboardStyle(t,color);
        t.setOnClickListener(v->{v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);action.run();});
        LayoutParams lp=new LayoutParams(0,dp(height),weight);
        int gap=dp(page==2?1:3);
        lp.setMargins(gap,gap,gap,gap);
        line.addView(t,lp);
        return t;
    }

    private void keyboardStyle(TextView key,int color) {
        android.graphics.drawable.StateListDrawable state=new android.graphics.drawable.StateListDrawable();
        state.addState(new int[]{android.R.attr.state_pressed},host.shape(0xff428aff,7));
        state.addState(new int[]{},host.shape(color,7));
        key.setBackground(state);
    }

    private void shortcuts() {
        int mod=mac?91:17;
        String prefix=mac?"⌘":"Ctrl+";
        String[] names={"C","V","X","A","Z","S","F","W","N"};
        String[] captions={"复制","粘贴","剪切","全选","撤销","保存","查找","关闭窗口","新建",
                "切换应用",mac?"所有窗口":"显示桌面",mac?"搜索":"开始菜单"};
        int cols=wide?6:3;
        LinearLayout line=null;
        for(int i=0;i<(host.inSingleApp()?names.length:captions.length);i++) {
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

    private static final int CHANGE_PAGE=-1, HIDE_KEY=-2;

    private void changeComputerPage() {
        // The view instances change, not the pending chord.
        stopRepeat();
        functions=!functions;
        modifierKeys.clear();
        body.removeAllViews();
        computer();
        scroll.scrollTo(0,0);
    }

    private void computer() {
        if(functions) {
            keys("Esc F1 F2 F3 F4 F5 F6",27,112,113,114,115,116,117);
            keys("F7 F8 F9 F10 F11 F12",118,119,120,121,122,123);
            keys("Home End PgUp PgDn Ins Del ⌫",36,35,33,34,45,46,8);
            keys("Caps - = ` [ ] \\ ; ' Enter",20,189,187,192,219,221,220,186,222,13);
        } else {
            keys("Esc 1 2 3 4 5 6 7 8 9 0 ⌫",27,49,50,51,52,53,54,55,56,57,48,8);
            keys("Tab Q W E R T Y U I O P",9,81,87,69,82,84,89,85,73,79,80);
            keys("Caps A S D F G H J K L Enter",20,65,83,68,70,71,72,74,75,76,13);
            keys("Shift Z X C V B N M , . /",16,90,88,67,86,66,78,77,188,190,191);
        }
        String modifiers=mac?"Ctrl Opt ⌘":"Ctrl Win Alt";
        if(functions) keys(modifiers+" Shift 空格 ← ↑ ↓ → ABC 收起",17,mac?18:91,mac?91:18,16,32,37,38,40,39,CHANGE_PAGE,HIDE_KEY);
        else keys(modifiers+" 空格 ← ↑ ↓ → Fn 收起",17,mac?18:91,mac?91:18,32,37,38,40,39,CHANGE_PAGE,HIDE_KEY);
    }

    private void keys(String labels,int... codes) {
        LinearLayout line=host.row(body);
        String[] names=labels.split(" ");
        for(int i=0;i<codes.length;i++) {
            int code=codes[i];
            String name=names[i];
            float weight=code==32?4:name.length()>1?1.65f:1;
            if(!functions) {
                if(code==9 || code==8) weight=1.5f;
                if(code==20 || code==13) weight=1.8f;
                if(code==16) weight=2.25f;
            }
            boolean mod=code==16 || code==17 || code==18 || code==91;
            TextView t=key(line,name,weight,wide?36:45,mod?0xff3c4b63:KEY,()->press(code));
            if(code==CHANGE_PAGE) {
                keyboardStyle(t,0xff294266);
                t.setContentDescription(functions?"切换到常用键":"切换到扩展键");
                t.setOnClickListener(v->{v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);changeComputerPage();});
            }else if(code==HIDE_KEY){
                keyboardStyle(t,0xff294266);
                t.setOnClickListener(v->close());
            }
            t.setAutoSizeTextTypeUniformWithConfiguration(9,16,1,android.util.TypedValue.COMPLEX_UNIT_SP);
            t.setSingleLine();
            t.setHorizontallyScrolling(false);
            if(code==20 && mac) {
                modifierKeys.computeIfAbsent(code,k->new java.util.ArrayList<>()).add(t);
                setModifierStyle(code,macCaps);
                t.setOnClickListener(v->{macCaps=!macCaps;setModifierStyle(code,macCaps);});
            } else if(mod) {
                modifierKeys.computeIfAbsent(code,k->new java.util.ArrayList<>()).add(t);
                t.setOnClickListener(v->toggleModifier(code));
                setModifierStyle(code,modifiers.contains(code));
            } else if(code>0 && (code<112 || code>123) && code!=20 && code!=27 && code!=13) {
                t.setOnTouchListener((v,event)->holdKey(t,code,event));
            }
        }
    }

    private boolean holdKey(TextView key,int code,MotionEvent e) {
        switch(e.getActionMasked()){
            case MotionEvent.ACTION_DOWN:
                stopRepeat();
                heldKey=key;
                heldCode=code;
                heldPointer=e.getPointerId(0);
                repeated=false;
                key.setPressed(true);
                key.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
                if(modifiers.isEmpty())repeatTimer.postDelayed(repeat,ViewConfiguration.getKeyRepeatTimeout());
                break;
            case MotionEvent.ACTION_MOVE:
                int index=e.findPointerIndex(heldPointer);
                int slop=ViewConfiguration.get(getContext()).getScaledTouchSlop();
                if(heldKey==key && (index<0 || e.getX(index)<-slop || e.getX(index)>=key.getWidth()+slop
                        || e.getY(index)<-slop || e.getY(index)>=key.getHeight()+slop))stopRepeat();
                break;
            case MotionEvent.ACTION_UP:
                if(heldKey==key && e.getPointerId(e.getActionIndex())==heldPointer){
                    boolean tap=!repeated && e.getX()>=0 && e.getX()<key.getWidth()
                            && e.getY()>=0 && e.getY()<key.getHeight();
                    stopRepeat();
                    if(tap)key.performClick();
                }
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
            case MotionEvent.ACTION_CANCEL:
                if(heldKey==key)stopRepeat();
                break;
            default:
                break;
        }
        return true;
    }

    void stopRepeat(){
        repeatTimer.removeCallbacks(repeat);
        if(heldKey!=null)heldKey.setPressed(false);
        heldKey=null;
        heldPointer=-1;
    }

    @Override public void onWindowFocusChanged(boolean focused){
        super.onWindowFocusChanged(focused);
        if(!focused)resetModifiers();
        else if(awaitingIme) editor().post(this::requestIme);
    }

    @Override protected void onDetachedFromWindow(){
        stopRepeat();
        super.onDetachedFromWindow();
    }

    private void setModifierStyle(int code,boolean active) {
        java.util.List<TextView> keys=modifierKeys.get(code);
        if(keys==null) return;
        for(TextView key:keys){
            key.setSelected(active);
            keyboardStyle(key,active?ACCENT:0xff3c4b63);
        }
    }

    private void toggleModifier(int code) {
        stopRepeat();
        boolean active=!modifiers.remove(code);
        if(active) modifiers.add(code);
        setModifierStyle(code,active);
    }

    void resetModifiers() {
        stopRepeat();
        for(int code:modifiers) setModifierStyle(code,false);
        modifiers.clear();
    }

    private boolean repeatHeldKey() {
        if(mac && macCaps && heldCode>=65 && heldCode<=90) {
            host.chord(16,heldCode);
            return true;
        }
        return host.repeatKey(heldCode);
    }

    private void press(int... codes) {
        LinkedHashSet<Integer> chord=new LinkedHashSet<>(modifiers);
        if(mac && macCaps && codes.length==1 && codes[0]>=65 && codes[0]<=90
                && !chord.contains(17) && !chord.contains(91) && !chord.contains(18)) {
            if(!chord.remove(16))chord.add(16);
        }
        for(int code:codes) chord.add(code);
        int[] combo=new int[chord.size()];
        int i=0;
        for(int code:chord) combo[i++]=code;
        resetModifiers();
        host.chord(combo);
    }
}
