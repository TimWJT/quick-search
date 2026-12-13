//! Quick Search client side, shared by `qs` and the window.
//!
//! - [`conn`]: talking to `quicksearch-service` over the pipe (Windows only).
//! - [`frecency`]: the per-user table of opened files in `%LOCALAPPDATA%\QuickSearch\`. The
//!   window writes it; `qs` only reads it. The service never sees it.
//! - [`service`]: starting the service on demand and stopping it when the window quits.
//! - [`pin`]: puts frecent files that match the query above the service's results, after the
//!   service confirms each one still exists and passes the query.

#[cfg(windows)]
pub mod conn;
pub mod frecency;
#[cfg(windows)]
pub mod pin;
#[cfg(windows)]
pub mod service;

#[cfg(windows)]
pub use conn::{ClientError, Conn, is_not_ready};
pub use frecency::Frecency;
