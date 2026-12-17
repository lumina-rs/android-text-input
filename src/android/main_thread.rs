//! Main-thread dispatch: run Rust closures on the Android main looper.
//!
//! UI-thread discipline (see AGENTS.md): view attachment, focus, and IMM calls
//! must run on the main thread, but `begin`/`end`/`set_state` may be called
//! from any thread. Rather than putting the main-thread work in Java,
//! `TextInputHelper.postTask` posts an opaque token to the main `Handler` and
//! calls back into [`native_run_task`] — so the logic stays in Rust and Java
//! stays marshaling-only.
//!
//! Tokens are registry IDs, not pointers: the closure lives in a
//! `Mutex<HashMap>` until its callback claims it with a remove. A duplicate or
//! stale callback is a logged lookup miss instead of undefined behavior.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};

use jni::objects::JClass;
use jni::sys::jlong;
use jni::{Env, jni_sig, jni_str};
use log::{error, trace};

use crate::Error;

use super::dex::{JniEnvExt, TextInputHelper, check, ensure_shim_loaded, java_vm};

/// A closure posted to the main thread. Receives an env attached to the main
/// thread. A panic is caught at the native-method boundary and logged.
pub(crate) type Task = Box<dyn for<'l> FnOnce(&mut Env<'l>) + Send + 'static>;

/// Tasks awaiting their main-thread callback, keyed by the token passed
/// through Java.
static PENDING_TASKS: OnceLock<Mutex<HashMap<i64, Task>>> = OnceLock::new();
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

fn pending_tasks() -> &'static Mutex<HashMap<i64, Task>> {
    PENDING_TASKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn take_task(token: i64) -> Option<Task> {
    pending_tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token)
}

/// Bound to `TextInputHelper.nativeRunTask`. Claims the closure registered
/// under `token` and runs it on the main thread.
pub(crate) fn native_run_task<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    token: jlong,
) -> Result<(), Error> {
    match take_task(token) {
        Some(task) => task(env),
        None => {
            error!(
                "nativeRunTask: no task registered for token {token} (duplicate or stale callback)"
            )
        }
    }
    Ok(())
}

/// Posts `task` to the main looper after `delay_millis`.
pub(crate) fn post_task(env: &mut Env, task: Task, delay_millis: i64) -> Result<(), Error> {
    ensure_shim_loaded()?;

    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    pending_tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token, task);

    let posted = {
        let r = TextInputHelper::post_task(env, token, delay_millis);
        check(env, r)
    };
    if let Err(e) = posted {
        // The Runnable was never queued; the callback will never claim it.
        let _ = take_task(token);
        return Err(e);
    }
    Ok(())
}

/// `Looper.getMainLooper().isCurrentThread()`.
fn is_main_thread(env: &mut Env) -> Result<bool, Error> {
    let main_looper = env
        .call_static_method_checked(
            jni_str!("android/os/Looper"),
            jni_str!("getMainLooper"),
            jni_sig!("()Landroid/os/Looper;"),
            &[],
        )?
        .l()?;
    Ok(env
        .call_method_checked(
            &main_looper,
            jni_str!("isCurrentThread"),
            jni_sig!("()Z"),
            &[],
        )?
        .z()?)
}

/// Where [`run_on_main`]'s closure ended up.
enum Dispatch<T> {
    /// The caller was the main thread; this is the closure's result.
    Inline(Result<T, Error>),
    /// Posted to the main looper; the result arrives here.
    Posted(mpsc::Receiver<Result<T, Error>>),
}

/// Runs `f` on the Android main thread and returns its result.
///
/// If the caller is already on the main thread, `f` runs synchronously (posting
/// and blocking would deadlock). Otherwise it is posted to the main looper and
/// the calling thread blocks until it completes.
pub(crate) fn run_on_main<T, F>(f: F) -> Result<T, Error>
where
    F: for<'l> FnOnce(&mut Env<'l>) -> Result<T, Error> + Send + 'static,
    T: Send + 'static,
{
    let dispatch = java_vm()?.attach_current_thread(|env| -> Result<_, Error> {
        if is_main_thread(env)? {
            return Ok(Dispatch::Inline(f(env)));
        }
        trace!("posting task to main thread and waiting");
        let (tx, rx) = mpsc::channel();
        let task: Task = Box::new(move |env| {
            // A dropped receiver just means the caller gave up; nothing to do.
            let _ = tx.send(f(env));
        });
        post_task(env, task, 0)?;
        Ok(Dispatch::Posted(rx))
    })?;
    match dispatch {
        Dispatch::Inline(result) => result,
        Dispatch::Posted(rx) => rx
            .recv()
            .map_err(|_| Error::Jni("main-thread task was dropped without running".into()))?,
    }
}
