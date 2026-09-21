//! Android-only internals: the JNI bridge, main-thread dispatch, and sessions.
//!
//! The crate's one `unsafe` call lives here, in `dex::activity_of` (see
//! CLAUDE.md). Everything here degrades into [`crate::Error`] rather than
//! panicking — JNI failures on the callback path log and continue, they never
//! abort.

mod dex;
mod input_connection;
mod main_thread;
mod session;

pub use dex::self_test;
pub use session::TextInputSession;
