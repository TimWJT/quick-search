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
    fn unix_to_filetime() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        assert_eq!(to_filetime(t), 116_444_736_010_000_000);
    }
}
