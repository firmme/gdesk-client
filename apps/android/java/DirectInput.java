package fun.gblg.udphole;

import android.text.Editable;
import android.text.Selection;
import android.text.SpannableStringBuilder;
import android.view.inputmethod.TextAttribute;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.KeyCharacterMap;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.widget.EditText;

// Keep only the current IME composition locally. The remote caret and
// surrounding document are intentionally unavailable to the phone IME.
final class DirectInput extends EditText {
    private final Main host;
    private final SpannableStringBuilder composition=new SpannableStringBuilder();
    private int generation;
    private int deadAccent;
    private long imeActivity;

    long imeActivity() { return imeActivity; }

    DirectInput(Main host) {
        super(host);
        this.host=host;
        setSingleLine();
        setInputType(InputType.TYPE_CLASS_TEXT);
        setImeOptions(EditorInfo.IME_ACTION_NONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI |
                EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        // A normal-sized editor anchor is kept behind the remote canvas.
        // Keep it opaque to the input framework but draw no local field/text.
        setTextColor(android.graphics.Color.TRANSPARENT);
        setHintTextColor(android.graphics.Color.TRANSPARENT);
        setBackgroundColor(android.graphics.Color.TRANSPARENT);
        setCursorVisible(false);
        setFocusableInTouchMode(true);
        setClickable(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        setPadding(0,0,0,0);
        setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        setLongClickable(false);
    }

    void reset() {
        generation++;
        deadAccent=0;
        clearComposition();
    }

    private void clearComposition() {
        BaseInputConnection.removeComposingSpans(composition);
        composition.clear();
        Selection.setSelection(composition,0);
    }

    private void reportSelection() {
        getContext().getSystemService(android.view.inputmethod.InputMethodManager.class)
                .updateSelection(this,Selection.getSelectionStart(composition),Selection.getSelectionEnd(composition),
                        BaseInputConnection.getComposingSpanStart(composition),
                        BaseInputConnection.getComposingSpanEnd(composition));
    }

    private boolean active() {
        return isShown() && hasFocus() && hasWindowFocus() && host.directTextAvailable();
    }

    private boolean commit(String value) {
        return active() && host.sendImeCommit(value);
    }

    @Override public InputConnection onCreateInputConnection(EditorInfo info) {
        if(super.onCreateInputConnection(info)==null) return null;
        clearComposition();
        int token=++generation;
        return new BaseInputConnection(this,true) {
            private boolean current() { return generation==token && active(); }
            @Override public Editable getEditable() {
                return generation==token ? composition : super.getEditable();
            }
            @Override public boolean commitText(CharSequence text,int cursor) {
                if(!current()) return false;
                String value=text.toString();
                if(!value.isEmpty()) imeActivity++;
                if(!commit(value)) return false;
                clearComposition();
                reportSelection();
                return true;
            }
            @Override public boolean commitText(CharSequence text,int cursor,TextAttribute attribute) {
                return commitText(text,cursor);
            }
            @Override public boolean replaceText(int start,int end,CharSequence text,int cursor,TextAttribute attribute) {
                if(!current() || start<0 || end<0) return false;
                int lo=Math.min(composition.length(),Math.min(start,end));
                int hi=Math.min(composition.length(),Math.max(start,end));
                String committed=composition.subSequence(0,lo).toString()+text
                        +composition.subSequence(hi,composition.length());
                return commitText(committed,cursor);
            }
            @Override public boolean setComposingText(CharSequence text,int cursor) {
                if(!current()) return false;
                if(text.length()!=0) imeActivity++;
                boolean handled=super.setComposingText(text,cursor);
                reportSelection();
                return handled;
            }
            @Override public boolean setComposingText(CharSequence text,int cursor,TextAttribute attribute) {
                return setComposingText(text,cursor);
            }
            @Override public boolean finishComposingText() {
                if(!current()) return false;
                String value=getEditable().toString();
                if(!commit(value)) return false;
                super.finishComposingText();
                clearComposition();
                reportSelection();
                return true;
            }
            @Override public void closeConnection() {
                if(generation==token) reset();
                super.closeConnection();
            }
            @Override public boolean deleteSurroundingText(int before,int after) {
                if(!current()) return false;
                if(before!=0 || after!=0) imeActivity++;
                if(composition.length()!=0) {
                    int caret=Math.max(0,Selection.getSelectionEnd(composition));
                    if(before<0 || after<0) return false;
                    int lo=Math.max(0,caret-before), hi=caret+Math.min(after,composition.length()-caret);
                    if(lo>0 && lo<composition.length() && Character.isLowSurrogate(composition.charAt(lo))) lo--;
                    if(hi>0 && hi<composition.length() && Character.isLowSurrogate(composition.charAt(hi))) hi++;
                    if(lo<hi) composition.delete(lo,hi);
                    reportSelection();
                    return true;
                }
                if(before==1 && after==0) return host.chord(8);
                if(before==0 && after==1) return host.chord(46);
                return false;
            }
            @Override public boolean deleteSurroundingTextInCodePoints(int before,int after) {
                return deleteSurroundingText(before,after);
            }
            @Override public boolean performEditorAction(int action) {
                if(!current()) return false;
                if(!finishComposingText()) return false;
                return host.chord(13);
            }
            @Override public boolean sendKeyEvent(KeyEvent event) {
                if(!current()) return false;
                if(event.getAction()==KeyEvent.ACTION_MULTIPLE && event.getCharacters()!=null)
                    return commitText(event.getCharacters(),1);
                if(event.getAction()==KeyEvent.ACTION_DOWN && composition.length()!=0) {
                    if(event.getKeyCode()==KeyEvent.KEYCODE_DEL) return deleteSurroundingText(1,0);
                    if(event.getKeyCode()==KeyEvent.KEYCODE_FORWARD_DEL) return deleteSurroundingText(0,1);
                    if(event.getKeyCode()==KeyEvent.KEYCODE_ENTER || event.getKeyCode()==KeyEvent.KEYCODE_NUMPAD_ENTER)
                        return finishComposingText();
                }
                return dispatchKeyEvent(event);
            }
        };
    }

    @Override public boolean onTouchEvent(android.view.MotionEvent event) { return false; }

    @Override public boolean onKeyPreIme(int code,KeyEvent event) {
        if(android.os.Build.VERSION.SDK_INT<30 && code==KeyEvent.KEYCODE_BACK
                && event.getAction()==KeyEvent.ACTION_UP && !event.isCanceled() && hasFocus()) {
            host.closePhoneKeyboard();
            return true;
        }
        return super.onKeyPreIme(code,event);
    }

    @Override public boolean onKeyDown(int code,KeyEvent event) {
        if(active()) {
            imeActivity++;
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
            if(key!=0 && composition.length()==0) return host.chord(key);
            if(composition.length()==0 && !event.isCtrlPressed() && !event.isMetaPressed()) {
                int c=event.getUnicodeChar();
                if((c&KeyCharacterMap.COMBINING_ACCENT)!=0) {
                    deadAccent=c&KeyCharacterMap.COMBINING_ACCENT_MASK;
                    return true;
                }
                if(c>0 && !Character.isISOControl(c)) {
                    int joined=deadAccent==0?0:KeyCharacterMap.getDeadChar(deadAccent,c);
                    String prefix=joined==0 && deadAccent!=0?new String(Character.toChars(deadAccent)):"";
                    deadAccent=0;
                    return commit(prefix+new String(Character.toChars(joined!=0?joined:c)));
                }
            }
        }
        return super.onKeyDown(code,event);
    }
}
