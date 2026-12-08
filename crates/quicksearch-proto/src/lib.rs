//! Quick Search pipe protocol, version 2.
//!
//! This crate is the contract between `quicksearch-service`, `qs` and the window. Change it only
//! by agreement, and bump [`PROTO_VERSION`] for any change to the bytes on the wire.
//!
//! # Connection
//! - Pipe: [`PIPE_NAME`], byte mode. The service sets `PIPE_REJECT_REMOTE_CLIENTS`, a DACL of
//!   SY + BA + AU, and the Medium integrity label `S:(ML;;NW;;;ME)`.
//! - Every message is one frame: a `u32` little-endian body length, then the body
//!   (see [`wire::write_frame`]). Bodies are at most [`limits::MAX_FRAME`] bytes.
//! - A request body starts with the client's `u16` protocol version, then a one-byte tag.
//!   A service that doesn't speak that version answers [`ErrorCode::UnsupportedVersion`].
//! - The protocol is read-only: the service only searches and reports status. It never opens,
//!   runs, moves or deletes anything.
//!
//! # Exchanges
//! - [`Request::Status`] → one [`Response::Status`].
//! - [`Request::Query`] → [`Response::QueryHeader`], then zero or more [`Response::Rows`]
//!   batches, then [`Response::End`]. A batch is closed when it reaches
//!   [`limits::ROWS_PER_BATCH`] rows **or** [`limits::ROW_BATCH_BYTES`] bytes, whichever comes
//!   first, so long paths can never push a frame past [`limits::MAX_FRAME`]. Use [`RowBatcher`].
//!   With [`QueryOptions::count_only`] the header is followed straight by `End`.
//! - Any request may be answered with a single [`Response::Error`] instead.
//! - A client may send several requests on one connection, one at a time.
//!
//! # Paths
//! NTFS names are UTF-16 and may hold lone surrogates, which UTF-8 can't carry. Paths on the wire
//! are therefore WTF-8 bytes (see [`wtf8`]): identical to UTF-8 for every valid name, and still
//! lossless for the rest. Query text is ordinary UTF-8.
//!
//! The query syntax the service accepts is described in `QUERY-SYNTAX.md` next to this crate.

pub mod wire;
pub mod wtf8;

mod messages;
pub use messages::*;

/// The pipe the service listens on.
pub const PIPE_NAME: &str = r"\\.\pipe\QuickSearch";

/// Bumped on any change to the bytes on the wire.
/// Version 2 (M6) added [`QueryOptions::fuzzy`].
pub const PROTO_VERSION: u16 = 2;

/// Limits both sides enforce. The service rejects or clamps anything beyond them.
pub mod limits {
    /// Largest frame body, in bytes.
    pub const MAX_FRAME: u32 = 4 << 20;
    /// Longest query text, in UTF-8 bytes.
    pub const MAX_QUERY_BYTES: usize = 4096;
    /// Longest path, in WTF-8 bytes (32,767 UTF-16 units × 3).
    pub const MAX_PATH_BYTES: usize = 32_767 * 3;
    /// The service clamps `QueryRequest::max` to this.
    pub const MAX_ROWS: u32 = 1_000_000;
    /// Most rows in one `Rows` frame.
    pub const ROWS_PER_BATCH: usize = 4096;
    /// A `Rows` frame is closed once its body reaches this many bytes. One row is at most
    /// `MAX_PATH_BYTES` + 33 bytes, so a batch stays well under `MAX_FRAME`.
    pub const ROW_BATCH_BYTES: usize = 512 << 10;
    /// Compiled size limit for `regex:` terms (passed to the regex crate's `size_limit`).
    pub const REGEX_SIZE_LIMIT: usize = 1 << 20;
    /// Longest short text field (version strings, volume names, error messages), in bytes.
    pub const MAX_TEXT_BYTES: usize = 4096;
}
