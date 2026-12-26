package fun.gblg.udphole;

final class SessionNoticePolicy {
    private static final long LIFETIME_MS=300_000;
    private static boolean expired(long now,long since){return since>0 && now-since>=LIFETIME_MS;}
    static boolean suppress(long now,long background,long posted){return expired(now,background)||expired(now,posted);}
}
