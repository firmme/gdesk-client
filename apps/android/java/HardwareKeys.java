package fun.gblg.udphole;

import android.view.KeyEvent;
import java.util.LinkedHashMap;
import java.util.Map;

final class HardwareKeys {
    interface Sink { void send(int key, boolean down); }
    private final Map<Long,Integer> held=new LinkedHashMap<>();

    void event(int device, int code, int key, boolean down, int repeat, Sink sink) {
        long id=((long)device<<32)|(code&0xffffffffL);
        if (!down) {
            Integer old=held.remove(id);
            if(old!=null && !held.containsValue(old)) sink.send(old,false);
        } else if (held.containsKey(id)) {
            if(repeat>0 && key!=16 && key!=17 && key!=18 && key!=91) sink.send(key,true);
        } else if (repeat==0) {
            boolean first=!held.containsValue(key);
            held.put(id,key);
            if(first) sink.send(key,true);
        }
    }

    void release(Sink sink) {
        Integer[] keys=new java.util.LinkedHashSet<>(held.values()).toArray(new Integer[0]);
        held.clear();
        for(int i=keys.length-1;i>=0;i--) sink.send(keys[i],false);
    }

    static int virtualKey(int code, boolean mac) {
        if(code>=KeyEvent.KEYCODE_A && code<=KeyEvent.KEYCODE_Z)
            return 65+code-KeyEvent.KEYCODE_A;
        if(code>=KeyEvent.KEYCODE_0 && code<=KeyEvent.KEYCODE_9)
            return 48+code-KeyEvent.KEYCODE_0;
        if(code>=KeyEvent.KEYCODE_F1 && code<=KeyEvent.KEYCODE_F12)
            return 112+code-KeyEvent.KEYCODE_F1;
        switch(code) {
            case KeyEvent.KEYCODE_DEL: return 8;
            case KeyEvent.KEYCODE_TAB: return 9;
            case KeyEvent.KEYCODE_ENTER: case KeyEvent.KEYCODE_NUMPAD_ENTER: return 13;
            case KeyEvent.KEYCODE_SHIFT_LEFT: case KeyEvent.KEYCODE_SHIFT_RIGHT: return 16;
            case KeyEvent.KEYCODE_CTRL_LEFT: case KeyEvent.KEYCODE_CTRL_RIGHT: return 17;
            case KeyEvent.KEYCODE_ALT_LEFT: case KeyEvent.KEYCODE_ALT_RIGHT: return 18;
            case KeyEvent.KEYCODE_CAPS_LOCK: return mac?0:20;
            case KeyEvent.KEYCODE_ESCAPE: return 27;
            case KeyEvent.KEYCODE_SPACE: return 32;
            case KeyEvent.KEYCODE_PAGE_UP: return 33;
            case KeyEvent.KEYCODE_PAGE_DOWN: return 34;
            case KeyEvent.KEYCODE_MOVE_END: return 35;
            case KeyEvent.KEYCODE_MOVE_HOME: return 36;
            case KeyEvent.KEYCODE_DPAD_LEFT: return 37;
            case KeyEvent.KEYCODE_DPAD_UP: return 38;
            case KeyEvent.KEYCODE_DPAD_RIGHT: return 39;
            case KeyEvent.KEYCODE_DPAD_DOWN: return 40;
            case KeyEvent.KEYCODE_INSERT: return mac?0:45;
            case KeyEvent.KEYCODE_FORWARD_DEL: return 46;
            case KeyEvent.KEYCODE_META_LEFT: case KeyEvent.KEYCODE_META_RIGHT: return 91;
            case KeyEvent.KEYCODE_SEMICOLON: return 186;
            case KeyEvent.KEYCODE_EQUALS: return 187;
            case KeyEvent.KEYCODE_COMMA: return 188;
            case KeyEvent.KEYCODE_MINUS: return 189;
            case KeyEvent.KEYCODE_PERIOD: return 190;
            case KeyEvent.KEYCODE_SLASH: return 191;
            case KeyEvent.KEYCODE_GRAVE: return 192;
            case KeyEvent.KEYCODE_LEFT_BRACKET: return 219;
            case KeyEvent.KEYCODE_BACKSLASH: return 220;
            case KeyEvent.KEYCODE_RIGHT_BRACKET: return 221;
            case KeyEvent.KEYCODE_APOSTROPHE: return 222;
            default: return 0;
        }
    }
}
