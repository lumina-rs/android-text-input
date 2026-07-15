//! Main-thread dispatch: run Rust closures on the Android main looper.
//!
//! UI-thread discipline (see CLAUDE.md): view attachment, focus, and IMM calls
//! must run on the main thread, but `begin`/`end`/`set_state` may be called
//! from any thread. Rather than putting the main-thread work in Java,
//! `TextInputHelper.postTask` posts an opaque token to the main `Handler` and
//! calls back into [`native_run_task`] — so the logic stays in Rust and Java
//! stays marshaling-only.
//!
//! Tokens are registry IDs, not pointers: the closure lives in a
//! `Mutex<HashMap>` until its callback claims it with a remove. A duplicate or
//! stale callback is a logged lookup miss instead of undefined behavior, which
//! keeps this module free of `unsafe`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use jni::objects::JClass;
use jni::sys::jlong;
use jni::JNIEnv;
use log::{error, trace};

use crate::Error;

use super::dex::{android_handles, check, class_of, jni_err, shim};

/// A closure posted to the main thread. Receives an env attached to the main
/// thread; must not panic (the callback path aborts on unwind).
pub(crate) type Task = Box<dyn FnOnce(&mut JNIEnv) + Send + 'static>;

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
pub(crate) extern "system" fn native_run_task(mut env: JNIEnv, _class: JClass, token: jlong) {
    let Some(task) = take_task(token) else {
        error!("nativeRunTask: no task registered for token {token} (duplicate or stale callback)");
        return;
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        task(&mut env);
    }));
    if result.is_err() {
        // Never unwind into the JVM: log and degrade (code standards, CLAUDE.md).
        error!("main-thread task panicked; state may be inconsistent");
    }
}

/// Posts `task` to the main looper after `delay_millis`.
pub(crate) fn post_task(env: &mut JNIEnv, task: Task, delay_millis: i64) -> Result<(), Error> {
    // The ndk-context Context (Application or Activity, either is fine for
    // class loading) is all the shim lookup needs.
    let context = android_handles()?.context_object();
    let helper = shim(env, &context)?.helper.clone();

    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    pending_tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token, task);

    let posted = {
        let r = env.call_static_method(
            class_of(&helper),
            "postTask",
            "(JJ)V",
            &[token.into(), delay_millis.into()],
        );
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
fn is_main_thread(env: &mut JNIEnv) -> Result<bool, Error> {
    let main_looper = {
        let r = env.call_static_method(
            "android/os/Looper",
            "getMainLooper",
            "()Landroid/os/Looper;",
            &[],
        );
        check(env, r)?.l().map_err(jni_err)?
    };
    let r = env.call_method(&main_looper, "isCurrentThread", "()Z", &[]);
    check(env, r)?.z().map_err(jni_err)
}

/// Runs `f` on the Android main thread and returns its result.
///
/// If the caller is already on the main thread, `f` runs synchronously (posting
/// and blocking would deadlock). Otherwise it is posted to the main looper and
/// the calling thread blocks until it completes.
pub(crate) fn run_on_main<T, F>(f: F) -> Result<T, Error>
where
    F: FnOnce(&mut JNIEnv) -> Result<T, Error> + Send + 'static,
    T: Send + 'static,
{
    let handles = android_handles()?;
    let mut env = handles.vm.attach_current_thread().map_err(jni_err)?;

    if is_main_thread(&mut env)? {
        return f(&mut env);
    }

    trace!("posting task to main thread and waiting");
    let (tx, rx) = mpsc::channel();
    let task: Task = Box::new(move |env| {
        // A dropped receiver just means the caller gave up; nothing to do.
        let _ = tx.send(f(env));
    });
    post_task(&mut env, task, 0)?;
    rx.recv()
        .map_err(|_| Error::Jni("main-thread task was dropped without running".into()))?
}
