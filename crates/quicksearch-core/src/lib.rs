//! Quick Search index and query engine.
//!
//! - [`Index`]: the column store (see `index.rs` for the layout), with live changes from the
//!   USN journal ([`Index::apply`]) and snapshots ([`Index::save_snapshot`]).
//! - [`Query`]: parsed query text (syntax: `crates/quicksearch-proto/QUERY-SYNTAX.md`).
//! - [`Index::search`]: runs a query in parallel and returns sorted entry ids.
//! - [`usn`]: turns journal records into [`Change`]s.
//! - [`win`] (Windows): reads volumes, follows their journals, secures the snapshot folder.

mod cols;
mod index;
pub mod mft;
mod query;
mod search;
mod snapshot;
pub mod usn;

#[cfg(windows)]
pub mod win;

pub use index::{Change, EntryMeta, Index, JournalPos, MAX_VOLUMES, NONE, VolumeInfo, VolumeLoader, record_of};
pub use query::{Query, QueryError};
pub use quicksearch_proto as proto;
pub use search::{BLOCK_SCAN, DIR_BITS, SearchResult};
pub use snapshot::{SnapshotError, VERSION as SNAPSHOT_VERSION};
