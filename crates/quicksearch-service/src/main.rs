//! Quick Search Windows service: indexes NTFS volumes, follows their USN journals, and answers
//! queries over a secured named pipe.
//!
//! ```text
//! quicksearch-service --install     copy to Program Files, register and start (admin)
//! quicksearch-service --uninstall   stop, unregister, remove files and the snapshot (admin)
//! quicksearch-service --console     run in this window until Enter (admin; for testing)
//! ```
//! With no arguments it expects to be started by the Service Control Manager.

#[cfg(windows)]
mod engine;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod scm;

use std::io::Write;
use std::sync::Mutex;

static CONSOLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set when running as the service or `--console`; tests log nowhere.
static LOG_TO_FILE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LOG: Mutex<()> = Mutex::new(());

/// Appends a line to `%ProgramData%\QuickSearch\service.log` (kept under 1 MB, one old copy),
/// and to stderr in `--console` mode.
pub fn log(line: &str) {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let text = format!("{} {line}\n", fmt_time(stamp));
    if CONSOLE.load(std::sync::atomic::Ordering::Relaxed) {
        eprint!("{text}");
    }
    #[cfg(windows)]
    if LOG_TO_FILE.load(std::sync::atomic::Ordering::Relaxed) {
        let _g = LOG.lock();
        // Checked and secured once: `snapshot_dir` rewrites the folder's ACL each call.
        static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        if let Some(dir) = DIR.get_or_init(|| quicksearch_core::win::snapshot_dir().ok()) {
            let path = dir.join("service.log");
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
                let _ = std::fs::rename(&path, dir.join("service.old.log"));
            }
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(text.as_bytes());
            }
        }
    }
}

/// UTC `YYYY-MM-DD HH:MM:SS` from Unix seconds.
fn fmt_time(t: u64) -> String {
    let (days, secs) = (t / 86400, t % 86400);
    // Civil-from-days (Howard Hinnant).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", secs / 3600, secs / 60 % 60, secs % 60)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("quicksearch-service only runs on Windows.");
    std::process::exit(3);
}

/// Asks Windows not to run this process in efficiency mode (EcoQoS). Windows otherwise treats a
/// service as background work: slower clocks and the efficient cores, which made every search
/// about twice as slow (measured: 10 ms became 18 ms). The service sleeps between searches, so
/// this costs nothing while idle.
#[cfg(windows)]
fn full_speed() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    // Control the setting (mask), and turn throttling off (state 0).
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: a valid struct of the size given, for our own process.
    let ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        log("couldn't turn off efficiency mode; searches may be slower");
    }
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None => scm::run_as_service(),
        Some("--install") => scm::install(),
        Some("--uninstall") => scm::uninstall(),
        Some("--console") => console(),
        Some("--date-created") => set_date_created(args.get(1).map(String::as_str)),
        Some("-V" | "--version") => {
            println!("quicksearch-service {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some(_) => {
            eprintln!("{}", USAGE);
            2
        }
    };
    std::process::exit(code);
}

const USAGE: &str = "\
quicksearch-service: the Quick Search background service

  --install     Copy to Program Files, register the service and start it (admin)
  --uninstall   Stop and remove the service, its files and its saved index (admin)
  --console     Run in this window until you press Enter (admin, for testing)
  --date-created on|off
                Index the date each file was created (on by default; off saves ~9 MB
                and turns off dc: and sorting by date created). Admin; restarts the service
  --version     Show the version";

/// `--date-created on|off`: writes `service.ini` and restarts the service if it's running.
#[cfg(windows)]
fn set_date_created(v: Option<&str>) -> i32 {
    let on = match v.map(str::to_ascii_lowercase).as_deref() {
        Some("on") => true,
        Some("off") => false,
        _ => {
            eprintln!("quicksearch-service: use --date-created on or --date-created off");
            return 2;
        }
    };
    if !quicksearch_core::win::is_elevated() {
        eprintln!("quicksearch-service: --date-created needs an admin terminal.");
        return 3;
    }
    let path = match quicksearch_core::win::service_ini_path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("quicksearch-service: can't use the settings folder: {e}");
            return 3;
        }
    };
    let text = format!(
        "# Quick Search service settings. Change with: quicksearch-service --date-created on|off
date_created = {on}
"
    );
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("quicksearch-service: can't write {}: {e}", path.display());
        return 3;
    }
    println!("Date created is now {}.", if on { "on" } else { "off" });
    match scm::restart_if_running() {
        Ok(true) => println!("Restarted the service.{}", if on { " It rereads the drives once (a few seconds)." } else { "" }),
        Ok(false) => println!("The service isn't running; the setting applies when it starts."),
        Err(e) => println!("Restart the service to apply it ({e})."),
    }
    0
}

/// Starts the engine and the pipe. Returns them for the caller to stop.
#[cfg(windows)]
fn start() -> Result<(std::sync::Arc<engine::Engine>, pipe::Server), String> {
    LOG_TO_FILE.store(true, std::sync::atomic::Ordering::Relaxed);
    full_speed();
    quicksearch_core::win::set_date_created(quicksearch_core::win::read_date_created_setting());
    let engine = engine::Engine::new();
    let server = pipe::Server::start(engine.clone(), quicksearch_proto::PIPE_NAME).map_err(|e| {
        format!("can't create the pipe {}: {e} (is another Quick Search service already running?)", quicksearch_proto::PIPE_NAME)
    })?;
    log(&format!("quicksearch-service {} listening on {}", env!("CARGO_PKG_VERSION"), quicksearch_proto::PIPE_NAME));
    let e = engine.clone();
    std::thread::Builder::new()
        .name("load".into())
        .spawn(move || {
            let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.load()));
            if let Err(payload) = loaded {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                log(&format!("load thread panicked ({msg}); exiting so Windows restarts the service"));
                std::process::exit(1);
            }
            // Periodic snapshot while running.
            while !e.is_stopping() {
                for _ in 0..300 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if e.is_stopping() {
                        return;
                    }
                    // The index lock may be poisoned, so every query would fail from now on.
                    // Exit without reporting a stop: the service's failure actions restart it
                    // (from the last snapshot plus the journal) 5 s later.
                    if e.watcher_failed() {
                        log("following changes failed; exiting so Windows restarts the service");
                        std::process::exit(1);
                    }
                }
                let saved = e.maybe_save();
                e.maybe_trim(saved);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((engine, server))
}

#[cfg(windows)]
fn stop(engine: &engine::Engine, server: pipe::Server) {
    log("stopping");
    server.stop();
    engine.shutdown();
    log("stopped");
}

#[cfg(windows)]
fn console() -> i32 {
    if !quicksearch_core::win::is_elevated() {
        eprintln!("quicksearch-service: --console reads the drives directly, which needs an admin terminal.");
        return 3;
    }
    CONSOLE.store(true, std::sync::atomic::Ordering::Relaxed);
    let (engine, server) = match start() {
        Ok(x) => x,
        Err(e) => {
            eprintln!("quicksearch-service: {e}");
            return 3;
        }
    };
    eprintln!("Running. Press Enter to stop.");
    let _ = std::io::stdin().read_line(&mut String::new());
    stop(&engine, server);
    0
}

#[cfg(test)]
mod tests {
    #[test]
    fn time_format() {
        assert_eq!(super::fmt_time(0), "1970-01-01 00:00:00Z");
        assert_eq!(super::fmt_time(1_796_601_600 + 3661), "2026-12-07 01:01:01Z");
    }
}
