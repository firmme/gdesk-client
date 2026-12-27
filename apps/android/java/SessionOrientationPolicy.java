package fun.gblg.udphole;

/** Session direction is independent of the coordinator transport lifetime. */
final class SessionOrientationPolicy {
    enum Direction { KEEP, SYSTEM, PORTRAIT, LANDSCAPE }

    static Direction entry(boolean tablet, boolean landscape, boolean followSystem, boolean recovering) {
        if (tablet || (followSystem && !recovering)) return Direction.SYSTEM;
        return landscape ? Direction.LANDSCAPE : Direction.PORTRAIT;
    }
    static Direction reset(boolean tablet, boolean hadRemote, boolean retaining) {
        if (retaining || !hadRemote) return Direction.KEEP;
        return tablet ? Direction.SYSTEM : Direction.PORTRAIT;
    }
    static boolean upright(int physicalAngle) {
        return physicalAngle >= 0 && (physicalAngle <= 25 || physicalAngle >= 335
                || Math.abs(physicalAngle - 180) <= 25);
    }
}
