//! Embedded-DEX loading and the Phase 1 JNI round-trip.
//!
//! The Java shim compiled by build.rs is embedded as bytes, loaded once per
//! process through `InMemoryDexClassLoader` (parented to the activity's class
//! loader), and its native methods are bound with `RegisterNatives`.

use std::sync::OnceLock;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::jlong;
use jni::{JNIEnv, JavaVM, NativeMethod};
use log::{error, trace};

use crate::Error;

/// Output of build.rs: `java/` compiled by javac and dexed by d8.
static DEX_BYTES: &[u8] = include_bytes!(env!("ANDROID_TEXT_INPUT_DEX"));

/// Binary name of the shim class, as `ClassLoader.loadClass` wants it.
const HELPER_CLASS_NAME: &str = "dev.androidtextinput.TextInputHelper";

/// Global ref to the loaded `TextInputHelper` class, natives already registered.
static HELPER_CLASS: OnceLock<GlobalRef> = OnceLock::new();

/// The JavaVM and activity context published by the app glue via `ndk-context`.
struct AndroidHandles {
    vm: JavaVM,
    /// Raw activity/context jobject; only ever used from an attached thread.
    context: *mut std::ffi::c_void,
}

fn android_handles() -> Result<AndroidHandles, Error> {
    // ndk-context panics when no glue has registered a context; contain that.
    let ctx = std::panic::catch_unwind(ndk_context::android_context)
        .map_err(|_| Error::NoAndroidContext)?;
    // SAFETY: ndk-context's contract is that `vm()` is a valid *JavaVM for the
    // lifetime of the process once set.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.map_err(jni_err)?;
    Ok(AndroidHandles { vm, context: ctx.context() })
}

fn jni_err(e: jni::errors::Error) -> Error {
    Error::Jni(e.to_string())
}

/// Converts a failed JNI call into [`Error`], capturing and clearing any pending
/// Java exception so later calls on this thread are legal.
fn check<T>(env: &mut JNIEnv, result: jni::errors::Result<T>) -> Result<T, Error> {
    match result {
        Ok(v) => Ok(v),
        Err(jni::errors::Error::JavaException) => {
            Err(Error::JavaException(describe_exception(env)))
        }
        Err(e) => Err(Error::Jni(e.to_string())),
    }
}

fn describe_exception(env: &mut JNIEnv) -> String {
    let Ok(throwable) = env.exception_occurred() else {
        return "unknown (exception_occurred failed)".into();
    };
    if env.exception_clear().is_err() {
        return "unknown (exception_clear failed)".into();
    }
    let described: Option<String> = (|| {
        let s = env
            .call_method(&throwable, "toString", "()Ljava/lang/String;", &[])
            .ok()?
            .l()
            .ok()?;
        let s = JString::from(s);
        let s = env.get_string(&s).ok()?;
        Some(s.into())
    })();
    described.unwrap_or_else(|| "unknown (toString failed)".into())
}

/// Returns the shim class, loading the embedded DEX and registering natives on
/// first use. Idempotent and safe to race: `RegisterNatives` re-registration is
/// harmless, and `OnceLock` keeps a single winner.
fn helper_class(env: &mut JNIEnv, context: &JObject) -> Result<&'static GlobalRef, Error> {
    if let Some(class) = HELPER_CLASS.get() {
        return Ok(class);
    }
    let class = load_helper_class(env, context)?;

    let natives = [NativeMethod {
        name: "nativeEcho".into(),
        sig: "(JLjava/lang/String;)J".into(),
        fn_ptr: native_echo as *mut std::ffi::c_void,
    }];
    let registered = env.register_native_methods(&class, &natives);
    check(env, registered)?;
    trace!("registered {} native method(s) on {HELPER_CLASS_NAME}", natives.len());

    let global = env.new_global_ref(&class).map_err(jni_err)?;
    let _ = HELPER_CLASS.set(global);
    Ok(HELPER_CLASS.get().expect("just set"))
}

/// `InMemoryDexClassLoader(ByteBuffer.wrap(dex), activityClassLoader).loadClass(...)`.
///
/// Parenting to the activity's class loader keeps the shim in the same loader
/// hierarchy as the app, which is what lets it see framework classes and lets
/// `findClass` during native callbacks resolve it later if ever needed.
fn load_helper_class<'l>(
    env: &mut JNIEnv<'l>,
    context: &JObject,
) -> Result<JClass<'l>, Error> {
    trace!("loading embedded DEX ({} bytes)", DEX_BYTES.len());

    // Copy the DEX into a Java heap buffer. A direct ByteBuffer over the static
    // bytes would avoid the copy but requires aliasing a &'static as *mut; the
    // shim is a few KB, so the copy is the sound and cheap choice.
    let dex_array = {
        let r = env.byte_array_from_slice(DEX_BYTES);
        check(env, r)?
    };
    let dex_buffer = {
        let r = env.call_static_method(
            "java/nio/ByteBuffer",
            "wrap",
            "([B)Ljava/nio/ByteBuffer;",
            &[JValue::Object(&dex_array)],
        );
        check(env, r)?.l().map_err(jni_err)?
    };

    let parent_loader = {
        let r = env.call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[]);
        check(env, r)?.l().map_err(jni_err)?
    };

    let dex_loader = {
        let r = env.new_object(
            "dalvik/system/InMemoryDexClassLoader",
            "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
            &[JValue::Object(&dex_buffer), JValue::Object(&parent_loader)],
        );
        check(env, r)?
    };

    let class_name = env.new_string(HELPER_CLASS_NAME).map_err(jni_err)?;
    let class = {
        let r = env.call_method(
            &dex_loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&class_name)],
        );
        check(env, r)?.l().map_err(jni_err)?
    };
    trace!("loaded {HELPER_CLASS_NAME}");
    Ok(JClass::from(class))
}

/// Bound to `TextInputHelper.nativeEcho`. Must never panic or leave an exception
/// pending; failures degrade to a logged error and a sentinel value.
extern "system" fn native_echo(
    mut env: JNIEnv,
    _class: JClass,
    value: jlong,
    note: JString,
) -> jlong {
    let note: String = match env.get_string(&note) {
        Ok(s) => s.into(),
        Err(e) => {
            error!("nativeEcho: could not read note string: {e}");
            String::new()
        }
    };
    trace!("nativeEcho(value={value}, note={note:?}) → {}", value + 1);
    value + 1
}

/// Proves the packaging pipeline end to end on the current device: loads the
/// embedded DEX (first call only), registers natives, and bounces a value
/// Rust → Java → Rust → Java → Rust.
///
/// Returns the round-trip evidence string on success. Cheap after the first
/// call; usable as a runtime diagnostic that the DEX/JNI plumbing works.
pub fn self_test() -> Result<String, Error> {
    let handles = android_handles()?;
    let mut env = handles.vm.attach_current_thread().map_err(jni_err)?;

    // SAFETY: ndk-context's contract is that `context()` is a valid global-ref
    // jobject for the activity/context, live for the process. We wrap it without
    // taking ownership and never delete it.
    let context = unsafe { JObject::from_raw(handles.context.cast()) };

    let class = helper_class(&mut env, &context)?;
    // Non-owning view of the class global ref for this call.
    // SAFETY: the GlobalRef in HELPER_CLASS keeps the class alive; JClass/JObject
    // wrappers do not delete references on drop.
    let class_local: JClass = unsafe { JClass::from_raw(class.as_obj().as_raw()) };

    let note = env.new_string("rust").map_err(jni_err)?;
    let result = {
        let r = env.call_static_method(
            &class_local,
            "roundTrip",
            "(JLjava/lang/String;)Ljava/lang/String;",
            &[JValue::Long(41), JValue::Object(&note)],
        );
        check(&mut env, r)?.l().map_err(jni_err)?
    };
    let result = JString::from(result);
    let result: String = env.get_string(&result).map_err(jni_err)?.into();

    let expected = "rust:java:42";
    if result != expected {
        return Err(Error::Jni(format!(
            "round-trip returned {result:?}, expected {expected:?}"
        )));
    }
    trace!("self_test passed: {result}");
    Ok(result)
}
