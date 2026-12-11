//! Saving the index to disk and loading it back, so a restart doesn't reread every drive.
//!
//! # Format (little-endian)
//! - magic `QFINDEX\0`, `u32` version
//! - volumes: count, then per volume its label, root, journal position and record map
//! - the columns: names arena, `name_off`, `name_len`, `parent`, `flags`
//! - `body_start`, `compacted_end`, `moved`
//! - hard links: (volume, record, entries)
//! - `size`: a presence byte, then `u32` low parts and `u8` high parts (see `cols.rs`)
//! - `mtime`, `ctime`: a presence byte each, then `u32` seconds since 1970 (`ctime` absent
//!   when date created is turned off)
//! - an xxHash3-64 of everything before it
//!
//! The exact state is saved, tail and tombstones included, so saving needs only a read lock.
//! Loading checks every id and offset, so a damaged or hostile file is refused, never trusted:
//! the caller then rereads the drives. Where the file lives and who may write it is the
//! caller's business (see `win::snapshot_dir`).

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;

use xxhash_rust::xxh3::Xxh3;

use crate::cols::{DateCol, SizeCol};
use crate::index::{F_DELETED, F_MOVED, Index, JournalPos, MAX_VOLUMES, NONE, Volume};

const MAGIC: &[u8; 8] = b"QFINDEX\0";
/// Bumped on any change to the layout above.
/// 2: compact size and date columns (1 stored `u64`s). An older file is refused and rebuilt.
pub const VERSION: u32 = 2;

#[derive(Debug)]
pub enum SnapshotError {
    Io(io::Error),
    /// Wrong magic or version: written by another build.
    Version,
    /// The checksum doesn't match.
    Checksum,
    /// The checksum matched but the contents don't make sense.
    Corrupt(&'static str),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Version => write!(f, "written by another version"),
            Self::Checksum => write!(f, "checksum mismatch"),
            Self::Corrupt(what) => write!(f, "corrupt ({what})"),
        }
    }
}

impl From<io::Error> for SnapshotError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Hashes everything written through it.
struct Hashing<W> {
    w: W,
    h: Xxh3,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.w.write(b)?;
        self.h.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

fn put<W: Write>(w: &mut W, b: &[u8]) -> io::Result<()> {
    w.write_all(b)
}

/// Writes a slice of fixed-size numbers through a 64 KiB staging buffer.
fn put_all<W: Write, T: Copy, const N: usize>(w: &mut W, xs: &[T], to: impl Fn(T) -> [u8; N]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(1 << 16);
    for chunk in xs.chunks((1 << 16) / N) {
        buf.clear();
        for &x in chunk {
            buf.extend_from_slice(&to(x));
        }
        w.write_all(&buf)?;
    }
    Ok(())
}

impl Index {
    /// Writes the snapshot (see the module docs).
    pub fn write_snapshot<W: Write>(&self, w: W) -> io::Result<()> {
        let mut w = Hashing { w, h: Xxh3::new() };
        put(&mut w, MAGIC)?;
        put(&mut w, &VERSION.to_le_bytes())?;

        put(&mut w, &(self.volumes.len() as u32).to_le_bytes())?;
        for v in &self.volumes {
            put(&mut w, &(v.label.len() as u16).to_le_bytes())?;
            put(&mut w, v.label.as_bytes())?;
            put(&mut w, &v.root.to_le_bytes())?;
            let j = v.journal.unwrap_or(JournalPos { id: 0, next_usn: 0 });
            put(&mut w, &[v.journal.is_some() as u8])?;
            put(&mut w, &j.id.to_le_bytes())?;
            put(&mut w, &j.next_usn.to_le_bytes())?;
            put(&mut w, &(v.record_to_entry.len() as u64).to_le_bytes())?;
            put_all(&mut w, &v.record_to_entry, u32::to_le_bytes)?;
        }

        put(&mut w, &(self.flags.len() as u64).to_le_bytes())?;
        put(&mut w, &(self.names.len() as u64).to_le_bytes())?;
        put(&mut w, &self.names)?;
        put_all(&mut w, &self.name_off, u32::to_le_bytes)?;
        put_all(&mut w, &self.name_len, u16::to_le_bytes)?;
        put_all(&mut w, &self.parent, u32::to_le_bytes)?;
        put(&mut w, &self.flags)?;

        put(&mut w, &self.body_start.to_le_bytes())?;
        put(&mut w, &self.compacted_end.to_le_bytes())?;
        put(&mut w, &(self.moved.len() as u32).to_le_bytes())?;
        put_all(&mut w, &self.moved, u32::to_le_bytes)?;

        put(&mut w, &(self.extra_links.len() as u32).to_le_bytes())?;
        // Sorted, so the same index always writes the same bytes.
        let mut links: Vec<_> = self.extra_links.iter().collect();
        links.sort_unstable_by_key(|(k, _)| **k);
        for (&(vol, rec), links) in links {
            put(&mut w, &[vol])?;
            put(&mut w, &rec.to_le_bytes())?;
            put(&mut w, &(links.len() as u32).to_le_bytes())?;
            put_all(&mut w, links, u32::to_le_bytes)?;
        }

        put(&mut w, &[self.size.is_some() as u8])?;
        if let Some(c) = &self.size {
            put_all(&mut w, &c.lo, u32::to_le_bytes)?;
            put(&mut w, &c.hi)?;
        }
        for col in [&self.mtime, &self.ctime] {
            put(&mut w, &[col.is_some() as u8])?;
            if let Some(c) = col {
                put_all(&mut w, &c.0, u32::to_le_bytes)?;
            }
        }

        let sum = w.h.digest();
        w.w.write_all(&sum.to_le_bytes())?;
        w.w.flush()
    }

    /// Saves to `path` atomically: a temp file next to it, flushed to disk, then renamed over.
    pub fn save_snapshot(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        let res = (|| {
            let f = std::fs::File::create(&tmp)?;
            let mut bw = io::BufWriter::with_capacity(1 << 20, &f);
            self.write_snapshot(&mut bw)?;
            bw.flush()?;
            drop(bw);
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    /// Loads a snapshot file. See [`Index::read_snapshot`].
    pub fn load_snapshot(path: &Path) -> Result<Index, SnapshotError> {
        Self::read_snapshot(&std::fs::read(path)?)
    }

    /// Parses a snapshot, checking the checksum and that every id and offset is in range.
    pub fn read_snapshot(bytes: &[u8]) -> Result<Index, SnapshotError> {
        if bytes.len() < 20 || &bytes[..8] != MAGIC {
            return Err(SnapshotError::Version);
        }
        if u32::from_le_bytes(bytes[8..12].try_into().unwrap()) != VERSION {
            return Err(SnapshotError::Version);
        }
        let (body, sum) = bytes.split_at(bytes.len() - 8);
        if xxhash_rust::xxh3::xxh3_64(body) != u64::from_le_bytes(sum.try_into().unwrap()) {
            return Err(SnapshotError::Checksum);
        }
        let mut r = Reader { b: body, pos: 12 };
        let bad = SnapshotError::Corrupt;

        let nvol = r.u32()? as usize;
        if nvol > MAX_VOLUMES {
            return Err(bad("volume count"));
        }
        let mut volumes = Vec::with_capacity(nvol);
        for _ in 0..nvol {
            let n = r.u16()? as usize;
            let label = String::from_utf8(r.take(n)?.to_vec()).map_err(|_| bad("volume label"))?;
            let root = r.u32()?;
            let has = r.u8()?;
            let id = r.u64()?;
            let next_usn = r.u64()? as i64;
            let map_len = r.len_of(4)?;
            let record_to_entry = r.u32s(map_len)?;
            let journal = (has == 1).then_some(JournalPos { id, next_usn });
            volumes.push(Volume { label, root, record_to_entry, entries: 0, journal });
        }

        let n = r.len_of(11)?; // each entry has at least 11 bytes of columns
        if n >= NONE as usize {
            return Err(bad("entry count"));
        }
        let names_len = r.len_of(1)?;
        let names = r.take(names_len)?.to_vec();
        let name_off = r.u32s(n)?;
        let name_len: Vec<u16> = r.take(n * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let parent = r.u32s(n)?;
        let flags = r.take(n)?.to_vec();

        let body_start = r.u32()?;
        let compacted_end = r.u32()?;
        let moved_len = r.u32()? as usize;
        let moved = r.u32s(moved_len)?;

        let nlinks = r.u32()? as usize;
        let mut extra_links = HashMap::with_capacity(nlinks.min(1 << 20));
        for _ in 0..nlinks {
            let vol = r.u8()?;
            let rec = r.u64()?;
            let k = r.u32()? as usize;
            extra_links.insert((vol, rec), r.u32s(k)?);
        }

        // Each column is exactly `n` long (`take` checks the bytes are there).
        let size = match r.u8()? {
            0 => None,
            1 => Some(SizeCol { lo: r.u32s(n)?, hi: r.take(n)?.to_vec() }),
            _ => return Err(bad("size column")),
        };
        let mut dates = [None, None];
        for c in &mut dates {
            *c = match r.u8()? {
                0 => None,
                1 => Some(DateCol(r.u32s(n)?)),
                _ => return Err(bad("date column")),
            };
        }
        if r.pos != body.len() {
            return Err(bad("trailing bytes"));
        }
        let [mtime, ctime] = dates;

        // Every id and offset in range, so nothing later can index out of bounds.
        let id_ok = |e: u32| (e as usize) < n;
        if !(0..n).all(|i| name_off[i] as usize + name_len[i] as usize <= names.len()) {
            return Err(bad("name offsets"));
        }
        if !parent.iter().all(|&p| p == NONE || id_ok(p)) {
            return Err(bad("parents"));
        }
        // No `max(1)`: entries with no volumes would index `volumes[0]` below.
        if !flags.iter().all(|&f| ((f >> 5) as usize) < nvol) {
            return Err(bad("volume numbers"));
        }
        for (k, v) in volumes.iter().enumerate() {
            if !id_ok(v.root) || parent[v.root as usize] != NONE || (flags[v.root as usize] >> 5) as usize != k {
                return Err(bad("volume roots"));
            }
            if !v.record_to_entry.iter().all(|&e| e == NONE || id_ok(e)) {
                return Err(bad("record map"));
            }
        }
        if !(body_start <= compacted_end && compacted_end as usize <= n) {
            return Err(bad("body range"));
        }
        // Each moved entry once, in the body, and flagged: anything else gives duplicate hits.
        let mut seen = vec![false; n];
        let moved_ok = moved.iter().all(|&e| {
            let i = e as usize;
            e >= body_start && e < compacted_end && flags[i] & F_MOVED != 0 && !std::mem::replace(&mut seen[i], true)
        });
        let body_ok = (body_start..compacted_end).all(|e| {
            let i = e as usize;
            parent[i] != NONE && ((flags[i] & F_MOVED != 0) == seen[i])
        });
        if !moved_ok || !body_ok || !extra_links.iter().all(|(&(v, _), l)| (v as usize) < nvol && l.iter().all(|&e| id_ok(e))) {
            return Err(bad("entry lists"));
        }

        let mut ix = Index {
            names,
            name_off,
            name_len,
            parent,
            flags,
            size,
            mtime,
            ctime,
            extra_links,
            volumes,
            body_start,
            compacted_end,
            moved,
            ..Default::default()
        };
        // Counts are rebuilt, not trusted.
        for e in 0..n as u32 {
            if ix.parent[e as usize] == NONE {
                continue;
            }
            if ix.flags[e as usize] & F_DELETED != 0 {
                ix.deleted += 1;
            } else {
                ix.live += 1;
                let v = ix.vol_of(e);
                ix.volumes[v].entries += 1;
            }
        }
        // Searches scan the body's names as one block. A snapshot from before case-only renames
        // were rewritten in place can have one elsewhere: put everything back in order once.
        // Also lays out an index saved before equal names were shared (saves ~40% of name bytes).
        if !ix.body_in_order() || ix.has_unshared_repeats() {
            ix.compact();
        }
        Ok(ix)
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], SnapshotError> {
        let end = self.pos.checked_add(n).ok_or(SnapshotError::Corrupt("length"))?;
        let s = self.b.get(self.pos..end).ok_or(SnapshotError::Corrupt("truncated"))?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, SnapshotError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, SnapshotError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, SnapshotError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// A `u64` count of items of `size` bytes each, refused if it can't fit in what's left.
    fn len_of(&mut self, size: usize) -> Result<usize, SnapshotError> {
        let n = self.u64()?;
        let left = (self.b.len() - self.pos) as u64;
        if n.saturating_mul(size as u64) > left {
            return Err(SnapshotError::Corrupt("length"));
        }
        Ok(n as usize)
    }
    fn u32s(&mut self, n: usize) -> Result<Vec<u32>, SnapshotError> {
        let b = self.take(n.checked_mul(4).ok_or(SnapshotError::Corrupt("length"))?)?;
        Ok(b.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::{find, sample, up};
    use crate::index::{Change, JournalPos};

    fn bytes(ix: &Index) -> Vec<u8> {
        let mut v = Vec::new();
        ix.write_snapshot(&mut v).unwrap();
        v
    }

    #[test]
    fn round_trip_keeps_everything_including_live_changes() {
        let mut ix = sample();
        ix.set_journal(0, Some(JournalPos { id: 77, next_usn: 12345 }));
        ix.apply(0, &[up(500, 106, "new.txt", false, true), up(108, 106, "Archive", true, false), Change::Delete { frn: 107 }]);
        let back = Index::read_snapshot(&bytes(&ix)).unwrap();
        assert_eq!(back.len(), ix.len());
        assert_eq!((back.deleted, back.churn()), (ix.deleted, ix.churn()));
        assert_eq!(back.volumes()[0].journal, Some(JournalPos { id: 77, next_usn: 12345 }));
        assert_eq!(back.volumes()[0].entries, ix.volumes()[0].entries);
        assert_eq!(back.path(find(&back, "annual report.pdf")), b"C:\\Users\\Tim\\Archive\\annual report.pdf");
        assert_eq!(back.entries_for_frn(0, 102).len(), 2);
        assert_eq!(bytes(&back), bytes(&ix));
        // And it still takes live changes.
        let mut back = back;
        back.apply(0, &[Change::Delete { frn: 500 }]);
        back.compact();
        assert_eq!(back.len(), ix.len() - 1);
    }

    #[test]
    fn an_old_case_only_rename_is_put_back_in_order_on_load() {
        // Older versions moved a case-only rename's name to the end of the arena, unflagged.
        let mut ix = sample();
        let users = find(&ix, "Users");
        let off = ix.names.len() as u32;
        ix.names.extend_from_slice(b"USERS");
        ix.name_off[users as usize] = off;
        assert!(!ix.body_in_order());
        let back = Index::read_snapshot(&bytes(&ix)).unwrap();
        assert!(back.body_in_order());
        assert_eq!(back.len(), ix.len());
        assert_eq!(back.path(find(&back, "notes.md")), b"C:\\USERS\\Tim\\notes.md");
    }

    #[test]
    fn damage_is_refused() {
        let good = bytes(&sample());
        let mut flipped = good.clone();
        flipped[40] ^= 1;
        assert!(matches!(Index::read_snapshot(&flipped), Err(SnapshotError::Checksum)));
        assert!(matches!(Index::read_snapshot(&good[..good.len() - 1]), Err(SnapshotError::Checksum)));
        let mut old = good.clone();
        old[8] = 99;
        assert!(matches!(Index::read_snapshot(&old), Err(SnapshotError::Version)));
        assert!(Index::read_snapshot(b"nope").is_err());
    }

    #[test]
    fn a_valid_checksum_over_bad_ids_is_still_refused() {
        // Someone who can write the file can also fix up the checksum, so ids are checked too.
        let ix = sample();
        let mut b = bytes(&ix);
        b.truncate(b.len() - 8);
        // The first parent column value sits after: header, 1 volume, entry count, names, offsets, lengths.
        let v = &ix.volumes[0];
        let n = ix.flags.len();
        let parent_at =
            12 + 4 + 2 + v.label.len() + 4 + 1 + 8 + 8 + 8 + v.record_to_entry.len() * 4 + 8 + 8 + ix.names.len() + n * 4 + n * 2;
        b[parent_at + 4..parent_at + 8].copy_from_slice(&(n as u32 + 5).to_le_bytes()); // entry 1's parent
        let sum = xxhash_rust::xxh3::xxh3_64(&b);
        b.extend_from_slice(&sum.to_le_bytes());
        assert!(matches!(Index::read_snapshot(&b), Err(SnapshotError::Corrupt("parents"))));
    }

    #[test]
    fn entries_without_volumes_are_refused() {
        // Would panic counting entries per volume if let through.
        let mut ix = sample();
        ix.volumes.clear();
        ix.extra_links.clear();
        assert!(matches!(Index::read_snapshot(&bytes(&ix)), Err(SnapshotError::Corrupt("volume numbers"))));
    }

    #[test]
    fn bad_moved_lists_are_refused() {
        // One new file, so there is a tail.
        let make = || {
            let mut ix = sample();
            ix.apply(0, &[up(500, 106, "new.txt", false, true)]);
            ix
        };
        let base = make();
        let e = base.body_start; // first body entry
        let with = |moved: Vec<u32>, flag: bool| {
            let mut ix = make();
            if flag {
                ix.flags[e as usize] |= F_MOVED;
            }
            ix.moved = moved;
            Index::read_snapshot(&bytes(&ix))
        };
        assert!(with(vec![e], true).is_ok());
        assert!(matches!(with(vec![e, e], true), Err(SnapshotError::Corrupt("entry lists")))); // twice
        assert!(matches!(with(vec![e], false), Err(SnapshotError::Corrupt("entry lists")))); // not flagged
        let tail = base.compacted_end;
        assert!((tail as usize) < base.flags.len());
        assert!(matches!(with(vec![tail], false), Err(SnapshotError::Corrupt("entry lists")))); // in the tail
    }

    #[test]
    fn save_is_atomic_and_loads_back() {
        let dir = std::env::temp_dir().join(format!("qs-snap-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.qfi");
        let ix = sample();
        ix.save_snapshot(&path).unwrap();
        ix.save_snapshot(&path).unwrap(); // over an existing file
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(Index::load_snapshot(&path).unwrap().len(), ix.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn round_trip_keeps_metadata_columns() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(true);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        l.push_with_meta(
            100,
            5,
            &w("big.bin"),
            0,
            crate::EntryMeta { size: 123_456_789, mtime: 134_000_000_000_000_000, ctime: 133_000_000_000_000_000 },
        );
        l.finish();
        let back = Index::read_snapshot(&bytes(&ix)).unwrap();
        assert!(back.has_metadata());
        let e = find(&back, "big.bin");
        assert_eq!(back.size(e), Some(123_456_789));
        assert_eq!(back.mtime(e), Some(134_000_000_000_000_000));
        assert_eq!(back.ctime(e), Some(133_000_000_000_000_000));
    }

    #[test]
    fn round_trip_without_date_created() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(false);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        l.push_with_meta(100, 5, &w("big.bin"), 0, crate::EntryMeta { size: 5 << 32, mtime: 134_000_000_000_000_000, ctime: 1 });
        l.finish();
        let back = Index::read_snapshot(&bytes(&ix)).unwrap();
        assert!(back.has_metadata() && !back.has_ctime());
        let e = find(&back, "big.bin");
        assert_eq!(back.size(e), Some(5 << 32));
        assert_eq!(back.ctime(e), None);
    }

    #[test]
    fn version_1_snapshots_are_refused() {
        let mut b = bytes(&sample());
        b[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert!(matches!(Index::read_snapshot(&b), Err(SnapshotError::Version)));
    }
}
