package fun.gblg.udphole;

import android.text.Editable;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.widget.EditText;

// Keep only the current IME composition locally. The remote caret and
// surrounding document are intentionally unavailable to the phone IME.
final class DirectInput extends EditText {
    private final Main host;
    private int generation;

    DirectInput(Main host) {
        super(host);
        this.host=host;
        setSingleLine();
        setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        setImeOptions(EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        setHint("直接输入 · 选词即发送");
        setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        setLongClickable(false);
    }

    void reset() {
        generation++;
        getText().clear();
    }

    private boolean active() {
        return isShown() && hasFocus() && hasWindowFocus() && host.inSingleApp() && host.appTextInput();
    }

    private void commit(String value) {
        if(!active() || value.isEmpty()) return;
        if("\n".equals(value) || "\r".equals(value) || "\r\n".equals(value)) host.chord(13);
        else if("\t".equals(value)) host.chord(9);
        else host.sendText(value,false);
    }

    @Override public InputConnection onCreateInputConnection(EditorInfo info) {
        if(super.onCreateInputConnection(info)==null) return null;
        int token=++generation;
        return new BaseInputConnection(this,true) {
            private boolean current() { return generation==token && active(); }
            @Override public Editable getEditable() {
                return generation==token ? DirectInput.this.getText() : super.getEditable();
            }
            @Override public boolean commitText(CharSequence text,int cursor) {
                if(!current()) return false;
                String value=text.toString();
                getEditable().clear();
                commit(value);
                return true;
            }
            @Override public boolean finishComposingText() {
                if(!current()) return false;
                String value=getEditable().toString();
                super.finishComposingText();
                getEditable().clear();
                commit(value);
                return true;
            }
            @Override public void closeConnection() {
                if(generation==token) reset();
                super.closeConnection();
            }
            @Override public boolean deleteSurroundingText(int before,int after) {
                if(!current()) return false;
                if(getEditable().length()!=0) return super.deleteSurroundingText(before,after);
                if(before==1 && after==0) host.chord(8);
                else if(before==0 && after==1) host.chord(46);
                else return false;
                return true;
            }
            @Override public boolean deleteSurroundingTextInCodePoints(int before,int after) {
                return deleteSurroundingText(before,after);
            }
            @Override public boolean performEditorAction(int action) {
                if(!current()) return false;
                finishComposingText();
                host.chord(13);
                return true;
            }
            @Override public boolean sendKeyEvent(KeyEvent event) {
                return current() && dispatchKeyEvent(event);
            }
        };
    }

    @Override public boolean onKeyDown(int code,KeyEvent event) {
        if(active()) {
            int key=0;
            switch(code) {
                case KeyEvent.KEYCODE_DEL: key=8; break;
                case KeyEvent.KEYCODE_FORWARD_DEL: key=46; break;
                case KeyEvent.KEYCODE_ENTER: case KeyEvent.KEYCODE_NUMPAD_ENTER: key=13; break;
                case KeyEvent.KEYCODE_TAB: key=9; break;
                case KeyEvent.KEYCODE_DPAD_LEFT: key=37; break;
                case KeyEvent.KEYCODE_DPAD_UP: key=38; break;
                case KeyEvent.KEYCODE_DPAD_RIGHT: key=39; break;
                case KeyEvent.KEYCODE_DPAD_DOWN: key=40; break;
            }
            if(key!=0 && length()==0) { host.chord(key); return true; }
            int c=event.getUnicodeChar();
            if(c>0 && !Character.isISOControl(c) && length()==0) {
                commit(new String(Character.toChars(c)));
                return true;
            }
        }
        return super.onKeyDown(code,event);
    }
}
