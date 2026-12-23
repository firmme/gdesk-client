package fun.gblg.udphole;

import java.util.function.Consumer;
import java.util.function.IntConsumer;

final class ImeCommit {
    private ImeCommit() {}

    static void deliver(String value,Consumer<String> text,IntConsumer key) {
        StringBuilder pending=new StringBuilder();
        for(int i=0;i<value.length();) {
            int cp=value.codePointAt(i);
            i+=Character.charCount(cp);
            if(Character.isISOControl(cp)) {
                if(cp!='\n' && cp!='\r' && cp!='\t') continue;
                if(pending.length()!=0) { text.accept(pending.toString()); pending.setLength(0); }
                if(cp=='\r' && i<value.length() && value.charAt(i)=='\n') i++;
                key.accept(cp=='\t'?9:13);
            } else {
                if(cp>=Character.MIN_SURROGATE && cp<=Character.MAX_SURROGATE) continue;
                if(pending.length()+Character.charCount(cp)>256) {
                    text.accept(pending.toString());
                    pending.setLength(0);
                }
                pending.appendCodePoint(cp);
            }
        }
        if(pending.length()!=0) text.accept(pending.toString());
    }
}
