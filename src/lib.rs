//! Soft-keyboard text input for self-rendered Android apps.
//!
//! Apps that render into a single native `Surface` have no `View` hierarchy and
//! therefore nothing the IME can talk to: no composition, no autocorrect, no swipe
//! typing, no CJK input. This crate implements the *editor* side of Android's
//! input-method framework — a hidden focusable view, an `InputConnection`, and the
//! `InputMethodManager` calls — and exposes it to Rust as an event-shaped API.
//!
//! The Java shim is compiled to DEX at build time (requires an Android SDK; see
//! the crate README) and loaded at runtime via `InMemoryDexClassLoader`, so
//! consumers need no Gradle, no AAR, and no `.java` files of their own. The
//! activity comes from [`android-activity`]'s `AndroidApp`, so the crate works
//! under either of its backends (NativeActivity or GameActivity).
//!
//! Everything except the JNI bridge is platform-independent and host-testable;
//! the bridge itself only exists when `target_os = "android"`.
//!
//! [`android-activity`]: https://crates.io/crates/android-activity

#![warn(missing_docs)]

// `editor` and `utf16` are consumed only by the Android bridge, so off Android they
// are reachable from the host tests alone. CI lints the android target with
// `-D warnings`, which is where genuinely dead code in them is caught.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod editor;
mod error;
mod types;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod utf16;

pub use error::Error;
pub use types::{ContentType, EditorConfig, EditorState, ImeAction, InputEvent, Key, Rect};

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
pub use android::{self_test, TextInputSession};
