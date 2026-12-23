package fun.gblg.udphole;

import android.app.*;
import android.content.*;
import android.content.pm.ServiceInfo;
import android.os.*;

/**
 * Foreground service that keeps local TCP loopback port forwarding alive when
 * the user switches to a mobile browser or another app on Android 14/15.
 */
public final class TunnelService extends Service {
    static final String ACTION_START = "fun.gblg.udphole.TUNNEL_START";
    static final String ACTION_STOP_ALL = "fun.gblg.udphole.TUNNEL_STOP_ALL";
    private static final String CHANNEL_ID = "gdesk_port_forward";
    private static final int NOTIF_ID = 4102;

    static volatile Runnable onStopRequested;
    private static volatile boolean running;
    private static volatile String lastSummary = "";

    static void update(Context ctx, String summary) {
        String text = (summary == null || summary.isEmpty()) ? "本机回环 TCP 端口映射运行中" : summary;
        if (running && text.equals(lastSummary)) return;
        lastSummary = text;
        if (running) {
            try {
                NotificationManager nm = ctx.getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIF_ID, buildNotification(ctx, text));
                    return;
                }
            } catch (Throwable ignored) {}
        }
        Intent i = new Intent(ctx, TunnelService.class);
        i.setAction(ACTION_START);
        i.putExtra("summary", text);
        try {
            ctx.startForegroundService(i);
        } catch (Throwable ignored) {
            try { ctx.startService(i); } catch (Throwable ignored2) {}
        }
    }

    static void stop(Context ctx) {
        boolean wasRunning = running;
        running = false;
        lastSummary = "";
        if (!wasRunning) return;
        try {
            ctx.stopService(new Intent(ctx, TunnelService.class));
        } catch (Throwable ignored) {}
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? null : intent.getAction();
        if (ACTION_STOP_ALL.equals(action)) {
            stopForActionOrTimeout();
            return START_NOT_STICKY;
        }
        String summary = intent == null ? null : intent.getStringExtra("summary");
        if (summary == null || summary.isEmpty()) {
            summary = "本机回环 TCP 端口映射运行中";
        }
        ensureChannel(this);
        Notification notif = buildNotification(this, summary);
        lastSummary = summary;
        running = true;

        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(NOTIF_ID, notif);
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onTimeout(int startId, int fgsType) {
        stopForActionOrTimeout();
    }

    private void stopForActionOrTimeout() {
        running = false;
        lastSummary = "";
        Runnable cb = onStopRequested;
        if (cb != null) cb.run();
        stopForeground(true);
        stopSelf();
    }

    @Override
    public void onDestroy() {
        running = false;
        lastSummary = "";
        stopForeground(true);
        super.onDestroy();
    }

    private static Notification buildNotification(Context ctx, String summary) {
        ensureChannel(ctx);
        Intent openIntent = new Intent(ctx, Main.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        PendingIntent openPi = PendingIntent.getActivity(
                ctx, 1, openIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);

        Intent stopIntent = new Intent(ctx, TunnelService.class);
        stopIntent.setAction(ACTION_STOP_ALL);
        PendingIntent stopPi = PendingIntent.getService(
                ctx, 2, stopIntent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);

        int icon = ctx.getApplicationInfo().icon;
        if (icon == 0) icon = android.R.drawable.stat_notify_sync;
        return new Notification.Builder(ctx, CHANNEL_ID)
                .setSmallIcon(icon)
                .setContentTitle("GDesk 端口映射运行中")
                .setContentText(summary)
                .setOngoing(true)
                .setContentIntent(openPi)
                .addAction(new Notification.Action.Builder(null, "停止映射", stopPi).build())
                .build();
    }

    private static void ensureChannel(Context ctx) {
        NotificationManager nm = ctx.getSystemService(NotificationManager.class);
        if (nm == null) return;
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "端口映射保活", NotificationManager.IMPORTANCE_LOW);
            ch.setDescription("保持 TCP 回环端口转发在切到浏览器时不断开");
            nm.createNotificationChannel(ch);
        }
    }
}
