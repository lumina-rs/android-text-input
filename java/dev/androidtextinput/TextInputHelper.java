package dev.androidtextinput;

import android.os.Handler;
import android.os.Looper;

/**
 * Marshaling shim for the android-text-input crate. Holds no buffer and no logic —
 * every decision lives in Rust where it can be unit-tested from {@code cargo test}.
 *
 * <p>Two duties: the DEX/JNI self-test round-trip ({@link #roundTrip}), and the
 * main-thread trampoline ({@link #postTask}) that lets Rust run closures on the
 * Android main looper without any logic living here.
 */
public final class TextInputHelper {
    private static final Handler MAIN_HANDLER = new Handler(Looper.getMainLooper());

    private TextInputHelper() {}

    /** Registered from Rust. Consumes the boxed closure identified by {@code token}. */
    private static native void nativeRunTask(long token);

    /**
     * Runs the Rust closure identified by {@code token} on the main thread after
     * {@code delayMillis}. The token is an ID into a Rust-side registry; a
     * duplicate or stale callback is a harmless lookup miss over there.
     */
    public static void postTask(final long token, long delayMillis) {
        MAIN_HANDLER.postDelayed(new Runnable() {
            @Override
            public void run() {
                nativeRunTask(token);
            }
        }, delayMillis);
    }

    /** Implemented in Rust; registered via RegisterNatives before first use. */
    private static native long nativeEcho(long value, String note);

    /**
     * Called from Rust. Returns {@code note + ":java:" + nativeEcho(value, note)},
     * evidence that both the outbound call and the native callback marshaled
     * primitives and strings correctly.
     */
    public static String roundTrip(long value, String note) {
        long echoed = nativeEcho(value, note);
        return note + ":java:" + echoed;
    }
}
