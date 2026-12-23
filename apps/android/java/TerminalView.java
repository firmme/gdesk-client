package fun.gblg.udphole;

import android.content.Context;
import android.graphics.*;
import android.text.InputType;
import android.view.*;
import android.view.inputmethod.*;
import java.nio.charset.StandardCharsets;
import java.util.*;

/**
 * Interactive ANSI/CJK terminal Canvas view backed by Rust vt100 binary cell-span snapshots.
 * Supports Chinese IME via BaseInputConnection, dynamic rows x cols resize, scrollback, and copy.
 */
final class TerminalView extends View {
    interface Listener {
        void onInputBytes(byte[] bytes);
        void onResize(int rows, int cols);
        void onScroll(int offset);
        void onLongPressMenu(String visibleText, String tappedLine);
    }

    private static final int BG_DEFAULT = 0xFF14181F;
    private static final int FG_DEFAULT = 0xFFE4EAF2;
    private static final int CURSOR_FILL = 0x8860B9FF;
    private static final int IME_BG = 0xFF2C3E58;

    private static final class Span {
        final int col;
        final int fg;
        final int bg;
        final int style;
        final String text;
        Span(int col, int fg, int bg, int style, String text) {
            this.col = col;
            this.fg = fg;
            this.bg = bg;
            this.style = style;
            this.text = text;
        }
    }

    private final Listener listener;
    private final Paint textPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint boldPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint fillPaint = new Paint();
    private final Paint linePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint badgePaint = new Paint(Paint.ANTI_ALIAS_FLAG);

    private float fontSp = 13.5f;
    private float cellW = 16f;
    private float cellH = 32f;
    private float baselineOffset = 24f;
    private float padPx;

    private int rows = 28;
    private int cols = 64;
    private int cursorRow = 0;
    private int cursorCol = 0;
    private boolean hideCursor = false;
    private boolean appCursor = false;
    private boolean bracketedPaste = false;
    private int scrollback = 0;
    private List<List<Span>> grid = Collections.emptyList();

    private boolean interactive = true;
    private boolean ctrlLatched = false;
    private String composing = "";

    private int lastSentRows = -1;
    private int lastSentCols = -1;
    private final Runnable resizeDispatch;

    private float touchStartX, touchStartY, lastTouchY;
    private boolean draggingScroll = false;
    private float scrollAccum = 0f;
    private final GestureDetector gestures;

    TerminalView(Context ctx, Listener listener) {
        super(ctx);
        this.listener = listener;
        this.resizeDispatch = () -> {
            int r = computeFitRows();
            int c = computeFitCols();
            if (r != lastSentRows || c != lastSentCols) {
                lastSentRows = r;
                lastSentCols = c;
                this.listener.onResize(r, c);
            }
        };
        float density = ctx.getResources().getDisplayMetrics().density;
        padPx = 6f * density;
        setFocusable(true);
        setFocusableInTouchMode(true);

        textPaint.setTypeface(Typeface.MONOSPACE);
        boldPaint.setTypeface(Typeface.create(Typeface.MONOSPACE, Typeface.BOLD));
        linePaint.setStrokeWidth(Math.max(1f, density));
        badgePaint.setTextSize(11f * density);
        badgePaint.setColor(Color.WHITE);
        updateFontMetrics();

        gestures = new GestureDetector(ctx, new GestureDetector.SimpleOnGestureListener() {
            @Override
            public boolean onSingleTapUp(MotionEvent e) {
                if (interactive) {
                    requestFocus();
                    InputMethodManager imm = (InputMethodManager) getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
                    if (imm != null) imm.showSoftInput(TerminalView.this, InputMethodManager.SHOW_IMPLICIT);
                }
                return true;
            }

            @Override
            public void onLongPress(MotionEvent e) {
                int tappedRow = Math.max(0, Math.min(rows - 1, (int) ((e.getY() - padPx) / cellH)));
                listener.onLongPressMenu(extractAllVisibleText(), extractLineText(tappedRow));
            }
        });
    }

    void setInteractive(boolean enabled) {
        this.interactive = enabled;
        if (!enabled) composing = "";
        invalidate();
    }

    void setCtrlLatched(boolean latched) {
        this.ctrlLatched = latched;
    }

    boolean isCtrlLatched() {
        return ctrlLatched;
    }

    boolean isAppCursor() {
        return appCursor;
    }

    boolean isBracketedPaste() {
        return bracketedPaste;
    }

    void adjustFontSp(float delta) {
        fontSp = Math.max(10f, Math.min(22f, fontSp + delta));
        updateFontMetrics();
        scheduleResize();
        invalidate();
    }

    void resetSizeTracking() {
        lastSentRows = -1;
        lastSentCols = -1;
        scheduleResize();
    }

    private void updateFontMetrics() {
        float scaled = getResources().getDisplayMetrics().scaledDensity;
        float px = fontSp * scaled;
        textPaint.setTextSize(px);
        boldPaint.setTextSize(px);
        Paint.FontMetrics fm = textPaint.getFontMetrics();
        cellW = Math.max(6f, textPaint.measureText("M"));
        cellH = Math.max(12f, (float) Math.ceil(fm.descent - fm.ascent + fm.leading));
        baselineOffset = -fm.ascent;
    }

    private int computeFitCols() {
        float w = Math.max(cellW * 20, getWidth() - padPx * 2f);
        return Math.max(20, Math.min(320, (int) Math.floor(w / cellW)));
    }

    private int computeFitRows() {
        float h = Math.max(cellH * 6, getHeight() - padPx * 2f);
        return Math.max(6, Math.min(120, (int) Math.floor(h / cellH)));
    }

    private void scheduleResize() {
        if (getWidth() <= 0 || getHeight() <= 0) return;
        removeCallbacks(resizeDispatch);
        postDelayed(resizeDispatch, 70);
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        scheduleResize();
    }

    void applyScreenPacket(byte[] data) {
        if (data == null || data.length < 11) return;
        int pos = 0;
        int r = u16(data, pos); pos += 2;
        int c = u16(data, pos); pos += 2;
        int cr = u16(data, pos); pos += 2;
        int cc = u16(data, pos); pos += 2;
        int flags = data[pos++] & 0xFF;
        int sb = u16(data, pos); pos += 2;

        List<List<Span>> next = new ArrayList<>(r);
        for (int row = 0; row < r && pos + 2 <= data.length; row++) {
            int count = u16(data, pos); pos += 2;
            List<Span> rowSpans = count == 0 ? Collections.emptyList() : new ArrayList<>(count);
            for (int i = 0; i < count && pos + 13 <= data.length; i++) {
                int col = u16(data, pos); pos += 2;
                int fg = i32(data, pos); pos += 4;
                int bg = i32(data, pos); pos += 4;
                int style = data[pos++] & 0xFF;
                int len = u16(data, pos); pos += 2;
                if (pos + len > data.length) break;
                String txt = new String(data, pos, len, StandardCharsets.UTF_8);
                pos += len;
                rowSpans.add(new Span(col, fg, bg, style, txt));
            }
            next.add(rowSpans);
        }

        this.rows = r;
        this.cols = c;
        this.cursorRow = cr;
        this.cursorCol = cc;
        this.hideCursor = (flags & 1) != 0;
        this.appCursor = (flags & 2) != 0;
        this.bracketedPaste = (flags & 4) != 0;
        this.scrollback = sb;
        this.grid = next;
        invalidate();
    }

    private static int u16(byte[] b, int o) {
        return ((b[o] & 0xFF) << 8) | (b[o + 1] & 0xFF);
    }

    private static int i32(byte[] b, int o) {
        return ((b[o] & 0xFF) << 24)
                | ((b[o + 1] & 0xFF) << 16)
                | ((b[o + 2] & 0xFF) << 8)
                | (b[o + 3] & 0xFF);
    }

    String extractLineText(int row) {
        if (row < 0 || row >= grid.size()) return "";
        StringBuilder sb = new StringBuilder();
        int cur = 0;
        for (Span sp : grid.get(row)) {
            while (cur < sp.col) {
                sb.append(' ');
                cur++;
            }
            sb.append(sp.text);
            cur += (sp.style & 4) != 0 ? 2 : sp.text.length();
        }
        return trimRight(sb.toString());
    }

    String extractAllVisibleText() {
        StringBuilder all = new StringBuilder();
        for (int r = 0; r < grid.size(); r++) {
            String line = extractLineText(r);
            if (r > 0) all.append('\n');
            all.append(line);
        }
        return all.toString().trim();
    }

    private static String trimRight(String s) {
        int end = s.length();
        while (end > 0 && s.charAt(end - 1) <= ' ') end--;
        return s.substring(0, end);
    }

    private float badgeLeft, badgeTop, badgeRight, badgeBottom;
    private boolean badgeHitDown;

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        canvas.drawColor(BG_DEFAULT);

        for (int r = 0; r < grid.size(); r++) {
            float top = padPx + r * cellH;
            if (top > getHeight()) break;
            float base = top + baselineOffset;
            for (Span sp : grid.get(r)) {
                float x = padPx + sp.col * cellW;
                boolean wide = (sp.style & 4) != 0;
                float spanW = wide ? (cellW * 2f) : (sp.text.length() * cellW);
                if (sp.bg != BG_DEFAULT) {
                    fillPaint.setColor(sp.bg);
                    canvas.drawRect(x, top, x + spanW, top + cellH, fillPaint);
                }
                Paint p = (sp.style & 1) != 0 ? boldPaint : textPaint;
                p.setColor(sp.fg);
                canvas.drawText(sp.text, x, base, p);
                if ((sp.style & 2) != 0) {
                    linePaint.setColor(sp.fg);
                    canvas.drawLine(x, top + cellH - 2f, x + spanW, top + cellH - 2f, linePaint);
                }
            }
        }

        // Cursor & inline IME composing preview
        float cx = padPx + cursorCol * cellW;
        float cy = padPx + cursorRow * cellH;
        if (scrollback == 0 && !hideCursor && interactive) {
            fillPaint.setColor(CURSOR_FILL);
            canvas.drawRect(cx, cy, cx + cellW, cy + cellH, fillPaint);
        }
        if (!composing.isEmpty() && interactive) {
            float preW = Math.max(cellW * 2f, textPaint.measureText(composing) + 8f);
            fillPaint.setColor(IME_BG);
            canvas.drawRect(cx, cy, cx + preW, cy + cellH, fillPaint);
            textPaint.setColor(Color.WHITE);
            canvas.drawText(composing, cx + 4f, cy + baselineOffset, textPaint);
        }

        // Clickable scrollback pill badge
        if (scrollback > 0) {
            String badge = "↓ 回到最新 (+" + scrollback + ")";
            float bw = badgePaint.measureText(badge) + 28f;
            float bh = Math.max(cellH * 1.15f, 36f);
            badgeLeft = getWidth() - bw - padPx;
            badgeTop = padPx;
            badgeRight = badgeLeft + bw;
            badgeBottom = badgeTop + bh;
            fillPaint.setColor(0xDD235FAF);
            canvas.drawRoundRect(badgeLeft, badgeTop, badgeRight, badgeBottom, 12f, 12f, fillPaint);
            canvas.drawText(badge, badgeLeft + 14f, badgeTop + bh * 0.68f, badgePaint);
        } else {
            badgeLeft = badgeTop = badgeRight = badgeBottom = 0f;
        }
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        gestures.onTouchEvent(e);
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                touchStartX = e.getX();
                touchStartY = e.getY();
                lastTouchY = e.getY();
                draggingScroll = false;
                scrollAccum = 0f;
                badgeHitDown = scrollback > 0
                        && touchStartX >= badgeLeft && touchStartX <= badgeRight
                        && touchStartY >= badgeTop && touchStartY <= badgeBottom;
                return true;
            case MotionEvent.ACTION_MOVE:
                float dy = e.getY() - lastTouchY;
                lastTouchY = e.getY();
                if (!draggingScroll && Math.abs(e.getY() - touchStartY) > cellH * 0.8f
                        && Math.abs(e.getY() - touchStartY) > Math.abs(e.getX() - touchStartX)) {
                    draggingScroll = true;
                    badgeHitDown = false;
                }
                if (draggingScroll) {
                    scrollAccum += dy;
                    int deltaLines = (int) (scrollAccum / cellH);
                    if (deltaLines != 0) {
                        scrollAccum -= deltaLines * cellH;
                        int next = Math.max(0, Math.min(4000, scrollback + deltaLines));
                        if (next != scrollback) {
                            scrollback = next;
                            listener.onScroll(scrollback);
                        }
                    }
                }
                return true;
            case MotionEvent.ACTION_UP:
                if (badgeHitDown && !draggingScroll && scrollback > 0
                        && e.getX() >= badgeLeft && e.getX() <= badgeRight
                        && e.getY() >= badgeTop && e.getY() <= badgeBottom) {
                    scrollback = 0;
                    listener.onScroll(0);
                    invalidate();
                }
                badgeHitDown = false;
                draggingScroll = false;
                return true;
            case MotionEvent.ACTION_CANCEL:
                badgeHitDown = false;
                draggingScroll = false;
                return true;
        }
        return super.onTouchEvent(e);
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return interactive;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_ACTION_NONE;
        return new BaseInputConnection(this, false) {
            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                composing = "";
                invalidate();
                if (interactive && text != null && text.length() > 0) {
                    sendTypedString(text.toString());
                }
                return true;
            }

            @Override
            public boolean setComposingText(CharSequence text, int newCursorPosition) {
                composing = text == null ? "" : text.toString();
                invalidate();
                return true;
            }

            @Override
            public boolean finishComposingText() {
                if (!composing.isEmpty() && interactive) {
                    String s = composing;
                    composing = "";
                    sendTypedString(s);
                } else {
                    composing = "";
                }
                invalidate();
                return true;
            }

            @Override
            public boolean deleteSurroundingText(int beforeLength, int afterLength) {
                if (!interactive) return true;
                if (!composing.isEmpty()) {
                    composing = "";
                    invalidate();
                    return true;
                }
                if (beforeLength <= 0) return true;
                int count = Math.min(beforeLength, 64);
                byte[] dels = new byte[count];
                Arrays.fill(dels, (byte) 0x7F);
                listener.onInputBytes(dels);
                return true;
            }

            @Override
            public boolean sendKeyEvent(KeyEvent event) {
                if (event.getAction() == KeyEvent.ACTION_DOWN) {
                    return handleKeyDown(event.getKeyCode(), event);
                }
                return true;
            }
        };
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (handleKeyDown(keyCode, event)) return true;
        return super.onKeyDown(keyCode, event);
    }

    private void sendTypedString(String text) {
        if (ctrlLatched && text.length() == 1) {
            char ch = Character.toLowerCase(text.charAt(0));
            ctrlLatched = false;
            if (ch >= 'a' && ch <= 'z') {
                listener.onInputBytes(new byte[]{(byte) (ch - 'a' + 1)});
                return;
            }
        }
        String normalized = text.replace("\r\n", "\r").replace("\n", "\r");
        listener.onInputBytes(normalized.getBytes(StandardCharsets.UTF_8));
    }

    private boolean handleKeyDown(int keyCode, KeyEvent event) {
        if (!interactive) return false;
        boolean ctrl = ctrlLatched || event.isCtrlPressed();
        if (keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) {
            ctrlLatched = false;
            listener.onInputBytes(new byte[]{'\r'});
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_DEL) {
            listener.onInputBytes(new byte[]{0x7F});
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_FORWARD_DEL) {
            listener.onInputBytes("\033[3~".getBytes(StandardCharsets.US_ASCII));
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_TAB) {
            String seq = event.isShiftPressed() ? "\033[Z" : "\t";
            listener.onInputBytes(seq.getBytes(StandardCharsets.US_ASCII));
            return true;
        }
        if (keyCode == KeyEvent.KEYCODE_ESCAPE) {
            listener.onInputBytes(new byte[]{0x1B});
            return true;
        }
        String arrowPrefix = appCursor ? "\033O" : "\033[";
        switch (keyCode) {
            case KeyEvent.KEYCODE_DPAD_UP:
                listener.onInputBytes((arrowPrefix + "A").getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_DPAD_DOWN:
                listener.onInputBytes((arrowPrefix + "B").getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_DPAD_RIGHT:
                listener.onInputBytes((arrowPrefix + "C").getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_DPAD_LEFT:
                listener.onInputBytes((arrowPrefix + "D").getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_MOVE_HOME:
                listener.onInputBytes("\033[H".getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_MOVE_END:
                listener.onInputBytes("\033[F".getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_PAGE_UP:
                listener.onInputBytes("\033[5~".getBytes(StandardCharsets.US_ASCII));
                return true;
            case KeyEvent.KEYCODE_PAGE_DOWN:
                listener.onInputBytes("\033[6~".getBytes(StandardCharsets.US_ASCII));
                return true;
        }
        int uni = event.getUnicodeChar();
        if (ctrl && keyCode >= KeyEvent.KEYCODE_A && keyCode <= KeyEvent.KEYCODE_Z) {
            ctrlLatched = false;
            listener.onInputBytes(new byte[]{(byte) (keyCode - KeyEvent.KEYCODE_A + 1)});
            return true;
        }
        if (uni != 0 && (uni & KeyCharacterMap.COMBINING_ACCENT) == 0) {
            sendTypedString(new String(Character.toChars(uni)));
            return true;
        }
        return false;
    }
}
