package dev.androidtextinput;

import android.content.Context;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/**
 * The invisible, focusable view the IME binds to. Attached to the activity's
 * content view by Rust (on the main thread) when a text-input session begins,
 * removed when it ends. Marshaling only: every decision happens in Rust via the
 * native callbacks.
 */
public final class TextInputView extends View {
    public TextInputView(Context context) {
        super(context);
        setFocusable(true);
        setFocusableInTouchMode(true);
    }

    /** Registered from Rust. Called on the main thread. */
    private static native void nativeWindowFocusChanged(boolean hasWindowFocus);

    /** Fills {@code outAttrs} (input type, IME action, initial selection) from Rust. */
    private static native void nativeOnCreateInputConnection(EditorInfo outAttrs);

    @Override
    public void onWindowFocusChanged(boolean hasWindowFocus) {
        super.onWindowFocusChanged(hasWindowFocus);
        // Rust decides whether to re-summon the keyboard (session still active?).
        nativeWindowFocusChanged(hasWindowFocus);
    }

    @Override
    public boolean onCheckIsTextEditor() {
        // Without this the IMM does not treat the view as an editor and
        // showSoftInput silently does nothing.
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        nativeOnCreateInputConnection(outAttrs);
        return new TextInputConnection();
    }
}
