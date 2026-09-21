//! Natives behind `TextInputConnection` and `EditorInfo` population.
//!
//! Every callback arrives on the application main thread while the IME blocks
//! on the synchronous ones, so handlers only take the editor mutex (never app
//! logic) and return. Each call is trace-logged with its arguments and result —
//! the keyboard matrix is debugged by reading these logs. A call after the
//! session ended degrades to false/null, and so does a failed one: the
//! bindings' `LogErrorAndDefault` policy logs the error and returns the
//! default.
//!
//! Outbound sync (Risk: cursor teleports and autocorrect loops): after every
//! mutation outside a batch, the new selection/compose is pushed via
//! `InputMethodManager.updateSelection` — deduplicated against the last report.

use std::sync::Arc;

use jni::objects::{JClass, JObject, JString, JValue};
use jni::sys::jint;
use jni::{jni_sig, jni_str, Env};
use log::{error, trace};

use crate::types::{ContentType, EditorConfig, ImeAction};
use crate::Error;

use super::dex::{check, EditorInfo};
use super::session::{
    active_session, activity_of_view, input_method_manager, lock_editor, ActiveSession,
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
        ContentType::Text => {
            TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_CAP_SENTENCES | autocorrect | multiline
        }
        ContentType::Password => {
            // Passwords must never feed suggestions or IME learning.
            TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_PASSWORD | TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
        ContentType::Number => TYPE_CLASS_NUMBER,
        ContentType::Phone => TYPE_CLASS_PHONE,
        ContentType::Email => TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_EMAIL_ADDRESS | autocorrect,
        ContentType::Uri => {
            TYPE_CLASS_TEXT | TYPE_TEXT_VARIATION_URI | TYPE_TEXT_FLAG_NO_SUGGESTIONS
        }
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
pub(crate) fn native_on_create_input_connection<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    out_attrs: EditorInfo<'local>,
) -> Result<(), Error> {
    let Some(session) = active_session() else {
        trace!("onCreateInputConnection with no active session; leaving EditorInfo defaults");
        return Ok(());
    };
    let (sel_start, sel_end, ..) = lock_editor(&session).selection_report();
    let input_type = input_type(&session.config);
    let ime_options = ime_options(&session.config);
    trace!(
        "onCreateInputConnection: inputType={input_type:#x} imeOptions={ime_options:#x} \
         initialSel={sel_start}..{sel_end}"
    );

    for (field, value) in [
        (jni_str!("inputType"), input_type),
        (jni_str!("imeOptions"), ime_options),
        (jni_str!("initialSelStart"), sel_start),
        (jni_str!("initialSelEnd"), sel_end),
    ] {
        let r = env.set_field(&out_attrs, field, jni_sig!("I"), JValue::Int(value));
        check(env, r)?;
    }
    // setInitialSurroundingText (API 30+) lets IMEs prime suggestions
    // without a getTextBeforeCursor round-trip.
    let sdk = {
        let r = env.get_static_field(
            jni_str!("android/os/Build$VERSION"),
            jni_str!("SDK_INT"),
            jni_sig!("I"),
        );
        check(env, r)?.i()?
    };
    if sdk >= 30 {
        let text = lock_editor(&session).state().text.clone();
        let jtext = env.new_string(text)?;
        let r = env.call_method(
            &out_attrs,
            jni_str!("setInitialSurroundingText"),
            jni_sig!("(Ljava/lang/CharSequence;)V"),
            &[JValue::Object(&jtext)],
        );
        check(env, r)?;
    }
    Ok(())
}

/// Pushes `updateSelection` if the report changed since the last push, plus
/// extracted-text and cursor-anchor updates for IMEs that monitor them.
/// No-op inside a batch edit; `endBatchEdit` triggers the final push.
pub(crate) fn push_selection_update(env: &mut Env, session: &Arc<ActiveSession>) {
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
        let view = &session.view;
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let (sel_start, sel_end, cand_start, cand_end) = report;
        let r = env.call_method(
            &imm,
            jni_str!("updateSelection"),
            jni_sig!("(Landroid/view/View;IIII)V"),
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
    env: &mut Env<'l>,
    session: &Arc<ActiveSession>,
) -> Result<JObject<'l>, Error> {
    let (text, sel_start, sel_end) = {
        let editor = lock_editor(session);
        let (sel_start, sel_end, ..) = editor.selection_report();
        (editor.state().text.clone(), sel_start, sel_end)
    };
    let extracted = {
        let r = env.new_object(
            jni_str!("android/view/inputmethod/ExtractedText"),
            jni_sig!("()V"),
            &[],
        );
        check(env, r)?
    };
    let jtext = env.new_string(&text)?;
    let r = env.set_field(
        &extracted,
        jni_str!("text"),
        jni_sig!("Ljava/lang/CharSequence;"),
        JValue::Object(&jtext),
    );
    check(env, r)?;
    for (field, value) in [
        (jni_str!("startOffset"), 0),
        (jni_str!("selectionStart"), sel_start),
        (jni_str!("selectionEnd"), sel_end),
        (jni_str!("flags"), 0),
        (jni_str!("partialStartOffset"), -1),
        (jni_str!("partialEndOffset"), -1),
    ] {
        let r = env.set_field(&extracted, field, jni_sig!("I"), JValue::Int(value));
        check(env, r)?;
    }
    Ok(extracted)
}

/// `imm.updateExtractedText(view, token, extracted)` while the IME monitors it
/// (fullscreen extract mode mirrors the field through these updates).
fn push_extracted_text(env: &mut Env, session: &Arc<ActiveSession>) {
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
        let view = &session.view;
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            jni_str!("updateExtractedText"),
            jni_sig!("(Landroid/view/View;ILandroid/view/inputmethod/ExtractedText;)V"),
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
pub(crate) fn push_cursor_anchor(env: &mut Env, session: &Arc<ActiveSession>) {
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
            let r = env.new_object(
                jni_str!("android/view/inputmethod/CursorAnchorInfo$Builder"),
                jni_sig!("()V"),
                &[],
            );
            check(env, r)?
        };
        let r = env.call_method(
            &builder,
            jni_str!("setSelectionRange"),
            jni_sig!("(II)Landroid/view/inputmethod/CursorAnchorInfo$Builder;"),
            &[JValue::Int(sel_start), JValue::Int(sel_end)],
        );
        check(env, r)?;
        if let Some((compose_start, compose_text)) = compose {
            let jtext = env.new_string(&compose_text)?;
            let r = env.call_method(
                &builder,
                jni_str!("setComposingText"),
                jni_sig!(
                    "(ILjava/lang/CharSequence;)Landroid/view/inputmethod/CursorAnchorInfo$Builder;"
                ),
                &[JValue::Int(compose_start), JValue::Object(&jtext)],
            );
            check(env, r)?;
        }
        if let Some(rect) = rect {
            let r = env.call_method(
                &builder,
                jni_str!("setInsertionMarkerLocation"),
                jni_sig!("(FFFFI)Landroid/view/inputmethod/CursorAnchorInfo$Builder;"),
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

        let view = &session.view;
        // The rect is in window coordinates; the matrix maps to screen. Use
        // the root (decor) view's screen position as the window origin.
        let root = {
            let r = env.call_method(
                view,
                jni_str!("getRootView"),
                jni_sig!("()Landroid/view/View;"),
                &[],
            );
            check(env, r)?.l()?
        };
        let location = env.new_int_array(2)?;
        {
            let r = env.call_method(
                &root,
                jni_str!("getLocationOnScreen"),
                jni_sig!("([I)V"),
                &[JValue::Object(&location)],
            );
            check(env, r)?;
        }
        let mut origin = [0i32; 2];
        location.get_region(env, 0, &mut origin)?;
        let matrix = {
            let r = env.new_object(jni_str!("android/graphics/Matrix"), jni_sig!("()V"), &[]);
            check(env, r)?
        };
        {
            let r = env.call_method(
                &matrix,
                jni_str!("setTranslate"),
                jni_sig!("(FF)V"),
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
                jni_str!("setMatrix"),
                jni_sig!(
                    "(Landroid/graphics/Matrix;)Landroid/view/inputmethod/CursorAnchorInfo$Builder;"
                ),
                &[JValue::Object(&matrix)],
            );
            check(env, r)?;
        }

        let info = {
            let r = env.call_method(
                &builder,
                jni_str!("build"),
                jni_sig!("()Landroid/view/inputmethod/CursorAnchorInfo;"),
                &[],
            );
            check(env, r)?.l()?
        };
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            jni_str!("updateCursorAnchorInfo"),
            jni_sig!("(Landroid/view/View;Landroid/view/inputmethod/CursorAnchorInfo;)V"),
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
pub(crate) fn restart_input(env: &mut Env, session: &Arc<ActiveSession>) {
    let result = (|| -> Result<(), Error> {
        let view = &session.view;
        let activity = activity_of_view(env, view)?;
        let imm = input_method_manager(env, &activity)?;
        let r = env.call_method(
            &imm,
            jni_str!("restartInput"),
            jni_sig!("(Landroid/view/View;)V"),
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

/// Reads a string argument, degrading to empty (with a log) so the edit still
/// reaches the state machine.
fn read_jstring(env: &Env, s: &JString) -> String {
    s.try_to_string(env).unwrap_or_else(|e| {
        error!("reading Java string failed: {e}");
        String::new()
    })
}

// --- getters -----------------------------------------------------------------

pub(crate) fn native_text_before_cursor<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    n: jint,
) -> Result<JString<'local>, Error> {
    let Some(session) = active_session() else {
        return Ok(JString::null());
    };
    let text = lock_editor(&session).text_before_cursor(n);
    trace!("getTextBeforeCursor({n}) → {text:?}");
    Ok(env.new_string(text)?)
}

pub(crate) fn native_text_after_cursor<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    n: jint,
) -> Result<JString<'local>, Error> {
    let Some(session) = active_session() else {
        return Ok(JString::null());
    };
    let text = lock_editor(&session).text_after_cursor(n);
    trace!("getTextAfterCursor({n}) → {text:?}");
    Ok(env.new_string(text)?)
}

pub(crate) fn native_selected_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
) -> Result<JString<'local>, Error> {
    let Some(session) = active_session() else {
        return Ok(JString::null());
    };
    let text = lock_editor(&session).selected_text();
    trace!("getSelectedText → {text:?}");
    match text {
        Some(text) => Ok(env.new_string(text)?),
        None => Ok(JString::null()),
    }
}

pub(crate) fn native_surrounding_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    before: jint,
    after: jint,
) -> Result<JObject<'local>, Error> {
    let Some(session) = active_session() else {
        return Ok(JObject::null());
    };
    let (text, head, end, offset) = lock_editor(&session).surrounding_text(before, after);
    trace!(
        "getSurroundingText({before}, {after}) → {text:?} head={head} end={end} offset={offset}"
    );
    let jtext = env.new_string(&text)?;
    let r = env.new_object(
        jni_str!("android/view/inputmethod/SurroundingText"),
        jni_sig!("(Ljava/lang/CharSequence;III)V"),
        &[
            JValue::Object(&jtext),
            JValue::Int(head),
            JValue::Int(end),
            JValue::Int(offset),
        ],
    );
    check(env, r)
}

pub(crate) fn native_cursor_caps_mode<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
    req_modes: jint,
) -> Result<jint, Error> {
    let Some(session) = active_session() else {
        return Ok(0);
    };
    let mode = lock_editor(&session).cursor_caps_mode(req_modes);
    trace!("getCursorCapsMode({req_modes:#x}) → {mode:#x}");
    Ok(mode)
}

// --- mutators ------------------------------------------------------------------

pub(crate) fn native_commit_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
    new_cursor_position: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let text = read_jstring(env, &text);
    let ok = lock_editor(&session).commit_text(&text, new_cursor_position);
    trace!("commitText({text:?}, {new_cursor_position}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_set_composing_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
    new_cursor_position: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let text = read_jstring(env, &text);
    let ok = lock_editor(&session).set_composing_text(&text, new_cursor_position);
    trace!("setComposingText({text:?}, {new_cursor_position}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_set_composing_region<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    start: jint,
    end: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).set_composing_region(start, end);
    trace!("setComposingRegion({start}, {end}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_finish_composing_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).finish_composing_text();
    trace!("finishComposingText → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_delete_surrounding_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    before: jint,
    after: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).delete_surrounding_text(before, after);
    trace!("deleteSurroundingText({before}, {after}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_delete_surrounding_text_in_code_points<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    before: jint,
    after: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).delete_surrounding_text_in_code_points(before, after);
    trace!("deleteSurroundingTextInCodePoints({before}, {after}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_set_selection<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    start: jint,
    end: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).set_selection(start, end);
    trace!("setSelection({start}, {end}) → {ok}");
    push_selection_update(env, &session);
    Ok(ok)
}

pub(crate) fn native_perform_editor_action<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
    action_code: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).perform_editor_action(action_code);
    trace!("performEditorAction({action_code}) → {ok}");
    Ok(ok)
}

pub(crate) fn native_send_key_event<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
    key_code: jint,
    action: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).send_key_event(key_code, action);
    trace!("sendKeyEvent(keyCode={key_code}, action={action}) → {ok}");
    Ok(ok)
}

pub(crate) fn native_begin_batch_edit<'local>(
    _env: &mut Env<'local>,
    _class: JClass<'local>,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let ok = lock_editor(&session).begin_batch_edit();
    trace!("beginBatchEdit → {ok}");
    Ok(ok)
}

pub(crate) fn native_end_batch_edit<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
    };
    let still_open = lock_editor(&session).end_batch_edit();
    trace!("endBatchEdit → {still_open}");
    // The closing bracket releases the suppressed selection report.
    push_selection_update(env, &session);
    Ok(still_open)
}

pub(crate) fn native_get_extracted_text<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    token: jint,
    flags: jint,
) -> Result<JObject<'local>, Error> {
    let Some(session) = active_session() else {
        return Ok(JObject::null());
    };
    let monitor = flags & GET_EXTRACTED_TEXT_MONITOR != 0;
    trace!("getExtractedText(token={token}, flags={flags:#x}) monitor={monitor}");
    *session
        .extract_monitor
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = monitor.then_some(token);
    build_extracted_text(env, &session)
}

pub(crate) fn native_request_cursor_updates<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    cursor_update_mode: jint,
) -> Result<bool, Error> {
    let Some(session) = active_session() else {
        return Ok(false);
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
        push_cursor_anchor(env, &session);
    }
    Ok(true)
}

pub(crate) fn native_unhandled<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    method: JString<'local>,
) -> Result<(), Error> {
    let method = read_jstring(env, &method);
    trace!("InputConnection.{method}: not modeled, default reply");
    Ok(())
}
