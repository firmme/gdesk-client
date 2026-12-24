package fun.gblg.udphole;

/** One-way bridge scoped to the current authenticated native connection AND request id.
 * Native revalidates both; a Java UI callback never grants a different connection. */
final class HostNative {
    private HostNative() {}
    static native boolean signal(long generation, String sid, String kind, String json);
    static native boolean video(long generation, String sid, int epoch, int sourceW, int sourceH,
                               int encodedW, int encodedH, boolean keyframe, byte[] csd, byte[] accessUnit);
}
