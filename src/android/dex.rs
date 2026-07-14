//! Embedded-DEX loading, native-method registration, and the JNI plumbing shared
//! by the rest of the bridge.
//!
//! The Java shim compiled by build.rs is embedded as bytes, loaded once per
//! process through `InMemoryDexClassLoader` (parented to the activity's class
//! loader), and every `native` method on the shim classes is bound here with
//! `RegisterNatives`.

use std::sync::OnceLock;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::jlong;
use jni::{JNIEnv, JavaVM, NativeMethod};
use log::{error, trace};

use crate::Error;

/// Output of build.rs: `java/` compiled by javac and dexed by d8.
static DEX_BYTES: &[u8] = include_bytes!(env!("ANDROID_TEXT_INPUT_DEX"));

/// Binary names, as `ClassLoader.loadClass` wants them.
const HELPER_CLASS_NAME: &str = "dev.androidtextinput.TextInputHelper";
const VIEW_CLASS_NAME: &str = "dev.androidtextinput.TextInputView";

/// Global refs to the loaded shim classes, natives already registered.
pub(crate) struct Shim {
    pub helper: GlobalRef,
    pub view: GlobalRef,
}

static SHIM: OnceLock<Shim> = OnceLock::new();

/// The JavaVM and activity context published by the app glue via `ndk-context`.
pub(crate) struct AndroidHandles {
    pub vm: JavaVM,
    /// Raw activity/context jobject; only ever used from an attached thread.
    context: *mut std::ffi::c_void,
}

impl AndroidHandles {
    /// Non-owning wrapper for the registered Context jobject. Depending on the
    /// glue this is an `Activity` (NativeActivity, custom glue) or the
    /// `Application` (android-activity); callers that need an `Activity`
    /// specifically must check with `is_instance_of`.
    ///
    /// SAFETY (upheld internally): ndk-context's contract is that `context()` is
    /// a valid global-ref jobject live for the process; we never delete it.
    pub fn context_object(&self) -> JObject<'static> {
        #[allow(unsafe_code)]
        unsafe {
            JObject::from_raw(self.context.cast())
        }
    }
}

pub(crate) fn android_handles() -> Result<AndroidHandles, Error> {
    // ndk-context panics when no glue has registered a context; contain that.
    let ctx = std::panic::catch_unwind(ndk_context::android_context)
        .map_err(|_| Error::NoAndroidContext)?;
    // SAFETY: ndk-context's contract is that `vm()` is a valid *JavaVM for the
    // lifetime of the process once set.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.map_err(jni_err)?;
    Ok(AndroidHandles { vm, context: ctx.context() })
}

pub(crate) fn jni_err(e: jni::errors::Error) -> Error {
    Error::Jni(e.to_string())
}

/// Converts a failed JNI call into [`Error`], capturing and clearing any pending
/// Java exception so later calls on this thread are legal.
pub(crate) fn check<T>(env: &mut JNIEnv, result: jni::errors::Result<T>) -> Result<T, Error> {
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

/// Non-owning `JClass` view of a class held in a `GlobalRef`, for call sites.
pub(crate) fn class_of(global: &GlobalRef) -> JClass<'_> {
    // SAFETY: the GlobalRef keeps the class alive for the wrapper's lifetime;
    // JClass does not delete the reference on drop.
    #[allow(unsafe_code)]
    unsafe {
        JClass::from_raw(global.as_obj().as_raw())
    }
}

/// Returns the shim classes, loading the embedded DEX and registering natives on
/// first use. Idempotent and safe to race: `RegisterNatives` re-registration is
/// harmless, and `OnceLock` keeps a single winner.
pub(crate) fn shim(env: &mut JNIEnv, context: &JObject) -> Result<&'static Shim, Error> {
    if let Some(shim) = SHIM.get() {
        return Ok(shim);
    }

    let loader = dex_class_loader(env, context)?;
    let helper = load_class(env, &loader, HELPER_CLASS_NAME)?;
    let view = load_class(env, &loader, VIEW_CLASS_NAME)?;

    let helper_natives = [
        NativeMethod {
            name: "nativeEcho".into(),
            sig: "(JLjava/lang/String;)J".into(),
            fn_ptr: native_echo as *mut std::ffi::c_void,
        },
        NativeMethod {
            name: "nativeRunTask".into(),
            sig: "(J)V".into(),
            fn_ptr: super::main_thread::native_run_task as *mut std::ffi::c_void,
        },
    ];
    let view_natives = [NativeMethod {
        name: "nativeWindowFocusChanged".into(),
        sig: "(Z)V".into(),
        fn_ptr: super::session::native_window_focus_changed as *mut std::ffi::c_void,
    }];
    let r = env.register_native_methods(&helper, &helper_natives);
    check(env, r)?;
    let r = env.register_native_methods(&view, &view_natives);
    check(env, r)?;
    trace!(
        "registered natives: {} on {HELPER_CLASS_NAME}, {} on {VIEW_CLASS_NAME}",
        helper_natives.len(),
        view_natives.len()
    );

    let shim = Shim {
        helper: env.new_global_ref(&helper).map_err(jni_err)?,
        view: env.new_global_ref(&view).map_err(jni_err)?,
    };
    let _ = SHIM.set(shim);
    Ok(SHIM.get().expect("just set"))
}

/// `new InMemoryDexClassLoader(ByteBuffer.wrap(dex), activityClassLoader)`.
///
/// Parenting to the activity's class loader keeps the shim in the same loader
/// hierarchy as the app, so it resolves framework classes normally.
fn dex_class_loader<'l>(env: &mut JNIEnv<'l>, context: &JObject) -> Result<JObject<'l>, Error> {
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

    let r = env.new_object(
        "dalvik/system/InMemoryDexClassLoader",
        "(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
        &[JValue::Object(&dex_buffer), JValue::Object(&parent_loader)],
    );
    check(env, r)
}

fn load_class<'l>(
    env: &mut JNIEnv<'l>,
    loader: &JObject,
    name: &str,
) -> Result<JClass<'l>, Error> {
    let class_name = env.new_string(name).map_err(jni_err)?;
    let class = {
        let r = env.call_method(
            loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&class_name)],
        );
        check(env, r)?.l().map_err(jni_err)?
    };
    trace!("loaded {name}");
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
    let context = handles.context_object();

    let shim = shim(&mut env, &context)?;
    let helper = class_of(&shim.helper);

    let note = env.new_string("rust").map_err(jni_err)?;
    let result = {
        let r = env.call_static_method(
            &helper,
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
