//! The column store: every file and folder name on the indexed volumes.
//!
//! One entry per name. Columns are parallel `Vec`s indexed by entry id (`u32`):
//! - `name_off` / `name_len`: the name's bytes in the shared WTF-8 arena `names`
//! - `parent`: the parent folder's entry id ([`NONE`] for a volume root)
//! - `flags`: folder, deleted, moved, hidden, system, and the volume number in the top 3 bits
//! - `size`, `mtime`, `ctime`: compact columns (see `cols.rs`), `None` when not indexed;
//!   `ctime` is also `None` when date created is turned off
//!
//! # Order
//! [`Index::compact`] renumbers entries: the volume roots first, then every live entry sorted by
//! name (the **body**, `body_start..compacted_end`). Searches walk the body front to back and
//! get name-sorted results without sorting. Live changes don't keep that order:
//! - a new entry is appended after the body (the **tail**);
//! - a body entry renamed to a different name gets [`F_MOVED`] and is listed in `moved`;
//! - a deleted entry gets [`F_DELETED`] (a tombstone) wherever it is.
//!
//! A search scans the body (skipping tombstones and moved entries), then the tail and `moved`,
//! and merges those few matches in. Compacting again folds them back and frees deleted entries.
//!
//! # Lookup
//! FRN lookup is a dense `Vec<u32>` per volume indexed by MFT record number (the low 48 bits of
//! the FRN), which is far smaller than a hash map. A record with several names (hard links) has
//! its first entry there and the rest in `extra_links`.

use std::cmp::Ordering;
use std::collections::HashMap;

use quicksearch_proto::wtf8;
use rayon::prelude::*;

use crate::cols::{DateCol, SizeCol};

/// "No entry" in `parent` and the record map.
pub const NONE: u32 = u32::MAX;

pub(crate) const F_DIR: u8 = 1;
pub(crate) const F_DELETED: u8 = 2;
/// A body entry renamed since the last compaction: out of name order, so the body scan skips
/// it and it's searched with the tail through `moved`.
pub(crate) const F_MOVED: u8 = 4;

/// Folder names that mark noise wherever they are: caches, build output, package stores,
/// version control internals. Their contents sort after other matches of the same rank in
/// relevance order (they're never hidden).
pub const NOISE_NAMES: &[&[u8]] = &[
    b"$Recycle.Bin",
    b"node_modules",
    b".git",
    b".svn",
    b".hg",
    b"__pycache__",
    b".cache",
    b".gradle",
    b".nuget",
    b".cargo",
    b".rustup",
    b".vs",
    b"WinSxS",
    b"LocalLow",
    b"Packages",
    b"Cache",
    b"Code Cache",
    b"GPUCache",
    b"CrashDumps",
    b"INetCache",
    b"Temp",
    b"System Volume Information",
];

/// Folder names that mark noise only directly under a drive root, like `C:\Windows`.
pub const NOISE_AT_ROOT: &[&[u8]] =
    &[b"Windows", b"Windows.old", b"$WINDOWS.~BT", b"$WinREAgent", b"ProgramData", b"Recovery", b"$SysReset"];
pub(crate) const F_HIDDEN: u8 = 8;
pub(crate) const F_SYSTEM: u8 = 16;
const VOL_SHIFT: u32 = 5;
/// Most entries the columns grow by at once (matches `win::COMPACT_AT`: see `push_entry_with_meta`).
const COLUMN_GROW_MAX: usize = 8192;
/// Most bytes the name arena grows by at once.
const NAMES_GROW_MAX: usize = 256 << 10;
/// Flags a live change may set from file attributes.
const ATTR_FLAGS: u8 = F_DIR | F_HIDDEN | F_SYSTEM;

/// The volume number lives in 3 bits of `flags`.
pub const MAX_VOLUMES: usize = 8;

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// The NTFS root folder's MFT record number.
pub(crate) const ROOT_RECORD: u64 = 5;
/// Record numbers past this are refused, so a bad journal record can't grow a record map
/// without limit. NTFS can't have more than 2^32 records.
const MAX_RECORD: u64 = u32::MAX as u64;

/// MFT record number from an FRN (the top 16 bits are a sequence number).
#[inline]
pub fn record_of(frn: u64) -> u64 {
    frn & 0x0000_FFFF_FFFF_FFFF
}

fn attr_flags(attributes: u32) -> u8 {
    let mut f = 0;
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        f |= F_DIR;
    }
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        f |= F_HIDDEN;
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        f |= F_SYSTEM;
    }
    f
}

/// Where a volume's index is up to in its USN journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalPos {
    pub id: u64,
    /// The first USN not yet applied.
    pub next_usn: i64,
}

#[derive(Debug)]
pub(crate) struct Volume {
    /// Like `C:`.
    pub(crate) label: String,
    pub(crate) root: u32,
    /// MFT record number → first entry with that record, or [`NONE`].
    pub(crate) record_to_entry: Vec<u32>,
    pub(crate) entries: u64,
    pub(crate) journal: Option<JournalPos>,
}

/// Per-entry metadata filled by the raw `$MFT` reader (M4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EntryMeta {
    pub size: u64,
    /// Last modification time (Windows FILETIME, 100 ns ticks since 1601-01-01 UTC).
    pub mtime: u64,
    /// Creation time (Windows FILETIME).
    pub ctime: u64,
}

/// One change read from a volume's USN journal (or refreshed from its raw MFT record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The record exists with this name and parent: add it, or rename/move it in place.
    /// `created` is set when the journal says the record was (re)created.
    Upsert { frn: u64, parent_frn: u64, name: Vec<u8>, attributes: u32, created: bool },
    /// Full state of an MFT record (from `FSCTL_GET_NTFS_FILE_RECORD`): fresh size, dates,
    /// attributes, and every non-DOS hard link `(parent_frn, name)`.
    SyncRecord { frn: u64, attributes: u32, meta: EntryMeta, links: Vec<(u64, Vec<u8>)> },
    /// The record is gone, with every name it had.
    Delete { frn: u64 },
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Index {
    pub(crate) names: Vec<u8>,
    pub(crate) name_off: Vec<u32>,
    pub(crate) name_len: Vec<u16>,
    pub(crate) parent: Vec<u32>,
    pub(crate) flags: Vec<u8>,
    /// Filled by the `$MFT` reader; `None` costs nothing. 5 bytes per entry.
    pub(crate) size: Option<SizeCol>,
    /// Seconds since 1970, 4 bytes per entry; read back as FILETIME.
    pub(crate) mtime: Option<DateCol>,
    /// Like `mtime`; `None` when date created is turned off.
    pub(crate) ctime: Option<DateCol>,
    /// (volume, MFT record number) → further entries for the same record (hard links),
    /// beyond the first. Keyed like `record_to_entry`: by record number, not the full FRN.
    pub(crate) extra_links: HashMap<(u8, u64), Vec<u32>>,
    pub(crate) volumes: Vec<Volume>,
    /// The sorted body is `body_start..compacted_end`; everything after is the tail.
    pub(crate) body_start: u32,
    pub(crate) compacted_end: u32,
    /// Body entries with [`F_MOVED`].
    pub(crate) moved: Vec<u32>,
    /// Tombstones still taking space in the columns.
    pub(crate) deleted: u64,
    pub(crate) live: u64,
    /// Built lazily by the first path sort; see [`Index::folder_rank`].
    pub(crate) folder_rank: std::sync::OnceLock<FolderRank>,
    /// Bit per entry: a folder in a noise location. Built lazily by the first relevance
    /// search; see [`Index::noise`]. Reset with `folder_rank` on any folder change.
    pub(crate) noise: std::sync::OnceLock<Vec<u64>>,
    /// How often each byte appears in the names. Built by the first search that scans the
    /// names as one block, to pick the rarest byte of the word; it only steers speed, so it is
    /// rebuilt at compaction, not on every change.
    pub(crate) byte_freq: std::sync::OnceLock<Box<[u64; 256]>>,
    /// Folder bits for path words like `\node_modules\`, keyed by (word, match case); see
    /// [`Index::dir_bits`]. Reset with `noise` on any folder change.
    pub(crate) path_bits: std::sync::Mutex<PathBitsCache>,
}

/// (word, match case) → its folder bits.
pub(crate) type PathBitsCache = HashMap<(Vec<u8>, bool), std::sync::Arc<DirBits>>;

/// One bit per entry (the first `len`), set for folders whose path with a `\` added at the end
/// contains a word that itself ends in `\`.
#[derive(Debug)]
pub(crate) struct DirBits {
    pub(crate) len: usize,
    pub(crate) bits: Vec<u64>,
}

impl DirBits {
    /// `Some(true)` if the path of an entry inside folder `p` contains the word; `None` if
    /// `p` is newer than these bits.
    #[inline]
    pub(crate) fn inside(&self, p: u32) -> Option<bool> {
        let i = p as usize;
        (i < self.len).then(|| (self.bits[i / 64] >> (i % 64)) & 1 != 0)
    }
}

/// What a caller needs to know about one volume.
#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub label: String,
    pub entries: u64,
    pub journal: Option<JournalPos>,
}

impl Index {
    pub fn new() -> Self {
        Self::default()
    }

    /// Live entries across all volumes (roots not counted).
    pub fn len(&self) -> u64 {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn volumes(&self) -> Vec<VolumeInfo> {
        self.volumes.iter().map(|v| VolumeInfo { label: v.label.clone(), entries: v.entries, journal: v.journal }).collect()
    }

    /// The volume number for a label like `C:`.
    pub fn volume_index(&self, label: &str) -> Option<usize> {
        self.volumes.iter().position(|v| v.label.eq_ignore_ascii_case(label))
    }

    pub fn set_journal(&mut self, vol: usize, pos: Option<JournalPos>) {
        self.volumes[vol].journal = pos;
    }

    /// Entries added or renamed since the last compaction, plus tombstones. Compact when this
    /// gets large: searches scan the pending ones separately, and tombstones hold memory.
    pub fn churn(&self) -> u64 {
        (self.flags.len() as u64 - self.compacted_end as u64) + self.moved.len() as u64 + self.deleted
    }

    /// Bytes held by the index's own allocations (capacity, not just length).
    pub fn memory_bytes(&self) -> usize {
        fn v<T>(x: &Vec<T>) -> usize {
            x.capacity() * size_of::<T>()
        }
        v(&self.names)
            + v(&self.name_off)
            + v(&self.name_len)
            + v(&self.parent)
            + v(&self.flags)
            + self.size.as_ref().map_or(0, SizeCol::bytes)
            + self.mtime.as_ref().map_or(0, DateCol::bytes)
            + self.ctime.as_ref().map_or(0, DateCol::bytes)
            + v(&self.moved)
            + self.volumes.iter().map(|x| v(&x.record_to_entry)).sum::<usize>()
            + self.extra_links.capacity() * (size_of::<((u8, u64), Vec<u32>)>() + 1)
            + self.extra_links.values().map(v).sum::<usize>()
            + self.folder_rank.get().map_or(0, FolderRank::bytes)
            + self.noise.get().map_or(0, v)
    }

    /// Entry ids in use (roots, body, tail), for benchmarks.
    #[doc(hidden)]
    pub fn flags_len(&self) -> usize {
        self.flags.len()
    }

    /// [`Index::memory_bytes`] split by part, for benchmarks.
    #[doc(hidden)]
    pub fn memory_report(&self) -> Vec<(&'static str, usize)> {
        fn v<T>(x: &Vec<T>) -> usize {
            x.capacity() * size_of::<T>()
        }
        vec![
            ("names", v(&self.names)),
            ("name_off", v(&self.name_off)),
            ("name_len", v(&self.name_len)),
            ("parent", v(&self.parent)),
            ("flags", v(&self.flags)),
            ("size", self.size.as_ref().map_or(0, SizeCol::bytes)),
            ("mtime", self.mtime.as_ref().map_or(0, DateCol::bytes)),
            ("ctime", self.ctime.as_ref().map_or(0, DateCol::bytes)),
            ("record maps", self.volumes.iter().map(|x| v(&x.record_to_entry)).sum::<usize>()),
            (
                "hard links",
                self.extra_links.capacity() * (size_of::<((u8, u64), Vec<u32>)>() + 1) + self.extra_links.values().map(v).sum::<usize>(),
            ),
            ("folder rank", self.folder_rank.get().map_or(0, FolderRank::bytes)),
            ("noise", self.noise.get().map_or(0, v)),
        ]
    }

    // ---- Reading entries ---------------------------------------------------------------

    #[inline]
    pub fn name(&self, e: u32) -> &[u8] {
        let off = self.name_off[e as usize] as usize;
        &self.names[off..off + self.name_len[e as usize] as usize]
    }

    #[inline]
    pub fn is_dir(&self, e: u32) -> bool {
        self.flags[e as usize] & F_DIR != 0
    }

    /// Size and date modified are indexed (date created may be off: see [`Index::has_ctime`]).
    #[inline]
    pub fn has_metadata(&self) -> bool {
        self.size.is_some() && self.mtime.is_some()
    }

    #[inline]
    pub fn has_ctime(&self) -> bool {
        self.ctime.is_some()
    }

    /// Drops the date created column (the setting was turned off). Frees its memory at once.
    pub fn drop_ctime(&mut self) {
        self.ctime = None;
    }

    #[inline]
    pub fn size(&self, e: u32) -> Option<u64> {
        self.size.as_ref().map(|c| c.get(e as usize))
    }

    /// FILETIME, to the second.
    #[inline]
    pub fn mtime(&self, e: u32) -> Option<u64> {
        self.mtime.as_ref().map(|c| c.get(e as usize))
    }

    /// FILETIME, to the second.
    #[inline]
    pub fn ctime(&self, e: u32) -> Option<u64> {
        self.ctime.as_ref().map(|c| c.get(e as usize))
    }

    /// Initializes the `size` and `mtime` columns, and `ctime` if `with_ctime` (zero-filled for
    /// any existing entries such as volume roots) if they are not already present.
    pub fn ensure_metadata(&mut self, with_ctime: bool) {
        let n = self.flags.len();
        if self.size.is_none() {
            self.size = Some(SizeCol::zeros(n));
        }
        if self.mtime.is_none() {
            self.mtime = Some(DateCol::zeros(n));
        }
        if with_ctime && self.ctime.is_none() {
            self.ctime = Some(DateCol::zeros(n));
        }
    }

    /// Not deleted and not a volume root.
    #[inline]
    pub(crate) fn is_live(&self, e: u32) -> bool {
        self.flags[e as usize] & F_DELETED == 0 && self.parent[e as usize] != NONE
    }

    #[inline]
    pub(crate) fn vol_of(&self, e: u32) -> usize {
        (self.flags[e as usize] >> VOL_SHIFT) as usize
    }

    pub fn parent(&self, e: u32) -> Option<u32> {
        match self.parent[e as usize] {
            NONE => None,
            p => Some(p),
        }
    }

    /// Writes the entry's full path (WTF-8) into `out`, replacing its contents. A volume root
    /// is `C:\`; anything else is `C:\folder\name`.
    pub fn path_into(&self, e: u32, out: &mut Vec<u8>) {
        out.clear();
        // Collect the chain bottom-up, then write it top-down. NTFS can't make parent loops,
        // but a bad journal record could, so cap the depth.
        let mut chain = [0u32; 256];
        let mut n = 0;
        let mut cur = e;
        loop {
            if n == chain.len() {
                break;
            }
            chain[n] = cur;
            n += 1;
            match self.parent[cur as usize] {
                NONE => break,
                p => cur = p,
            }
        }
        for (k, &id) in chain[..n].iter().rev().enumerate() {
            if k > 0 && out.last() != Some(&b'\\') {
                out.push(b'\\');
            }
            out.extend_from_slice(self.name(id));
        }
        if n == 1 {
            out.push(b'\\'); // "C:" → "C:\"
        }
    }

    pub fn path(&self, e: u32) -> Vec<u8> {
        let mut v = Vec::new();
        self.path_into(e, &mut v);
        v
    }

    /// The first entry for a record number, or [`NONE`].
    #[inline]
    fn lookup(&self, vol: usize, rec: u64) -> u32 {
        self.volumes[vol].record_to_entry.get(rec as usize).copied().unwrap_or(NONE)
    }

    /// Every live entry for an FRN on a volume: the first, then any hard links.
    pub fn entries_for_frn(&self, vol: usize, frn: u64) -> Vec<u32> {
        if vol >= self.volumes.len() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let first = self.lookup(vol, record_of(frn));
        if first != NONE {
            out.push(first);
        }
        if let Some(more) = self.extra_links.get(&(vol as u8, record_of(frn))) {
            out.extend_from_slice(more);
        }
        out.retain(|&e| self.is_live(e));
        out
    }

    // ---- Live changes ------------------------------------------------------------------

    /// Applies journal changes for one volume. Returns true if anything changed.
    pub fn apply(&mut self, vol: usize, changes: &[Change]) -> bool {
        let mut any = false;
        for c in changes {
            any |= match c {
                Change::Upsert { frn, parent_frn, name, attributes, created } => {
                    self.upsert(vol, *frn, *parent_frn, name, *attributes, *created)
                }
                Change::SyncRecord { frn, attributes, meta, links } => self.sync_record(vol, *frn, *attributes, *meta, links),
                Change::Delete { frn } => self.delete_record(vol, *frn),
            };
        }
        any
    }

    /// Reconciles one MFT record's complete state (attributes, size, timestamps, and all
    /// non-DOS hard links) into the index. Preserves existing entry IDs in place whenever
    /// possible so directory children keep valid `parent` links.
    fn sync_record(&mut self, vol: usize, frn: u64, attributes: u32, meta: EntryMeta, links: &[(u64, Vec<u8>)]) -> bool {
        let rec = record_of(frn);
        if rec == ROOT_RECORD || rec > MAX_RECORD {
            return false;
        }
        let root = self.volumes[vol].root;
        let attrs = attr_flags(attributes);
        let new_links: Vec<(u32, &[u8])> = links
            .iter()
            .filter(|(_, name)| !name.is_empty() && name.len() <= u16::MAX as usize)
            .map(|(pfrn, name)| {
                let p = match self.lookup(vol, record_of(*pfrn)) {
                    NONE => root,
                    p => p,
                };
                (p, name.as_slice())
            })
            .collect();

        if new_links.is_empty() {
            return self.delete_record(vol, frn);
        }

        let old_ids = self.entries_for_frn(vol, rec);
        let mut old_used = vec![false; old_ids.len()];
        let mut new_matched: Vec<Option<u32>> = vec![None; new_links.len()];
        let mut changed = false;

        // Pass 1: exact (parent, name) matches keep their entry ID untouched.
        for (ni, &(p, name)) in new_links.iter().enumerate() {
            for (oi, &e) in old_ids.iter().enumerate() {
                if old_used[oi] {
                    continue;
                }
                let p_eff = if p == e { root } else { p };
                if self.parent[e as usize] == p_eff && self.name(e) == name {
                    old_used[oi] = true;
                    new_matched[ni] = Some(e);
                    changed |= self.update_entry_meta(e, attrs, meta);
                    break;
                }
            }
        }

        // Pass 2: pair remaining unmatched links 1-to-1 with unmatched old IDs (renames/moves).
        for (ni, &(p, name)) in new_links.iter().enumerate() {
            if new_matched[ni].is_some() {
                continue;
            }
            if let Some(oi) = old_used.iter().position(|&u| !u) {
                old_used[oi] = true;
                let e = old_ids[oi];
                let i = e as usize;
                let p_eff = if p == e { root } else { p };
                if self.name(e) != name {
                    self.rename(e, name);
                }
                if (self.flags[i] | attrs) & F_DIR != 0 {
                    self.reset_folder_caches();
                }
                self.parent[i] = p_eff;
                self.update_entry_meta(e, attrs, meta);
                new_matched[ni] = Some(e);
                changed = true;
            }
        }

        // Tombstone any old links that no longer exist.
        for (oi, &e) in old_ids.iter().enumerate() {
            if !old_used[oi] {
                self.tombstone(e);
                changed = true;
            }
        }

        // Push any newly added hard links.
        let mut final_ids = Vec::with_capacity(new_links.len());
        let flags = attrs | ((vol as u8) << VOL_SHIFT);
        for (ni, &(p, name)) in new_links.iter().enumerate() {
            if let Some(e) = new_matched[ni] {
                final_ids.push(e);
            } else {
                let id = self.push_entry_with_meta(name, p, flags, meta);
                self.volumes[vol].entries += 1;
                self.live += 1;
                if attrs & F_DIR != 0 {
                    self.reset_folder_ranks();
                }
                final_ids.push(id);
                changed = true;
            }
        }

        // Update record_to_entry and extra_links.
        let map = &mut self.volumes[vol].record_to_entry;
        if map.len() <= rec as usize {
            let want = rec as usize + 1;
            if map.capacity() < want {
                map.reserve_exact((want - map.len()).max((map.len() / 16).min(COLUMN_GROW_MAX)));
            }
            map.resize(want, NONE);
        }
        map[rec as usize] = final_ids[0];
        if final_ids.len() > 1 {
            self.extra_links.insert((vol as u8, rec), final_ids[1..].to_vec());
        } else {
            self.extra_links.remove(&(vol as u8, rec));
        }

        changed
    }

    fn update_entry_meta(&mut self, e: u32, attrs: u8, meta: EntryMeta) -> bool {
        let i = e as usize;
        let mut changed = false;
        if self.flags[i] & ATTR_FLAGS != attrs {
            if (self.flags[i] ^ attrs) & F_DIR != 0 {
                self.reset_folder_caches();
            } else if attrs & F_DIR != 0 {
                self.reset_folder_ranks();
            }
            self.flags[i] = (self.flags[i] & !ATTR_FLAGS) | attrs;
            changed = true;
        }
        // `set` compares the stored (rounded) values, so a sub-second change isn't a change.
        if let Some(c) = &mut self.size {
            changed |= c.set(i, meta.size);
        }
        if let Some(c) = &mut self.mtime {
            changed |= c.set(i, meta.mtime);
        }
        if let Some(c) = &mut self.ctime {
            changed |= c.set(i, meta.ctime);
        }
        changed
    }

    fn upsert(&mut self, vol: usize, frn: u64, parent_frn: u64, name: &[u8], attributes: u32, created: bool) -> bool {
        let rec = record_of(frn);
        if rec == ROOT_RECORD || rec > MAX_RECORD || name.is_empty() || name.len() > u16::MAX as usize {
            return false;
        }
        let root = self.volumes[vol].root;
        let p = match self.lookup(vol, record_of(parent_frn)) {
            NONE => root,
            p => p,
        };
        let attrs = attr_flags(attributes);
        let e = self.lookup(vol, rec);

        if e == NONE {
            let flags = attrs | ((vol as u8) << VOL_SHIFT);
            let id = self.push_entry(name, p, flags);
            let map = &mut self.volumes[vol].record_to_entry;
            if map.len() <= rec as usize {
                let want = rec as usize + 1;
                if map.capacity() < want {
                    map.reserve_exact((want - map.len()).max((map.len() / 16).min(COLUMN_GROW_MAX)));
                }
                map.resize(want, NONE);
            }
            map[rec as usize] = id;
            self.volumes[vol].entries += 1;
            self.live += 1;
            if attrs & F_DIR != 0 {
                self.reset_folder_ranks();
            }
            return true;
        }

        let p = if p == e { root } else { p }; // a folder can't be its own parent
        let same_name = self.name(e) == name;
        let i = e as usize;
        if same_name && self.parent[i] == p && self.flags[i] & ATTR_FLAGS == attrs {
            return false; // a repeat (reasons pile up until the file is closed)
        }
        // A hard-linked file reports whichever name it was opened by. If that's one of its
        // other names, nothing changed. (M2 can't tell which link a rename moved: M4 reads
        // every name from the record.)
        if !created
            && let Some(more) = self.extra_links.get(&(vol as u8, rec))
            && more.iter().any(|&x| self.parent[x as usize] == p && self.name(x) == name)
        {
            return false;
        }
        if created {
            // The record was reused while we still had its old occupant: the journal order
            // guarantees a delete came first, so this only heals a missed one. Its other names
            // (hard links) belonged to the old file.
            self.drop_extra_links(vol, rec);
        }
        if !same_name {
            self.rename(e, name);
        }
        if (self.flags[i] | attrs) & F_DIR != 0 {
            self.reset_folder_caches();
        }
        self.parent[i] = p;
        self.flags[i] = (self.flags[i] & !ATTR_FLAGS) | attrs;
        true
    }

    fn drop_extra_links(&mut self, vol: usize, rec: u64) {
        if let Some(more) = self.extra_links.remove(&(vol as u8, rec)) {
            for e in more {
                self.tombstone(e);
            }
        }
    }

    fn tombstone(&mut self, e: u32) {
        let i = e as usize;
        if self.flags[i] & F_DELETED != 0 || self.parent[i] == NONE {
            return;
        }
        if self.flags[i] & F_DIR != 0 {
            self.reset_folder_ranks();
        }
        self.flags[i] |= F_DELETED;
        let vol = self.vol_of(e);
        self.volumes[vol].entries -= 1;
        self.live -= 1;
        self.deleted += 1;
    }

    fn delete_record(&mut self, vol: usize, frn: u64) -> bool {
        let rec = record_of(frn);
        if rec == ROOT_RECORD {
            return false;
        }
        let first = self.lookup(vol, rec);
        let had_links = self.extra_links.contains_key(&(vol as u8, rec));
        if first == NONE && !had_links {
            return false;
        }
        if first != NONE {
            self.volumes[vol].record_to_entry[rec as usize] = NONE;
            self.tombstone(first);
        }
        self.drop_extra_links(vol, rec);
        true
    }

    // ---- Loading -----------------------------------------------------------------------

    /// Starts loading a new volume. Push its records, then call [`VolumeLoader::finish`].
    /// `label` is like `C:`.
    pub fn load_volume(&mut self, label: &str) -> VolumeLoader<'_> {
        let vol = self.volumes.len();
        assert!(vol < MAX_VOLUMES, "more than {MAX_VOLUMES} volumes");
        let names_before = self.names.len();
        let root = self.push_entry(label.as_bytes(), NONE, F_DIR | ((vol as u8) << VOL_SHIFT));
        self.volumes.push(Volume { label: label.to_owned(), root, record_to_entry: Vec::new(), entries: 0, journal: None });
        VolumeLoader::new(self, vol, root, names_before, true)
    }

    /// Drops everything indexed for a volume (freeing it) and starts loading it again, keeping
    /// its volume number. Used when its journal was reset or wrapped.
    pub fn reload_volume(&mut self, vol: usize) -> VolumeLoader<'_> {
        for e in 0..self.flags.len() as u32 {
            if self.vol_of(e) == vol {
                self.tombstone(e);
            }
        }
        let v = &mut self.volumes[vol];
        v.record_to_entry = Vec::new();
        v.journal = None;
        self.extra_links.retain(|&(v, _), _| v as usize != vol);
        self.compact();
        let start = self.flags.len() as u32;
        let names_before = self.names.len();
        VolumeLoader::new(self, vol, start, names_before, false)
    }

    fn push_entry(&mut self, name: &[u8], parent: u32, flags: u8) -> u32 {
        self.push_entry_with_meta(name, parent, flags, EntryMeta::default())
    }

    fn push_entry_with_meta(&mut self, name: &[u8], parent: u32, flags: u8, meta: EntryMeta) -> u32 {
        let id = u32::try_from(self.flags.len()).ok().filter(|&i| i != NONE).expect("index over 4G entries");
        let off = u32::try_from(self.names.len()).expect("name arena over 4 GiB");
        if self.flags.len() == self.flags.capacity() {
            // Columns are built at their exact size, so the default doubling would add ~40-90 MB
            // for the first live change. Grow by 1/16, at most 8192: the index compacts (and
            // rebuilds every column at its exact size) once 8192 changes pile up, so more room
            // than that is never used.
            let more = (self.flags.len() / 16).clamp(1024, COLUMN_GROW_MAX);
            self.name_off.reserve_exact(more);
            self.name_len.reserve_exact(more);
            self.parent.reserve_exact(more);
            self.flags.reserve_exact(more);
            if let Some(c) = &mut self.size {
                c.reserve_exact(more);
            }
            if let Some(c) = &mut self.mtime {
                c.reserve_exact(more);
            }
            if let Some(c) = &mut self.ctime {
                c.reserve_exact(more);
            }
        }
        grow_names(&mut self.names, name.len());
        self.names.extend_from_slice(name);
        self.name_off.push(off);
        self.name_len.push(name.len() as u16);
        self.parent.push(parent);
        self.flags.push(flags);
        if let Some(c) = &mut self.size {
            c.push(meta.size);
        }
        if let Some(c) = &mut self.mtime {
            c.push(meta.mtime);
        }
        if let Some(c) = &mut self.ctime {
            c.push(meta.ctime);
        }
        id
    }

    /// Renumbers every entry so ids follow name order: volume roots first (root of volume `v`
    /// gets id `v`), then live entries sorted by name. Searches then walk every column front to
    /// back, and tombstones are dropped, which frees their memory. Parallel sort; ~0.2 s for 2M.
    pub fn compact(&mut self) {
        let n = self.flags.len();
        let mut order: Vec<u32> = (0..n as u32).into_par_iter().filter(|&e| self.is_live(e)).collect();
        order.par_sort_unstable_by(|&a, &b| cmp_name(self.name(a), self.name(b)).then(a.cmp(&b)));
        let roots: Vec<u32> = self.volumes.iter().map(|v| v.root).collect();

        let mut new_of = vec![NONE; n];
        for (k, &old) in roots.iter().chain(&order).enumerate() {
            new_of[old as usize] = k as u32;
        }
        let keep = roots.len() + order.len();

        // Equal names sit next to each other in name order: each run is stored once and its
        // entries share the bytes (about 40% of all name bytes are repeats like "index.js").
        let ids = || roots.iter().chain(&order);
        let mut arena = 0usize;
        let mut prev: &[u8] = &[];
        for &e in ids() {
            let n = self.name(e);
            if n != prev || arena == 0 {
                arena += n.len();
            }
            prev = n;
        }
        let mut names = Vec::with_capacity(arena + 64);
        let mut name_off = Vec::with_capacity(keep);
        let mut name_len = Vec::with_capacity(keep);
        let mut parent = Vec::with_capacity(keep);
        let mut flags = Vec::with_capacity(keep);
        let mut last: Option<(usize, usize)> = None; // (offset, length) of the previous name
        for &old in ids() {
            let o = old as usize;
            let n = self.name(old);
            match last {
                Some((off, len)) if len == n.len() && &names[off..off + len] == n => name_off.push(off as u32),
                _ => {
                    last = Some((names.len(), n.len()));
                    name_off.push(names.len() as u32);
                    names.extend_from_slice(n);
                }
            }
            name_len.push(self.name_len[o]);
            parent.push(match self.parent[o] {
                NONE => NONE,
                // An entry whose folder was deleted hangs off its volume root, so a path is
                // never `file.txt\` with no drive.
                p => match new_of[p as usize] {
                    NONE => self.vol_of(old) as u32,
                    np => np,
                },
            });
            flags.push(self.flags[o] & !F_MOVED);
        }
        if let Some(c) = &mut self.size {
            *c = c.permuted(ids());
        }
        if let Some(c) = &mut self.mtime {
            *c = c.permuted(ids());
        }
        if let Some(c) = &mut self.ctime {
            *c = c.permuted(ids());
        }

        for v in &mut self.volumes {
            v.root = new_of[v.root as usize];
            for slot in &mut v.record_to_entry {
                if *slot != NONE {
                    *slot = new_of[*slot as usize];
                }
            }
        }
        self.extra_links.retain(|_, links| {
            links.retain_mut(|e| {
                *e = new_of[*e as usize];
                *e != NONE
            });
            !links.is_empty()
        });
        self.extra_links.shrink_to_fit();

        self.names = names;
        self.name_off = name_off;
        self.name_len = name_len;
        self.parent = parent;
        self.flags = flags;
        self.body_start = roots.len() as u32;
        self.compacted_end = keep as u32;
        self.moved = Vec::new();
        self.deleted = 0;
        self.byte_freq = std::sync::OnceLock::new();
        self.reset_folder_caches();
    }

    /// Gives `e` a new name. In the body, a name that only changes ASCII case (same length,
    /// same order) is rewritten in place; any other new name goes to the end of the arena and
    /// the entry is marked moved. So the names of the body's unmoved entries stay in id order
    /// in the arena, which lets a search scan them as one block ([`Index::body_in_order`]).
    fn rename(&mut self, e: u32, name: &[u8]) {
        let i = e as usize;
        let in_body = e >= self.body_start && e < self.compacted_end && self.flags[i] & F_MOVED == 0;
        // Shared with an equal neighbour's name: rewriting it would rename that one too.
        let shared = |j: u32| j >= self.body_start && j < self.compacted_end && self.name_off[j as usize] == self.name_off[i];
        if in_body && cmp_name(self.name(e), name) == Ordering::Equal && !shared(e.wrapping_sub(1)) && !shared(e + 1) {
            let off = self.name_off[i] as usize;
            self.names[off..off + name.len()].copy_from_slice(name);
            return;
        }
        let off = u32::try_from(self.names.len()).expect("name arena over 4 GiB");
        grow_names(&mut self.names, name.len());
        self.names.extend_from_slice(name);
        self.name_off[i] = off;
        self.name_len[i] = name.len() as u16;
        if in_body {
            self.flags[i] |= F_MOVED;
            self.moved.push(e);
        }
    }

    /// True if two neighbours in the body have equal names stored twice (an index compacted by
    /// a version before names were shared).
    pub(crate) fn has_unshared_repeats(&self) -> bool {
        (self.body_start.saturating_add(1)..self.compacted_end).any(|e| {
            let (a, b) = ((e - 1) as usize, e as usize);
            (self.flags[a] | self.flags[b]) & F_MOVED == 0 && self.name_off[a] != self.name_off[b] && self.name(e - 1) == self.name(e)
        })
    }

    /// True if the body's unmoved entries have their names in id order in the arena, none
    /// overlapping, except that equal neighbours may share one copy. Always true after
    /// [`Index::compact`]; an older snapshot may break it.
    pub(crate) fn body_in_order(&self) -> bool {
        let (mut start, mut end) = (usize::MAX, 0usize);
        for e in self.body_start..self.compacted_end {
            let i = e as usize;
            if self.flags[i] & F_MOVED != 0 {
                continue;
            }
            let off = self.name_off[i] as usize;
            let len = self.name_len[i] as usize;
            if off == start && off + len == end {
                continue; // shares the previous name
            }
            if off < end {
                return false;
            }
            (start, end) = (off, off + len);
        }
        true
    }

    /// Drops what's derived from folder names and parents. Called when a folder is renamed or
    /// moved, or entries are renumbered.
    pub(crate) fn reset_folder_caches(&mut self) {
        self.reset_folder_ranks();
        self.path_bits = Default::default();
    }

    /// Called when a folder is created or deleted. Folder paths stay valid then: a new folder
    /// is past the end of every [`DirBits`] (so its entries build their paths), and a deleted
    /// one is never searched.
    pub(crate) fn reset_folder_ranks(&mut self) {
        self.folder_rank = std::sync::OnceLock::new();
        self.noise = std::sync::OnceLock::new();
    }

    /// See [`DirBits`]. `word` ends in `\` and is lowercase ASCII unless `case`. A match in an
    /// entry's path can't end inside its name (names have no `\`), so it ends at the `\` after
    /// some folder: the entry's path contains `word` exactly when its parent's bit is set.
    /// Each folder's bit is its parent's bit or "its path + `\` ends with `word`", so one walk
    /// over the folders (a few ms) answers it for every entry, and the result is kept.
    pub(crate) fn dir_bits(&self, word: &[u8], case: bool) -> std::sync::Arc<DirBits> {
        let key = (word.to_vec(), case);
        if let Some(b) = self.path_bits.lock().unwrap().get(&key) {
            return b.clone();
        }
        let n = self.flags.len();
        // 0 unknown, 1 no, 2 yes, 3 visiting (breaks parent cycles)
        let mut state = vec![0u8; n];
        let mut stack = Vec::new();
        for e in 0..n as u32 {
            if self.flags[e as usize] & F_DIR == 0 || state[e as usize] != 0 {
                continue;
            }
            let mut x = e;
            loop {
                let i = x as usize;
                if state[i] != 0 {
                    break;
                }
                state[i] = 3;
                stack.push(x);
                match self.parent[i] {
                    NONE => break,
                    p => x = p,
                }
            }
            while let Some(x) = stack.pop() {
                let p = self.parent[x as usize];
                let up = p != NONE && state[p as usize] == 2;
                state[x as usize] = if up || self.dir_ends_with(x, word, case) { 2 } else { 1 };
            }
        }
        let mut bits = vec![0u64; n.div_ceil(64)];
        for (i, &s) in state.iter().enumerate() {
            if s == 2 {
                bits[i / 64] |= 1 << (i % 64);
            }
        }
        let b = std::sync::Arc::new(DirBits { len: n, bits });
        let mut cache = self.path_bits.lock().unwrap();
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, b.clone());
        b
    }

    /// True if folder `x`'s path with a `\` at the end ends with `word`, read from the end
    /// up the parents, so only as many names as `word` covers.
    fn dir_ends_with(&self, x: u32, word: &[u8], case: bool) -> bool {
        // Bytes of `word` still to match, from its end.
        let mut k = word.len();
        let mut cur = x;
        for _ in 0..256 {
            let name = self.name(cur);
            // A volume root's path is `C:\` whether or not its stored name ends in `\`.
            let sep: &[u8] = if name.ends_with(b"\\") { b"" } else { b"\\" };
            for &b in sep.iter().chain(name.iter().rev()) {
                if k == 0 {
                    return true;
                }
                k -= 1;
                if word[k] != if case { b } else { b.to_ascii_lowercase() } {
                    return false;
                }
            }
            match self.parent[cur as usize] {
                NONE => return k == 0,
                p => cur = p,
            }
        }
        false
    }

    /// True if `e` is in a noise location (or is one): see [`NOISE_NAMES`] and
    /// [`NOISE_AT_ROOT`]. Relevance order puts these after everything else in the same rank.
    #[inline]
    pub(crate) fn is_noise(&self, e: u32) -> bool {
        let bits = self.noise();
        let bit = |x: u32| bits.get(x as usize / 64).is_some_and(|w| (w >> (x % 64)) & 1 != 0);
        if bit(e) {
            return true;
        }
        match self.parent[e as usize] {
            NONE => false,
            p => bit(p),
        }
    }

    /// One bit per entry, set for folders in noise locations. Only folders are walked
    /// (about a tenth of the entries), each once, so it's a few ms for 2M entries.
    pub(crate) fn noise(&self) -> &[u64] {
        self.noise.get_or_init(|| {
            let n = self.flags.len();
            // 0 unknown, 1 clean, 2 noise, 3 visiting (breaks parent cycles in O(cycle length))
            let mut state = vec![0u8; n];
            let mut stack = Vec::new();
            for e in 0..n as u32 {
                if self.flags[e as usize] & F_DIR == 0 || state[e as usize] != 0 {
                    continue;
                }
                // Walk up to a known folder, then resolve back down.
                let mut x = e;
                loop {
                    let i = x as usize;
                    if state[i] != 0 {
                        break;
                    }
                    let p = self.parent[i];
                    if p == NONE {
                        state[i] = 1; // a volume root
                        break;
                    }
                    state[i] = 3;
                    stack.push(x);
                    x = p;
                }
                while let Some(x) = stack.pop() {
                    let i = x as usize;
                    let p = self.parent[i];
                    let parent_noise = state[p as usize] == 2;
                    let at_root = self.parent[p as usize] == NONE;
                    let name = self.name(x);
                    let noisy = parent_noise
                        || NOISE_NAMES.iter().any(|w| name.eq_ignore_ascii_case(w))
                        || (at_root && NOISE_AT_ROOT.iter().any(|w| name.eq_ignore_ascii_case(w)));
                    state[i] = if noisy { 2 } else { 1 };
                }
            }
            let mut bits = vec![0u64; n.div_ceil(64)];
            for (i, &s) in state.iter().enumerate() {
                if s == 2 {
                    bits[i / 64] |= 1 << (i % 64);
                }
            }
            bits
        })
    }

    pub(crate) fn folder_rank(&self) -> &FolderRank {
        self.folder_rank.get_or_init(|| {
            let n = self.flags.len();
            let is_folder = |e: usize| self.flags[e] & F_DIR != 0 && self.flags[e] & F_DELETED == 0;
            let mut bits = vec![0u64; n.div_ceil(64)];
            for e in (0..n).filter(|&e| is_folder(e)) {
                bits[e / 64] |= 1 << (e % 64);
            }
            let mut prefix = Vec::with_capacity(bits.len());
            let mut count = 0u32;
            for w in &bits {
                prefix.push(count);
                count += w.count_ones();
            }
            let mut dirs: Vec<(Vec<u8>, u32)> =
                (0..n as u32).into_par_iter().filter(|&e| is_folder(e as usize)).map(|e| (self.path(e), e)).collect();
            dirs.par_sort_unstable_by(|a, b| cmp_name(&a.0, &b.0).then(a.1.cmp(&b.1)));
            let mut fr = FolderRank { bits, prefix, ranks: vec![0; count as usize] };
            for (k, (_, e)) in dirs.iter().enumerate() {
                let slot = fr.slot(*e).expect("a folder has a slot");
                fr.ranks[slot] = k as u32;
            }
            fr
        })
    }
}

/// Each folder's position among all folders sorted by full path. Built on the first path sort,
/// then kept until a folder changes. Only folders take a slot: a bit per entry says which ones
/// are folders, and a running count per 64 entries finds a folder's slot without a hash map
/// (~1.4 MB for 2.3M entries instead of 9 MB).
#[derive(Debug)]
pub(crate) struct FolderRank {
    bits: Vec<u64>,
    /// Folders before each 64-entry word.
    prefix: Vec<u32>,
    ranks: Vec<u32>,
}

impl FolderRank {
    #[inline]
    fn slot(&self, e: u32) -> Option<usize> {
        let w = e as usize >> 6;
        let bit = 1u64 << (e & 63);
        let word = *self.bits.get(w)?;
        (word & bit != 0).then(|| (self.prefix[w] + (word & (bit - 1)).count_ones()) as usize)
    }

    /// The folder's rank, or `u32::MAX` if `e` isn't a folder this was built with.
    #[inline]
    pub(crate) fn get(&self, e: u32) -> u32 {
        self.slot(e).map_or(u32::MAX, |s| self.ranks[s])
    }

    fn bytes(&self) -> usize {
        self.bits.capacity() * 8 + self.prefix.capacity() * 4 + self.ranks.capacity() * 4
    }
}

/// Makes room for `n` more name bytes, growing the arena by 1/16 (at most 256 KiB) rather than
/// doubling it.
fn grow_names(names: &mut Vec<u8>, n: usize) {
    if names.capacity() - names.len() < n {
        names.reserve_exact((names.len() / 16).clamp(64 << 10, NAMES_GROW_MAX).max(n));
    }
}

/// Case-insensitive name order: ASCII letters fold, other bytes compare as they are.
pub(crate) fn cmp_name(a: &[u8], b: &[u8]) -> Ordering {
    let n = a.len().min(b.len());
    for i in 0..n {
        let (x, y) = (a[i].to_ascii_lowercase(), b[i].to_ascii_lowercase());
        if x != y {
            return x.cmp(&y);
        }
    }
    a.len().cmp(&b.len())
}

/// Loads one volume's records. Created by [`Index::load_volume`] or [`Index::reload_volume`].
#[derive(Debug)]
pub struct VolumeLoader<'a> {
    index: &'a mut Index,
    vol: usize,
    /// First id this loader added (the root, for a new volume). Rolled back to on failure.
    start: u32,
    /// First id of a pushed record.
    first: u32,
    /// Arena length before this loader, for rolling back.
    names_before: usize,
    new_volume: bool,
    /// Set by `finish`. A loader dropped without it (the read failed partway) removes
    /// everything it added, so no half-read volume is left in the index.
    done: bool,
    /// Parent FRN per new entry, resolved to entry ids in `finish`.
    parent_frns: Vec<u64>,
    frns: Vec<u64>,
    utf8: Vec<u8>,
}

impl<'a> VolumeLoader<'a> {
    fn new(index: &'a mut Index, vol: usize, start: u32, names_before: usize, new_volume: bool) -> Self {
        let first = if new_volume { start + 1 } else { start };
        VolumeLoader {
            index,
            vol,
            start,
            first,
            names_before,
            new_volume,
            done: false,
            parent_frns: Vec::new(),
            frns: Vec::new(),
            utf8: Vec::new(),
        }
    }

    /// The volume number being loaded.
    pub fn volume(&self) -> usize {
        self.vol
    }

    /// Enables the `size` and `mtime` columns for this index, and `ctime` if `with_ctime`.
    pub fn enable_metadata(&mut self, with_ctime: bool) {
        self.index.ensure_metadata(with_ctime);
    }

    /// Reserve room for about `n` records with about `name_bytes` of names.
    pub fn reserve(&mut self, n: usize, name_bytes: usize) {
        let ix = &mut *self.index;
        ix.names.reserve(name_bytes);
        ix.name_off.reserve(n);
        ix.name_len.reserve(n);
        ix.parent.reserve(n);
        ix.flags.reserve(n);
        if let Some(c) = &mut ix.size {
            c.reserve(n);
        }
        if let Some(c) = &mut ix.mtime {
            c.reserve(n);
        }
        if let Some(c) = &mut ix.ctime {
            c.reserve(n);
        }
        self.parent_frns.reserve(n);
        self.frns.reserve(n);
    }

    /// Adds one name. `name` is UTF-16 straight from NTFS. A second call with the same FRN adds
    /// a hard link.
    pub fn push(&mut self, frn: u64, parent_frn: u64, name: &[u16], attributes: u32) {
        let mut buf = std::mem::take(&mut self.utf8);
        buf.clear();
        wtf8::from_wide(name, &mut buf);
        self.push_wtf8(frn, parent_frn, &buf, attributes);
        self.utf8 = buf;
    }

    /// Like [`push`](Self::push), with `size`, `mtime` and `ctime` (M4).
    pub fn push_with_meta(&mut self, frn: u64, parent_frn: u64, name: &[u16], attributes: u32, meta: EntryMeta) {
        let mut buf = std::mem::take(&mut self.utf8);
        buf.clear();
        wtf8::from_wide(name, &mut buf);
        self.push_wtf8_with_meta(frn, parent_frn, &buf, attributes, meta);
        self.utf8 = buf;
    }

    /// Like [`push`](Self::push), with the name already in WTF-8.
    pub fn push_wtf8(&mut self, frn: u64, parent_frn: u64, name: &[u8], attributes: u32) {
        self.push_wtf8_with_meta(frn, parent_frn, name, attributes, EntryMeta::default());
    }

    /// Like [`push_wtf8`](Self::push_wtf8), with `size`, `mtime` and `ctime` (M4).
    pub fn push_wtf8_with_meta(&mut self, frn: u64, parent_frn: u64, name: &[u8], attributes: u32, meta: EntryMeta) {
        if record_of(frn) == ROOT_RECORD || record_of(frn) > MAX_RECORD || name.len() > u16::MAX as usize {
            return; // the root already exists, named after the volume
        }
        let flags = attr_flags(attributes) | ((self.vol as u8) << VOL_SHIFT);
        self.index.push_entry_with_meta(name, NONE, flags, meta);
        self.parent_frns.push(parent_frn);
        self.frns.push(frn);
    }

    /// Links parents, builds the record map, then compacts. Returns the entry count.
    pub fn finish(self) -> u64 {
        self.finish_inner(true)
    }

    /// Like [`finish`](Self::finish), but leaves the new entries in the tail. Call
    /// [`Index::compact`] once after loading several volumes.
    pub fn finish_deferred(self) -> u64 {
        self.finish_inner(false)
    }

    fn finish_inner(mut self, compact: bool) -> u64 {
        self.done = true;
        let (vol, first) = (self.vol, self.first);
        let frns = std::mem::take(&mut self.frns);
        let parent_frns = std::mem::take(&mut self.parent_frns);
        let index = &mut *self.index;
        let count = frns.len();

        // Record map, sized to the highest record number of an entry. Parent FRNs don't count:
        // a bogus parent number must not grow the map.
        let max_rec = frns.iter().map(|&f| record_of(f)).max().unwrap_or(0).max(ROOT_RECORD);
        let mut map = vec![NONE; max_rec as usize + 1];
        let root = index.volumes[vol].root;
        map[ROOT_RECORD as usize] = root;
        for (k, &frn) in frns.iter().enumerate() {
            let e = first + k as u32;
            let slot = &mut map[record_of(frn) as usize];
            if *slot == NONE {
                *slot = e;
            } else {
                index.extra_links.entry((vol as u8, record_of(frn))).or_default().push(e);
            }
        }

        // Parents. A missing parent (a system file whose folder isn't listed) hangs off the root.
        for (k, &pfrn) in parent_frns.iter().enumerate() {
            let e = first + k as u32;
            let p = map.get(record_of(pfrn) as usize).copied().unwrap_or(NONE);
            index.parent[e as usize] = if p == NONE || p == e { root } else { p };
        }

        let v = &mut index.volumes[vol];
        v.record_to_entry = map;
        v.entries = count as u64;
        index.live += count as u64;
        index.reset_folder_caches();
        if compact {
            index.compact();
        }
        count as u64
    }
}

impl Drop for VolumeLoader<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let ix = &mut *self.index;
        let keep = self.start as usize;
        ix.names.truncate(self.names_before);
        ix.name_off.truncate(keep);
        ix.name_len.truncate(keep);
        ix.parent.truncate(keep);
        ix.flags.truncate(keep);
        if let Some(c) = &mut ix.size {
            c.truncate(keep);
        }
        if let Some(c) = &mut ix.mtime {
            c.truncate(keep);
        }
        if let Some(c) = &mut ix.ctime {
            c.truncate(keep);
        }
        if self.new_volume {
            ix.volumes.truncate(self.vol);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// A small C: tree used by the search tests too.
    pub(crate) fn sample() -> Index {
        const D: u32 = FILE_ATTRIBUTE_DIRECTORY;
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        // (frn, parent frn, name, attributes)
        let recs: &[(u64, u64, &str, u32)] = &[
            (100, 5, "Windows", D),
            (101, 100, "System32", D),
            (102, 101, "notepad.exe", 0),
            (103, 101, "kernel32.dll", 0),
            (104, 101, "kernelbase.dll", 0),
            (105, 5, "Users", D),
            (106, 105, "Tim", D),
            (107, 106, "notes.md", 0),
            (108, 106, "Notes", D),
            (109, 108, "annual report.pdf", 0),
            (110, 108, "report-draft.docx", 0),
            (111, 106, "photo 2026.PNG", 0),
            (112, 106, "123.png", 0),
            (113, 106, "node_modules", D),
            (114, 113, "readme.md", 0),
            (115, 106, "Ünïcødé.txt", 0),
            (116, 9999, "orphan.txt", 0),
            (117, 106, "config.json", 0),
            (118, 106, "system.config", 0),
        ];
        for &(f, p, n, a) in recs {
            l.push(f, p, &w(n), a);
        }
        // A hard link: record 102 also appears as C:\Users\Tim\np.exe
        l.push(102, 106, &w("np.exe"), 0);
        l.finish();
        ix
    }

    pub(crate) fn find(ix: &Index, name: &str) -> u32 {
        (0..ix.flags.len() as u32).find(|&e| ix.is_live(e) && ix.name(e) == name.as_bytes()).unwrap()
    }

    pub(crate) fn up(frn: u64, parent: u64, name: &str, dir: bool, created: bool) -> Change {
        Change::Upsert {
            frn,
            parent_frn: parent,
            name: name.as_bytes().to_vec(),
            attributes: if dir { FILE_ATTRIBUTE_DIRECTORY } else { 0 },
            created,
        }
    }

    fn body_names(ix: &Index) -> Vec<&[u8]> {
        (ix.body_start..ix.compacted_end).map(|e| ix.name(e)).collect()
    }

    #[test]
    fn paths_and_parents() {
        let ix = sample();
        assert_eq!(ix.len(), 20);
        assert_eq!(ix.path(find(&ix, "notepad.exe")), b"C:\\Windows\\System32\\notepad.exe");
        assert_eq!(ix.path(find(&ix, "annual report.pdf")), b"C:\\Users\\Tim\\Notes\\annual report.pdf");
        assert_eq!(ix.path(0), b"C:\\");
        assert_eq!(ix.path(find(&ix, "orphan.txt")), b"C:\\orphan.txt");
        assert!(ix.is_dir(find(&ix, "Users")));
    }

    #[test]
    fn hard_links_are_separate_entries() {
        let ix = sample();
        let links = ix.entries_for_frn(0, 102);
        assert_eq!(links.len(), 2);
        let paths: Vec<Vec<u8>> = links.iter().map(|&e| ix.path(e)).collect();
        assert!(paths.contains(&b"C:\\Windows\\System32\\notepad.exe".to_vec()));
        assert!(paths.contains(&b"C:\\Users\\Tim\\np.exe".to_vec()));
        assert!(ix.entries_for_frn(0, ROOT_RECORD).is_empty(), "the root is not an entry");
    }

    #[test]
    fn body_is_case_insensitive_name_order() {
        let ix = sample();
        let names = body_names(&ix);
        for pair in names.windows(2) {
            assert_ne!(cmp_name(pair[0], pair[1]), Ordering::Greater);
        }
        assert_eq!(names.len(), 20);
        assert!(!names.contains(&&b"C:"[..]));
        assert_eq!(ix.churn(), 0);
    }

    #[test]
    fn a_failed_load_leaves_nothing_behind() {
        let mut ix = sample();
        let before = (ix.flags.len(), ix.names.len(), ix.volumes.len(), ix.len());
        {
            let mut l = ix.load_volume("D:");
            l.push(200, 5, &w("half-read.txt"), 0);
            // dropped without finish(), as when enumerate() fails partway
        }
        assert_eq!((ix.flags.len(), ix.names.len(), ix.volumes.len(), ix.len()), before);
        // A later volume loads cleanly on top.
        let mut l = ix.load_volume("E:");
        l.push(300, 5, &w("ok.txt"), 0);
        l.push(301, u64::MAX >> 16, &w("bogus-parent.txt"), 0);
        l.finish();
        assert_eq!(ix.volumes().len(), 2);
        assert_eq!(ix.volumes[1].record_to_entry.len(), 302); // not sized by the bogus parent
        assert!(!body_names(&ix).contains(&&b"half-read.txt"[..]));
        assert_eq!(ix.path(find(&ix, "bogus-parent.txt")), b"E:\\bogus-parent.txt");
        assert_eq!(ix.vol_of(find(&ix, "ok.txt")), 1);
        assert_eq!(ix.vol_of(find(&ix, "notes.md")), 0);
    }

    #[test]
    fn create_rename_move_delete() {
        let mut ix = sample();
        // Create a folder and a file in it.
        assert!(ix.apply(0, &[up(500, 106, "Projects", true, true), up(501, 500, "plan.txt", false, true)]));
        assert_eq!(ix.len(), 22);
        let plan = find(&ix, "plan.txt");
        assert!(plan >= ix.compacted_end, "new entries go to the tail");
        assert_eq!(ix.path(plan), b"C:\\Users\\Tim\\Projects\\plan.txt");
        // Repeats (reasons pile up until close) change nothing.
        assert!(!ix.apply(0, &[up(501, 500, "plan.txt", false, true)]));

        // Rename a body folder: same id, children follow, marked as moved.
        let notes = find(&ix, "Notes");
        assert!(ix.apply(0, &[up(108, 106, "Archive", true, false)]));
        assert_eq!(find(&ix, "Archive"), notes);
        assert!(ix.moved.contains(&notes) && ix.flags[notes as usize] & F_MOVED != 0);
        assert_eq!(ix.path(find(&ix, "annual report.pdf")), b"C:\\Users\\Tim\\Archive\\annual report.pdf");
        // A case-only rename keeps name order, so it isn't moved.
        let users = find(&ix, "Users");
        ix.apply(0, &[up(105, 5, "USERS", true, false)]);
        assert_eq!(ix.flags[users as usize] & F_MOVED, 0);

        // Move a file to another folder.
        ix.apply(0, &[up(107, 500, "notes.md", false, false)]);
        assert_eq!(ix.path(find(&ix, "notes.md")), b"C:\\USERS\\Tim\\Projects\\notes.md");

        // Delete removes every name of the record.
        assert!(ix.apply(0, &[Change::Delete { frn: 102 }]));
        assert!(ix.entries_for_frn(0, 102).is_empty());
        assert_eq!(ix.len(), 20);
        assert_eq!(ix.deleted, 2);
        assert!(!ix.apply(0, &[Change::Delete { frn: 102 }]), "deleting twice is a no-op");

        // Compacting folds everything back into name order and frees tombstones.
        let mem_before = ix.flags.len();
        ix.compact();
        assert_eq!(ix.churn(), 0);
        assert_eq!(ix.flags.len(), mem_before - 2);
        let names = body_names(&ix);
        for pair in names.windows(2) {
            assert_ne!(cmp_name(pair[0], pair[1]), Ordering::Greater);
        }
        assert_eq!(ix.path(find(&ix, "plan.txt")), b"C:\\USERS\\Tim\\Projects\\plan.txt");
        assert_eq!(ix.path(find(&ix, "annual report.pdf")), b"C:\\USERS\\Tim\\Archive\\annual report.pdf");
        assert_eq!(ix.entries_for_frn(0, 501), [find(&ix, "plan.txt")]);
    }

    #[test]
    fn reused_record_heals_and_orphans_go_to_their_root() {
        let mut ix = sample();
        // Record 102 is recreated as something else without a delete: the stale hard link goes.
        ix.apply(0, &[up(102, 106, "fresh.txt", false, true)]);
        assert_eq!(ix.entries_for_frn(0, 102), [find(&ix, "fresh.txt")]);
        assert_eq!(ix.len(), 19);

        // A second volume, so the fallback root must be the entry's own volume root.
        let mut l = ix.load_volume("D:");
        l.push(200, 5, &w("Data"), FILE_ATTRIBUTE_DIRECTORY);
        l.push(201, 200, &w("keep.txt"), 0);
        l.finish();
        // Delete the folder but not its child (a missed record), then compact.
        ix.apply(1, &[Change::Delete { frn: 200 }]);
        ix.compact();
        assert_eq!(ix.path(find(&ix, "keep.txt")), b"D:\\keep.txt");
    }

    #[test]
    fn reload_frees_the_old_entries() {
        let mut ix = sample();
        let mut l = ix.load_volume("D:");
        for k in 0..1000u64 {
            l.push(100 + k, 5, &w(&format!("old{k}.txt")), 0);
        }
        l.finish();
        let big = ix.flags.len();
        let mut l = ix.reload_volume(1);
        l.push(100, 5, &w("new.txt"), 0);
        l.finish();
        assert_eq!(ix.flags.len(), big - 999);
        assert_eq!(ix.volumes()[1].entries, 1);
        assert_eq!(ix.len(), 21);
        assert_eq!(ix.path(find(&ix, "new.txt")), b"D:\\new.txt");
        assert_eq!(ix.path(find(&ix, "notepad.exe")), b"C:\\Windows\\System32\\notepad.exe");
        // A reload that fails partway leaves the volume empty, not half-read.
        {
            let mut l = ix.reload_volume(1);
            l.push(101, 5, &w("half.txt"), 0);
        }
        assert_eq!(ix.volumes()[1].entries, 0);
        assert_eq!(ix.len(), 20);
        assert!((0..ix.flags.len() as u32).all(|e| ix.name(e) != b"half.txt"));
    }

    #[test]
    fn a_live_change_grows_memory_by_a_little_not_double() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        for k in 0..100_000u64 {
            l.push(100 + k, 5, &w(&format!("file{k}.txt")), 0);
        }
        l.finish();
        let before = ix.memory_bytes();
        // A record past the end of the record map, as new files often get.
        ix.apply(0, &[up(100_200, 5, "new.txt", false, true)]);
        assert!(ix.memory_bytes() < before + before / 8, "{before} -> {}", ix.memory_bytes());
    }

    #[test]
    fn memory_is_counted() {
        assert!(sample().memory_bytes() > 0);
    }

    #[test]
    fn sync_record_updates_metadata_and_hard_links() {
        // Whole-second FILETIMEs (dates are kept to the second).
        let ft = |s: u64| 134_000_000_000_000_000 + s * 10_000_000;
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(true);
        l.push_with_meta(100, 5, &w("Docs"), FILE_ATTRIBUTE_DIRECTORY, EntryMeta { size: 0, mtime: 1000, ctime: 500 });
        l.push_with_meta(101, 100, &w("a.txt"), 0, EntryMeta { size: 100, mtime: ft(2000), ctime: ft(1500) });
        l.finish();

        // Update size, mtime, and add a second hard link.
        assert!(ix.apply(
            0,
            &[Change::SyncRecord {
                frn: 101,
                attributes: 0,
                meta: EntryMeta { size: 4096, mtime: ft(3000), ctime: ft(1500) },
                links: vec![(100, b"a.txt".to_vec()), (5, b"a-link.txt".to_vec())],
            }]
        ));
        let links = ix.entries_for_frn(0, 101);
        assert_eq!(links.len(), 2);
        for &e in &links {
            assert_eq!(ix.size(e), Some(4096));
            assert_eq!(ix.mtime(e), Some(ft(3000)));
            assert_eq!(ix.ctime(e), Some(ft(1500)));
        }

        // No-op sync returns false.
        assert!(!ix.apply(
            0,
            &[Change::SyncRecord {
                frn: 101,
                attributes: 0,
                meta: EntryMeta { size: 4096, mtime: ft(3000), ctime: ft(1500) },
                links: vec![(100, b"a.txt".to_vec()), (5, b"a-link.txt".to_vec())],
            }]
        ));

        // Remove the first hard link and rename the second.
        assert!(ix.apply(
            0,
            &[Change::SyncRecord {
                frn: 101,
                attributes: 0,
                meta: EntryMeta { size: 8192, mtime: ft(4000), ctime: ft(1500) },
                links: vec![(5, b"b-link.txt".to_vec())],
            }]
        ));
        let links = ix.entries_for_frn(0, 101);
        assert_eq!(links.len(), 1);
        assert_eq!(ix.path(links[0]), b"C:\\b-link.txt");
        assert_eq!(ix.size(links[0]), Some(8192));

        // Compact preserves metadata.
        ix.compact();
        let e = find(&ix, "b-link.txt");
        assert_eq!(ix.size(e), Some(8192));
        assert_eq!(ix.mtime(e), Some(ft(4000)));
        assert_eq!(ix.ctime(e), Some(ft(1500)));
    }
}
