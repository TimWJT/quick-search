//! Starting and stopping `quicksearch-service` from the user's side.
//!
//! The service is installed to start on demand: [`Conn::open`](crate::Conn::open) starts it when
//! the pipe isn't there, and the window stops it when it fully quits (Quit in the tray menu), so
//! nothing stays in memory while Quick Search is closed. `--install` lets signed-in users start
//! and stop it (and only that); without that right these calls fail quietly.

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT,
    SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STATUS, SERVICE_STOP, SERVICE_STOPPED, StartServiceW,
};

const SERVICE_NAME: &str = "QuickSearch";

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn open(access: u32) -> Option<(Sc, Sc)> {
    let name: Vec<u16> = SERVICE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: null machine/database = this PC's active database; the name is NUL-terminated.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return None;
    }
    let scm = Sc(scm);
    let svc = unsafe { OpenServiceW(scm.0, name.as_ptr(), access) };
    if svc.is_null() { None } else { Some((scm, Sc(svc))) }
}

/// Asks Windows to start the service. `true` if it was started or is already starting/running.
pub fn start() -> bool {
    const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
    let Some((_scm, svc)) = open(SERVICE_START) else { return false };
    // SAFETY: a valid service handle; no arguments.
    unsafe { StartServiceW(svc.0, 0, std::ptr::null()) != 0 || GetLastError() == ERROR_SERVICE_ALREADY_RUNNING }
}

/// Asks the service to stop and returns at once (it saves its index, then exits).
/// `false` if it isn't installed, isn't running, or this user may not stop it.
pub fn stop() -> bool {
    let Some((_scm, svc)) = open(SERVICE_STOP | SERVICE_QUERY_STATUS) else { return false };
    let mut s: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: a valid service handle and status buffer.
    unsafe {
        if QueryServiceStatus(svc.0, &mut s) == 0 || s.dwCurrentState == SERVICE_STOPPED {
            return false;
        }
        ControlService(svc.0, SERVICE_CONTROL_STOP, &mut s) != 0
    }
}
