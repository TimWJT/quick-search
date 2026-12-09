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

mod fmt;
#[cfg(windows)]
mod preview;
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
    ui::run();
}

#[cfg(windows)]
pub const WM_APP_RESULTS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
#[cfg(windows)]
pub const WM_APP_PREVIEW: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;
#[cfg(windows)]
pub const WM_APP_UPDATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 6;
