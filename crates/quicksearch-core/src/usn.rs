//! Turning `FSCTL_READ_USN_JOURNAL` output into [`Change`]s.
//!
//! The journal adds a record each time a file's change reasons grow, and the reasons pile up
//! until the last handle closes. So one new file can produce several records, all with
//! `FILE_CREATE`. [`Index::apply`](crate::Index::apply) treats an upsert with the same name and
//! parent as a no-op, so repeats cost one lookup.

use std::collections::HashMap;
use std::io;

use quicksearch_proto::wtf8;

use crate::index::{Change, EntryMeta, record_of};
use crate::mft::ParseOutcome;

pub const USN_REASON_DATA_OVERWRITE: u32 = 0x0000_0001;
pub const USN_REASON_DATA_EXTEND: u32 = 0x0000_0002;
pub const USN_REASON_DATA_TRUNCATION: u32 = 0x0000_0004;
pub const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
pub const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
pub const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
pub const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
/// Attributes or timestamps set: keeps the hidden and system flags and dates current.
pub const USN_REASON_BASIC_INFO_CHANGE: u32 = 0x0000_8000;
/// A hard link was added or removed on the record.
pub const USN_REASON_HARD_LINK_CHANGE: u32 = 0x0001_0000;

/// The reasons the watcher asks the journal for.
/// Data changes and `HARD_LINK_CHANGE` trigger an `FSCTL_GET_NTFS_FILE_RECORD` refresh in M4
/// so sizes, timestamps and hard links stay current.
pub const WATCH_REASONS: u32 = USN_REASON_DATA_OVERWRITE
    | USN_REASON_DATA_EXTEND
    | USN_REASON_DATA_TRUNCATION
    | USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_BASIC_INFO_CHANGE
    | USN_REASON_HARD_LINK_CHANGE;

/// Parses one `FSCTL_READ_USN_JOURNAL` output buffer: the next USN, then `USN_RECORD_V2`s.
/// Appends the changes to `out` and returns the next USN to read from, or `None` if the
/// buffer is shorter than its header. Bad records end the parse; nothing here panics.
pub fn parse_journal(buf: &[u8], out: &mut Vec<Change>) -> Option<i64> {
    let next = i64::from_le_bytes(buf.get(..8)?.try_into().ok()?);
    let mut at = 8;
    let mut wide = Vec::with_capacity(260);
    while at + 60 <= buf.len() {
        let r = &buf[at..];
        let len = u32_at(r, 0) as usize;
        if len < 60 || len > r.len() {
            break;
        }
        if u16_at(r, 4) == 2 {
            let frn = u64_at(r, 8);
            let parent_frn = u64_at(r, 16);
            let reason = u32_at(r, 40);
            let attributes = u32_at(r, 52);
            let name_len = u16_at(r, 56) as usize;
            let name_off = u16_at(r, 58) as usize;
            if name_off + name_len <= len
                && let Some(c) = to_change(frn, parent_frn, reason, attributes, &r[name_off..name_off + name_len], &mut wide)
            {
                out.push(c);
            }
        }
        at += len.next_multiple_of(8);
    }
    Some(next)
}

fn to_change(frn: u64, parent_frn: u64, reason: u32, attributes: u32, name_utf16le: &[u8], wide: &mut Vec<u16>) -> Option<Change> {
    if reason & USN_REASON_FILE_DELETE != 0 {
        return Some(Change::Delete { frn });
    }
    if reason & USN_REASON_RENAME_OLD_NAME != 0 && reason & USN_REASON_RENAME_NEW_NAME == 0 {
        return None; // the new-name record follows
    }
    if reason & WATCH_REASONS == 0 {
        return None;
    }
    wide.clear();
    wide.extend(name_utf16le.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])));
    let mut name = Vec::with_capacity(wide.len());
    wtf8::from_wide(wide, &mut name);
    Some(Change::Upsert { frn, parent_frn, name, attributes, created: reason & USN_REASON_FILE_CREATE != 0 })
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// Refreshes changed FRNs from a record reader (on Windows, `FSCTL_GET_NTFS_FILE_RECORD`) so
/// live sizes, dates, attributes and hard links stay current.
///
/// - Deduplicates repeated records within one USN batch and skips records deleted by the end
///   of the batch.
/// - Distinguishes `NotInUse` (`Delete`) from `Unparsable` / `Err` (keeps the latest USN
///   `Upsert` and increments the returned unparsable count).
/// - Emits parents before children when a record's current parent also appears in this batch
///   (e.g. file modified, new folder created, file moved into new folder in one batch), with a
///   cycle guard.
pub fn enrich_changes(raw: &[Change], mut read_rec: impl FnMut(u64) -> io::Result<ParseOutcome>) -> (Vec<Change>, u64) {
    let mut final_deleted: HashMap<u64, bool> = HashMap::with_capacity(raw.len());
    let mut last_upsert: HashMap<u64, &Change> = HashMap::with_capacity(raw.len());
    for c in raw {
        match c {
            Change::Upsert { frn, .. } | Change::SyncRecord { frn, .. } => {
                let rec = record_of(*frn);
                final_deleted.insert(rec, false);
                last_upsert.insert(rec, c);
            }
            Change::Delete { frn } => {
                final_deleted.insert(record_of(*frn), true);
            }
        }
    }

    let mut unparsable = 0u64;
    let mut resolved: HashMap<u64, Change> = HashMap::with_capacity(last_upsert.len());
    for (&rec, &c) in &last_upsert {
        if final_deleted.get(&rec) == Some(&true) {
            continue;
        }
        let next = match c {
            Change::SyncRecord { .. } => c.clone(),
            Change::Upsert { frn, .. } => match read_rec(rec) {
                Ok(ParseOutcome::Parsed(m)) => Change::SyncRecord {
                    frn: m.frn,
                    attributes: m.attributes,
                    meta: EntryMeta { size: m.size, mtime: m.mtime, ctime: m.ctime },
                    links: m.links.into_iter().map(|l| (l.parent_frn, l.name)).collect(),
                },
                Ok(ParseOutcome::NotInUse) => Change::Delete { frn: *frn },
                Ok(ParseOutcome::Unparsable) => {
                    unparsable += 1;
                    c.clone()
                }
                Err(_) => c.clone(),
            },
            Change::Delete { .. } => continue,
        };
        resolved.insert(rec, next);
    }

    fn emit_rec(rec: u64, resolved: &mut HashMap<u64, Change>, state: &mut HashMap<u64, u8>, out: &mut Vec<Change>) {
        if state.get(&rec).copied().unwrap_or(0) != 0 {
            return;
        }
        state.insert(rec, 1); // visiting (cycle guard)
        let parents: Vec<u64> = match resolved.get(&rec) {
            Some(Change::SyncRecord { links, .. }) => links.iter().map(|(p, _)| record_of(*p)).collect(),
            Some(Change::Upsert { parent_frn, .. }) => vec![record_of(*parent_frn)],
            _ => Vec::new(),
        };
        for prec in parents {
            if prec != rec && resolved.contains_key(&prec) {
                emit_rec(prec, resolved, state, out);
            }
        }
        if let Some(change) = resolved.remove(&rec) {
            out.push(change);
        }
        state.insert(rec, 2); // emitted
    }

    let mut state: HashMap<u64, u8> = HashMap::with_capacity(final_deleted.len());
    let mut out = Vec::with_capacity(final_deleted.len());
    for c in raw {
        match c {
            Change::Delete { frn } => {
                let rec = record_of(*frn);
                if final_deleted.get(&rec) == Some(&true) && state.get(&rec).copied().unwrap_or(0) == 0 {
                    out.push(Change::Delete { frn: *frn });
                    state.insert(rec, 2);
                }
            }
            Change::Upsert { frn, .. } | Change::SyncRecord { frn, .. } => {
                let rec = record_of(*frn);
                if final_deleted.get(&rec) != Some(&true) {
                    emit_rec(rec, &mut resolved, &mut state, &mut out);
                }
            }
        }
    }
    (out, unparsable)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a `USN_RECORD_V2` the way NTFS lays it out (8-byte aligned).
    pub(crate) fn record(frn: u64, parent: u64, reason: u32, attrs: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (60 + name.len()).next_multiple_of(8);
        let mut r = vec![0u8; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4..6].copy_from_slice(&2u16.to_le_bytes());
        r[8..16].copy_from_slice(&frn.to_le_bytes());
        r[16..24].copy_from_slice(&parent.to_le_bytes());
        r[40..44].copy_from_slice(&reason.to_le_bytes());
        r[52..56].copy_from_slice(&attrs.to_le_bytes());
        r[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[58..60].copy_from_slice(&60u16.to_le_bytes());
        r[60..60 + name.len()].copy_from_slice(&name);
        r
    }

    #[test]
    fn parses_records_into_changes() {
        let mut buf = 4242i64.to_le_bytes().to_vec();
        buf.extend(record(500, 106, USN_REASON_FILE_CREATE, 0, "new.txt"));
        buf.extend(record(107, 106, USN_REASON_RENAME_OLD_NAME, 0, "notes.md"));
        buf.extend(record(107, 106, USN_REASON_RENAME_NEW_NAME, 0, "notes2.md"));
        buf.extend(record(102, 101, USN_REASON_FILE_DELETE | 0x8000_0000, 0, "notepad.exe"));
        buf.extend(record(103, 101, USN_REASON_DATA_EXTEND, 0, "kernel32.dll")); // data extend: watched for M4 size refresh
        buf.extend(record(104, 101, 0x0000_0800, 0, "acl.dll")); // security change only: ignored
        let mut out = Vec::new();
        assert_eq!(parse_journal(&buf, &mut out), Some(4242));
        assert_eq!(
            out,
            [
                Change::Upsert { frn: 500, parent_frn: 106, name: b"new.txt".to_vec(), attributes: 0, created: true },
                Change::Upsert { frn: 107, parent_frn: 106, name: b"notes2.md".to_vec(), attributes: 0, created: false },
                Change::Delete { frn: 102 },
                Change::Upsert { frn: 103, parent_frn: 101, name: b"kernel32.dll".to_vec(), attributes: 0, created: false },
            ]
        );
    }

    #[test]
    fn bad_buffers_dont_panic() {
        let mut out = Vec::new();
        assert_eq!(parse_journal(&[1, 2, 3], &mut out), None);
        let mut buf = 1i64.to_le_bytes().to_vec();
        let mut r = record(500, 106, USN_REASON_FILE_CREATE, 0, "x");
        r[0..4].copy_from_slice(&9999u32.to_le_bytes()); // length past the end
        buf.extend(r);
        assert_eq!(parse_journal(&buf, &mut out), Some(1));
        let mut buf = 1i64.to_le_bytes().to_vec();
        let mut r = record(500, 106, USN_REASON_FILE_CREATE, 0, "x");
        r[58..60].copy_from_slice(&200u16.to_le_bytes()); // name past the record
        buf.extend(r);
        parse_journal(&buf, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn enrich_distinguishes_not_in_use_from_unparsable() {
        let raw = vec![
            Change::Upsert { frn: 10, parent_frn: 5, name: b"gone.txt".to_vec(), attributes: 0, created: false },
            Change::Upsert { frn: 11, parent_frn: 5, name: b"weird.txt".to_vec(), attributes: 0, created: false },
            Change::Upsert { frn: 12, parent_frn: 5, name: b"err.txt".to_vec(), attributes: 0, created: false },
        ];
        let (out, unparsable) = enrich_changes(&raw, |rec| match rec {
            10 => Ok(ParseOutcome::NotInUse),
            11 => Ok(ParseOutcome::Unparsable),
            12 => Err(io::Error::other("transient")),
            _ => unreachable!(),
        });
        assert_eq!(unparsable, 1);
        assert_eq!(
            out,
            [
                Change::Delete { frn: 10 },
                raw[1].clone(), // Unparsable falls back to Upsert, never Delete
                raw[2].clone(), // Err falls back to Upsert
            ]
        );
    }

    #[test]
    fn enrich_emits_new_parent_before_moved_child() {
        use crate::index::tests::{find, sample};
        use crate::mft::{MftLink, MftRecord};

        let mut ix = sample();
        // Add a.txt (rec 500) under C:\Users\Tim (rec 106) first.
        ix.apply(0, &[Change::Upsert { frn: 500, parent_frn: 106, name: b"a.txt".to_vec(), attributes: 0, created: true }]);

        // One USN batch:
        // 1. a.txt (500) modified
        // 2. folder New (501) created under Tim (106)
        // 3. a.txt (500) moved into New (501)
        let batch = vec![
            Change::Upsert { frn: 500, parent_frn: 106, name: b"a.txt".to_vec(), attributes: 0, created: false },
            Change::Upsert { frn: 501, parent_frn: 106, name: b"New".to_vec(), attributes: 0x10, created: true },
            Change::Upsert { frn: 500, parent_frn: 501, name: b"a.txt".to_vec(), attributes: 0, created: false },
        ];

        let (enriched, unparsable) = enrich_changes(&batch, |rec| match rec {
            500 => Ok(ParseOutcome::Parsed(MftRecord {
                frn: 500,
                is_dir: false,
                attributes: 0,
                size: 123,
                mtime: 999,
                ctime: 888,
                links: vec![MftLink { parent_frn: 501, name: b"a.txt".to_vec() }],
            })),
            501 => Ok(ParseOutcome::Parsed(MftRecord {
                frn: 501,
                is_dir: true,
                attributes: 0x10,
                size: 0,
                mtime: 999,
                ctime: 999,
                links: vec![MftLink { parent_frn: 106, name: b"New".to_vec() }],
            })),
            _ => unreachable!(),
        });
        assert_eq!(unparsable, 0);
        // Folder 501 must be emitted before child 500.
        assert!(matches!(enriched[0], Change::SyncRecord { frn: 501, .. }));
        assert!(matches!(enriched[1], Change::SyncRecord { frn: 500, .. }));

        ix.apply(0, &enriched);
        assert_eq!(ix.path(find(&ix, "a.txt")), b"C:\\Users\\Tim\\New\\a.txt");
    }

    #[test]
    fn enrich_breaks_parent_cycles() {
        use crate::mft::{MftLink, MftRecord};
        let batch = vec![
            Change::Upsert { frn: 20, parent_frn: 21, name: b"x".to_vec(), attributes: 0x10, created: false },
            Change::Upsert { frn: 21, parent_frn: 20, name: b"y".to_vec(), attributes: 0x10, created: false },
        ];
        let (out, unparsable) = enrich_changes(&batch, |rec| {
            let parent = if rec == 20 { 21 } else { 20 };
            Ok(ParseOutcome::Parsed(MftRecord {
                frn: rec,
                is_dir: true,
                attributes: 0x10,
                size: 0,
                mtime: 0,
                ctime: 0,
                links: vec![MftLink { parent_frn: parent, name: b"d".to_vec() }],
            }))
        });
        assert_eq!(unparsable, 0);
        assert_eq!(out.len(), 2);
    }
}
