//! Crate error type.
//!
//! One uniform type on every target (the Android-only `jni` error types are
//! flattened to strings) so consumers can write cross-platform error handling.

#![deny(unsafe_code)]

use std::fmt;

/// Errors surfaced by android-text-input.
///
/// Per the crate's code standards, nothing caller-triggerable panics: JNI and
/// input-method-framework failures degrade into these variants (and a log line)
/// instead of aborting.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// No Android context is registered with `ndk-context`. This normally means
    /// the process was not started by an Android activity glue (NativeActivity,
    /// GameActivity, or equivalent) that populates `ndk_context`.
    NoAndroidContext,
    /// A JNI operation failed. The payload is diagnostic detail.
    Jni(String),
    /// A text-input session is already active; end it before beginning another.
    SessionActive,
    /// The Context registered with `ndk-context` is not an `Activity`, so the
    /// crate has no window to attach its input view to. Notably,
    /// `android-activity` registers the `Application`; consumers using it must
    /// pass `AndroidApp::activity_as_ptr()` to
    /// `TextInputSession::begin_with_activity` instead of `begin`.
    NotAnActivity,
    /// The Java side threw an exception; the payload is its `toString()`.
    JavaException(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoAndroidContext => {
                write!(f, "no Android context registered with ndk-context")
            }
            Error::Jni(detail) => write!(f, "JNI operation failed: {detail}"),
            Error::SessionActive => {
                write!(f, "a text-input session is already active")
            }
            Error::NotAnActivity => write!(
                f,
                "the ndk-context Context is not an Activity; pass the activity \
                 explicitly via TextInputSession::begin_with_activity"
            ),
            Error::JavaException(detail) => write!(f, "Java exception: {detail}"),
        }
    }
}

impl std::error::Error for Error {}
