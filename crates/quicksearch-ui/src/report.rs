//! Crash log and the "Copy problem report" button.
//!
//! The window has no console, so a panic would vanish. [`install_crash_log`] appends each one
//! (message, place, backtrace) to `%LOCALAPPDATA%\QuickSearch\crash.log`. [`problem_report`]
//! gathers what someone helping needs: versions, Windows, the drives the service indexed (with
//! any error it gave for them) and the end of the crash log. It holds no file names.

use std::io::Write;
use std::path::PathBuf;

/// Kept under this size: the oldest half is dropped.
const CRASH_LOG_MAX: u64 = 256 << 10;
/// Lines of the crash log put in a report.
const REPORT_LINES: usize = 60;

fn crash_log_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("QuickSearch").join("crash.log"))
}

/// Writes every panic to the crash log, then lets the default handler run.
pub fn install_crash_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = crash_log_path() {
            let msg = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(no message)");
            let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            let thread = std::thread::current().name().unwrap_or("unnamed").to_owned();
            let bt = std::backtrace::Backtrace::force_capture();
            let text = format!(
                "---- {} Quick Search {} crashed on thread '{thread}' at {place}\n{msg}\n{bt}\n",
                crate::fmt_utc_now(),
                env!("CARGO_PKG_VERSION")
            );
            let _ = append(&path, &text);
        }
        default(info);
    }));
}

fn append(path: &PathBuf, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > CRASH_LOG_MAX) {
        let old = std::fs::read(path)?;
        let half = &old[old.len() / 2..];
        let start = half.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
        std::fs::write(path, &half[start..])?;
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// The last `n` lines of the crash log, or `None` if there isn't one.
fn crash_tail(n: usize) -> Option<String> {
    let text = std::fs::read_to_string(crash_log_path()?).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    Some(lines[lines.len().saturating_sub(n)..].join("\n"))
}

/// `Windows 11 Home 24H2 (build 26100.1234)`, from the registry.
fn windows_version() -> String {
    let get = |name: &str| reg_string(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", name);
    let product = get("ProductName").unwrap_or_else(|| "Windows".into());
    let build: u32 = get("CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0);
    // Windows 11 still says "Windows 10" in ProductName.
    let product = if build >= 22000 { product.replacen("Windows 10", "Windows 11", 1) } else { product };
    let display = get("DisplayVersion").unwrap_or_default();
    let ubr = reg_dword(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "UBR").unwrap_or(0);
    format!("{product} {display} (build {build}.{ubr})")
}

fn reg_string(key: &str, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if ok.is_err() {
        return None;
    }
    let n = (len as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_owned())
}

fn reg_dword(key: &str, name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::HSTRING;
    let mut v = 0u32;
    let mut len = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut len),
        )
    };
    ok.is_ok().then_some(v)
}

/// The text the "Copy problem report" button puts on the clipboard.
pub fn problem_report() -> String {
    let mut out = format!(
        "Quick Search problem report\nWindow: {}\nWindows: {}\nTime: {}\n",
        env!("CARGO_PKG_VERSION"),
        windows_version(),
        crate::fmt_utc_now()
    );
    let status = quicksearch_client::Conn::open().and_then(|mut c| c.status());
    match status {
        Ok(s) => {
            out += &format!("Service: {}, {} entries, {} MB\n", s.service_version, s.total_entries, s.memory_bytes >> 20);
            for v in &s.volumes {
                let detail = if v.detail.is_empty() { String::new() } else { format!(" ({})", v.detail) };
                out += &format!("  {} {} {:?}: {} entries{detail}\n", v.root, v.filesystem, v.state, v.entries);
            }
        }
        Err(e) => out += &format!("Service: not answering: {e}\n"),
    }
    match crash_tail(REPORT_LINES) {
        Some(t) if !t.trim().is_empty() => out += &format!("\nLast crashes (end of crash.log):\n{t}\n"),
        _ => out += "\nNo crashes logged.\n",
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_has_versions_and_windows() {
        let r = problem_report();
        println!("{r}");
        assert!(r.starts_with("Quick Search problem report"));
        assert!(windows_version().contains("(build "), "{}", windows_version());
    }

    #[test]
    fn crash_log_drops_its_oldest_half_when_full() {
        let path = std::env::temp_dir().join(format!("qs-crash-test-{}.log", std::process::id()));
        let line = "x".repeat(99) + "\n";
        for _ in 0..(CRASH_LOG_MAX as usize / 100 + 10) {
            append(&path, &line).unwrap();
        }
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len <= CRASH_LOG_MAX + 100, "{len}");
        assert!(std::fs::read_to_string(&path).unwrap().lines().all(|l| l.len() == 99));
        let _ = std::fs::remove_file(path);
    }
}
