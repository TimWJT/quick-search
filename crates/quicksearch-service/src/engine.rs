//! The index, its watcher and the snapshot, shared by every pipe connection.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use quicksearch_core::win::{self, DriveStart, Watcher};
use quicksearch_core::{Index, Query};
use quicksearch_proto::{
    CountsRequest, ErrorCode, ErrorReply, QueryHeader, QueryOptions, QueryRequest, Response, RowBatcher, StatusReply, VolumeState,
    VolumeStatus, limits,
};

use crate::log;

/// Save the snapshot this often while changes keep coming.
const SAVE_EVERY: Duration = Duration::from_secs(10 * 60);
/// With no search for this long, the service hands its memory back to Windows (see
/// [`Engine::maybe_trim`]), and again every this long while it stays idle.
pub const IDLE_TRIM: Duration = Duration::from_secs(10 * 60);
/// Replies are built in full before they're sent (so a slow client never holds the index
/// lock). A reply may grow to this size freely; past it, it needs one of [`BIG_SLOTS`].
pub const SMALL_REPLY: usize = 8 << 20;
/// How many replies over [`SMALL_REPLY`] may be held at once, first come first served. A
/// million-row reply is about 175 MB, so all clients together hold at most about
/// 32 × 8 MB + 2 × 200 MB instead of growing without bound. Past it a query gets `NotReady`.
pub const BIG_SLOTS: usize = 2;

/// Asks Windows to move this process's memory out of RAM. Nothing is lost: pages come back
/// from the page file (or the exe) as they're touched.
fn trim_working_set() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: our own process; (-1, -1) means "empty the working set".
    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// The frames of one reply. Holds a big-reply slot, if it took one, until it's dropped.
#[derive(Debug)]
pub struct Reply {
    pub frames: Vec<Vec<u8>>,
    slot: Option<Arc<AtomicUsize>>,
}

impl Reply {
    /// A reply with no slot (status, errors, small results).
    pub fn small(frames: Vec<Vec<u8>>) -> Reply {
        Reply { frames, slot: None }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(s) = &self.slot {
            s.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[derive(Debug, Clone)]
struct Drive {
    label: String,
    filesystem: String,
    state: VolumeState,
    detail: String,
}

#[derive(Debug)]
pub struct Engine {
    pub index: Arc<RwLock<Index>>,
    ready: AtomicBool,
    /// Set by `shutdown`: `load` then starts no watcher and the periodic save loop ends.
    stopping: AtomicBool,
    drives: Mutex<Vec<Drive>>,
    watcher: Mutex<Option<Watcher>>,
    snapshot: Option<PathBuf>,
    /// `Watcher::applied` at the last save.
    saved_at: Mutex<(u64, Instant)>,
    /// The index has changes the snapshot lacks that the watcher's counters don't show: journal
    /// changes replayed at startup, or a save that failed. Cleared by a successful save.
    dirty: AtomicBool,
    /// Big-reply slots in use (see [`BIG_SLOTS`]).
    big_replies: Arc<AtomicUsize>,
    small_reply: usize,
    /// When the last search or count came in.
    last_used: Mutex<Instant>,
    /// When memory was last handed back, if not used since.
    trimmed: Mutex<Option<Instant>>,
}

impl Engine {
    pub fn new() -> Arc<Engine> {
        let snapshot = match win::snapshot_path() {
            Ok(p) => Some(p),
            Err(e) => {
                log(&format!("snapshots off: {e}"));
                None
            }
        };
        let drives = win::fixed_drives()
            .into_iter()
            .map(|d| Drive {
                filesystem: win::filesystem(&d).unwrap_or_default(),
                label: d,
                state: VolumeState::Indexing,
                detail: String::new(),
            })
            .collect();
        Arc::new(Engine {
            index: Arc::new(RwLock::new(Index::new())),
            ready: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            drives: Mutex::new(drives),
            watcher: Mutex::new(None),
            snapshot,
            saved_at: Mutex::new((0, Instant::now())),
            dirty: AtomicBool::new(false),
            big_replies: Arc::default(),
            small_reply: SMALL_REPLY,
            last_used: Mutex::new(Instant::now()),
            trimmed: Mutex::new(None),
        })
    }

    /// A ready engine over a given index, with no drives, watcher or snapshot. For tests.
    #[cfg(test)]
    pub fn with_index(ix: Index) -> Arc<Engine> {
        Self::with_index_and_small_reply(ix, SMALL_REPLY)
    }

    /// [`Engine::with_index`] with a smaller [`SMALL_REPLY`]. For tests.
    #[cfg(test)]
    pub fn with_index_and_small_reply(ix: Index, small_reply: usize) -> Arc<Engine> {
        Arc::new(Engine {
            index: Arc::new(RwLock::new(ix)),
            ready: AtomicBool::new(true),
            stopping: AtomicBool::new(false),
            drives: Mutex::new(Vec::new()),
            watcher: Mutex::new(None),
            snapshot: None,
            saved_at: Mutex::new((0, Instant::now())),
            dirty: AtomicBool::new(false),
            big_replies: Arc::default(),
            small_reply,
            last_used: Mutex::new(Instant::now()),
            trimmed: Mutex::new(None),
        })
    }

    /// Loads the index (snapshot or drives), then follows the journals. Runs on its own thread
    /// while the pipe already answers (queries get `NotReady` until this is done).
    pub fn load(&self) {
        let t = Instant::now();
        let labels: Vec<String> = self.drives.lock().unwrap().iter().map(|d| d.label.clone()).collect();
        let (ix, why, dropped_ctime, results) = win::start(self.snapshot.as_deref(), &labels);
        let mut save_now = why.is_some() || dropped_ctime;
        if dropped_ctime {
            log("date created is off: dropped it from the index");
        }
        match &why {
            None => log("started from the snapshot"),
            Some(w) => log(&format!("snapshot not used: {w}")),
        }
        {
            let mut drives = self.drives.lock().unwrap();
            for (label, r) in results {
                let Some(d) = drives.iter_mut().find(|d| d.label == label) else {
                    continue;
                };
                let (state, detail) = match r {
                    DriveStart::Resumed { changes } => {
                        log(&format!("{label}: resumed, {changes} journal changes since the snapshot"));
                        if changes > 0 {
                            // Saved with the next periodic save (or at stop), not right now.
                            self.dirty.store(true, Ordering::SeqCst);
                        }
                        (VolumeState::Ready, String::new())
                    }
                    DriveStart::Read(s) => {
                        save_now = true;
                        log(&format!(
                            "{label}: read {} entries in {} ms (rec0 fixup: {:?})",
                            s.entries,
                            (s.read + s.build).as_millis(),
                            s.rec0_fixup
                        ));
                        (VolumeState::Ready, String::new())
                    }
                    DriveStart::Skipped(e) => (VolumeState::Skipped, e.to_string()),
                    DriveStart::Failed(e) => {
                        log(&format!("{label}: failed: {e}"));
                        (VolumeState::Failed, e.to_string())
                    }
                };
                d.state = state;
                d.detail = detail;
            }
        }
        *self.index.write().unwrap() = ix;
        self.ready.store(true, Ordering::SeqCst);
        {
            let ix = self.index.read().unwrap();
            log(&format!(
                "ready in {} ms, {} entries, index {:.1} MB, process {:.1} MB, date created {}",
                t.elapsed().as_millis(),
                ix.len(),
                ix.memory_bytes() as f64 / 1e6,
                win::private_bytes() as f64 / 1e6,
                if ix.has_ctime() { "on" } else { "off" }
            ));
        }
        if save_now {
            self.save(0);
        }
        // Checked under the watcher lock, which `shutdown` takes after setting `stopping`, so a
        // stop during the load can't miss a watcher started here.
        let mut w = self.watcher.lock().unwrap();
        if !self.stopping.load(Ordering::SeqCst) {
            *w = Some(Watcher::start(self.index.clone(), |line| log(&line)));
        }
    }

    /// A watcher thread panicked: the index can't be trusted any more (see `Watcher::failed`).
    pub fn watcher_failed(&self) -> bool {
        self.watcher.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(Watcher::failed)
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    fn used(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
        *self.trimmed.lock().unwrap() = None;
    }

    /// After [`IDLE_TRIM`] with no search, moves the index out of RAM (Windows pages it out and
    /// brings pages back as the next search touches them), so an idle service shows a few MB
    /// in Task Manager instead of ~100. Repeats every `IDLE_TRIM` while idle, and at once with
    /// `again` (after a save, which reads the whole index back in).
    pub fn maybe_trim(&self, again: bool) {
        if !self.ready.load(Ordering::SeqCst) || self.last_used.lock().unwrap().elapsed() < IDLE_TRIM {
            return;
        }
        let mut trimmed = self.trimmed.lock().unwrap();
        if again || trimmed.is_none_or(|t| t.elapsed() >= IDLE_TRIM) {
            if trimmed.is_none() {
                log("idle: handing memory back to Windows");
            }
            trim_working_set();
            *trimmed = Some(Instant::now());
        }
    }

    /// Saves the snapshot if anything changed since the last save and `SAVE_EVERY` has passed.
    /// `true` if it saved.
    pub fn maybe_save(&self) -> bool {
        if self.watcher_failed() {
            return false; // never save an index a panic may have left half-updated
        }
        let Some(rev) = self.watcher.lock().unwrap().as_ref().map(revision) else {
            return false;
        };
        let (last, when) = *self.saved_at.lock().unwrap();
        let due = save_due(rev, last, self.dirty.load(Ordering::SeqCst)) && when.elapsed() >= SAVE_EVERY;
        if due {
            self.save(rev);
        }
        due
    }

    /// `applied`: [`revision`] as of the index being saved.
    fn save(&self, applied: u64) {
        let Some(path) = &self.snapshot else { return };
        // Held for the whole save: the periodic save and the one at stop must not share the
        // temp file.
        let mut saved = self.saved_at.lock().unwrap();
        let t = Instant::now();
        // A read lock: queries keep running; the watcher waits.
        let res = self.index.read().unwrap().save_snapshot(path);
        match res {
            Ok(()) => {
                log(&format!("snapshot saved in {} ms", t.elapsed().as_millis()));
                *saved = (applied, Instant::now());
                self.dirty.store(false, Ordering::SeqCst);
            }
            Err(e) => {
                log(&format!("snapshot save failed: {e}"));
                // Retried by the next periodic save or at stop, even with no new changes.
                self.dirty.store(true, Ordering::SeqCst);
                // Keep saved.0 unchanged so shutdown() knows the snapshot is still dirty,
                // while bumping the timestamp so periodic saves back off for SAVE_EVERY.
                saved.1 = Instant::now();
            }
        }
    }

    /// Stops following the journals and saves if anything changed since the last save.
    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let w = self.watcher.lock().unwrap().take();
        // No watcher: the load hasn't finished (it saves by itself if it needs to).
        let Some(w) = w else { return };
        if w.failed() {
            return; // a panic may have left the index half-updated: keep the last good snapshot
        }
        // Final count, after every watcher thread has applied its last batch.
        let rereads = w.rereads();
        let rev = w.stop() + rereads;
        if save_due(rev, self.saved_at.lock().unwrap().0, self.dirty.load(Ordering::SeqCst)) {
            self.save(rev);
        }
    }

    pub fn status(&self) -> StatusReply {
        let ix = self.index.read().unwrap();
        let volumes = self
            .drives
            .lock()
            .unwrap()
            .iter()
            .map(|d| VolumeStatus {
                root: format!("{}\\", d.label),
                filesystem: d.filesystem.clone(),
                state: d.state,
                detail: d.detail.clone(),
                entries: ix.volume_index(&d.label).map_or(0, |v| ix.volumes()[v].entries),
            })
            .collect();
        StatusReply {
            service_version: env!("CARGO_PKG_VERSION").to_owned(),
            volumes,
            total_entries: ix.len(),
            memory_bytes: win::private_bytes(),
        }
    }

    /// Runs a query and returns every frame body to send, in order. Built under the read lock
    /// and sent after it's released, so a slow client never holds up the watcher.
    /// The window's type filter counts in one pass: see [`quicksearch_proto::Request::Counts`].
    pub fn counts(&self, r: &CountsRequest) -> Reply {
        self.used();
        let err = |code, message: String| Reply::small(vec![Response::Error(ErrorReply { code, message }).encode()]);
        if !self.ready.load(Ordering::SeqCst) {
            return err(ErrorCode::NotReady, "Quick Search is still reading the drives. Try again in a few seconds.".into());
        }
        let options = QueryOptions { count_only: true, ..r.options };
        let parse = |t: &str| Query::parse(t, options).map_err(|e| err(ErrorCode::BadQuery, e.to_string()));
        let joined = |t: &String| if t.trim().is_empty() { r.base.clone() } else { format!("{} {t}", r.base) };
        if r.types.iter().map(joined).any(|t| t.len() > limits::MAX_QUERY_BYTES) {
            return err(ErrorCode::QueryTooLong, format!("the query is over {} bytes", limits::MAX_QUERY_BYTES));
        }
        let base = match parse(&r.base) {
            Ok(q) => q,
            Err(e) => return e,
        };
        let types = match r.types.iter().map(|t| parse(t)).collect::<Result<Vec<_>, _>>() {
            Ok(v) => v,
            Err(e) => return e,
        };
        let ix = self.index.read().unwrap();
        // A regex option reads each whole text as one pattern: only joining keeps that meaning.
        let split = if options.regex { None } else { ix.count_types(&base, &types) };
        let got = match split {
            Some(got) => got,
            // Joining the texts changes what they mean (see `count_types`): count them joined.
            None => match r.types.iter().map(|t| parse(&joined(t))).collect::<Result<Vec<_>, _>>() {
                Ok(qs) => ix.count_many(&qs),
                Err(e) => return e,
            },
        };
        match got {
            Ok(c) => Reply::small(vec![Response::Counts(c).encode()]),
            Err(e) => err(ErrorCode::BadQuery, e.to_string()),
        }
    }

    pub fn query(&self, r: &QueryRequest) -> Reply {
        self.used();
        let err = |code, message: String| Reply::small(vec![Response::Error(ErrorReply { code, message }).encode()]);
        if !self.ready.load(Ordering::SeqCst) {
            return err(ErrorCode::NotReady, "Quick Search is still reading the drives. Try again in a few seconds.".into());
        }
        if r.text.len() > limits::MAX_QUERY_BYTES {
            return err(ErrorCode::QueryTooLong, format!("the query is over {} bytes", limits::MAX_QUERY_BYTES));
        }
        let q = match Query::parse(&r.text, r.options) {
            Ok(q) => q,
            Err(e) => return err(ErrorCode::BadQuery, e.to_string()),
        };
        let t = Instant::now();
        let ix = self.index.read().unwrap();
        let res = match ix.search(&q, r.sort, r.offset, r.max.min(limits::MAX_ROWS), r.options.count_only) {
            Ok(x) => x,
            Err(e) => return err(ErrorCode::BadQuery, e.to_string()),
        };
        let mut frames = Vec::with_capacity(2 + res.entries.len() / limits::ROWS_PER_BATCH);
        let header = |elapsed: Duration| {
            Response::QueryHeader(QueryHeader {
                total: res.total,
                returned: res.entries.len() as u32,
                elapsed_us: elapsed.as_micros().min(u32::MAX as u128) as u32,
            })
            .encode()
        };
        frames.push(Vec::new()); // the header, once timing is known
        let mut reply = Reply::small(Vec::new());
        let mut batcher = RowBatcher::new();
        let mut size = 0usize;
        let mut over = false;
        // False once the reply outgrows SMALL_REPLY and no big-reply slot is free.
        let mut keep = |body: Vec<u8>, frames: &mut Vec<Vec<u8>>, reply: &mut Reply| {
            size += body.len();
            frames.push(body);
            if size > self.small_reply && reply.slot.is_none() {
                // Take a free slot with a compare-exchange loop: `fetch_update` is deprecated on newer
                // toolchains (CI) and its replacement `try_update` doesn't exist on older ones.
                let mut n = self.big_replies.load(Ordering::SeqCst);
                loop {
                    if n >= BIG_SLOTS {
                        return false;
                    }
                    match self.big_replies.compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                        Ok(_) => break,
                        Err(now) => n = now,
                    }
                }
                reply.slot = Some(self.big_replies.clone());
            }
            true
        };
        for &e in &res.entries {
            if let Some(body) = batcher.push(&ix.row(e, r.fields))
                && !keep(body, &mut frames, &mut reply)
            {
                over = true;
                break;
            }
        }
        if !over && let Some(body) = batcher.finish() {
            over = !keep(body, &mut frames, &mut reply);
        }
        drop(ix);
        if over {
            return err(ErrorCode::NotReady, "Quick Search is busy sending other large results. Try again, or ask for fewer rows.".into());
        }
        frames[0] = header(t.elapsed());
        frames.push(Response::End.encode());
        reply.frames = frames;
        reply
    }
}

/// How far the watcher has changed the index: journal changes applied plus drives read again
/// (a reread replaces a drive without counting as applied changes). Only grows.
fn revision(w: &Watcher) -> u64 {
    w.applied() + w.rereads()
}

/// Whether the snapshot is behind the index: changed since `last_saved` (a [`revision`]) or
/// marked dirty (startup replay, a failed save).
fn save_due(rev: u64, last_saved: u64, dirty: bool) -> bool {
    dirty || rev != last_saved
}

#[cfg(test)]
mod save_tests {
    use super::save_due;

    #[test]
    fn replay_reread_and_failed_saves_are_saved_later() {
        assert!(!save_due(0, 0, false), "nothing changed");
        assert!(save_due(0, 0, true), "replayed at startup, or the first save failed");
        assert!(save_due(1, 0, false), "a drive was read again");
        assert!(save_due(5, 3, false));
    }
}
