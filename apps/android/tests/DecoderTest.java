package fun.gblg.udphole;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;

public final class DecoderTest {
    public static void main(String[] args) throws Exception {
        CountDownLatch first = new CountDownLatch(1);
        AtomicInteger checks = new AtomicInteger();
        // The next generation arrives while waiting for a hardware frame.
        assert !Decoder.firstTimedOut(first, () -> checks.incrementAndGet() == 1, 600);
        assert checks.get() == 2;
        assert Decoder.firstTimedOut(first, () -> true, 1);
        first.countDown();
        assert !Decoder.firstTimedOut(first, () -> true, 600);
    }
}
