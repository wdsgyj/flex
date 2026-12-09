package dev.flex.runtime;

import java.util.concurrent.atomic.AtomicLong;

/** Isolated ART fixture; this class is never shipped in the AAR. */
public final class NativeBridge {
    private static final AtomicLong callbacks = new AtomicLong();
    private static native int run();
    private static native void nested();
    private static native int rpcAttach(long context);
    private static native long[] rpc(int op, long a, long b, long c, String text);
    private static native byte[] rpcEvent(long context, long request);

    public static void rpcNotify(long context, long request) {
        if (context != 1) throw new AssertionError("Unexpected context");
        callbacks.incrementAndGet();
        if (request == 1) throw new IllegalStateException("JNI exception recovery");
        if (request == 3) nested();
    }

    public static void main(String[] args) {
        System.load(args[0]);
        if (run() != 0) throw new AssertionError("Production notifier lifecycle failed");
        long expected = 1 + 3 * 4 * (1 + 5000 + 2);
        if (callbacks.get() != expected) throw new AssertionError("Missing JNI callbacks");
        System.out.println("JNI_LIFETIME_PASS callbacks=" + callbacks.get());
    }
}
