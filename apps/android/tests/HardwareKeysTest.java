package fun.gblg.udphole;

import android.view.KeyEvent;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

public final class HardwareKeysTest {
    private static void expect(List<String> actual,String... expected) {
        if(!actual.equals(Arrays.asList(expected))) throw new AssertionError(actual);
        actual.clear();
    }

    public static void main(String[] args) {
        HardwareKeys keys=new HardwareKeys();
        List<String> log=new ArrayList<>();
        HardwareKeys.Sink sink=(code,down)->log.add(code+(down?" down":" up"));
        int ctrl=KeyEvent.KEYCODE_CTRL_LEFT, letter=KeyEvent.KEYCODE_A;
        keys.event(1,ctrl,17,true,0,sink);
        keys.event(1,ctrl,17,true,1,sink);
        keys.event(1,letter,65,true,0,sink);
        keys.event(1,letter,65,true,1,sink);
        keys.event(1,letter,65,false,0,sink);
        keys.event(1,ctrl,17,false,0,sink);
        expect(log,"17 down","65 down","65 down","65 up","17 up");

        keys.event(1,ctrl,17,true,0,sink);
        keys.event(2,KeyEvent.KEYCODE_CTRL_RIGHT,17,true,0,sink);
        keys.event(1,ctrl,17,false,0,sink);
        keys.event(1,letter,65,true,0,sink);
        keys.release(sink);
        keys.release(sink);
        keys.event(1,letter,65,true,2,sink);
        keys.event(1,letter,65,false,0,sink);
        keys.event(2,KeyEvent.KEYCODE_CTRL_RIGHT,17,false,0,sink);
        expect(log,"17 down","65 down","65 up","17 up");

        keys.event(1,letter,65,true,0,sink);
        keys.event(1,letter,65,false,0,sink);
        expect(log,"65 down","65 up");
        if(HardwareKeys.virtualKey(KeyEvent.KEYCODE_META_RIGHT,true)!=91
                || HardwareKeys.virtualKey(KeyEvent.KEYCODE_DPAD_LEFT,false)!=37
                || HardwareKeys.virtualKey(KeyEvent.KEYCODE_F12,false)!=123
                || HardwareKeys.virtualKey(KeyEvent.KEYCODE_VOLUME_UP,false)!=0)
            throw new AssertionError("key mapping");
        System.out.println("HardwareKeysTest passed");
    }
}
