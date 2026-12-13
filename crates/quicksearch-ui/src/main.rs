//! Quick Search window.
//!
//! ```text
//! quicksearch          open the window (or bring the running one forward)
//! quicksearch --tray   start in the tray only (used by "Start with Windows")
//! quicksearch --quit   close the running window cleanly (used by the installer)
//! ```
//!
//! Native Win32: an edit box, a virtual list view and a preview pane. Searches go to the
//! service over the pipe on a worker thread ([`worker`]), so typing never waits. Runs as the
//! signed-in user (never elevated): opening, dragging and the right-click menu are Explorer's.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod actions;
mod fmt;
#[cfg(windows)]
mod preview;
#[cfg(windows)]
mod report;
mod settings;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod sound;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod updater;
#[cfg(windows)]
mod worker;

#[cfg(not(windows))]
fn main() {
    eprintln!("Quick Search only runs on Windows.");
}

#[cfg(windows)]
fn main() {
    report::install_crash_log();
    ui::run();
}

/// Now as UTC `YYYY-MM-DD HH:MM:SSZ`.
pub fn fmt_utc_now() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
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

#[cfg(windows)]
pub const WM_APP_RESULTS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
#[cfg(windows)]
pub const WM_APP_PREVIEW: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;
#[cfg(windows)]
pub const WM_APP_UPDATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 6;
