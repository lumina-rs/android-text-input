//! Text-input sessions: attach the invisible `TextInputView`, take focus, and
//! drive `InputMethodManager` show/hide.
//!
//! Every IMM call and its boolean result is trace-logged (Risk #1 in the plan:
//! these APIs fail silently). `showSoftInput` legitimately returns false when
//! the view is not yet attached/focused/window-focused, so it is retried a few
//! times off the main looper before we give up — with logs either way.
//!
//! Activity discovery: `ndk-context` registers a `Context`, which is the
//! `Activity` under NativeActivity-style glue but the `Application` under
//! `android-activity` — so [`TextInputSession::begin_with_activity`] exists for
//! consumers to hand us the activity directly. After `begin`, the activity is
//! always re-derived from `view.getContext()`, never cached, so an activity
//! recreation can't leave us holding a dead handle.

use std::sync::Mutex;

use jni::objects::{GlobalRef, JClass, JObject, JValue};
use jni::sys::{jboolean, jint};
use jni::JNIEnv;
use log::{error, trace, warn};

use crate::Error;

use super::dex::{android_handles, check, class_of, jni_err, shim};
use super::main_thread::{post_task, run_on_main, Task};

/// `android.R.id.content` — stable public API since API 1.
const ANDROID_R_ID_CONTENT: jint = 0x0102_0002;

/// How many times to retry `showSoftInput` (100 ms apart) when it reports false.
const SHOW_RETRIES: u32 = 5;
const SHOW_RETRY_DELAY_MILLIS: i64 = 100;

/// The view of the currently active session, if any. Read by the window-focus
/// callback to decide whether to re-summon the keyboard; guarded by a mutex the
/// main thread can always take without waiting on app logic.
static ACTIVE_VIEW: Mutex<Option<GlobalRef>> = Mutex::new(None);

fn active_view() -> std::sync::MutexGuard<'static, Option<GlobalRef>> {
    // The mutex only ever guards a GlobalRef swap; a poisoned lock cannot leave
    // the value torn, so recover rather than panic.
    ACTIVE_VIEW.lock().unwrap_or_else(|e| e.into_inner())
}

/// One text-editing session: keyboard shown, IME bound to the hidden view.
///
/// Phase 2 scope: keyboard visibility only. `EditorConfig`, `EditorState`, and
/// the `InputEvent` stream arrive in Phase 3.
///
/// Sessions are exclusive: a second [`begin`](Self::begin) while one is live
/// returns [`Error::SessionActive`]. Dropping the session without calling
/// [`end`](Self::end) hides the keyboard best-effort.
pub struct TextInputSession {
    view: GlobalRef,
    ended: bool,
}

impl TextInputSession {
    /// Attaches the hidden input view to the activity's content view, focuses
    /// it, and asks the IME to show the soft keyboard.
    ///
    /// Uses the `Context` registered with `ndk-context`, which must be an
    /// `Activity` (true under NativeActivity glue and most custom activities).
    /// Under `android-activity` — which registers the `Application` — this
    /// returns [`Error::NotAnActivity`]; use
    /// [`begin_with_activity`](Self::begin_with_activity) there.
    ///
    /// May be called from any thread; the work runs on the Android main thread
    /// (synchronously when the caller *is* the main thread, else posted+awaited).
    pub fn begin() -> Result<Self, Error> {
        let view = run_on_main(|env| {
            let context = android_handles()?.context_object();
            let is_activity = env
                .is_instance_of(&context, "android/app/Activity")
                .map_err(jni_err)?;
            if !is_activity {
                return Err(Error::NotAnActivity);
            }
            begin_on_main(env, &context)
        })?;
        Ok(Self { view, ended: false })
    }

    /// Like [`begin`](Self::begin), but with the `android.app.Activity`
    /// supplied by the caller as a raw JNI reference — e.g.
    /// `android_activity::AndroidApp::activity_as_ptr()`.
    ///
    /// # Safety
    ///
    /// `activity` must be a valid JNI reference (local or global) to an
    /// `android.app.Activity`, valid for the duration of this call. The crate
    /// takes its own global reference; the caller's reference is not retained.
    pub unsafe fn begin_with_activity(activity: *mut std::ffi::c_void) -> Result<Self, Error> {
        if activity.is_null() {
            return Err(Error::Jni("begin_with_activity: null activity".into()));
        }
        let handles = android_handles()?;
        let mut env = handles.vm.attach_current_thread().map_err(jni_err)?;
        // Snapshot to our own global ref while the caller's guarantee holds;
        // the ref then stays valid for the posted main-thread work.
        let activity = unsafe { JObject::from_raw(activity.cast()) };
        let is_activity = env
            .is_instance_of(&activity, "android/app/Activity")
            .map_err(jni_err)?;
        if !is_activity {
            return Err(Error::NotAnActivity);
        }
        let activity = env.new_global_ref(&activity).map_err(jni_err)?;
        drop(env);

        let view = run_on_main(move |env| begin_on_main(env, activity.as_obj()))?;
        Ok(Self { view, ended: false })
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
        let view = self.view.clone();
        let result = run_on_main(move |env| end_on_main(env, view.as_obj()));
        if let Err(e) = result {
            // Session teardown is best-effort by contract; degrade to a log.
            error!("ending text-input session failed: {e}");
        }
    }
}

impl Drop for TextInputSession {
    fn drop(&mut self) {
        self.end_inner();
    }
}

fn begin_on_main(env: &mut JNIEnv, activity: &JObject) -> Result<GlobalRef, Error> {
    let mut active = active_view();
    if active.is_some() {
        return Err(Error::SessionActive);
    }

    let shim = shim(env, activity)?;
    let view = {
        let class = class_of(&shim.view);
        let r = env.new_object(
            &class,
            "(Landroid/content/Context;)V",
            &[JValue::Object(activity)],
        );
        check(env, r)?
    };

    let content = content_view(env, activity)?;
    let params = {
        let r = env.new_object(
            "android/view/ViewGroup$LayoutParams",
            "(II)V",
            &[JValue::Int(1), JValue::Int(1)],
        );
        check(env, r)?
    };
    {
        let r = env.call_method(
            &content,
            "addView",
            "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V",
            &[JValue::Object(&view), JValue::Object(&params)],
        );
        check(env, r)?;
    }
    trace!("TextInputView attached to content view");

    request_focus(env, &view)?;
    show_soft_input(env, activity, &view, 1)?;

    let global = env.new_global_ref(&view).map_err(jni_err)?;
    *active = Some(global.clone());
    Ok(global)
}

fn end_on_main(env: &mut JNIEnv, view: &JObject) -> Result<(), Error> {
    // Clear the active slot first so a queued show-retry sees the session dead.
    {
        let mut active = active_view();
        let same = match active.as_ref() {
            Some(current) => env
                .is_same_object(current.as_obj(), view)
                .map_err(jni_err)?,
            None => false,
        };
        if same {
            *active = None;
        }
    }

    let activity = activity_of_view(env, view)?;

    let window_token = {
        let r = env.call_method(view, "getWindowToken", "()Landroid/os/IBinder;", &[]);
        check(env, r)?.l().map_err(jni_err)?
    };
    if window_token.is_null() {
        trace!("hideSoftInputFromWindow skipped: view has no window token");
    } else {
        let imm = input_method_manager(env, &activity)?;
        let hidden = {
            let r = env.call_method(
                &imm,
                "hideSoftInputFromWindow",
                "(Landroid/os/IBinder;I)Z",
                &[JValue::Object(&window_token), JValue::Int(0)],
            );
            check(env, r)?.z().map_err(jni_err)?
        };
        trace!("hideSoftInputFromWindow → {hidden}");
    }

    {
        let r = env.call_method(view, "clearFocus", "()V", &[]);
        check(env, r)?;
    }
    let content = content_view(env, &activity)?;
    {
        let r = env.call_method(
            &content,
            "removeView",
            "(Landroid/view/View;)V",
            &[JValue::Object(view)],
        );
        check(env, r)?;
    }
    trace!("TextInputView detached");
    Ok(())
}

/// The activity the view was constructed with: `view.getContext()`.
fn activity_of_view<'l>(env: &mut JNIEnv<'l>, view: &JObject) -> Result<JObject<'l>, Error> {
    let context = {
        let r = env.call_method(view, "getContext", "()Landroid/content/Context;", &[]);
        check(env, r)?.l().map_err(jni_err)?
    };
    if context.is_null() {
        return Err(Error::Jni("view has no context".into()));
    }
    Ok(context)
}

/// `activity.findViewById(android.R.id.content)`.
fn content_view<'l>(env: &mut JNIEnv<'l>, activity: &JObject) -> Result<JObject<'l>, Error> {
    let content = {
        let r = env.call_method(
            activity,
            "findViewById",
            "(I)Landroid/view/View;",
            &[JValue::Int(ANDROID_R_ID_CONTENT)],
        );
        check(env, r)?.l().map_err(jni_err)?
    };
    if content.is_null() {
        return Err(Error::Jni(
            "activity has no android.R.id.content view to attach to".into(),
        ));
    }
    Ok(content)
}

/// `activity.getSystemService("input_method")`.
fn input_method_manager<'l>(
    env: &mut JNIEnv<'l>,
    activity: &JObject,
) -> Result<JObject<'l>, Error> {
    let service_name = env.new_string("input_method").map_err(jni_err)?;
    let imm = {
        let r = env.call_method(
            activity,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[JValue::Object(&service_name)],
        );
        check(env, r)?.l().map_err(jni_err)?
    };
    if imm.is_null() {
        return Err(Error::Jni("InputMethodManager service unavailable".into()));
    }
    Ok(imm)
}

fn request_focus(env: &mut JNIEnv, view: &JObject) -> Result<(), Error> {
    let focused = {
        let r = env.call_method(view, "requestFocus", "()Z", &[]);
        check(env, r)?.z().map_err(jni_err)?
    };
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
    env: &mut JNIEnv,
    activity: &JObject,
    view: &JObject,
    attempt: u32,
) -> Result<(), Error> {
    let imm = input_method_manager(env, activity)?;
    let shown = {
        let r = env.call_method(
            &imm,
            "showSoftInput",
            "(Landroid/view/View;I)Z",
            &[JValue::Object(view), JValue::Int(0)],
        );
        check(env, r)?.z().map_err(jni_err)?
    };
    trace!("showSoftInput → {shown} (attempt {attempt}/{SHOW_RETRIES})");
    if shown {
        return Ok(());
    }
    if attempt >= SHOW_RETRIES {
        warn!("showSoftInput still false after {SHOW_RETRIES} attempts; giving up");
        return Ok(());
    }

    let view_ref = env.new_global_ref(view).map_err(jni_err)?;
    let retry: Task = Box::new(move |env| {
        // The session may have ended (or been replaced) while we were queued.
        let still_active = match active_view().as_ref() {
            Some(current) => env
                .is_same_object(current.as_obj(), view_ref.as_obj())
                .unwrap_or(false),
            None => false,
        };
        if !still_active {
            trace!("showSoftInput retry {attempt} dropped: session no longer active");
            return;
        }
        let result = (|| {
            let activity = activity_of_view(env, view_ref.as_obj())?;
            request_focus(env, view_ref.as_obj())?;
            show_soft_input(env, &activity, view_ref.as_obj(), attempt + 1)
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
pub(crate) extern "system" fn native_window_focus_changed(
    mut env: JNIEnv,
    _class: JClass,
    has_focus: jboolean,
) {
    let has_focus = has_focus != 0;
    trace!("window focus changed: has_focus={has_focus}");
    if !has_focus {
        return;
    }
    let Some(view) = active_view().clone() else {
        return;
    };
    let result = (|| {
        let activity = activity_of_view(&mut env, view.as_obj())?;
        request_focus(&mut env, view.as_obj())?;
        show_soft_input(&mut env, &activity, view.as_obj(), 1)
    })();
    if let Err(e) = result {
        error!("re-showing keyboard after focus regain failed: {e}");
    }
}
