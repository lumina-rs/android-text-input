//! Embedded-DEX loading, the bindings for the shim classes, and the JNI
//! plumbing shared by the rest of the bridge.
//!
//! The Java shim compiled by build.rs is embedded as bytes and loaded once per
//! process through `InMemoryDexClassLoader` (parented to the activity's class
//! loader). `bind_java_type!` declares each shim class's `native` methods with
//! their Java signatures; looking a binding up through that loader registers
//! them, type-checked against the Rust implementations at compile time.

use std::sync::OnceLock;

use android_activity::AndroidApp;
use jni::descriptors::Desc;
use jni::objects::{JByteArray, JClass, JClassLoader, JObject, JString, JValue, JValueOwned};
use jni::refs::{Global, LoaderContext};
use jni::signature::{FieldSignature, MethodSignature};
use jni::strings::JNIStr;
use jni::sys::jlong;
use jni::{Env, JavaVM, jni_sig, jni_str};
use log::trace;

use crate::Error;

/// Output of build.rs: `java/` compiled by javac and dexed by d8.
static DEX_BYTES: &[u8] = include_bytes!(env!("ANDROID_TEXT_INPUT_DEX"));

// `jni 0.22`'s `bind_java_type!` expands to `AtomicBool::fetch_update`,
// deprecated in Rust 1.100 in favor of `try_update`. Wrap the generated
// bindings in a private module with `#[allow(deprecated)]` until `jni`
// updates upstream so downstream Android CI stays warning-free under
// `-D warnings`.
#[allow(deprecated)]
mod bindings {
    use jni::bind_java_type;
    use jni::errors::LogErrorAndDefault;

    bind_java_type! {
        pub(crate) EditorInfo => android.view.inputmethod.EditorInfo,
    }

    bind_java_type! {
        pub(crate) TextInputHelper => dev.androidtextinput.TextInputHelper,
        native_methods_export = false,
        native_methods_error_policy = LogErrorAndDefault,
        methods {
            static fn post_task(token: jlong, delay_millis: jlong),
            static fn round_trip(value: jlong, note: JString) -> JString,
        },
        native_methods {
            static fn native_run_task {
                sig = (token: jlong),
                fn = super::super::main_thread::native_run_task,
            },
            static fn native_echo {
                sig = (value: jlong, note: JString) -> jlong,
                fn = super::native_echo,
            },
        },
    }

    bind_java_type! {
        pub(crate) TextInputView => dev.androidtextinput.TextInputView,
        type_map = { EditorInfo => android.view.inputmethod.EditorInfo },
        native_methods_export = false,
        native_methods_error_policy = LogErrorAndDefault,
        native_methods {
            static fn native_window_focus_changed {
                sig = (has_window_focus: bool),
                fn = super::super::session::native_window_focus_changed,
            },
            static fn native_on_create_input_connection {
                sig = (out_attrs: EditorInfo),
                fn = super::super::input_connection::native_on_create_input_connection,
            },
        },
    }

    bind_java_type! {
        pub(crate) TextInputConnection => dev.androidtextinput.TextInputConnection,
        native_methods_export = false,
        native_methods_error_policy = LogErrorAndDefault,
        native_methods {
            static fn native_text_before_cursor {
                sig = (n: jint) -> JString,
                fn = super::super::input_connection::native_text_before_cursor,
            },
            static fn native_text_after_cursor {
                sig = (n: jint) -> JString,
                fn = super::super::input_connection::native_text_after_cursor,
            },
            static fn native_selected_text {
                sig = () -> JString,
                fn = super::super::input_connection::native_selected_text,
            },
            static fn native_surrounding_text {
                sig = (before_length: jint, after_length: jint) -> JObject,
                fn = super::super::input_connection::native_surrounding_text,
            },
            static fn native_cursor_caps_mode {
                sig = (req_modes: jint) -> jint,
                fn = super::super::input_connection::native_cursor_caps_mode,
            },
            static fn native_commit_text {
                sig = (text: JString, new_cursor_position: jint) -> bool,
                fn = super::super::input_connection::native_commit_text,
            },
            static fn native_set_composing_text {
                sig = (text: JString, new_cursor_position: jint) -> bool,
                fn = super::super::input_connection::native_set_composing_text,
            },
            static fn native_set_composing_region {
                sig = (start: jint, end: jint) -> bool,
                fn = super::super::input_connection::native_set_composing_region,
            },
            static fn native_finish_composing_text {
                sig = () -> bool,
                fn = super::super::input_connection::native_finish_composing_text,
            },
            static fn native_delete_surrounding_text {
                sig = (before_length: jint, after_length: jint) -> bool,
                fn = super::super::input_connection::native_delete_surrounding_text,
            },
            static fn native_delete_surrounding_text_in_code_points {
                sig = (before_length: jint, after_length: jint) -> bool,
                fn = super::super::input_connection::native_delete_surrounding_text_in_code_points,
            },
            static fn native_set_selection {
                sig = (start: jint, end: jint) -> bool,
                fn = super::super::input_connection::native_set_selection,
            },
            static fn native_perform_editor_action {
                sig = (action_code: jint) -> bool,
                fn = super::super::input_connection::native_perform_editor_action,
            },
            static fn native_send_key_event {
                sig = (key_code: jint, action: jint) -> bool,
                fn = super::super::input_connection::native_send_key_event,
            },
            static fn native_begin_batch_edit {
                sig = () -> bool,
                fn = super::super::input_connection::native_begin_batch_edit,
            },
            static fn native_end_batch_edit {
                sig = () -> bool,
                fn = super::super::input_connection::native_end_batch_edit,
            },
            static fn native_get_extracted_text {
                sig = (token: jint, flags: jint) -> JObject,
                fn = super::super::input_connection::native_get_extracted_text,
            },
            static fn native_request_cursor_updates {
                sig = (cursor_update_mode: jint) -> bool,
                fn = super::super::input_connection::native_request_cursor_updates,
            },
            static fn native_unhandled {
                sig = (method: JString),
                fn = super::super::input_connection::native_unhandled,
            },
        },
    }
}

pub(crate) use bindings::{EditorInfo, TextInputHelper, TextInputView};
use bindings::{TextInputConnectionAPI, TextInputHelperAPI, TextInputViewAPI};

/// Set once the shim classes are loaded and their natives registered; the
/// bindings cache the classes, so later lookups need no loader.
static SHIM_LOADED: OnceLock<()> = OnceLock::new();

/// The process's `JavaVM`. android-activity initializes the singleton before
/// `android_main`, so holding an `AndroidApp` guarantees it is set.
pub(crate) fn java_vm() -> Result<JavaVM, Error> {
    Ok(JavaVM::singleton()?)
}

/// A global reference of our own to `app`'s `Activity`.
pub(crate) fn activity_of(env: &Env, app: &AndroidApp) -> Result<Global<JObject<'static>>, Error> {
    let raw = app.activity_as_ptr() as jni::sys::jobject;
    if raw.is_null() {
        return Err(Error::Jni("AndroidApp activity pointer is null".into()));
    }
    // SAFETY: android-activity documents `activity_as_ptr` as a JNI global
    // reference it owns and keeps valid while the `AndroidApp` lives. `app` is
    // borrowed for this whole call, and the `Cast` is dropped before it
    // returns, after `new_global_ref` has taken our own reference.
    #[allow(unsafe_code)]
    let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw) }?;
    Ok(env.new_global_ref(&*activity)?)
}

/// Converts a failed JNI call into [`Error`], capturing and clearing any pending
/// Java exception so later calls on this thread are legal.
pub(crate) fn check<T>(env: &mut Env, result: jni::errors::Result<T>) -> Result<T, Error> {
    match result {
        Ok(v) => Ok(v),
        Err(jni::errors::Error::JavaException) => {
            Err(Error::JavaException(describe_exception(env)))
        }
        Err(e) => Err(e.into()),
    }
}

fn describe_exception(env: &mut Env) -> String {
    let Some(throwable) = env.exception_occurred() else {
        return "unknown (no pending exception)".into();
    };
    env.exception_clear();
    let described: Option<String> = (|| {
        let s = env
            .call_method(
                &throwable,
                jni_str!("toString"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )
            .ok()?
            .l()
            .ok()?;
        let s = env.cast_local::<JString>(s).ok()?;
        s.try_to_string(env).ok()
    })();
    described.unwrap_or_else(|| "unknown (toString failed)".into())
}

/// Checked JNI call wrappers on [`Env`] that route every result through
/// [`check`], capturing and clearing any pending Java exception.
pub(crate) trait JniEnvExt<'local> {
    fn call_method_checked<'other_local, 'sig, 'sig_args, O, N, S>(
        &mut self,
        obj: O,
        name: N,
        sig: S,
        args: &[JValue],
    ) -> Result<JValueOwned<'local>, Error>
    where
        O: AsRef<JObject<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>;

    fn call_static_method_checked<'other_local, 'sig, 'sig_args, C, N, S>(
        &mut self,
        class: C,
        name: N,
        sig: S,
        args: &[JValue],
    ) -> Result<JValueOwned<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>;

    fn new_object_checked<'other_local, 'sig, 'sig_args, C, S>(
        &mut self,
        class: C,
        ctor_sig: S,
        ctor_args: &[JValue],
    ) -> Result<JObject<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>;

    fn set_field_checked<'other_local, 'sig, O, N, S>(
        &mut self,
        obj: O,
        name: N,
        sig: S,
        value: JValue,
    ) -> Result<(), Error>
    where
        O: AsRef<JObject<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<FieldSignature<'sig>>;

    fn get_static_field_checked<'other_local, 'sig, C, N, S>(
        &mut self,
        class: C,
        name: N,
        sig: S,
    ) -> Result<JValueOwned<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<FieldSignature<'sig>>;

    fn byte_array_from_slice_checked(&mut self, buf: &[u8]) -> Result<JByteArray<'local>, Error>;
}

impl<'local> JniEnvExt<'local> for Env<'local> {
    fn call_method_checked<'other_local, 'sig, 'sig_args, O, N, S>(
        &mut self,
        obj: O,
        name: N,
        sig: S,
        args: &[JValue],
    ) -> Result<JValueOwned<'local>, Error>
    where
        O: AsRef<JObject<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>,
    {
        let r = self.call_method(obj, name, sig, args);
        check(self, r)
    }

    fn call_static_method_checked<'other_local, 'sig, 'sig_args, C, N, S>(
        &mut self,
        class: C,
        name: N,
        sig: S,
        args: &[JValue],
    ) -> Result<JValueOwned<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>,
    {
        let r = self.call_static_method(class, name, sig, args);
        check(self, r)
    }

    fn new_object_checked<'other_local, 'sig, 'sig_args, C, S>(
        &mut self,
        class: C,
        ctor_sig: S,
        ctor_args: &[JValue],
    ) -> Result<JObject<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        S: AsRef<MethodSignature<'sig, 'sig_args>>,
    {
        let r = self.new_object(class, ctor_sig, ctor_args);
        check(self, r)
    }

    fn set_field_checked<'other_local, 'sig, O, N, S>(
        &mut self,
        obj: O,
        name: N,
        sig: S,
        value: JValue,
    ) -> Result<(), Error>
    where
        O: AsRef<JObject<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<FieldSignature<'sig>>,
    {
        let r = self.set_field(obj, name, sig, value);
        check(self, r)
    }

    fn get_static_field_checked<'other_local, 'sig, C, N, S>(
        &mut self,
        class: C,
        name: N,
        sig: S,
    ) -> Result<JValueOwned<'local>, Error>
    where
        C: Desc<'local, JClass<'other_local>>,
        N: AsRef<JNIStr>,
        S: AsRef<FieldSignature<'sig>>,
    {
        let r = self.get_static_field(class, name, sig);
        check(self, r)
    }

    fn byte_array_from_slice_checked(&mut self, buf: &[u8]) -> Result<JByteArray<'local>, Error> {
        let r = self.byte_array_from_slice(buf);
        check(self, r)
    }
}

/// Loads the embedded DEX through `context`'s class loader and registers the
/// shim's natives, once per process. Idempotent and safe to race: the bindings
/// keep a single winner.
pub(crate) fn load_shim(env: &mut Env, context: &JObject) -> Result<(), Error> {
    if SHIM_LOADED.get().is_some() {
        return Ok(());
    }
    let loader = dex_class_loader(env, context)?;
    let loader = LoaderContext::Loader(&loader);
    TextInputHelperAPI::get(env, &loader)?;
    TextInputViewAPI::get(env, &loader)?;
    TextInputConnectionAPI::get(env, &loader)?;
    trace!("shim classes loaded, natives registered");
    let _ = SHIM_LOADED.set(());
    Ok(())
}

/// Fails unless [`load_shim`] has run; every entry point loads it first.
pub(crate) fn ensure_shim_loaded() -> Result<(), Error> {
    match SHIM_LOADED.get() {
        Some(()) => Ok(()),
        None => Err(Error::Jni("shim classes used before load_shim".into())),
    }
}

/// `new InMemoryDexClassLoader(ByteBuffer.wrap(dex), contextClassLoader)`.
///
/// Parenting to the activity's class loader keeps the shim in the same loader
/// hierarchy as the app, so it resolves framework classes normally.
fn dex_class_loader<'l>(env: &mut Env<'l>, context: &JObject) -> Result<JClassLoader<'l>, Error> {
    trace!("loading embedded DEX ({} bytes)", DEX_BYTES.len());

    // Copy the DEX into a Java heap buffer. A direct ByteBuffer over the static
    // bytes would avoid the copy but requires aliasing a &'static as *mut; the
    // shim is a few KB, so the copy is the sound and cheap choice.
    let dex_array = env.byte_array_from_slice_checked(DEX_BYTES)?;
    let dex_buffer = env
        .call_static_method_checked(
            jni_str!("java/nio/ByteBuffer"),
            jni_str!("wrap"),
            jni_sig!("([B)Ljava/nio/ByteBuffer;"),
            &[JValue::Object(&dex_array)],
        )?
        .l()?;

    let parent_loader = env
        .call_method_checked(
            context,
            jni_str!("getClassLoader"),
            jni_sig!("()Ljava/lang/ClassLoader;"),
            &[],
        )?
        .l()?;

    let loader = env.new_object_checked(
        jni_str!("dalvik/system/InMemoryDexClassLoader"),
        jni_sig!("(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V"),
        &[JValue::Object(&dex_buffer), JValue::Object(&parent_loader)],
    )?;
    Ok(env.cast_local::<JClassLoader>(loader)?)
}

/// Bound to `TextInputHelper.nativeEcho`.
fn native_echo<'local>(
    env: &mut Env<'local>,
    _class: jni::objects::JClass<'local>,
    value: jlong,
    note: JString<'local>,
) -> Result<jlong, Error> {
    let note = note.try_to_string(env)?;
    let next = value.wrapping_add(1);
    trace!("nativeEcho(value={value}, note={note:?}) → {next}");
    Ok(next)
}

/// Proves the packaging pipeline end to end on the current device: loads the
/// embedded DEX (first call only), registers natives, and bounces a value
/// Rust → Java → Rust → Java → Rust.
///
/// Returns the round-trip evidence string on success. Cheap after the first
/// call; usable as a runtime diagnostic that the DEX/JNI plumbing works.
pub fn self_test(app: &AndroidApp) -> Result<String, Error> {
    java_vm()?.attach_current_thread(|env| -> Result<String, Error> {
        let activity = activity_of(env, app)?;
        load_shim(env, &activity)?;

        let note = env.new_string("rust")?;
        let result = {
            let r = TextInputHelper::round_trip(env, 41, &note);
            check(env, r)?
        };
        let result = result.try_to_string(env)?;

        let expected = "rust:java:42";
        if result != expected {
            return Err(Error::Jni(format!(
                "round-trip returned {result:?}, expected {expected:?}"
            )));
        }
        trace!("self_test passed: {result}");
        Ok(result)
    })
}
