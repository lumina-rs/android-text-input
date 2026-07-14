//! Main-thread dispatch: run Rust closures on the Android main looper.
//!
//! UI-thread discipline (see CLAUDE.md): view attachment, focus, and IMM calls
//! must run on the main thread, but `begin`/`end` may be called from any thread.
//! Rather than putting the main-thread work in Java, `TextInputHelper.postTask`
//! posts an opaque token to the main `Handler` and calls back into
//! [`native_run_task`], which reclaims and runs the boxed Rust closure — so the
//! logic stays in Rust and Java stays marshaling-only.

use std::sync::mpsc;

use jni::objects::{JClass, JValue};
use jni::sys::jlong;
use jni::JNIEnv;
use log::{error, trace};

use crate::Error;

use super::dex::{android_handles, check, class_of, jni_err, shim};

/// A closure posted to the main thread. Receives an env attached to the main
/// thread; must not panic (the callback path aborts on unwind).
pub(crate) type Task = Box<dyn FnOnce(&mut JNIEnv) + Send + 'static>;

/// Bound to `TextInputHelper.nativeRunTask`. Reclaims the boxed closure exactly
/// once and runs it on the main thread.
pub(crate) extern "system" fn native_run_task(mut env: JNIEnv, _class: JClass, token: jlong) {
    if token == 0 {
        error!("nativeRunTask: null token");
        return;
    }
    // SAFETY: the token is a Box<Task> pointer minted by `post_task` and posted
    // exactly once; the Handler runs each posted Runnable exactly once.
    #[allow(unsafe_code)]
    let task = unsafe { Box::from_raw(token as *mut Task) };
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
    let token = Box::into_raw(Box::new(task)) as jlong;
    let posted = {
        let helper = class_of(&helper);
        let r = env.call_static_method(
            &helper,
            "postTask",
            "(JJ)V",
            &[JValue::Long(token), JValue::Long(delay_millis)],
        );
        check(env, r)
    };
    if let Err(e) = posted {
        // The Runnable was never queued; reclaim the box instead of leaking it.
        // SAFETY: on error the token never crossed into Java, so this is the
        // unique owner.
        #[allow(unsafe_code)]
        drop(unsafe { Box::from_raw(token as *mut Task) });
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
