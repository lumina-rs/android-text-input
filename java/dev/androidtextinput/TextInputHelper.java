package dev.androidtextinput;

/**
 * Marshaling shim for the android-text-input crate. Holds no buffer and no logic —
 * every decision lives in Rust where it can be unit-tested from {@code cargo test}.
 *
 * <p>Phase 1 scope: prove the embedded-DEX pipeline. Rust loads this class via
 * {@code InMemoryDexClassLoader}, registers {@link #nativeEcho} with
 * {@code RegisterNatives}, then calls {@link #roundTrip}, which bounces back into
 * Rust — one call exercising Rust→Java→Rust→Java→Rust.
 */
public final class TextInputHelper {
    private TextInputHelper() {}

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
