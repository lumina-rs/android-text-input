package dev.androidtextinput;

import android.os.Bundle;
import android.os.Handler;
import android.view.KeyEvent;
import android.view.inputmethod.CompletionInfo;
import android.view.inputmethod.CorrectionInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputContentInfo;
import android.view.inputmethod.SurroundingText;

/**
 * The InputConnection the IME talks to. Marshaling only: every method is one
 * native call into the Rust state machine, which owns the editor state, applies
 * the edit, and emits the matching {@code InputEvent}. Never a Java-side buffer
 * (see docs/IMPLEMENTATION_PLAN.md, design principle 1).
 *
 * <p>All calls arrive on the application main thread. After the session ends,
 * a stale connection's natives degrade to no-ops returning false/null.
 */
final class TextInputConnection implements InputConnection {
    TextInputConnection() {}

    private static native String nativeTextBeforeCursor(int n);
    private static native String nativeTextAfterCursor(int n);
    private static native String nativeSelectedText();
    private static native Object nativeSurroundingText(int beforeLength, int afterLength);
    private static native int nativeCursorCapsMode(int reqModes);
    private static native boolean nativeCommitText(String text, int newCursorPosition);
    private static native boolean nativeSetComposingText(String text, int newCursorPosition);
    private static native boolean nativeSetComposingRegion(int start, int end);
    private static native boolean nativeFinishComposingText();
    private static native boolean nativeDeleteSurroundingText(int beforeLength, int afterLength);
    private static native boolean nativeDeleteSurroundingTextInCodePoints(
            int beforeLength, int afterLength);
    private static native boolean nativeSetSelection(int start, int end);
    private static native boolean nativePerformEditorAction(int actionCode);
    private static native boolean nativeSendKeyEvent(int keyCode, int action);
    private static native boolean nativeBeginBatchEdit();
    private static native boolean nativeEndBatchEdit();

    private static native Object nativeGetExtractedText(int token, int flags);
    private static native boolean nativeRequestCursorUpdates(int cursorUpdateMode);

    /** Trace hook for InputConnection calls the crate does not model yet. */
    private static native void nativeUnhandled(String method);

    @Override
    public CharSequence getTextBeforeCursor(int n, int flags) {
        return nativeTextBeforeCursor(n);
    }

    @Override
    public CharSequence getTextAfterCursor(int n, int flags) {
        return nativeTextAfterCursor(n);
    }

    @Override
    public CharSequence getSelectedText(int flags) {
        return nativeSelectedText();
    }

    @Override
    public SurroundingText getSurroundingText(int beforeLength, int afterLength, int flags) {
        // Built in Rust (android.view.inputmethod.SurroundingText, API 31+);
        // only reached on devices that have the class.
        return (SurroundingText) nativeSurroundingText(beforeLength, afterLength);
    }

    @Override
    public int getCursorCapsMode(int reqModes) {
        return nativeCursorCapsMode(reqModes);
    }

    @Override
    public boolean commitText(CharSequence text, int newCursorPosition) {
        return nativeCommitText(text != null ? text.toString() : "", newCursorPosition);
    }

    @Override
    public boolean setComposingText(CharSequence text, int newCursorPosition) {
        return nativeSetComposingText(text != null ? text.toString() : "", newCursorPosition);
    }

    @Override
    public boolean setComposingRegion(int start, int end) {
        return nativeSetComposingRegion(start, end);
    }

    @Override
    public boolean finishComposingText() {
        return nativeFinishComposingText();
    }

    @Override
    public boolean deleteSurroundingText(int beforeLength, int afterLength) {
        return nativeDeleteSurroundingText(beforeLength, afterLength);
    }

    @Override
    public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
        return nativeDeleteSurroundingTextInCodePoints(beforeLength, afterLength);
    }

    @Override
    public boolean setSelection(int start, int end) {
        return nativeSetSelection(start, end);
    }

    @Override
    public boolean performEditorAction(int actionCode) {
        return nativePerformEditorAction(actionCode);
    }

    @Override
    public boolean sendKeyEvent(KeyEvent event) {
        if (event == null) {
            return false;
        }
        return nativeSendKeyEvent(event.getKeyCode(), event.getAction());
    }

    @Override
    public boolean beginBatchEdit() {
        return nativeBeginBatchEdit();
    }

    @Override
    public boolean endBatchEdit() {
        return nativeEndBatchEdit();
    }

    // --- Not modeled yet; trace-logged so keyboard-matrix debugging sees them.

    @Override
    public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
        return (ExtractedText)
                nativeGetExtractedText(request != null ? request.token : 0, flags);
    }

    @Override
    public boolean commitCompletion(CompletionInfo text) {
        nativeUnhandled("commitCompletion");
        return false;
    }

    @Override
    public boolean commitCorrection(CorrectionInfo correctionInfo) {
        // Decoration only (correction flash animation); acknowledging is safe.
        nativeUnhandled("commitCorrection");
        return true;
    }

    @Override
    public boolean performContextMenuAction(int id) {
        nativeUnhandled("performContextMenuAction");
        return false;
    }

    @Override
    public boolean clearMetaKeyStates(int states) {
        nativeUnhandled("clearMetaKeyStates");
        return true;
    }

    @Override
    public boolean reportFullscreenMode(boolean enabled) {
        nativeUnhandled("reportFullscreenMode");
        return true;
    }

    @Override
    public boolean performPrivateCommand(String action, Bundle data) {
        nativeUnhandled("performPrivateCommand");
        return false;
    }

    @Override
    public boolean requestCursorUpdates(int cursorUpdateMode) {
        return nativeRequestCursorUpdates(cursorUpdateMode);
    }

    @Override
    public Handler getHandler() {
        return null; // Main thread is fine.
    }

    @Override
    public void closeConnection() {
        nativeUnhandled("closeConnection");
    }

    @Override
    public boolean commitContent(InputContentInfo inputContentInfo, int flags, Bundle opts) {
        nativeUnhandled("commitContent");
        return false;
    }
}
