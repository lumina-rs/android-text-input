//! Natives behind `TextInputConnection` and `EditorInfo` population.
//!
//! Every callback arrives on the application main thread while the IME blocks
//! on the synchronous ones, so handlers only take the editor mutex (never app
//! logic) and return. Each call is trace-logged with its arguments and result —
//! the keyboard matrix is debugged by reading these logs. A call after the
//! session ended degrades to false/null.
//!
//! Outbound sync (Risk: cursor teleports and autocorrect loops): after every
//! mutation outside a batch, the new selection/compose is pushed via
//! `InputMethodManager.updateSelection` — deduplicated against the last report.

use std::sync::Arc;

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jobject, jstring};
use jni::JNIEnv;
use log::{error, trace};

use crate::types::{ContentType, EditorConfig, ImeAction};
use crate::Error;

use super::dex::{check, jni_err};
use super::session::{
    activity_of_view, active_session, input_method_manager, lock_editor, ActiveSession,
};

// EditorInfo.inputType (stable API constants).
const TYPE_CLASS_TEXT: i32 = 0x1;
const TYPE_CLASS_NUMBER: i32 = 0x2;
const TYPE_CLASS_PHONE: i32 = 0x3;
const TYPE_TEXT_VARIATION_URI: i32 = 0x10;
const TYPE_TEXT_VARIATION_EMAIL_ADDRESS: i32 = 0x20;
const TYPE_TEXT_VARIATION_PASSWORD: i32 = 0x80;
const TYPE_TEXT_FLAG_CAP_SENTENCES: i32 = 0x4000;
const TYPE_TEXT_FLAG_AUTO_CORRECT: i32 = 0x8000;
const TYPE_TEXT_FLAG_MULTI_LINE: i32 = 0x2_0000;
const TYPE_TEXT_FLAG_NO_SUGGESTIONS: i32 = 0x8_0000;

// EditorInfo.imeOptions.
const IME_FLAG_NO_ENTER_ACTION: i32 = 0x4000_0000;

// InputConnection request flags.
const GET_EXTRACTED_TEXT_MONITOR: i32 = 0x1;
const CURSOR_UPDATE_IMMEDIATE: i32 = 0x1;
const CURSOR_UPDATE_MONITOR: i32 = 0x2;

// CursorAnchorInfo.FLAG_HAS_VISIBLE_REGION.
const FLAG_HAS_VISIBLE_REGION: i32 = 0x1;

const BUILDER_CLASS: &str = "android/view/inputmethod/CursorAnchorInfo$Builder";
const BUILDER_TYPE: &str = "Landroid/view/inputmethod/CursorAnchorInfo$Builder;";

fn action_code(action: ImeAction) -> i32 {
    match action {
        ImeAction::None => 1,
        ImeAction::Go => 2,
        ImeAction::Search => 3,
        ImeAction::Send => 4,
        ImeAction::Next => 5,
        ImeAction::Done => 6,
        ImeAction::Previous => 7,
    }
}

fn input_type(config: &EditorConfig) -> i32 {
    let autocorrect = if config.autocorrect {
        TYPE_TEXT_FLAG_AUTO_CORRECT
    } else {
        TYPE_TEXT_FLAG_NO_SUGGESTIONS
    };
    let multiline = if config.multiline {
        TYPE_TEXT_FLAG_MULTI_LINE
    } else {
        0
    };
    match config.content_type {
        ContentType::Text => TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_CAP_SENTENCES | autocorrect | multiline,
        ContentType::Password => {
            // Passwords must never feed suggestions or IME learning.
            TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD | TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
        ContentType::Number => TYPE_CLASS_NUMBER,
        ContentType::Phone => TYPE_CLASS_PHONE,
        ContentType::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS | autocorrect,
        ContentType::Uri => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI | TYPE_TEXT_FLAG_NO_SUGGESTIONS,
    }
}

fn ime_options(config: &EditorConfig) -> i32 {
    // Fullscreen extract mode (landscape) is allowed: getExtractedText and the
    // monitor protocol are implemented.
    let enter = if config.multiline {
        IME_FLAG_NO_ENTER_ACTION
    } else {
        0
    };
    action_code(config.action) | enter
}

/// Bound to `TextInputView.nativeOnCreateInputConnection`: fill `EditorInfo`.
pub(crate) extern "system" fn native_on_create_input_connection(
    mut env: JNIEnv,
    _class: JClass,
    out_attrs: JObject,
) {
    let Some(session) = active_session() else {
        trace!("onCreateInputConnection with no active session; leaving EditorInfo defaults");
        return;
    };
    let (sel_start, sel_end, ..) = lock_editor(&session).selection_report();
    let input_type = input_type(&session.config);
    let ime_options = ime_options(&session.config);
    trace!(
        "onCreateInputConnection: inputType={input_type:#x} imeOptions={ime_options:#x} \
         initialSel={sel_start}..{sel_end}"
    );

    let result = (|| -> Result<(), Error> {
        for (field, value) in [
            ("inputType", input_type),
            ("imeOptions", ime_options),
            ("initialSelStart", sel_start),
            ("initialSelEnd", sel_end),
        ] {
            let r = env.set_field(&out_attrs, field, "I", JValue::Int(value));
            check(&mut env, r)?;
        }
        // setInitialSurroundingText (API 30+) lets IMEs prime suggestions
        // without a getTextBeforeCursor round-trip.
        let sdk = {
            let r = env.get_static_field("android/os/Build$VERSION", "SDK_INT", "I");
            check(&mut env, r)?.i().map_err(jni_err)?
        };
        if sdk >= 30 {
            let text = lock_editor(&session).state().text.clone();
            let jtext = env.new_string(text).map_err(jni_err)?;
            let r = env.call_method(
                &out_attrs,
                "setInitialSurroundingText",
                "(Ljava/lang/CharSequence;)V",
                &[JValue::Object(&jtext)],
            );
            check(&mut env, r)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        error!("populating EditorInfo failed: {e}");
    }
}

/// Pushes `updateSelection` if the report changed since the last push, plus
/// extracted-text and cursor-anchor updates for IMEs that monitor them.
/// No-op inside a batch edit; `endBatchEdit` triggers the final push.
pub(crate) fn push_selection_update(env: &mut JNIEnv, session: &Arc<ActiveSession>) {
    let report = {
        let editor = lock_editor(session);
        if editor.in_batch() {
            return;
        }
        editor.selection_report()
    };
    {
        let mut last = session
            .last_reported
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *last == report {
            return;
        }
        *last = report;
    }
    let result = (|| -> Result<(), Error> {
        let view = session.view.as_obj();
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let (sel_start, sel_end, cand_start, cand_end) = report;
        let r = env.call_method(
            &imm,
            "updateSelection",
            "(Landroid/view/View;IIII)V",
            &[
                JValue::Object(view),
                JValue::Int(sel_start),
                JValue::Int(sel_end),
                JValue::Int(cand_start),
                JValue::Int(cand_end),
            ],
        );
        check(env, r)?;
        Ok(())
    })();
    match result {
        Ok(()) => trace!("updateSelection{report:?}"),
        Err(e) => error!("updateSelection failed: {e}"),
    }
    push_extracted_text(env, session);
    if session
        .anchor_monitor
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        push_cursor_anchor(env, session);
    }
}

/// Builds an `android.view.inputmethod.ExtractedText` for the current state.
fn build_extracted_text<'l>(
    env: &mut JNIEnv<'l>,
    session: &Arc<ActiveSession>,
) -> Result<JObject<'l>, Error> {
    let (text, sel_start, sel_end) = {
        let editor = lock_editor(session);
        let (sel_start, sel_end, ..) = editor.selection_report();
        (editor.state().text.clone(), sel_start, sel_end)
    };
    let extracted = {
        let r = env.new_object("android/view/inputmethod/ExtractedText", "()V", &[]);
        check(env, r)?
    };
    let jtext = env.new_string(&text).map_err(jni_err)?;
    let r = env.set_field(
        &extracted,
        "text",
        "Ljava/lang/CharSequence;",
        JValue::Object(&jtext),
    );
    check(env, r)?;
    for (field, value) in [
        ("startOffset", 0),
        ("selectionStart", sel_start),
        ("selectionEnd", sel_end),
        ("flags", 0),
        ("partialStartOffset", -1),
        ("partialEndOffset", -1),
    ] {
        let r = env.set_field(&extracted, field, "I", JValue::Int(value));
        check(env, r)?;
    }
    Ok(extracted)
}

/// `imm.updateExtractedText(view, token, extracted)` while the IME monitors it
/// (fullscreen extract mode mirrors the field through these updates).
fn push_extracted_text(env: &mut JNIEnv, session: &Arc<ActiveSession>) {
    let token = {
        let monitor = session
            .extract_monitor
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match *monitor {
            Some(token) => token,
            None => return,
        }
    };
    let result = (|| -> Result<(), Error> {
        let extracted = build_extracted_text(env, session)?;
        let view = session.view.as_obj();
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            "updateExtractedText",
            "(Landroid/view/View;ILandroid/view/inputmethod/ExtractedText;)V",
            &[
                JValue::Object(view),
                JValue::Int(token),
                JValue::Object(&extracted),
            ],
        );
        check(env, r)?;
        Ok(())
    })();
    match result {
        Ok(()) => trace!("updateExtractedText(token={token})"),
        Err(e) => error!("updateExtractedText failed: {e}"),
    }
}

/// Builds a `CursorAnchorInfo` (selection, composing text, insertion-marker
/// rect, window→screen matrix) and pushes it via `updateCursorAnchorInfo`.
/// This is what makes CJK candidate windows track the caret.
pub(crate) fn push_cursor_anchor(env: &mut JNIEnv, session: &Arc<ActiveSession>) {
    let (sel_start, sel_end, compose, rect) = {
        let editor = lock_editor(session);
        let (sel_start, sel_end, ..) = editor.selection_report();
        let compose = editor.compose_info();
        let rect = *session
            .cursor_rect
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (sel_start, sel_end, compose, rect)
    };
    let result = (|| -> Result<(), Error> {
        let builder = {
            let r = env.new_object(BUILDER_CLASS, "()V", &[]);
            check(env, r)?
        };
        let r = env.call_method(
            &builder,
            "setSelectionRange",
            format!("(II){BUILDER_TYPE}"),
            &[JValue::Int(sel_start), JValue::Int(sel_end)],
        );
        check(env, r)?;
        if let Some((compose_start, compose_text)) = compose {
            let jtext = env.new_string(&compose_text).map_err(jni_err)?;
            let r = env.call_method(
                &builder,
                "setComposingText",
                format!("(ILjava/lang/CharSequence;){BUILDER_TYPE}"),
                &[JValue::Int(compose_start), JValue::Object(&jtext)],
            );
            check(env, r)?;
        }
        if let Some(rect) = rect {
            let r = env.call_method(
                &builder,
                "setInsertionMarkerLocation",
                format!("(FFFFI){BUILDER_TYPE}"),
                &[
                    JValue::Float(rect.left),
                    JValue::Float(rect.top),
                    JValue::Float(rect.bottom), // baseline: bottom of caret line
                    JValue::Float(rect.bottom),
                    JValue::Int(FLAG_HAS_VISIBLE_REGION),
                ],
            );
            check(env, r)?;
        }

        let view = session.view.as_obj();
        // The rect is in window coordinates; the matrix maps to screen. Use
        // the root (decor) view's screen position as the window origin.
        let root = {
            let r = env.call_method(view, "getRootView", "()Landroid/view/View;", &[]);
            check(env, r)?.l().map_err(jni_err)?
        };
        let location = env.new_int_array(2).map_err(jni_err)?;
        {
            let r = env.call_method(
                &root,
                "getLocationOnScreen",
                "([I)V",
                &[JValue::Object(&location)],
            );
            check(env, r)?;
        }
        let mut origin = [0i32; 2];
        env.get_int_array_region(&location, 0, &mut origin)
            .map_err(jni_err)?;
        let matrix = {
            let r = env.new_object("android/graphics/Matrix", "()V", &[]);
            check(env, r)?
        };
        {
            let r = env.call_method(
                &matrix,
                "setTranslate",
                "(FF)V",
                &[
                    JValue::Float(origin[0] as f32),
                    JValue::Float(origin[1] as f32),
                ],
            );
            check(env, r)?;
        }
        {
            let r = env.call_method(
                &builder,
                "setMatrix",
                format!("(Landroid/graphics/Matrix;){BUILDER_TYPE}"),
                &[JValue::Object(&matrix)],
            );
            check(env, r)?;
        }

        let info = {
            let r = env.call_method(
                &builder,
                "build",
                "()Landroid/view/inputmethod/CursorAnchorInfo;",
                &[],
            );
            check(env, r)?.l().map_err(jni_err)?
        };
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            "updateCursorAnchorInfo",
            "(Landroid/view/View;Landroid/view/inputmethod/CursorAnchorInfo;)V",
            &[JValue::Object(view), JValue::Object(&info)],
        );
        check(env, r)?;
        Ok(())
    })();
    match result {
        Ok(()) => trace!("updateCursorAnchorInfo(sel={sel_start}..{sel_end}, rect={rect:?})"),
        Err(e) => error!("updateCursorAnchorInfo failed: {e}"),
    }
}

/// `InputMethodManager.restartInput` — used when `set_state` changes the text
/// structurally and the IME must re-query everything.
pub(crate) fn restart_input(env: &mut JNIEnv, session: &Arc<ActiveSession>) {
    let result = (|| -> Result<(), Error> {
        let view = session.view.as_obj();
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            "restartInput",
            "(Landroid/view/View;)V",
            &[JValue::Object(view)],
        );
        check(env, r)?;
        Ok(())
    })();
    match result {
        Ok(()) => trace!("restartInput"),
        Err(e) => error!("restartInput failed: {e}"),
    }
}

fn jstring_or_null(env: &mut JNIEnv, s: impl AsRef<str>) -> jstring {
    match env.new_string(s.as_ref()) {
        Ok(js) => js.into_raw(),
        Err(e) => {
            error!("allocating Java string failed: {e}");
            std::ptr::null_mut()
        }
    }
}

fn read_jstring(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(String::from).unwrap_or_else(|e| {
        error!("reading Java string failed: {e}");
        String::new()
    })
}

// --- getters -----------------------------------------------------------------

pub(crate) extern "system" fn native_text_before_cursor(
    mut env: JNIEnv,
    _class: JClass,
    n: jint,
) -> jstring {
    let Some(session) = active_session() else {
        return std::ptr::null_mut();
    };
    let text = lock_editor(&session).text_before_cursor(n);
    trace!("getTextBeforeCursor({n}) → {text:?}");
    jstring_or_null(&mut env, text)
}

pub(crate) extern "system" fn native_text_after_cursor(
    mut env: JNIEnv,
    _class: JClass,
    n: jint,
) -> jstring {
    let Some(session) = active_session() else {
        return std::ptr::null_mut();
    };
    let text = lock_editor(&session).text_after_cursor(n);
    trace!("getTextAfterCursor({n}) → {text:?}");
    jstring_or_null(&mut env, text)
}

pub(crate) extern "system" fn native_selected_text(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(session) = active_session() else {
        return std::ptr::null_mut();
    };
    let text = lock_editor(&session).selected_text();
    trace!("getSelectedText → {text:?}");
    match text {
        Some(text) => jstring_or_null(&mut env, text),
        None => std::ptr::null_mut(),
    }
}

pub(crate) extern "system" fn native_surrounding_text(
    mut env: JNIEnv,
    _class: JClass,
    before: jint,
    after: jint,
) -> jobject {
    let Some(session) = active_session() else {
        return std::ptr::null_mut();
    };
    let (text, head, end, offset) = lock_editor(&session).surrounding_text(before, after);
    trace!("getSurroundingText({before}, {after}) → {text:?} head={head} end={end} offset={offset}");
    let result = (|| -> Result<jobject, Error> {
        let jtext = env.new_string(&text).map_err(jni_err)?;
        let r = env.new_object(
            "android/view/inputmethod/SurroundingText",
            "(Ljava/lang/CharSequence;III)V",
            &[
                JValue::Object(&jtext),
                JValue::Int(head),
                JValue::Int(end),
                JValue::Int(offset),
            ],
        );
        Ok(check(&mut env, r)?.into_raw())
    })();
    result.unwrap_or_else(|e| {
        error!("building SurroundingText failed: {e}");
        std::ptr::null_mut()
    })
}

pub(crate) extern "system" fn native_cursor_caps_mode(
    _env: JNIEnv,
    _class: JClass,
    req_modes: jint,
) -> jint {
    let Some(session) = active_session() else {
        return 0;
    };
    let mode = lock_editor(&session).cursor_caps_mode(req_modes);
    trace!("getCursorCapsMode({req_modes:#x}) → {mode:#x}");
    mode
}

// --- mutators ------------------------------------------------------------------

pub(crate) extern "system" fn native_commit_text(
    mut env: JNIEnv,
    _class: JClass,
    text: JString,
    new_cursor_position: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let text = read_jstring(&mut env, &text);
    let ok = lock_editor(&session).commit_text(&text, new_cursor_position);
    trace!("commitText({text:?}, {new_cursor_position}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_set_composing_text(
    mut env: JNIEnv,
    _class: JClass,
    text: JString,
    new_cursor_position: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let text = read_jstring(&mut env, &text);
    let ok = lock_editor(&session).set_composing_text(&text, new_cursor_position);
    trace!("setComposingText({text:?}, {new_cursor_position}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_set_composing_region(
    mut env: JNIEnv,
    _class: JClass,
    start: jint,
    end: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).set_composing_region(start, end);
    trace!("setComposingRegion({start}, {end}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_finish_composing_text(
    mut env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).finish_composing_text();
    trace!("finishComposingText → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_delete_surrounding_text(
    mut env: JNIEnv,
    _class: JClass,
    before: jint,
    after: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).delete_surrounding_text(before, after);
    trace!("deleteSurroundingText({before}, {after}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_delete_surrounding_text_in_code_points(
    mut env: JNIEnv,
    _class: JClass,
    before: jint,
    after: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).delete_surrounding_text_in_code_points(before, after);
    trace!("deleteSurroundingTextInCodePoints({before}, {after}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_set_selection(
    mut env: JNIEnv,
    _class: JClass,
    start: jint,
    end: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).set_selection(start, end);
    trace!("setSelection({start}, {end}) → {ok}");
    push_selection_update(&mut env, &session);
    ok.into()
}

pub(crate) extern "system" fn native_perform_editor_action(
    _env: JNIEnv,
    _class: JClass,
    action_code: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).perform_editor_action(action_code);
    trace!("performEditorAction({action_code}) → {ok}");
    ok.into()
}

pub(crate) extern "system" fn native_send_key_event(
    _env: JNIEnv,
    _class: JClass,
    key_code: jint,
    action: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).send_key_event(key_code, action);
    trace!("sendKeyEvent(keyCode={key_code}, action={action}) → {ok}");
    ok.into()
}

pub(crate) extern "system" fn native_begin_batch_edit(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let ok = lock_editor(&session).begin_batch_edit();
    trace!("beginBatchEdit → {ok}");
    ok.into()
}

pub(crate) extern "system" fn native_end_batch_edit(
    mut env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let still_open = lock_editor(&session).end_batch_edit();
    trace!("endBatchEdit → {still_open}");
    // The closing bracket releases the suppressed selection report.
    push_selection_update(&mut env, &session);
    still_open.into()
}

pub(crate) extern "system" fn native_get_extracted_text(
    mut env: JNIEnv,
    _class: JClass,
    token: jint,
    flags: jint,
) -> jobject {
    let Some(session) = active_session() else {
        return std::ptr::null_mut();
    };
    let monitor = flags & GET_EXTRACTED_TEXT_MONITOR != 0;
    trace!("getExtractedText(token={token}, flags={flags:#x}) monitor={monitor}");
    *session
        .extract_monitor
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = monitor.then_some(token);
    match build_extracted_text(&mut env, &session) {
        Ok(extracted) => extracted.into_raw(),
        Err(e) => {
            error!("building ExtractedText failed: {e}");
            std::ptr::null_mut()
        }
    }
}

pub(crate) extern "system" fn native_request_cursor_updates(
    mut env: JNIEnv,
    _class: JClass,
    cursor_update_mode: jint,
) -> jboolean {
    let Some(session) = active_session() else {
        return 0;
    };
    let monitor = cursor_update_mode & CURSOR_UPDATE_MONITOR != 0;
    let immediate = cursor_update_mode & CURSOR_UPDATE_IMMEDIATE != 0;
    trace!("requestCursorUpdates({cursor_update_mode:#x}) immediate={immediate} monitor={monitor}");
    session
        .anchor_monitor
        .store(monitor, std::sync::atomic::Ordering::Relaxed);
    // Push the current anchor now whenever we already have a caret rect, not
    // only for IMMEDIATE: IMEs that request MONITOR at onStartInput (Gboard
    // does) can place their candidate window immediately instead of waiting for
    // the next edit. Sending one extra CursorAnchorInfo is harmless.
    let have_rect = session
        .cursor_rect
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    if (immediate || monitor) && have_rect {
        push_cursor_anchor(&mut env, &session);
    }
    1
}

pub(crate) extern "system" fn native_unhandled(
    mut env: JNIEnv,
    _class: JClass,
    method: JString,
) {
    let method = read_jstring(&mut env, &method);
    trace!("InputConnection.{method}: not modeled, default reply");
}
