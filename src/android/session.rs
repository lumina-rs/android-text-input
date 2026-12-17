//! Text-input sessions: attach the invisible `TextInputView`, take focus, and
//! drive `InputMethodManager` show/hide; own the editor state machine the
//! InputConnection natives apply IME edits to.
//!
//! Every IMM call and its boolean result is trace-logged (Risk #1 in the plan:
//! these APIs fail silently). `showSoftInput` legitimately returns false when
//! the view is not yet attached/focused/window-focused, so it is retried a few
//! times off the main looper before we give up — with logs either way.
//!
//! The activity comes from the caller's `AndroidApp` at `begin`. After that it
//! is always re-derived from `view.getContext()`, never cached, so an activity
//! recreation can't leave us holding a dead handle.

use std::fmt;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

use android_activity::AndroidApp;
use jni::objects::{JClass, JObject, JValue};
use jni::refs::{Global, LoaderContext, Reference as _};
use jni::sys::jint;
use jni::{Env, jni_sig, jni_str};
use log::{error, trace, warn};

use crate::Error;
use crate::editor::Editor;
use crate::types::{EditorConfig, EditorState, InputEvent, Rect};

use super::dex::{JniEnvExt, TextInputView, activity_of, java_vm, load_shim};
use super::input_connection::{push_cursor_anchor, push_selection_update, restart_input};
use super::main_thread::{Task, post_task, run_on_main};

/// `android.R.id.content` — stable public API since API 1.
const ANDROID_R_ID_CONTENT: jint = 0x0102_0002;

/// How many times to retry `showSoftInput` (100 ms apart) when it reports false.
const SHOW_RETRIES: u32 = 5;
const SHOW_RETRY_DELAY_MILLIS: i64 = 100;

/// Everything the currently active session shares with the JNI callbacks.
pub(crate) struct ActiveSession {
    /// The attached `TextInputView`.
    pub view: Global<JObject<'static>>,
    /// The state machine; the InputConnection natives apply IME edits here.
    pub editor: Mutex<Editor>,
    /// Session keyboard configuration, read by `onCreateInputConnection`.
    pub config: EditorConfig,
    /// Last `(selStart, selEnd, candStart, candEnd)` pushed via
    /// `updateSelection`, for deduplication.
    pub last_reported: Mutex<(i32, i32, i32, i32)>,
    /// Caret rectangle from `set_cursor_rect`, window coordinates.
    pub cursor_rect: Mutex<Option<Rect>>,
    /// IME asked for continuous `CursorAnchorInfo` updates
    /// (`requestCursorUpdates` with CURSOR_UPDATE_MONITOR).
    pub anchor_monitor: AtomicBool,
    /// `Some(token)` while the IME monitors extracted text
    /// (`getExtractedText` with GET_EXTRACTED_TEXT_MONITOR).
    pub extract_monitor: Mutex<Option<i32>>,
    /// Optional wake callback fired on the Android main thread whenever the
    /// IME finishes enqueuing one or more `InputEvent`s.
    pub on_event: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl ActiveSession {
    /// Invokes the registered `on_event` callback if any completed events are
    /// pending. Releases all internal locks before running the callback.
    pub(crate) fn notify_if_pending(&self) {
        let pending = lock_editor(self).has_pending_events();
        if !pending {
            return;
        }
        let cb = self
            .on_event
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = cb {
            cb();
        }
    }
}

/// The active session, if any. Read by the native callbacks; guarded by a
/// mutex the main thread can always take without waiting on app logic.
static ACTIVE: Mutex<Option<Arc<ActiveSession>>> = Mutex::new(None);

fn active_slot() -> MutexGuard<'static, Option<Arc<ActiveSession>>> {
    // Only ever guards an Arc swap; a poisoned lock cannot leave it torn.
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn active_session() -> Option<Arc<ActiveSession>> {
    active_slot().clone()
}

pub(crate) fn lock_editor(session: &ActiveSession) -> MutexGuard<'_, Editor> {
    session.editor.lock().unwrap_or_else(|e| e.into_inner())
}

/// One text-editing session: keyboard shown, IME bound to the hidden view.
///
/// Sessions are exclusive: a second [`begin`](Self::begin) while one is live
/// returns [`Error::SessionActive`]. Dropping the session without calling
/// [`end`](Self::end) hides the keyboard best-effort.
pub struct TextInputSession {
    shared: Arc<ActiveSession>,
    ended: bool,
}

impl TextInputSession {
    /// Attaches the hidden input view to `app`'s activity, focuses it, and
    /// asks the IME to show the soft keyboard configured per `config`, editing
    /// `initial`.
    ///
    /// May be called from any thread; the work runs on the Android main thread
    /// (synchronously when the caller *is* the main thread, else posted+awaited).
    pub fn begin(
        app: &AndroidApp,
        config: EditorConfig,
        initial: EditorState,
    ) -> Result<Self, Error> {
        // Load the shim through the activity's class loader before the first
        // main-thread hop, which needs it; later posts find it cached.
        let activity = java_vm()?.attach_current_thread(|env| -> Result<_, Error> {
            let activity = activity_of(env, app)?;
            load_shim(env, &activity)?;
            Ok(activity)
        })?;
        let shared = run_on_main(move |env| begin_on_main(env, &activity, config, initial))?;
        Ok(Self {
            shared,
            ended: false,
        })
    }

    /// Drains the edit operations the IME performed since the last call, in
    /// order. Call once per frame (any thread) and apply them to the app's
    /// text — [`EditorState::apply`] implements the application rules.
    pub fn events(&self) -> impl Iterator<Item = InputEvent> + use<> {
        lock_editor(&self.shared).drain_events().into_iter()
    }

    /// A snapshot of the editor state the IME currently sees.
    #[must_use]
    pub fn state(&self) -> EditorState {
        lock_editor(&self.shared).state().clone()
    }

    /// Replaces the editor state after an app-side edit (input filters,
    /// programmatic changes, undo). Text changes make the IME restart its
    /// understanding of the field (`restartInput`); pure selection/compose
    /// moves are reported via `updateSelection`.
    pub fn set_state(&self, state: EditorState) {
        let shared = self.shared.clone();
        let result = run_on_main(move |env| {
            let text_changed = {
                let mut editor = lock_editor(&shared);
                let changed = editor.state().text != state.text;
                editor.set_state(state);
                changed
            };
            if text_changed {
                // Re-sync the dedup cache; the IME re-reads everything anyway.
                *shared
                    .last_reported
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = lock_editor(&shared).selection_report();
                restart_input(env, &shared);
            } else {
                push_selection_update(env, &shared);
            }
            Ok(())
        });
        if let Err(e) = result {
            error!("set_state failed: {e}");
        }
    }

    /// Updates the caret rectangle (window coordinates, i.e. the app's surface
    /// pixel space). IMEs that requested cursor-anchor monitoring — CJK
    /// keyboards positioning their candidate window — receive a
    /// `CursorAnchorInfo` update. Call whenever the caret moves or the text
    /// layout changes.
    pub fn set_cursor_rect(&self, rect: Rect) {
        let shared = self.shared.clone();
        let result = run_on_main(move |env| {
            *shared.cursor_rect.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
            if shared
                .anchor_monitor
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                push_cursor_anchor(env, &shared);
            }
            Ok(())
        });
        if let Err(e) = result {
            error!("set_cursor_rect failed: {e}");
        }
    }

    /// Registers a callback invoked whenever the IME enqueues new
    /// [`InputEvent`]s (runs on the Android main thread after releasing
    /// internal locks). Use this to wake a sleeping event loop (e.g.
    /// `AndroidAppWaker::wake` or `winit::window::Window::request_redraw`) so
    /// keystrokes are drained immediately instead of waiting for the next tick.
    pub fn set_on_event(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self
            .shared
            .on_event
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(callback));
    }

    /// Removes any wake callback previously registered with
    /// [`set_on_event`](Self::set_on_event).
    pub fn clear_on_event(&self) {
        *self
            .shared
            .on_event
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Hides the keyboard, releases focus, and detaches the view.
    pub fn end(mut self) {
        self.end_inner();
    }

    fn end_inner(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        let shared = self.shared.clone();
        let result = run_on_main(move |env| end_on_main(env, &shared.view));
        if let Err(e) = result {
            // Session teardown is best-effort by contract; degrade to a log.
            error!("ending text-input session failed: {e}");
        }
    }
}

impl fmt::Debug for TextInputSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextInputSession")
            .field("ended", &self.ended)
            .field("config", &self.shared.config)
            .finish_non_exhaustive()
    }
}

impl Drop for TextInputSession {
    fn drop(&mut self) {
        self.end_inner();
    }
}

fn begin_on_main(
    env: &mut Env,
    activity: &JObject,
    config: EditorConfig,
    initial: EditorState,
) -> Result<Arc<ActiveSession>, Error> {
    let mut active = active_slot();
    if active.is_some() {
        return Err(Error::SessionActive);
    }

    let view = {
        let class = TextInputView::lookup_class(env, &LoaderContext::None)?;
        env.new_object_checked(
            &*class,
            jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(activity)],
        )?
    };

    let editor = Editor::new(initial);
    let session = Arc::new(ActiveSession {
        view: env.new_global_ref(&view)?,
        last_reported: Mutex::new(editor.selection_report()),
        editor: Mutex::new(editor),
        config,
        cursor_rect: Mutex::new(None),
        anchor_monitor: AtomicBool::new(false),
        extract_monitor: Mutex::new(None),
        on_event: Mutex::new(None),
    });
    // Publish before attaching: attachment triggers onCreateInputConnection,
    // which reads the session.
    *active = Some(session.clone());
    drop(active);

    let mut attached_content = None;
    let attach = (|| -> Result<(), Error> {
        let content = content_view(env, activity)?;
        let params = env.new_object_checked(
            jni_str!("android/view/ViewGroup$LayoutParams"),
            jni_sig!("(II)V"),
            &[JValue::Int(1), JValue::Int(1)],
        )?;
        env.call_method_checked(
            &content,
            jni_str!("addView"),
            jni_sig!("(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V"),
            &[JValue::Object(&view), JValue::Object(&params)],
        )?;
        attached_content = Some(content);
        trace!("TextInputView attached to content view");
        request_focus(env, &view)?;
        show_soft_input(env, activity, &view, 1)
    })();
    if let Err(e) = attach {
        *active_slot() = None;
        if let Some(content) = attached_content {
            let _ = env.call_method_checked(
                &content,
                jni_str!("removeView"),
                jni_sig!("(Landroid/view/View;)V"),
                &[JValue::Object(&view)],
            );
        }
        return Err(e);
    }

    Ok(session)
}

fn end_on_main(env: &mut Env, view: &JObject) -> Result<(), Error> {
    // Clear the active slot first so queued retries and stale InputConnection
    // calls see the session dead.
    {
        let mut active = active_slot();
        let same = match active.as_ref() {
            Some(current) => env.is_same_object(&current.view, view)?,
            None => false,
        };
        if same {
            *active = None;
        }
    }

    let activity = activity_of_view(env, view)?;

    let window_token = env
        .call_method_checked(
            view,
            jni_str!("getWindowToken"),
            jni_sig!("()Landroid/os/IBinder;"),
            &[],
        )?
        .l()?;
    if window_token.is_null() {
        trace!("hideSoftInputFromWindow skipped: view has no window token");
    } else {
        let imm = input_method_manager(env, &activity)?;
        let hidden = env
            .call_method_checked(
                &imm,
                jni_str!("hideSoftInputFromWindow"),
                jni_sig!("(Landroid/os/IBinder;I)Z"),
                &[JValue::Object(&window_token), JValue::Int(0)],
            )?
            .z()?;
        trace!("hideSoftInputFromWindow → {hidden}");
    }

    env.call_method_checked(view, jni_str!("clearFocus"), jni_sig!("()V"), &[])?;
    let content = content_view(env, &activity)?;
    env.call_method_checked(
        &content,
        jni_str!("removeView"),
        jni_sig!("(Landroid/view/View;)V"),
        &[JValue::Object(view)],
    )?;
    trace!("TextInputView detached");
    Ok(())
}

/// The activity the view was constructed with: `view.getContext()`.
pub(crate) fn activity_of_view<'l>(
    env: &mut Env<'l>,
    view: &JObject,
) -> Result<JObject<'l>, Error> {
    let context = env
        .call_method_checked(
            view,
            jni_str!("getContext"),
            jni_sig!("()Landroid/content/Context;"),
            &[],
        )?
        .l()?;
    if context.is_null() {
        return Err(Error::Jni("view has no context".into()));
    }
    Ok(context)
}

/// `activity.findViewById(android.R.id.content)`.
fn content_view<'l>(env: &mut Env<'l>, activity: &JObject) -> Result<JObject<'l>, Error> {
    let content = env
        .call_method_checked(
            activity,
            jni_str!("findViewById"),
            jni_sig!("(I)Landroid/view/View;"),
            &[JValue::Int(ANDROID_R_ID_CONTENT)],
        )?
        .l()?;
    if content.is_null() {
        return Err(Error::Jni(
            "activity has no android.R.id.content view to attach to".into(),
        ));
    }
    Ok(content)
}

/// `activity.getSystemService("input_method")`.
pub(crate) fn input_method_manager<'l>(
    env: &mut Env<'l>,
    activity: &JObject,
) -> Result<JObject<'l>, Error> {
    let service_name = env.new_string("input_method")?;
    let imm = env
        .call_method_checked(
            activity,
            jni_str!("getSystemService"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
            &[JValue::Object(&service_name)],
        )?
        .l()?;
    if imm.is_null() {
        return Err(Error::Jni("InputMethodManager service unavailable".into()));
    }
    Ok(imm)
}

fn request_focus(env: &mut Env, view: &JObject) -> Result<(), Error> {
    let focused = env
        .call_method_checked(view, jni_str!("requestFocus"), jni_sig!("()Z"), &[])?
        .z()?;
    trace!("requestFocus → {focused}");
    if !focused {
        warn!("TextInputView did not take focus; keyboard may not appear");
    }
    Ok(())
}

/// `imm.showSoftInput(view, 0)`, retried off the main looper while it reports
/// false — the classic silent failure when the view is not yet attached,
/// focused, and window-focused (android-activity #44).
fn show_soft_input(
    env: &mut Env,
    activity: &JObject,
    view: &JObject,
    attempt: u32,
) -> Result<(), Error> {
    let imm = input_method_manager(env, activity)?;
    let shown = env
        .call_method_checked(
            &imm,
            jni_str!("showSoftInput"),
            jni_sig!("(Landroid/view/View;I)Z"),
            &[JValue::Object(view), JValue::Int(0)],
        )?
        .z()?;
    trace!("showSoftInput → {shown} (attempt {attempt}/{SHOW_RETRIES})");
    if shown {
        return Ok(());
    }
    if attempt >= SHOW_RETRIES {
        warn!("showSoftInput still false after {SHOW_RETRIES} attempts; giving up");
        return Ok(());
    }

    let view_ref = env.new_global_ref(view)?;
    let retry: Task = Box::new(move |env| {
        // The session may have ended (or been replaced) while we were queued.
        let still_active = match active_session() {
            Some(current) => env
                .is_same_object(&current.view, &view_ref)
                .unwrap_or(false),
            None => false,
        };
        if !still_active {
            trace!("showSoftInput retry {attempt} dropped: session no longer active");
            return;
        }
        let result = (|| {
            let activity = activity_of_view(env, &view_ref)?;
            request_focus(env, &view_ref)?;
            show_soft_input(env, &activity, &view_ref, attempt + 1)
        })();
        if let Err(e) = result {
            error!("showSoftInput retry failed: {e}");
        }
    });
    post_task(env, retry, SHOW_RETRY_DELAY_MILLIS)?;
    Ok(())
}

/// Bound to `TextInputView.nativeWindowFocusChanged`; arrives on the main
/// thread. On focus regain with a live session, re-take focus and re-show the
/// keyboard (the IME dismisses across app switches; the session survives).
pub(crate) fn native_window_focus_changed<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    has_focus: bool,
) -> Result<(), Error> {
    trace!("window focus changed: has_focus={has_focus}");
    if !has_focus {
        return Ok(());
    }
    let Some(session) = active_session() else {
        return Ok(());
    };
    let view = &session.view;
    let activity = activity_of_view(env, view)?;
    request_focus(env, view)?;
    show_soft_input(env, &activity, view, 1)
}
