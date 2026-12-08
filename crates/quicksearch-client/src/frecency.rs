//! The per-user frecency table: which files were opened from Quick Search, how often and how
//! recently.
//!
//! Stored in `%LOCALAPPDATA%\QuickSearch\frecency.tsv`, one line per path:
//! `count<TAB>last opened (Unix seconds)<TAB>path`. Paths are WTF-8 bytes, the same as on the
//! wire. Tabs and newlines can't appear in Windows file names, so the format needs no escaping.
//! Saved atomically (temp file, then rename). The window is the only writer.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The table keeps at most this many paths; the lowest scores go first.
pub const MAX_ENTRIES: usize = 1000;
/// At most this many frecent files are pinned above a query's results.
pub const MAX_PINS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: Vec<u8>,
    pub count: u32,
    /// Unix seconds.
    pub last: u64,
}

#[derive(Debug, Default, Clone)]
pub struct Frecency {
    pub entries: Vec<Entry>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Opens count for more when they were recent: within an hour ×4, a day ×2, a week ×1,
/// a month ×½, older ×¼.
pub fn score(e: &Entry, now: u64) -> f64 {
    let age = now.saturating_sub(e.last);
    let w = match age {
        a if a < 3600 => 4.0,
        a if a < 86_400 => 2.0,
        a if a < 7 * 86_400 => 1.0,
        a if a < 30 * 86_400 => 0.5,
        _ => 0.25,
    };
    e.count as f64 * w
}

/// `%LOCALAPPDATA%\QuickSearch\frecency.tsv`, or `None` if `LOCALAPPDATA` isn't set.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("QuickSearch").join("frecency.tsv"))
}

impl Frecency {
    /// Reads the table. A missing file is an empty table; bad lines are skipped.
    pub fn load(path: &Path) -> Frecency {
        let Ok(bytes) = std::fs::read(path) else {
            return Frecency::default();
        };
        Frecency::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Frecency {
        let mut entries = Vec::new();
        // Notepad and PowerShell 5 may save the file with a UTF-8 byte order mark.
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        for line in bytes.split(|&b| b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let mut parts = line.splitn(3, |&b| b == b'\t');
            let (Some(c), Some(l), Some(p)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let num = |b: &[u8]| std::str::from_utf8(b).ok()?.parse::<u64>().ok();
            let (Some(count), Some(last)) = (num(c), num(l)) else {
                continue;
            };
            if p.is_empty() || count == 0 {
                continue;
            }
            entries.push(Entry { path: p.to_vec(), count: count.min(u32::MAX as u64) as u32, last });
        }
        Frecency { entries }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for e in &self.entries {
            out.extend_from_slice(format!("{}\t{}\t", e.count, e.last).as_bytes());
            out.extend_from_slice(&e.path);
            out.push(b'\n');
        }
        out
    }

    /// Writes to a unique temp file next to `path`, then renames it over `path`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("frecency");
        let tmp = path.with_file_name(format!("{stem}.{}.{n}.tmp", std::process::id()));
        let res = (|| -> io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&self.to_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    /// Records that `path` was opened at `now`, then trims the table to [`MAX_ENTRIES`].
    pub fn record(&mut self, path: &[u8], now: u64) {
        match self.entries.iter_mut().find(|e| eq_path(&e.path, path)) {
            Some(e) => {
                e.count = e.count.saturating_add(1);
                e.last = now;
                e.path = path.to_vec(); // keep the newest spelling
            }
            None => self.entries.push(Entry { path: path.to_vec(), count: 1, last: now }),
        }
        if self.entries.len() > MAX_ENTRIES {
            self.entries.sort_by(|a, b| score(b, now).total_cmp(&score(a, now)));
            self.entries.truncate(MAX_ENTRIES);
        }
    }

    /// Paths that might match `text`, best score first, at most `max`. A loose check: every
    /// plain word must be in the name (or in the path, for a word with `\` or `/`). Filters,
    /// wildcards and `!` words are left to the service, which confirms each candidate. No
    /// candidates without a plain word, or for regex queries.
    pub fn candidates(&self, text: &str, regex: bool, match_case: bool, match_path: bool, now: u64, max: usize) -> Vec<Vec<u8>> {
        if regex || max == 0 {
            return Vec::new();
        }
        let words = plain_words(text);
        if words.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(&Entry, f64)> = self
            .entries
            .iter()
            .filter(|e| {
                let path = String::from_utf8_lossy(&e.path);
                let name = path.rsplit('\\').next().unwrap_or(&path);
                words.iter().all(|w| {
                    let hay = if match_path || w.contains('\\') { &*path } else { name };
                    if match_case { hay.contains(w.as_str()) } else { hay.to_lowercase().contains(&w.to_lowercase()) }
                })
            })
            .map(|e| (e, score(e, now)))
            .collect();
        hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        hits.into_iter().take(max).map(|(e, _)| e.path.clone()).collect()
    }
}

/// Windows paths compare case-insensitively.
pub fn eq_path(a: &[u8], b: &[u8]) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    String::from_utf8_lossy(a).to_lowercase() == String::from_utf8_lossy(b).to_lowercase()
}

/// The query's plain words: not filters, not `!` words, no wildcards. Quotes group words.
fn plain_words(text: &str) -> Vec<String> {
    const FILTERS: [&str; 10] = ["ext", "file", "files", "folder", "folders", "regex", "size", "dm", "dc", ""];
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut push = |w: &mut String| {
        let word = std::mem::take(w);
        if word.is_empty() || word.starts_with('!') || word.contains(['*', '?']) {
            return;
        }
        if let Some((name, _)) = word.split_once(':')
            && FILTERS.contains(&name.to_ascii_lowercase().as_str())
        {
            return;
        }
        out.push(word.replace('/', "\\"));
    };
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => push(&mut cur),
            c => cur.push(c),
        }
    }
    push(&mut cur);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;

    #[test]
    fn round_trip_and_bad_lines() {
        let mut f = Frecency::default();
        f.record(b"C:\\Users\\Tim\\notes.md", 1000);
        f.record(b"C:\\Users\\Tim\\notes.md", 2000);
        f.record("C:\\Users\\Tim\\Ünïcødé.txt".as_bytes(), 3000);
        let back = Frecency::parse(&f.to_bytes());
        assert_eq!(back.entries, f.entries);
        assert_eq!(back.entries[0].count, 2);
        let junk = Frecency::parse(b"x\ty\tC:\\a\n3\t5\n0\t1\tC:\\b\r\n2\t9\tC:\\c\r\n");
        assert_eq!(junk.entries, [Entry { path: b"C:\\c".to_vec(), count: 2, last: 9 }]);
        let bom = Frecency::parse(b"\xEF\xBB\xBF4\t7\tC:\\first\n");
        assert_eq!(bom.entries, [Entry { path: b"C:\\first".to_vec(), count: 4, last: 7 }]);
    }

    #[test]
    fn recent_and_frequent_wins() {
        let now = 100 * DAY;
        let mut f = Frecency::default();
        for _ in 0..10 {
            f.record(b"C:\\old\\report.pdf", now - 60 * DAY); // 10 × ¼ = 2.5
        }
        f.record(b"C:\\new\\report.docx", now - 60); // 1 × 4 = 4
        f.record(b"C:\\new\\other.txt", now);
        assert_eq!(
            f.candidates("report", false, false, false, now, 3),
            [b"C:\\new\\report.docx".to_vec(), b"C:\\old\\report.pdf".to_vec()]
        );
        assert_eq!(f.candidates("REPORT ext:pdf", false, false, false, now, 1), [b"C:\\new\\report.docx".to_vec()]);
        assert!(f.candidates("REPORT", false, true, false, now, 3).is_empty());
        assert_eq!(f.candidates("old\\ rep", false, false, false, now, 3), [b"C:\\old\\report.pdf".to_vec()]);
        assert_eq!(f.candidates("\"report.p\" !x *.pdf", false, false, false, now, 3).len(), 1);
        // Words only in the folder don't count unless they're path words or match_path is on.
        assert!(f.candidates("new", false, false, false, now, 3).is_empty());
        assert_eq!(f.candidates("new", false, false, true, now, 3).len(), 2);
        assert!(f.candidates("ext:pdf", false, false, false, now, 3).is_empty());
        assert!(f.candidates("report", true, false, false, now, 3).is_empty());
    }

    #[test]
    fn same_path_any_case_is_one_entry_and_the_table_is_capped() {
        let mut f = Frecency::default();
        f.record(b"C:\\A.txt", 1);
        f.record(b"c:\\a.TXT", 2);
        assert_eq!(f.entries.len(), 1);
        assert_eq!(f.entries[0].path, b"c:\\a.TXT");
        for i in 0..MAX_ENTRIES + 5 {
            f.record(format!("C:\\f{i}").as_bytes(), 10 + i as u64);
        }
        assert_eq!(f.entries.len(), MAX_ENTRIES);
        assert!(f.entries.iter().any(|e| e.path == b"c:\\a.TXT")); // count 2 beats count 1
    }

    #[test]
    fn save_is_atomic() {
        let dir = std::env::temp_dir().join(format!("qs-frecency-{}", std::process::id()));
        let path = dir.join("frecency.tsv");
        let mut f = Frecency::default();
        f.record(b"C:\\x.txt", 5);
        f.save(&path).unwrap();
        f.save(&path).unwrap();
        assert!(!path.with_extension("tmp").exists());
        assert_eq!(Frecency::load(&path).entries, f.entries);
        assert!(Frecency::load(&dir.join("missing")).entries.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
