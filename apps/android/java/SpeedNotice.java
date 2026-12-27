package fun.gblg.udphole;

/** A device-list speed observation expires after one minute of elapsed time. */
final class SpeedNotice {
    static final long LIFETIME_MS=60_000;
    final String text;
    final long measuredAt;
    SpeedNotice(String text,long measuredAt){this.text=text;this.measuredAt=measuredAt;}
    boolean active(long now){return now>=measuredAt && now-measuredAt<LIFETIME_MS;}
    long remaining(long now){return active(now)?LIFETIME_MS-(now-measuredAt):0;}
    String shortText(){return text.split("·",2)[0].trim();}
}
