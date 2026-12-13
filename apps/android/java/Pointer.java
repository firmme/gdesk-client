package fun.gblg.udphole;

import java.util.function.Consumer;

// Coordinates are normalized to the fitted video rectangle. Trackpad motion
// accumulates here so that the local pointer and remote clicks always agree.
final class Pointer {
    private final Consumer<String> send;
    private final float slop, step;
    float x = .5f, y = .5f;
    boolean direct;
    private float startX, startY, lastX, lastY, scroll;
    private boolean active, moved, dragging, multi, held;
    private long seq;

    Pointer(Consumer<String> send, float slop, float step) {
        this.send = send;
        this.slop = slop;
        this.step = step;
    }

    private String position() {
        return "{\"seq\":" + (++seq) + ",\"x\":" + Math.round(x * 65535)
                + ",\"y\":" + Math.round(y * 65535) + "}";
    }

    private void button(int b, boolean down) {
        send.accept("{\"Button\":[" + b + "," + down + "," + position() + "]}");
    }

    private static float clamp(float v) { return Math.min(1, Math.max(0, v)); }

    void down(float px, float py, int w, int h) {
        if (w <= 0 || h <= 0 || px < 0 || px >= w || py < 0 || py >= h) return;
        active = true;
        moved = dragging = multi = held = false;
        lastX = startX = px;
        lastY = startY = py;
        if (direct) {
            x = px / w;
            y = py / h;
        }
    }

    void hold() {
        if (active && !moved && !multi) held = true;
    }

    void move(float px, float py, int w, int h) {
        if (!active || multi || w <= 0 || h <= 0) return;
        if (!moved && Math.hypot(px - startX, py - startY) < slop) return;
        if (!moved && (held || direct)) {
            button(0, true);
            dragging = true;
        }
        moved = true;
        x = clamp(direct ? px / w : x + (px - lastX) / w);
        y = clamp(direct ? py / h : y + (py - lastY) / h);
        lastX = px;
        lastY = py;
        send.accept("{\"Move\":" + position() + "}");
    }

    void second(float middle) {
        if (!active) return;
        if (dragging) button(0, false);
        dragging = false;
        multi = true;
        lastY = middle;
        scroll = 0;
    }

    void wheel(float middle) {
        if (!active || !multi) return;
        scroll += middle - lastY;
        lastY = middle;
        int ticks = (int)(scroll / step);
        if (ticks != 0) {
            scroll -= ticks * step;
            send.accept("{\"Wheel\":[" + (120 * ticks) + "," + position() + "]}");
        }
    }

    void up() {
        if (!active) return;
        if (dragging) button(0, false);
        else if (!multi && !moved) {
            button(held ? 1 : 0, true);
            button(held ? 1 : 0, false);
        }
        active = false;
    }

    void cancel() {
        active = false;
        send.accept("\"Release\"");
    }
}
