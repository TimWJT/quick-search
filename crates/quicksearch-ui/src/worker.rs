//! The search thread: owns the pipe connection and the frecency table, so the window never
//! waits on either. Each job's result is queued and the window is woken with
//! [`crate::WM_APP_RESULTS`]. Typing fast queues many queries; only the newest one runs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use quicksearch_client::frecency::{self, Frecency};
use quicksearch_client::{ClientError, Conn, pin};
use quicksearch_proto::{CountsRequest, ErrorCode, Fields, QueryRequest, Row};

/// Rows fetched per page; more are fetched as the list scrolls.
pub const PAGE: u32 = 500;
/// Most rows shown in the recent list (empty search box).
const RECENT: usize = 50;

#[derive(Debug)]
pub enum Job {
    /// A new search. `req.offset` is 0. After its rows are sent, the type filter `counts` are
    /// counted unless a newer job comes in first.
    Query { generation: u64, req: QueryRequest, counts: Option<CountsRequest> },
    /// The next page of the current search, from `req.offset`.
    More { generation: u64, req: QueryRequest },
    /// The search box is empty: list recently opened files, minus what the settings hide.
    Recent { generation: u64, hide: RecentFilter },
    /// A file was opened from the window: count it in the frecency table.
    Opened(Vec<u8>),
}

/// What the recent list leaves out, the same as every search does.
#[derive(Debug, Default)]
pub struct RecentFilter {
    /// "Show hidden files" is on.
    pub hidden: bool,
    /// From `actions::exclude_needles`.
    pub excludes: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Batch {
    pub generation: u64,
    /// Rows to show. For a new search, pinned rows come first.
    pub rows: Vec<Row>,
    /// How many of `rows` are pinned (new searches only).
    pub pinned: usize,
    /// Rows the service sent for this job (pins excluded), to know where the next page starts.
    pub fetched: u32,
    pub total: u64,
    pub elapsed_us: u32,
    /// Appends to the current list instead of replacing it.
    pub append: bool,
    pub recent: bool,
    pub error: Option<String>,
    /// A follow-up batch with only the type filter counts (`None` for any it couldn't count).
    pub counts: Option<Vec<Option<u64>>>,
}

#[derive(Debug)]
pub struct Worker {
    tx: Sender<Job>,
    pub done: Arc<Mutex<VecDeque<Batch>>>,
    /// The newest search's generation, set as it's sent: the search thread checks it between
    /// steps and drops work for a search that's already been replaced.
    latest: Arc<AtomicU64>,
}

/// The fields every search asks for.
pub const FIELDS: Fields = Fields(Fields::SIZE.0 | Fields::MODIFIED.0 | Fields::ATTRIBUTES.0);

impl Worker {
    /// `wake` is called (from the worker thread) after each finished job.
    pub fn start(wake: impl Fn() + Send + 'static) -> Worker {
        let (tx, rx) = channel();
        let done = Arc::new(Mutex::new(VecDeque::new()));
        let latest = Arc::new(AtomicU64::new(0));
        let (d, l) = (done.clone(), latest.clone());
        std::thread::Builder::new().name("search".into()).spawn(move || run(rx, &d, &wake, &l)).expect("spawn search thread");
        Worker { tx, done, latest }
    }

    pub fn send(&self, job: Job) {
        if let Job::Query { generation, .. } | Job::More { generation, .. } | Job::Recent { generation, .. } = &job {
            self.latest.fetch_max(*generation, Ordering::SeqCst);
        }
        let _ = self.tx.send(job);
    }
}

fn run(rx: Receiver<Job>, done: &Mutex<VecDeque<Batch>>, wake: &dyn Fn(), latest: &AtomicU64) {
    let mut conn: Option<Conn> = None;
    let table_path = frecency::default_path();
    let mut table = table_path.as_deref().map(Frecency::load).unwrap_or_default();
    let mut pending: Option<Job> = None;
    loop {
        let first = match pending.take() {
            Some(j) => j,
            None => match rx.recv() {
                Ok(j) => j,
                Err(_) => break,
            },
        };
        // Keep only the newest search; record every open (including `first`!).
        let mut search_job: Option<Job> = None;
        match first {
            Job::Opened(p) => record(&mut table, table_path.as_deref(), &p),
            other => search_job = Some(other),
        }
        while let Ok(next) = rx.try_recv() {
            match next {
                Job::Opened(p) => record(&mut table, table_path.as_deref(), &p),
                newer => search_job = Some(newer),
            }
        }
        let Some(job) = search_job else {
            continue;
        };
        let mut count_req = None;
        let batch = match job {
            Job::Opened(_) => continue,
            Job::Recent { generation, hide } => recent(&table, generation, &hide, &|| latest.load(Ordering::SeqCst) != generation),
            Job::Query { generation, req, counts } => {
                count_req = counts;
                search(&mut conn, &table, generation, &req, false, &|| latest.load(Ordering::SeqCst) != generation)
            }
            Job::More { generation, req } => search(&mut conn, &table, generation, &req, true, &|| false),
        };
        let generation = batch.generation;
        let ok = batch.error.is_none();
        done.lock().unwrap().push_back(batch);
        wake();
        // A newer search was typed meanwhile: its own counts will come; skip these.
        let Some(creq) = count_req.filter(|_| ok && latest.load(Ordering::SeqCst) == generation) else {
            continue;
        };
        // One request for all counts; an older service doesn't know it, so count one at a time.
        let counts = match conn.as_mut().map(|c| c.counts(&creq)) {
            Some(Ok(n)) => n.into_iter().map(Some).collect(),
            Some(Err(ClientError::Service(e))) if e.code == ErrorCode::BadRequest => {
                match count_each(&mut conn, &creq, &rx, &mut table, table_path.as_deref()) {
                    Ok(c) => c,
                    Err(newer) => {
                        pending = Some(newer);
                        continue;
                    }
                }
            }
            Some(Err(ClientError::Service(_))) => vec![None; creq.types.len()],
            _ => {
                conn = None; // reconnect on the next search
                vec![None; creq.types.len()]
            }
        };
        if pending.is_none() {
            done.lock().unwrap().push_back(Batch { generation, counts: Some(counts), ..Default::default() });
            wake();
        }
    }
}

/// Counts each type filter with its own search (services before the counts request). Stops at
/// a newer search and hands it back.
fn count_each(
    conn: &mut Option<Conn>,
    creq: &CountsRequest,
    rx: &Receiver<Job>,
    table: &mut Frecency,
    table_path: Option<&std::path::Path>,
) -> Result<Vec<Option<u64>>, Job> {
    let mut counts = Vec::with_capacity(creq.types.len());
    for t in &creq.types {
        // A newer search beats finishing the counts for this one.
        if let Ok(next) = rx.try_recv() {
            match next {
                Job::Opened(p) => record(table, table_path, &p),
                newer => return Err(newer),
            }
        }
        let req =
            QueryRequest { text: format!("{} {t}", creq.base).trim().to_owned(), max: 0, options: creq.options, ..Default::default() };
        counts.push(conn.as_mut().and_then(|c| c.query(&req, |_| Ok(())).ok()).map(|h| h.total));
    }
    Ok(counts)
}

fn record(table: &mut Frecency, path: Option<&std::path::Path>, opened: &[u8]) {
    table.record(opened, frecency::now());
    if let Some(p) = path {
        let _ = table.save(p);
    }
}

/// Runs `req` (and pins, for a new search). Reconnects once if the pipe broke, e.g. after
/// the service restarted.
/// `stale`: a newer search replaced this one (skip the extra pin checks).
fn search(conn: &mut Option<Conn>, table: &Frecency, generation: u64, req: &QueryRequest, append: bool, stale: &dyn Fn() -> bool) -> Batch {
    let mut batch = Batch { generation, append, ..Default::default() };
    for attempt in 0..2 {
        if conn.is_none() {
            match Conn::open() {
                Ok(c) => *conn = Some(c),
                Err(e) => {
                    batch.error = Some(message(&e));
                    return batch;
                }
            }
        }
        let c = conn.as_mut().unwrap();
        match run_query(c, table, req, append, stale) {
            Ok(b) => {
                return Batch { generation, append, ..b };
            }
            // The service was started a moment ago and is loading its index: wait, then retry.
            Err(ClientError::Service(e)) if e.code == ErrorCode::NotReady && attempt == 0 => {
                if let Err(e) = c.wait_ready(std::time::Duration::from_secs(3)) {
                    *conn = None;
                    batch.error = Some(message(&e));
                    return batch;
                }
            }
            Err(ClientError::Service(e)) => {
                batch.error = Some(e.message);
                return batch;
            }
            Err(ClientError::WrongVersion) => {
                batch.error = Some(message(&ClientError::WrongVersion));
                return batch;
            }
            Err(e) => {
                *conn = None;
                if attempt == 1 {
                    batch.error = Some(message(&e));
                }
            }
        }
    }
    batch
}

fn run_query(c: &mut Conn, table: &Frecency, req: &QueryRequest, append: bool, stale: &dyn Fn() -> bool) -> Result<Batch, ClientError> {
    let mut rows = Vec::new();
    let header = c.query(req, |row| {
        rows.push(row.clone());
        Ok(())
    })?;
    let fetched = rows.len() as u32;
    let mut pinned = 0;
    if !append && pin::applies(req) && !table.entries.is_empty() && !stale() {
        // A failed pin check only loses the pins: the rows already arrived.
        if let Ok(pins) = pin::pinned(c, table, req, &rows) {
            pinned = pins.len();
            rows = pin::merge(pins, rows, usize::MAX);
        }
    }
    Ok(Batch { rows, pinned, fetched, total: header.total, elapsed_us: header.elapsed_us, ..Default::default() })
}

/// The frecency table's best entries that still exist, read from disk, minus hidden files
/// (unless shown) and the "Never show results from" folders. Stops early once `stale`.
fn recent(table: &Frecency, generation: u64, hide: &RecentFilter, stale: &dyn Fn() -> bool) -> Batch {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    let now = frecency::now();
    let mut entries: Vec<_> = table.entries.iter().collect();
    entries.sort_by(|a, b| frecency::score(b, now).total_cmp(&frecency::score(a, now)));
    let mut rows = Vec::new();
    for e in entries {
        if rows.len() >= RECENT || stale() {
            break;
        }
        if crate::actions::is_excluded(&quicksearch_proto::wtf8::to_string_lossy(&e.path), &hide.excludes) {
            continue;
        }
        let w = crate::fmt::wide_wtf8(&e.path);
        let os = {
            use std::ffi::OsString;
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&w[..w.len().saturating_sub(1)])
        };
        let Ok(m) = std::fs::metadata(&os) else {
            continue;
        };
        if !hide.hidden && m.file_attributes() & HIDDEN_OR_SYSTEM != 0 {
            continue;
        }
        rows.push(Row {
            path: e.path.clone(),
            is_dir: m.is_dir(),
            size: (!m.is_dir()).then_some(m.len()),
            modified: m.modified().ok().map(crate::fmt::to_filetime),
            created: None,
            attributes: None,
        });
    }
    Batch { generation, total: rows.len() as u64, rows, recent: true, ..Default::default() }
}

fn message(e: &ClientError) -> String {
    match e {
        ClientError::NotRunning => {
            "The Quick Search service isn't running and couldn't be started. Reinstall Quick Search to fix it.".into()
        }
        ClientError::WrongVersion => "The Quick Search service is from a different build than this window. Reinstall it from the same build with quicksearch-service --install in an admin terminal."
            .into(),
        e => e.to_string(),
    }
}
