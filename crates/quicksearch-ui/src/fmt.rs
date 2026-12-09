//! Text for the results list and the preview: names, folders, sizes and dates.

/// `C:\Users\Tim\notes.md` → (`notes.md`, `C:\Users\Tim`). A drive root keeps its backslash.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rfind('\\') {
        Some(i) if i + 1 < path.len() => {
            let folder = &path[..i];
            // `C:` alone reads as "current folder on C"; show `C:\`.
            if folder.len() == 2 && folder.ends_with(':') { (&path[i + 1..], &path[..=i]) } else { (&path[i + 1..], folder) }
        }
        _ => (path, ""),
    }
}

/// Explorer-style sizes: `0 bytes`, `812 bytes`, `1.4 KB`, `23.5 MB`, `1.02 GB`.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    let digits = if v < 10.0 {
        2
    } else if v < 100.0 {
        1
    } else {
        0
    };
    format!("{v:.digits$} {}", UNITS[u])
}

/// `1234567` → `1,234,567`.
pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A FILETIME (100 ns ticks since 1601, UTC) as local `YYYY-MM-DD HH:MM`, or empty for 0.
#[cfg(windows)]
pub fn filetime(ft: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if ft == 0 {
        return String::new();
    }
    let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute)
}

/// A `SystemTime` as a FILETIME, for files read from disk (the recent list, the preview).
pub fn to_filetime(t: std::time::SystemTime) -> u64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() + 11_644_473_600) * 10_000_000 + d.subsec_nanos() as u64 / 100,
        Err(_) => 0,
    }
}

/// How long ago `ft` was, for the Modified column: `Today 14:05`, `Yesterday`, `3 days ago`,
/// `2 wk ago`, `5 mo ago`, `2 yr ago`. Days are counted by local calendar date.
#[cfg(windows)]
pub fn age(ft: u64, now: u64) -> String {
    let (Some(t), Some(n)) = (local_days(ft), local_days(now)) else {
        return String::new();
    };
    age_from_days(n.0 - t.0, t.1)
}

/// Picks the wording once the local calendar days between the two times are known.
pub fn age_from_days(days: i64, time: (u16, u16)) -> String {
    match days {
        i64::MIN..=0 => format!("Today {:02}:{:02}", time.0, time.1),
        1 => "Yesterday".into(),
        2..=6 => format!("{days} days ago"),
        7..=59 => format!("{} wk ago", days / 7),
        60..=364 => format!("{} mo ago", days / 30),
        _ => format!("{} yr ago", days / 365),
    }
}

/// A FILETIME as (local day number, (hour, minute)).
#[cfg(windows)]
fn local_days(ft: u64) -> Option<(i64, (u16, u16))> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime};
    if ft == 0 {
        return None;
    }
    let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut lf = FILETIME::default();
    unsafe {
        FileTimeToSystemTime(&f, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
        SystemTimeToFileTime(&local, &mut lf).ok()?;
    }
    let ticks = ((lf.dwHighDateTime as u64) << 32) | lf.dwLowDateTime as u64;
    Some(((ticks / 864_000_000_000) as i64, (local.wHour, local.wMinute)))
}

/// UTF-16 with a trailing NUL, for Win32.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A WTF-8 path from the wire as UTF-16 with a trailing NUL. Lone surrogates survive, so
/// shell calls get the real name even when UTF-8 can't spell it.
pub fn wide_wtf8(path: &[u8]) -> Vec<u16> {
    let mut out = Vec::with_capacity(path.len() + 1);
    if !quicksearch_proto::wtf8::to_wide(path, &mut out) {
        out.clear();
        out.extend(String::from_utf8_lossy(path).encode_utf16());
    }
    out.push(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_paths() {
        assert_eq!(split_path(r"C:\Users\Tim\notes.md"), ("notes.md", r"C:\Users\Tim"));
        assert_eq!(split_path(r"C:\Windows"), ("Windows", r"C:\"));
        assert_eq!(split_path(r"C:\"), (r"C:\", ""));
        assert_eq!(split_path("odd"), ("odd", ""));
    }

    #[test]
    fn sizes_like_explorer() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1023), "1023 bytes");
        assert_eq!(size(1024), "1.00 KB");
        assert_eq!(size(1536), "1.50 KB");
        assert_eq!(size(23 * 1024 * 1024 + 512 * 1024), "23.5 MB");
        assert_eq!(size(500 * 1024 * 1024), "500 MB");
        assert_eq!(size(1 << 40), "1.00 TB");
    }

    #[test]
    fn groups_digits() {
        assert_eq!(group(0), "0");
        assert_eq!(group(999), "999");
        assert_eq!(group(1000), "1,000");
        assert_eq!(group(1_234_567), "1,234,567");
    }

    #[test]
    fn ages() {
        assert_eq!(age_from_days(0, (9, 5)), "Today 09:05");
        assert_eq!(age_from_days(1, (0, 0)), "Yesterday");
        assert_eq!(age_from_days(3, (0, 0)), "3 days ago");
        assert_eq!(age_from_days(20, (0, 0)), "2 wk ago");
        assert_eq!(age_from_days(100, (0, 0)), "3 mo ago");
        assert_eq!(age_from_days(800, (0, 0)), "2 yr ago");
    }

    #[test]
    fn unix_to_filetime() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        assert_eq!(to_filetime(t), 116_444_736_010_000_000);
    }
}
