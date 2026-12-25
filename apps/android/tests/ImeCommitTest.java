package fun.gblg.udphole;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

public final class ImeCommitTest {
    public static void main(String[] args) {
        List<String> output=new ArrayList<>();
        ImeCommit.deliver("abc 中文 👋\r\n下一行\t结尾",output::add,k->output.add("KEY:"+k));
        assert output.equals(Arrays.asList("abc 中文 👋","KEY:13","下一行","KEY:9","结尾")) : output;
        output.clear();
        String first=new String(new char[255]).replace('\0','a');
        ImeCommit.deliver(first+"👋中文",output::add,k->{throw new AssertionError(k);});
        assert output.equals(Arrays.asList(first,"👋中文")) : output;
        ImeCommit.LockPrompt lock=new ImeCommit.LockPrompt();
        lock.update(true);
        assert !lock.take(false); // status arrives before first frame
        assert lock.take(true);  // first interactive frame opens keyboard
        assert !lock.take(true); // user dismissal is respected
        lock.update(true);
        assert !lock.take(true); // redundant lock status does not reopen
        lock.update(false);
        lock.update(true);
        assert lock.take(true); // a later distinct lock opens again
        lock.update(false);
        lock.update(true);
        lock.reset();
        assert !lock.take(true); // no stale request on next session
        System.out.println("IME Unicode delivery and locked desktop keyboard tests passed");
    }
}
