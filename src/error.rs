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
            Error::JavaException(detail) => write!(f, "Java exception: {detail}"),
        }
    }
}

impl std::error::Error for Error {}
