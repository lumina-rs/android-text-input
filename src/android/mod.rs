//! Android-only internals: the JNI bridge and DEX loading.
//!
//! This is the only part of the crate allowed to contain `unsafe` (see CLAUDE.md);
//! the submodules re-assert that boundary. Everything here degrades into
//! [`crate::Error`] rather than panicking — JNI failures on the callback path log
//! and continue, they never abort.

mod dex;

pub use dex::self_test;
