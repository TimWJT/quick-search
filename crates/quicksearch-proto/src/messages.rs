//! Requests and responses. See the crate docs for how they're exchanged.

use crate::limits::{MAX_PATH_BYTES, MAX_QUERY_BYTES, MAX_TEXT_BYTES, ROW_BATCH_BYTES, ROWS_PER_BATCH};
use crate::wire::{Dec, Enc, WireError};
use crate::{PROTO_VERSION, wtf8};

// ---------------------------------------------------------------------------------------------
// Requests

/// Client → service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Service and volume state.
    Status,
    /// Run a search.
    Query(QueryRequest),
    /// Count matches for `base` joined with each of `types` (the window's type filter counts),
    /// in one pass. Answered with [`Response::Counts`]. Added without a version bump: an older
    /// service answers [`ErrorCode::BadRequest`] and the client counts one search at a time.
    Counts(CountsRequest),
}

/// See [`Request::Counts`]. Each count is for the text `base` + space + one of `types`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CountsRequest {
    pub base: String,
    pub options: QueryOptions,
    pub types: Vec<String>,
}

/// At most this many texts in one [`CountsRequest`].
pub const MAX_COUNTS: usize = 32;

/// A search. `text` uses the syntax in `QUERY-SYNTAX.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRequest {
    pub text: String,
    /// Skip this many sorted results.
    pub offset: u32,
    /// Return at most this many rows. The service clamps it to `limits::MAX_ROWS`.
    pub max: u32,
    pub sort: Sort,
    pub options: QueryOptions,
    /// Which optional columns to fill in each row.
    pub fields: Fields,
}

impl Default for QueryRequest {
    fn default() -> Self {
        Self { text: String::new(), offset: 0, max: 100, sort: Sort::Relevance, options: QueryOptions::default(), fields: Fields::NONE }
    }
}

/// Switches that change how the whole query text is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueryOptions {
    /// Case-sensitive matching (default: case-insensitive).
    pub match_case: bool,
    /// Every term matches against the full path, not just the name.
    pub match_path: bool,
    /// The whole text is one regular expression.
    pub regex: bool,
    /// Send only the header (with the total), no rows.
    pub count_only: bool,
    /// With relevance order, when the words match few names exactly, add the closest fuzzy
    /// name matches after them (typo tolerance). Protocol v2.
    pub fuzzy: bool,
}

impl QueryOptions {
    fn to_bits(self) -> u8 {
        self.match_case as u8
            | (self.match_path as u8) << 1
            | (self.regex as u8) << 2
            | (self.count_only as u8) << 3
            | (self.fuzzy as u8) << 4
    }
    fn from_bits(b: u8) -> Result<Self, WireError> {
        if b & !0x1F != 0 {
            return Err(WireError::BadValue { field: "query options", value: b as u32 });
        }
        Ok(Self { match_case: b & 1 != 0, match_path: b & 2 != 0, regex: b & 4 != 0, count_only: b & 8 != 0, fuzzy: b & 16 != 0 })
    }
}

/// Result order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Sort {
    /// Exact and starts-with name matches first, noise folders last, then by name.
    #[default]
    Relevance = 0,
    NameAsc = 1,
    NameDesc = 2,
    PathAsc = 3,
    PathDesc = 4,
    SizeAsc = 5,
    SizeDesc = 6,
    ModifiedAsc = 7,
    ModifiedDesc = 8,
    CreatedAsc = 9,
    CreatedDesc = 10,
}

impl Sort {
    pub const ALL: [Sort; 11] = [
        Sort::Relevance,
        Sort::NameAsc,
        Sort::NameDesc,
        Sort::PathAsc,
        Sort::PathDesc,
        Sort::SizeAsc,
        Sort::SizeDesc,
        Sort::ModifiedAsc,
        Sort::ModifiedDesc,
        Sort::CreatedAsc,
        Sort::CreatedDesc,
    ];
    fn from_u8(v: u8) -> Result<Self, WireError> {
        Self::ALL.get(v as usize).copied().ok_or(WireError::BadValue { field: "sort", value: v as u32 })
    }
}

/// Optional row columns, as bit flags. The path and file/folder kind are always sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fields(pub u8);

impl Fields {
    pub const NONE: Fields = Fields(0);
    pub const SIZE: Fields = Fields(1);
    pub const MODIFIED: Fields = Fields(2);
    pub const CREATED: Fields = Fields(4);
    pub const ATTRIBUTES: Fields = Fields(8);
    pub const ALL: Fields = Fields(0x0F);

    pub fn contains(self, other: Fields) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Fields {
    type Output = Fields;
    fn bitor(self, rhs: Fields) -> Fields {
        Fields(self.0 | rhs.0)
    }
}

const REQ_STATUS: u8 = 1;
const REQ_QUERY: u8 = 2;
const REQ_COUNTS: u8 = 3;

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Enc::with_capacity(32);
        e.u16(PROTO_VERSION);
        match self {
            Request::Status => e.u8(REQ_STATUS),
            Request::Query(q) => {
                e.u8(REQ_QUERY);
                e.str(&q.text);
                e.u32(q.offset);
                e.u32(q.max);
                e.u8(q.sort as u8);
                e.u8(q.options.to_bits());
                e.u8(q.fields.0);
            }
            Request::Counts(c) => {
                e.u8(REQ_COUNTS);
                e.str(&c.base);
                e.u8(c.options.to_bits());
                e.u32(c.types.len() as u32);
                for t in &c.types {
                    e.str(t);
                }
            }
        }
        e.finish()
    }

    /// The service should answer `VersionMismatch` with [`ErrorCode::UnsupportedVersion`] and
    /// `TooLarge` on the query text with [`ErrorCode::QueryTooLong`].
    pub fn decode(body: &[u8]) -> Result<Self, WireError> {
        let mut d = Dec::new(body);
        let version = d.u16()?;
        if version != PROTO_VERSION {
            return Err(WireError::VersionMismatch { got: version, want: PROTO_VERSION });
        }
        let req = match d.u8()? {
            REQ_STATUS => Request::Status,
            REQ_QUERY => {
                let text = d.str("query text", MAX_QUERY_BYTES)?.to_owned();
                let offset = d.u32()?;
                let max = d.u32()?;
                let sort = Sort::from_u8(d.u8()?)?;
                let options = QueryOptions::from_bits(d.u8()?)?;
                let fields = d.u8()?;
                if fields & !Fields::ALL.0 != 0 {
                    return Err(WireError::BadValue { field: "fields", value: fields as u32 });
                }
                Request::Query(QueryRequest { text, offset, max, sort, options, fields: Fields(fields) })
            }
            REQ_COUNTS => {
                let base = d.str("query text", MAX_QUERY_BYTES)?.to_owned();
                let options = QueryOptions::from_bits(d.u8()?)?;
                let n = d.u32()? as usize;
                if n > MAX_COUNTS {
                    return Err(WireError::TooLarge { field: "counts", len: n, max: MAX_COUNTS });
                }
                let mut types = Vec::with_capacity(n);
                for _ in 0..n {
                    types.push(d.str("query text", MAX_QUERY_BYTES)?.to_owned());
                }
                Request::Counts(CountsRequest { base, options, types })
            }
            t => {
                return Err(WireError::BadValue { field: "request", value: t as u32 });
            }
        };
        d.end()?;
        Ok(req)
    }
}

// ---------------------------------------------------------------------------------------------
// Responses

/// Service → client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    Status(StatusReply),
    QueryHeader(QueryHeader),
    Rows(Vec<Row>),
    End,
    Error(ErrorReply),
    /// One total per text of a [`Request::Counts`], in order.
    Counts(Vec<u64>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReply {
    /// The service's crate version, e.g. "0.1.0".
    pub service_version: String,
    pub volumes: Vec<VolumeStatus>,
    /// Entries across all volumes (hard links count once per name).
    pub total_entries: u64,
    /// The service's private bytes.
    pub memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeStatus {
    /// Root as the user sees it, e.g. `C:\`.
    pub root: String,
    /// e.g. "NTFS", "exFAT".
    pub filesystem: String,
    pub state: VolumeState,
    /// Why the volume is skipped or failed; empty otherwise.
    pub detail: String,
    pub entries: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VolumeState {
    Indexing = 0,
    Ready = 1,
    /// Not indexed by design (no USN journal: FAT, exFAT, ReFS, network).
    Skipped = 2,
    /// Should have been indexed but couldn't be.
    Failed = 3,
}

impl VolumeState {
    fn from_u8(v: u8) -> Result<Self, WireError> {
        Ok(match v {
            0 => Self::Indexing,
            1 => Self::Ready,
            2 => Self::Skipped,
            3 => Self::Failed,
            _ => {
                return Err(WireError::BadValue { field: "volume state", value: v as u32 });
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryHeader {
    /// Every match, before `offset` and `max`.
    pub total: u64,
    /// Rows that follow in `Rows` frames.
    pub returned: u32,
    /// Time the service spent searching and sorting, in microseconds.
    pub elapsed_us: u32,
}

/// One result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Row {
    /// Full path in WTF-8 (see [`crate::wtf8`]).
    pub path: Vec<u8>,
    pub is_dir: bool,
    /// Bytes. Filled only when asked for and known.
    pub size: Option<u64>,
    /// FILETIME (100 ns ticks since 1601-01-01 UTC).
    pub modified: Option<u64>,
    /// FILETIME.
    pub created: Option<u64>,
    /// Win32 `FILE_ATTRIBUTE_*` bits.
    pub attributes: Option<u32>,
}

impl Row {
    /// The path for display or printing. Use `wtf8::to_wide` to open the file.
    pub fn path_lossy(&self) -> std::borrow::Cow<'_, str> {
        wtf8::to_string_lossy(&self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorReply {
    pub code: ErrorCode,
    /// For people: says what was wrong and, where it can, what to do.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    UnsupportedVersion,
    /// The request couldn't be decoded.
    BadRequest,
    QueryTooLong,
    /// The text decoded fine but isn't a valid query (bad regex, bad `size:` value…).
    BadQuery,
    /// Still loading; try again shortly.
    NotReady,
    Internal,
    /// A code from a newer service.
    Other(u16),
}

impl ErrorCode {
    fn to_u16(self) -> u16 {
        match self {
            Self::UnsupportedVersion => 1,
            Self::BadRequest => 2,
            Self::QueryTooLong => 3,
            Self::BadQuery => 4,
            Self::NotReady => 5,
            Self::Internal => 6,
            Self::Other(v) => v,
        }
    }
    fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::UnsupportedVersion,
            2 => Self::BadRequest,
            3 => Self::QueryTooLong,
            4 => Self::BadQuery,
            5 => Self::NotReady,
            6 => Self::Internal,
            v => Self::Other(v),
        }
    }
}

const RES_STATUS: u8 = 1;
const RES_HEADER: u8 = 2;
const RES_ROWS: u8 = 3;
const RES_END: u8 = 4;
const RES_ERROR: u8 = 5;
const RES_COUNTS: u8 = 6;

const ROW_DIR: u8 = 1;
const ROW_SIZE: u8 = 2;
const ROW_MODIFIED: u8 = 4;
const ROW_CREATED: u8 = 8;
const ROW_ATTRIBUTES: u8 = 16;

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Enc::with_capacity(64);
        match self {
            Response::Status(s) => {
                e.u8(RES_STATUS);
                e.str(&s.service_version);
                e.u64(s.total_entries);
                e.u64(s.memory_bytes);
                e.u32(s.volumes.len() as u32);
                for v in &s.volumes {
                    e.str(&v.root);
                    e.str(&v.filesystem);
                    e.u8(v.state as u8);
                    e.str(&v.detail);
                    e.u64(v.entries);
                }
            }
            Response::QueryHeader(h) => {
                e.u8(RES_HEADER);
                e.u64(h.total);
                e.u32(h.returned);
                e.u32(h.elapsed_us);
            }
            Response::Rows(rows) => {
                debug_assert!(rows.len() <= ROWS_PER_BATCH);
                e.u8(RES_ROWS);
                e.u32(rows.len() as u32);
                for r in rows {
                    encode_row(&mut e, r);
                }
            }
            Response::End => e.u8(RES_END),
            Response::Error(err) => {
                e.u8(RES_ERROR);
                e.u16(err.code.to_u16());
                e.str(&err.message);
            }
            Response::Counts(c) => {
                e.u8(RES_COUNTS);
                e.u32(c.len() as u32);
                for &n in c {
                    e.u64(n);
                }
            }
        }
        e.finish()
    }

    pub fn decode(body: &[u8]) -> Result<Self, WireError> {
        let mut d = Dec::new(body);
        let res = match d.u8()? {
            RES_STATUS => {
                let service_version = d.str("service version", MAX_TEXT_BYTES)?.to_owned();
                let total_entries = d.u64()?;
                let memory_bytes = d.u64()?;
                let n = d.u32()? as usize;
                let mut volumes = Vec::with_capacity(n.min(d.remaining() / 8));
                for _ in 0..n {
                    volumes.push(VolumeStatus {
                        root: d.str("volume root", MAX_TEXT_BYTES)?.to_owned(),
                        filesystem: d.str("filesystem", MAX_TEXT_BYTES)?.to_owned(),
                        state: VolumeState::from_u8(d.u8()?)?,
                        detail: d.str("volume detail", MAX_TEXT_BYTES)?.to_owned(),
                        entries: d.u64()?,
                    });
                }
                Response::Status(StatusReply { service_version, volumes, total_entries, memory_bytes })
            }
            RES_HEADER => Response::QueryHeader(QueryHeader { total: d.u64()?, returned: d.u32()?, elapsed_us: d.u32()? }),
            RES_ROWS => {
                let n = d.u32()? as usize;
                if n > ROWS_PER_BATCH {
                    return Err(WireError::TooLarge { field: "rows", len: n, max: ROWS_PER_BATCH });
                }
                let mut rows = Vec::with_capacity(n.min(d.remaining() / 5));
                for _ in 0..n {
                    rows.push(decode_row(&mut d)?);
                }
                Response::Rows(rows)
            }
            RES_END => Response::End,
            RES_COUNTS => {
                let n = d.u32()? as usize;
                if n > MAX_COUNTS {
                    return Err(WireError::TooLarge { field: "counts", len: n, max: MAX_COUNTS });
                }
                let mut c = Vec::with_capacity(n);
                for _ in 0..n {
                    c.push(d.u64()?);
                }
                Response::Counts(c)
            }
            RES_ERROR => Response::Error(ErrorReply {
                code: ErrorCode::from_u16(d.u16()?),
                message: d.str("error message", MAX_TEXT_BYTES)?.to_owned(),
            }),
            t => {
                return Err(WireError::BadValue { field: "response", value: t as u32 });
            }
        };
        d.end()?;
        Ok(res)
    }
}

/// Builds `Rows` frame bodies that respect both batch limits (row count and bytes). The service
/// pushes rows in order and writes each body it gets back, then calls [`RowBatcher::finish`].
#[derive(Debug)]
pub struct RowBatcher {
    enc: Enc,
    count: u32,
}

impl Default for RowBatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl RowBatcher {
    const HEADER: usize = 5; // tag + u32 count

    pub fn new() -> Self {
        let mut enc = Enc::with_capacity(64 << 10);
        enc.u8(RES_ROWS);
        enc.u32(0);
        Self { enc, count: 0 }
    }

    /// Adds a row. Returns a finished frame body when the batch is full.
    pub fn push(&mut self, row: &Row) -> Option<Vec<u8>> {
        debug_assert!(row.path.len() <= MAX_PATH_BYTES);
        encode_row(&mut self.enc, row);
        self.count += 1;
        if self.count as usize >= ROWS_PER_BATCH || self.enc.len() >= ROW_BATCH_BYTES {
            return self.take();
        }
        None
    }

    /// The last, partly filled batch, if it has any rows.
    pub fn finish(mut self) -> Option<Vec<u8>> {
        self.take()
    }

    fn take(&mut self) -> Option<Vec<u8>> {
        if self.count == 0 {
            return None;
        }
        let mut body = std::mem::replace(&mut self.enc, Enc::new()).finish();
        body[1..Self::HEADER].copy_from_slice(&self.count.to_le_bytes());
        *self = Self::new();
        Some(body)
    }
}

fn encode_row(e: &mut Enc, r: &Row) {
    let flags = (r.is_dir as u8 * ROW_DIR)
        | (r.size.is_some() as u8 * ROW_SIZE)
        | (r.modified.is_some() as u8 * ROW_MODIFIED)
        | (r.created.is_some() as u8 * ROW_CREATED)
        | (r.attributes.is_some() as u8 * ROW_ATTRIBUTES);
    e.u8(flags);
    e.bytes(&r.path);
    if let Some(v) = r.size {
        e.u64(v);
    }
    if let Some(v) = r.modified {
        e.u64(v);
    }
    if let Some(v) = r.created {
        e.u64(v);
    }
    if let Some(v) = r.attributes {
        e.u32(v);
    }
}

fn decode_row(d: &mut Dec<'_>) -> Result<Row, WireError> {
    let flags = d.u8()?;
    if flags & !0x1F != 0 {
        return Err(WireError::BadValue { field: "row flags", value: flags as u32 });
    }
    let path = d.bytes("path", MAX_PATH_BYTES)?;
    if !wtf8::is_valid(path) {
        return Err(WireError::BadText { field: "path" });
    }
    Ok(Row {
        path: path.to_vec(),
        is_dir: flags & ROW_DIR != 0,
        size: if flags & ROW_SIZE != 0 { Some(d.u64()?) } else { None },
        modified: if flags & ROW_MODIFIED != 0 { Some(d.u64()?) } else { None },
        created: if flags & ROW_CREATED != 0 { Some(d.u64()?) } else { None },
        attributes: if flags & ROW_ATTRIBUTES != 0 { Some(d.u32()?) } else { None },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        let reqs = [
            Request::Status,
            Request::Query(QueryRequest::default()),
            Request::Query(QueryRequest {
                text: "report ext:pdf;docx !draft size:>1mb".into(),
                offset: 7,
                max: 1_000_000,
                sort: Sort::ModifiedDesc,
                options: QueryOptions { match_case: true, match_path: false, regex: true, count_only: true, fuzzy: true },
                fields: Fields::SIZE | Fields::MODIFIED,
            }),
            Request::Counts(CountsRequest::default()),
            Request::Counts(CountsRequest {
                base: "notes !hidden:".into(),
                options: QueryOptions { fuzzy: true, ..Default::default() },
                types: vec![String::new(), "folder:".into(), "ext:png;jpg".into()],
            }),
        ];
        for r in reqs {
            assert_eq!(Request::decode(&r.encode()).unwrap(), r);
        }
    }

    #[test]
    fn responses_round_trip() {
        let mut lone = Vec::new();
        wtf8::from_wide(&[b'C' as u16, b':' as u16, b'\\' as u16, 0xD800], &mut lone);
        let resps = [
            Response::Counts(vec![]),
            Response::Counts(vec![0, 7, u64::MAX]),
            Response::Status(StatusReply {
                service_version: "0.1.0".into(),
                volumes: vec![
                    VolumeStatus {
                        root: "C:\\".into(),
                        filesystem: "NTFS".into(),
                        state: VolumeState::Ready,
                        detail: String::new(),
                        entries: 2_100_000,
                    },
                    VolumeStatus {
                        root: "E:\\".into(),
                        filesystem: "exFAT".into(),
                        state: VolumeState::Skipped,
                        detail: "no USN journal".into(),
                        entries: 0,
                    },
                ],
                total_entries: 2_100_000,
                memory_bytes: 90 << 20,
            }),
            Response::QueryHeader(QueryHeader { total: 12345, returned: 100, elapsed_us: 850 }),
            Response::Rows(vec![
                Row {
                    path: b"C:\\Windows\\notepad.exe".to_vec(),
                    is_dir: false,
                    size: Some(360_448),
                    modified: Some(133_000_000_000_000_000),
                    created: None,
                    attributes: Some(0x20),
                },
                Row { path: b"C:\\Windows".to_vec(), is_dir: true, ..Row::default() },
                Row { path: lone, ..Row::default() },
            ]),
            Response::Rows(Vec::new()),
            Response::End,
            Response::Error(ErrorReply { code: ErrorCode::BadQuery, message: "regex: unclosed group".into() }),
            Response::Error(ErrorReply { code: ErrorCode::Other(999), message: String::new() }),
        ];
        for r in resps {
            assert_eq!(Response::decode(&r.encode()).unwrap(), r);
        }
    }

    #[test]
    fn rejects_wrong_version_long_query_and_junk() {
        let mut body = Request::Status.encode();
        body[0] = 99;
        assert!(matches!(Request::decode(&body), Err(WireError::VersionMismatch { got: 99, .. })));

        let long = Request::Query(QueryRequest { text: "a".repeat(MAX_QUERY_BYTES + 1), ..Default::default() });
        assert!(matches!(Request::decode(&long.encode()), Err(WireError::TooLarge { field: "query text", .. })));

        let mut body = Request::Status.encode();
        body.push(0);
        assert_eq!(Request::decode(&body), Err(WireError::TrailingBytes(1)));

        assert!(Response::decode(&[RES_ROWS, 0xFF, 0xFF, 0xFF, 0x7F]).is_err());
        assert!(Response::decode(&[]).is_err());
        assert!(Response::decode(&[200]).is_err());
    }

    #[test]
    fn batcher_respects_row_and_byte_limits() {
        // Short paths: closed by row count.
        let short = Row { path: b"C:\\a".to_vec(), ..Row::default() };
        let mut b = RowBatcher::new();
        let mut frames: Vec<Vec<u8>> = (0..ROWS_PER_BATCH + 10).filter_map(|_| b.push(&short)).collect();
        frames.extend(b.finish());
        let counts: Vec<usize> = frames
            .iter()
            .map(|f| match Response::decode(f).unwrap() {
                Response::Rows(r) => r.len(),
                _ => panic!(),
            })
            .collect();
        assert_eq!(counts, [ROWS_PER_BATCH, 10]);

        // Longest paths: closed by bytes, every frame under MAX_FRAME, nothing lost.
        let long =
            Row { path: vec![b'x'; MAX_PATH_BYTES], size: Some(1), modified: Some(2), created: Some(3), attributes: Some(4), is_dir: true };
        let mut b = RowBatcher::new();
        let mut frames: Vec<Vec<u8>> = (0..50).filter_map(|_| b.push(&long)).collect();
        frames.extend(b.finish());
        let mut total = 0;
        for f in &frames {
            assert!(f.len() <= crate::limits::MAX_FRAME as usize);
            let Response::Rows(r) = Response::decode(f).unwrap() else { panic!() };
            assert!(r.iter().all(|x| *x == long));
            total += r.len();
        }
        assert_eq!(total, 50);
        assert!(frames.len() > 1);
        assert!(RowBatcher::new().finish().is_none());
    }

    #[test]
    fn every_truncation_fails_cleanly() {
        let r = Response::Rows(vec![Row { path: b"C:\\a.txt".to_vec(), size: Some(1), ..Row::default() }]).encode();
        for cut in 0..r.len() {
            assert!(Response::decode(&r[..cut]).is_err());
        }
        let q = Request::Query(QueryRequest { text: "abc".into(), ..Default::default() }).encode();
        for cut in 0..q.len() {
            assert!(Request::decode(&q[..cut]).is_err());
        }
    }
}
