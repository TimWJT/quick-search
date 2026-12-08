//! Quick Find client side, shared by `qf` and the window.
//!
//! - [`conn`]: talking to `quickfind-service` over the pipe (Windows only).
//! - [`frecency`]: the per-user table of opened files in `%LOCALAPPDATA%\QuickFind\`. The
//!   window writes it; `qf` only reads it. The service never sees it.
//! - [`pin`]: puts frecent files that match the query above the service's results, after the
//!   service confirms each one still exists and passes the query.

#[cfg(windows)]
pub mod conn;
pub mod frecency;
#[cfg(windows)]
pub mod pin;

#[cfg(windows)]
pub use conn::{ClientError, Conn};
pub use frecency::Frecency;
