//! Crate error type.
//!
//! One uniform type on every target (the Android-only `jni` error types are
//! flattened to strings) so consumers can write cross-platform error handling.

use std::fmt;

/// Errors surfaced by android-text-input.
///
/// Per the crate's code standards, nothing caller-triggerable panics: JNI and
/// input-method-framework failures degrade into these variants (and a log line)
/// instead of aborting.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A JNI operation failed. The payload is diagnostic detail.
    Jni(String),
    /// A text-input session is already active; end it before beginning another.
    SessionActive,
    /// The Java side threw an exception; the payload is its `toString()`.
    JavaException(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Jni(detail) => write!(f, "JNI operation failed: {detail}"),
            Error::SessionActive => {
                write!(f, "a text-input session is already active")
            }
            Error::JavaException(detail) => write!(f, "Java exception: {detail}"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for Error {
    fn from(e: jni::errors::Error) -> Self {
        Error::Jni(e.to_string())
    }
}
