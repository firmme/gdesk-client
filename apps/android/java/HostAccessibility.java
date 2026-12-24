package fun.gblg.udphole;

import android.accessibilityservice.*;
import android.content.*;
import android.graphics.*;
import android.os.*;
import android.text.InputType;
import android.view.*;
import android.view.accessibility.*;
import org.json.*;
import java.util.*;

/** Attended input only. Does not listen to keystrokes, read clipboard, take screenshots,
 * store field contents, or interact with permission panels and authentication screens. */
public final class HostAccessibility extends AccessibilityService {
    private static HostAccessibility service;
    private final Handler ui=new Handler(Looper.getMainLooper());
    private final ArrayDeque<Job> queue=new ArrayDeque<>();
    private boolean drawing;private long revision,pressAt;
    private int held=-1,pressWindow=-1;private final ArrayList<Point> path=new ArrayList<>();
    @Override protected void onServiceConnected(){super.onServiceConnected();service=this;}
    @Override public void onAccessibilityEvent(AccessibilityEvent e){
        if(HostSession.current==null||!HostSession.current.policy.control || held<0 || e==null)return;
        if(e.getEventType()==AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED && pressWindow>=0 && e.getWindowId()!=pressWindow)clear();
    }
    @Override public void onInterrupt(){revoke();}
    @Override public boolean onUnbind(Intent i){revoke();return super.onUnbind(i);}
    @Override public void onDestroy(){revoke();super.onDestroy();}
    private void revoke(){
        if(service!=this)return;clear();service=null;HostSession h=HostSession.current;
        if(h!=null)h.toView(true);
    }
    static boolean available(){return service!=null;}
    static void clear(){HostAccessibility s=service;if(s!=null){s.revision++;s.queue.clear();s.resetPress();}}
    private void resetPress(){held=-1;pressAt=0;pressWindow=-1;path.clear();}
    static void input(HostSession h,Object action){
        HostAccessibility s=service;
        if(s==null || h==null || !h.canInput())return;
        try{s.consume(h,action);}catch(RuntimeException ignored){s.resetPress();}
    }
    private static boolean blocked(String name,String mine,boolean allowOwnHome){
        if(name==null||name.isEmpty()||name.equals("android"))return true;
        if(name.equals(mine))return !allowOwnHome;
        String p=name.toLowerCase(Locale.ROOT);
        for(String part:new String[]{".systemui",".permissioncontroller",".permissionmanager",".permission.ui",
                ".packageinstaller",".settings",".keyguard",".biometric",".credentialmanager",".credentialprovider",
                ".securitycenter",".securitypermission",".authenticator",".devicepolicy"})if(p.contains(part))return true;
        return false;
    }
    private static boolean sensitive(AccessibilityNodeInfo node){
        if(node==null)return false;
        if(node.isPassword() || (Build.VERSION.SDK_INT>=34&&node.isAccessibilityDataSensitive()))return true;
        int type=node.getInputType(),c=type&InputType.TYPE_MASK_CLASS,v=type&InputType.TYPE_MASK_VARIATION;
        return (c==InputType.TYPE_CLASS_TEXT && (v==InputType.TYPE_TEXT_VARIATION_PASSWORD||v==InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD||
            v==InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD)) || (c==InputType.TYPE_CLASS_NUMBER&&v==InputType.TYPE_NUMBER_VARIATION_PASSWORD);
    }
    private static boolean sensitiveFocus(AccessibilityNodeInfo r){
        if(sensitive(r))return true;AccessibilityNodeInfo n=r.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if(n==null)return false;try{return sensitive(n);}finally{n.recycle();}
    }
    /** Return active ordinary application window ID. An overlay at the contact point or
     * any new focused dialog from another package gets the final say, never coordinates alone. */
    private int target(HostSession h,Point pt,boolean ownHome){
        return targetPath(h,pt==null?Collections.<Point>emptyList():Collections.singletonList(pt),ownHome);
    }
    private int targetPath(HostSession h,List<Point> points,boolean ownHome){
        if(!h.canInput())return -1;
        AccessibilityNodeInfo r=getRootInActiveWindow();if(r==null)return -1;
        List<AccessibilityWindowInfo> ws=null;
        try{
            int id=r.getWindowId();
            String name=r.getPackageName()==null?"":r.getPackageName().toString();
            if(blocked(name,getPackageName(),ownHome) || sensitiveFocus(r))return -1;
            ws=getWindows();if(ws==null||ws.isEmpty())return -1;
            int layer=Integer.MIN_VALUE;Rect box=new Rect(),activeBox=new Rect();
            for(AccessibilityWindowInfo win:ws)if(win.getId()==id){
                if(win.getType()!=AccessibilityWindowInfo.TYPE_APPLICATION || !win.isActive() ||
                    (Build.VERSION.SDK_INT>=30&&win.getDisplayId()!=Display.DEFAULT_DISPLAY))return -1;
                layer=win.getLayer();win.getBoundsInScreen(activeBox);break;
            }
            if(layer==Integer.MIN_VALUE)return -1;
            for(Point pt:points)if(!activeBox.contains(pt.x,pt.y))return -1;
            for(AccessibilityWindowInfo win:ws){
                if(win.getId()==id || win.getLayer()<=layer || (Build.VERSION.SDK_INT>=30&&win.getDisplayId()!=Display.DEFAULT_DISPLAY))continue;
                if(win.isActive()||win.isFocused())return -1;
                win.getBoundsInScreen(box);for(Point pt:points)if(box.contains(pt.x,pt.y))return -1;
            }
            return id;
        }finally{r.recycle();if(ws!=null)for(AccessibilityWindowInfo win:ws)win.recycle();}
    }
    private static Point point(HostSession s,JSONObject obj){
        if(obj==null || obj.optBoolean("relative",false))return null;
        int x=HostPolicy.axis(obj.optInt("x",-1),s.sourceW),y=HostPolicy.axis(obj.optInt("y",-1),s.sourceH);
        return x<0||y<0?null:new Point(x,y);
    }
    private void addPoint(Point p){
        if(path.isEmpty()||!path.get(path.size()-1).equals(p)){
            if(path.size()>=63)path.remove(1);path.add(p);
        }
    }
    private void consume(HostSession h,Object raw){
        if("Release".equals(raw)){clear();return;}
        if(!(raw instanceof JSONObject))return;
        JSONObject o=(JSONObject)raw;JSONArray a;
        if(o.has("Move")){
            if(held==0){Point pt=point(h,o.optJSONObject("Move"));if(pt!=null)addPoint(pt);}
            return;
        }
        if((a=o.optJSONArray("Button"))!=null && a.length()==3){
            int b=a.optInt(0,-1);if(b!=0&&b!=1)return;
            Point pt=point(h,a.optJSONObject(2));if(pt==null){resetPress();return;}
            if(a.optBoolean(1)){
                resetPress();int id=target(h,pt,false);if(id<0)return;
                held=b;pressWindow=id;pressAt=SystemClock.uptimeMillis();addPoint(pt);
            }else if(held==b){
                int window=pressWindow;long elapsed=SystemClock.uptimeMillis()-pressAt;
                if(elapsed>15000||target(h,pt,false)!=window){resetPress();return;}
                addPoint(pt);ArrayList<Point> points=new ArrayList<>(path);resetPress();
                if(points.isEmpty())return;
                int longest=0;Point first=points.get(0);
                for(Point p:points)longest=Math.max(longest,Math.max(Math.abs(p.x-first.x),Math.abs(p.y-first.y)));
                boolean drag=b==0&&longest>ViewConfiguration.get(this).getScaledTouchSlop();
                boolean hold=b==1||(!drag && elapsed>=ViewConfiguration.getLongPressTimeout());
                if(!drag)points=new ArrayList<>(Collections.singletonList(first));
                long duration=hold?ViewConfiguration.getLongPressTimeout()+80L:(drag?Math.max(90,Math.min(elapsed,600)):45);
                enqueue(h,window,points,duration);
            }
            return;
        }
        int dx=0,dy=0;Point from=null;
        if((a=o.optJSONArray("Scroll"))!=null&&a.length()==3){
            dx=a.optInt(0);dy=a.optInt(1);from=point(h,a.optJSONObject(2));
        }else if((a=o.optJSONArray("Wheel"))!=null&&a.length()==2){
            dy=a.optInt(0);from=point(h,a.optJSONObject(1));
        }
        if(from!=null && (dx!=0||dy!=0)){
            int win=target(h,from,false);if(win<0 || queue.size()>2)return;
            float density=getResources().getDisplayMetrics().density;
            int x=scrollTo(from.x,dx,h.sourceW,density),y=scrollTo(from.y,dy,h.sourceH,density);
            Point to=new Point(x,y);if(to.equals(from)||target(h,to,false)!=win)return;
            enqueue(h,win,Arrays.asList(from,to),140);return;
        }
        if(o.has("AndroidNavigation")){
            String key=o.optString("AndroidNavigation","");boolean home="home".equals(key);
            int code=home?GLOBAL_ACTION_HOME:"back".equals(key)?GLOBAL_ACTION_BACK:"recents".equals(key)?GLOBAL_ACTION_RECENTS:0;
            // HOME may leave the just-authorized GDesk app but never touches a system prompt.
            if(code!=0 && target(h,null,home)>=0){clear();performGlobalAction(code);}
            return;
        }
        if(o.has("AndroidText")||o.has("Text"))edit(h,o.optString(o.has("AndroidText")?"AndroidText":"Text",""),0);
        else if((a=o.optJSONArray("Key"))!=null&&a.length()==2&&a.optBoolean(1)){
            int k=a.optInt(0);if(k==8||k==46||k==13)edit(h,"",k);
        }
    }
    private static int scrollTo(int p,int wheel,int size,float d){
        if(wheel==0)return p;
        // WM_MOUSEWHEEL +120 is one notch up; swiping down reveals earlier content.
        float travel=Math.max(18*d,Math.min(0.60f*size,Math.abs((long)wheel)*0.75f*d));
        return HostPolicy.clamp(Math.round(p+Math.signum((float)wheel)*travel),0,size-1);
    }
    static final class Job{
        final HostSession h;final int window;final ArrayList<Point> points;final long duration,rev;
        Job(HostSession s,int id,List<Point> pts,long ms,long rev){h=s;window=id;points=new ArrayList<>(pts);duration=ms;this.rev=rev;}
    }
    private void enqueue(HostSession h,int window,List<Point> pts,long span){
        if(queue.size()>=12)return;queue.add(new Job(h,window,pts,span,revision));drain();
    }
    private void drain(){
        if(drawing)return;Job j=queue.poll();if(j==null)return;
        if(j.rev!=revision || service!=this || !j.h.canInput()){queue.clear();return;}
        if(targetPath(j.h,j.points,false)!=j.window){ui.post(this::drain);return;}
        Path line=new Path();Point start=j.points.get(0);line.moveTo(start.x,start.y);
        for(int i=1;i<j.points.size();i++){Point p=j.points.get(i);line.lineTo(p.x,p.y);}
        GestureDescription.Builder g=new GestureDescription.Builder();
        if(Build.VERSION.SDK_INT>=30)g.setDisplayId(Display.DEFAULT_DISPLAY);
        g.addStroke(new GestureDescription.StrokeDescription(line,0,j.duration));
        drawing=true;
        GestureResultCallback cb=new GestureResultCallback(){
            public void onCompleted(GestureDescription d){drawing=false;drain();}
            public void onCancelled(GestureDescription d){drawing=false;drain();}
        };
        try{if(!dispatchGesture(g.build(),cb,ui)){drawing=false;ui.post(this::drain);}}
        catch(RuntimeException e){drawing=false;ui.post(this::drain);}
    }
    private void edit(HostSession h,String insert,int vk){
        if(insert.length()>8192 || target(h,null,false)<0)return;
        AccessibilityNodeInfo r=getRootInActiveWindow();if(r==null)return;
        AccessibilityNodeInfo field=null;
        try{
            field=r.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
            if(field==null || !field.isEditable() || !field.isFocused() || !field.isEnabled() || !field.isVisibleToUser() ||
                field.getWindowId()!=r.getWindowId() || sensitive(field) ||
                blocked(field.getPackageName()==null?"":field.getPackageName().toString(),getPackageName(),false))return;
            if(vk==13 && Build.VERSION.SDK_INT>=30 && field.getActionList().contains(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER) &&
                field.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId()))return;
            if(vk==13 && (field.getInputType()&InputType.TYPE_TEXT_FLAG_MULTI_LINE)==0)return;
            CharSequence text=field.getText();String original=text==null||field.isShowingHintText()?"":text.toString();
            HostEdit out=HostEdit.apply(original,field.getTextSelectionStart(),field.getTextSelectionEnd(),insert,vk);if(out==null)return;
            Bundle content=new Bundle();content.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,out.value);
            if(field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT,content)){
                Bundle selection=new Bundle();selection.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT,out.caret);
                selection.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT,out.caret);
                field.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION,selection);
            }
        }finally{if(field!=null)field.recycle();r.recycle();}
    }
}
