//! Crash log and the "Copy problem report" button.
//!
//! The window has no console, so a panic would vanish. [`install_crash_log`] appends each one
//! (message, place, backtrace) to `%LOCALAPPDATA%\QuickSearch\crash.log`. [`problem_report`]
//! gathers what someone helping needs: versions, Windows, the state of each drive the service
//! indexed and when and where recent crashes happened. It's built from known fields only, so
//! it holds no file names (crash messages and backtraces stay in the log).

use std::io::Write;
use std::path::PathBuf;

/// Kept under this size: the oldest half is dropped.
const CRASH_LOG_MAX: u64 = 256 << 10;
/// Crashes listed in a report (newest last).
const REPORT_CRASHES: usize = 5;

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

/// The whole crash log (kept under `CRASH_LOG_MAX`), or `None` if there isn't one.
fn crash_log() -> Option<String> {
    std::fs::read_to_string(crash_log_path()?).ok()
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
    let status = quicksearch_client::Conn::open().and_then(|mut c| c.status()).map_err(|e| error_kind(&e));
    build_report(&windows_version(), status, crash_log())
}

/// What went wrong talking to the service, as a kind only: an error's own text can name files.
fn error_kind(e: &quicksearch_client::ClientError) -> String {
    use quicksearch_client::ClientError as E;
    match e {
        E::NotRunning => "not running".into(),
        E::Io(e) => format!("I/O error ({:?})", e.kind()),
        E::Protocol(_) => "protocol error".into(),
        E::WrongVersion => "a different version".into(),
        E::Service(r) => format!("error {:?}", r.code),
        E::Untrusted => "the pipe isn't the service's".into(),
    }
}

/// The report, built only from known fields: versions, Windows, each drive's state and size,
/// and when and where in Quick Search's own code each recent crash happened. Crash messages,
/// backtraces and the service's error texts stay on this PC (they can name files).
fn build_report(windows: &str, status: Result<quicksearch_proto::StatusReply, String>, crash_log: Option<String>) -> String {
    let mut out = format!(
        "Quick Search problem report\nWindow: {}\nWindows: {}\nTime: {}\n",
        env!("CARGO_PKG_VERSION"),
        safe(windows, |c| c.is_ascii_alphanumeric() || " ().-".contains(c)),
        crate::fmt_utc_now()
    );
    match status {
        Ok(s) => {
            out += &format!(
                "Service: {}, {} entries, {} MB\n",
                safe(&s.service_version, |c| c.is_ascii_alphanumeric() || c == '.'),
                s.total_entries,
                s.memory_bytes >> 20
            );
            for v in &s.volumes {
                out += &format!(
                    "  {} {} {:?}: {} entries\n",
                    safe(&v.root, |c| c.is_ascii_alphabetic() || ":\\".contains(c)),
                    safe(&v.filesystem, |c| c.is_ascii_alphanumeric()),
                    v.state,
                    v.entries
                );
            }
        }
        Err(kind) => out += &format!("Service: not answering: {kind}\n"),
    }
    let crashes = crash_log.as_deref().map(crash_lines).unwrap_or_default();
    if crashes.is_empty() {
        out += "\nNo crashes logged.\n";
    } else {
        out += "\nLast crashes (messages and backtraces stay in crash.log on this PC):\n";
        for c in &crashes[crashes.len().saturating_sub(REPORT_CRASHES)..] {
            out += &format!("  {c}\n");
        }
    }
    out
}

/// `text` if every character passes `ok`, otherwise `?`.
fn safe(text: &str, ok: impl Fn(char) -> bool) -> String {
    if !text.is_empty() && text.chars().all(ok) { text.to_owned() } else { "?".into() }
}

/// One line per crash, from the log's header lines (`---- <time> Quick Search <version> crashed
/// on thread '<name>' at <place>`), keeping the place only when it's in Quick Search's own source.
fn crash_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("---- ")?;
            let (time, rest) = rest.split_once(" Quick Search ")?;
            let (version, rest) = rest.split_once(" crashed on thread '")?;
            let (thread, place) = rest.split_once("' at ")?;
            let time = safe(time, |c| c.is_ascii_digit() || " -:TZUC".contains(c));
            let version = safe(version, |c| c.is_ascii_digit() || c == '.');
            let thread = safe(thread, |c| c.is_ascii_alphanumeric() || "-_".contains(c));
            let ours = place.replace('/', "\\");
            let place =
                if ours.starts_with("crates\\quicksearch") && ours.chars().all(|c| c.is_ascii_alphanumeric() || "\\_-.:".contains(c)) {
                    ours
                } else {
                    "outside Quick Search's code".into()
                };
            Some(format!("{time}  v{version}  thread {thread}  at {place}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_has_versions_and_windows() {
        // Built from fixtures: a unit test mustn't start the installed service or read the
        // real crash log.
        let r = build_report("Windows 11 Home 24H2 (build 26100.1)", Err("not running".into()), None);
        assert!(r.starts_with("Quick Search problem report"));
        assert!(r.contains("Windows 11") && r.contains("No crashes logged"));
        assert!(windows_version().contains("(build "), "{}", windows_version());
    }

    #[test]
    fn report_holds_no_file_names() {
        let crash = "---- 2026-12-13 23:54:00 UTC Quick Search 2.3.0 crashed on thread 'main' at crates\\quicksearch-ui\\src\\ui.rs:120:5\n\
                     Cannot open \"D:\\Work\\Project Aurora budget.xlsx\" or notes.docx or D:\\Work\\private_module.rs\n\
                     stack backtrace:\n   0: C:\\Users\\x\\.cargo\\registry\\src\\lib.rs:5:9\n\
                     ---- 2026-12-14 00:01:00 UTC Quick Search 2.3.1 crashed on thread 'search' at C:\\Users\\x\\.cargo\\registry\\src\\secret_lib.rs:5:9\n\
                     ---- 2026-12-14 00:02:00 UTC Quick Search 2.3.1 crashed on thread 'D:\\Work\\plan.docx' at crates\\quicksearch-ui\\src\\worker.rs:9";
        let volumes = vec![quicksearch_proto::VolumeStatus {
            root: "C:".into(),
            filesystem: "NTFS".into(),
            state: quicksearch_proto::VolumeState::Failed,
            entries: 5,
            detail: "can't read D:\\Work\\Project Aurora budget.xlsx".into(),
        }];
        let status = quicksearch_proto::StatusReply { service_version: "2.3.1".into(), volumes, total_entries: 5, memory_bytes: 0 };
        let r = build_report("Windows", Ok(status), Some(crash.into()));
        for leak in
            ["Work", "Aurora", "budget", "xlsx", "notes", "docx", "private_module", "Users", "registry", "secret_lib", "stack backtrace:"]
        {
            assert!(!r.contains(leak), "{leak} leaked:\n{r}");
        }
        assert!(r.contains("at crates\\quicksearch-ui\\src\\ui.rs:120:5"), "{r}");
        assert!(r.contains("thread search  at outside Quick Search's code"), "{r}");
        assert!(r.contains("thread ?  at crates\\quicksearch-ui\\src\\worker.rs:9"), "{r}");
        assert!(r.contains("C: NTFS Failed: 5 entries"), "{r}");

        let r = build_report("Windows", Err(error_kind(&quicksearch_client::ClientError::Protocol("D:\\Work\\a.txt".into()))), None);
        assert!(r.contains("not answering: protocol error") && !r.contains("Work"), "{r}");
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
