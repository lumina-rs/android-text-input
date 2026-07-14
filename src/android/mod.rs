//! Android-only internals: the JNI bridge, main-thread dispatch, and sessions.
//!
//! This is the only part of the crate allowed to contain `unsafe` (see CLAUDE.md).
//! Everything here degrades into [`crate::Error`] rather than panicking — JNI
//! failures on the callback path log and continue, they never abort.

mod dex;
mod input_connection;
mod main_thread;
mod session;

pub use dex::self_test;
pub use session::TextInputSession;
