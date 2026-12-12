//! Service Control Manager plumbing, and `--install` / `--uninstall`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_SPECIFIC_ERROR, GetLastError, NO_ERROR,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS,
    SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START,
    SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONS_FLAG, SERVICE_FAILURE_ACTIONSW, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS, SetServiceObjectSecurity, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
};

use crate::log;

pub const SERVICE_NAME: &str = "QuickSearch";
const DISPLAY_NAME: &str = "Quick Search";
const DESCRIPTION: &str = "Indexes file and folder names on NTFS drives so Quick Search (qs) can search them instantly. Read-only.";
/// Everything `--install` copies. `quicksearch.exe` is the window (runs as the user, not the service).
const FILES: [&str; 3] = ["quicksearch-service.exe", "qs.exe", "quicksearch.exe"];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---- Running as a service ------------------------------------------------------------------

static STATUS: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static STOP: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn set_status(state: u32, wait_hint_ms: u32) {
    set_status_code(state, wait_hint_ms, NO_ERROR);
}

/// `exit` other than `NO_ERROR` (with `SERVICE_STOPPED`) tells Windows the service failed, so
/// its failure actions restart it (see `FailureActionsOnNonCrashFailures` in `install_inner`).
fn set_status_code(state: u32, wait_hint_ms: u32, exit: u32) {
    let h: SERVICE_STATUS_HANDLE = STATUS.load(Ordering::SeqCst);
    if h.is_null() {
        return;
    }
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: u32::from(exit == ERROR_SERVICE_SPECIFIC_ERROR),
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    unsafe { SetServiceStatus(h, &s) };
}

unsafe extern "system" fn handler(control: u32, _: u32, _: *mut std::ffi::c_void, _: *mut std::ffi::c_void) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            set_status(SERVICE_STOP_PENDING, 10_000);
            *STOP.0.lock().unwrap() = true;
            STOP.1.notify_all();
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(SERVICE_NAME);
    let h = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null()) };
    if h.is_null() {
        log("RegisterServiceCtrlHandlerExW failed");
        return;
    }
    STATUS.store(h, Ordering::SeqCst);
    set_status(SERVICE_START_PENDING, 5_000);
    let (engine, server) = match crate::start() {
        Ok(x) => x,
        Err(e) => {
            log(&e);
            // A failure, not a clean stop: Windows restarts the service (e.g. if another
            // program held the pipe name for a moment).
            set_status_code(SERVICE_STOPPED, 0, ERROR_SERVICE_SPECIFIC_ERROR);
            return;
        }
    };
    set_status(SERVICE_RUNNING, 0);
    let mut stop = STOP.0.lock().unwrap();
    while !*stop {
        stop = STOP.1.wait(stop).unwrap();
    }
    drop(stop);
    crate::stop(&engine, server);
    set_status(SERVICE_STOPPED, 0);
}

pub fn run_as_service() -> i32 {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        eprintln!("quicksearch-service: not started by the service manager.\n\n{}", crate::USAGE);
        return 2;
    }
    0
}

// ---- Install and uninstall -----------------------------------------------------------------

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn os_err(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn open_scm() -> Result<Sc, String> {
    let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS) };
    if h.is_null() { Err(os_err("can't open the service manager")) } else { Ok(Sc(h)) }
}

fn open_service(scm: &Sc) -> Result<Option<Sc>, String> {
    let h = unsafe { OpenServiceW(scm.0, wide(SERVICE_NAME).as_ptr(), SERVICE_ALL_ACCESS) };
    if !h.is_null() {
        return Ok(Some(Sc(h)));
    }
    if unsafe { GetLastError() } == ERROR_SERVICE_DOES_NOT_EXIST { Ok(None) } else { Err(os_err("can't open the service")) }
}

fn state(svc: &Sc) -> Result<u32, String> {
    let mut s: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { QueryServiceStatus(svc.0, &mut s) } == 0 {
        return Err(os_err("can't query the service state"));
    }
    Ok(s.dwCurrentState)
}

/// Stops the service and waits up to 30 s. Retries `ControlService` if the service is still
/// in `SERVICE_START_PENDING` (when it does not yet accept stop controls).
fn stop_service(svc: &Sc) -> Result<(), String> {
    const ERROR_SERVICE_CANNOT_ACCEPT_CTRL: u32 = 1061;
    const ERROR_SERVICE_NOT_ACTIVE: u32 = 1062;
    if state(svc)? == SERVICE_STOPPED {
        return Ok(());
    }
    let mut s: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    let mut sent = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut s) } != 0;
    if !sent {
        let err = unsafe { GetLastError() };
        if err == ERROR_SERVICE_NOT_ACTIVE {
            return Ok(());
        }
        if err != ERROR_SERVICE_CANNOT_ACCEPT_CTRL {
            return Err(os_err("can't stop the service"));
        }
    }
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let st = state(svc)?;
        if st == SERVICE_STOPPED {
            return Ok(());
        }
        if Instant::now() > until {
            return Err("the service didn't stop within 30 s".into());
        }
        if !sent && st != SERVICE_START_PENDING {
            if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut s) } != 0 {
                sent = true;
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_SERVICE_NOT_ACTIVE {
                    return Ok(());
                }
                if err != ERROR_SERVICE_CANNOT_ACCEPT_CTRL {
                    return Err(os_err("can't stop the service"));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Stops and starts the service if it is running. `Ok(false)`: not installed or not running.
pub fn restart_if_running() -> Result<bool, String> {
    let scm = open_scm()?;
    let Some(svc) = open_service(&scm)? else { return Ok(false) };
    if state(&svc)? == SERVICE_STOPPED {
        return Ok(false);
    }
    stop_service(&svc)?;
    if unsafe { StartServiceW(svc.0, 0, std::ptr::null()) } == 0 {
        return Err(os_err("stopped, but can't start the service again"));
    }
    Ok(true)
}

fn install_dir() -> PathBuf {
    std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files")).join("QuickSearch")
}

fn need_admin(what: &str) -> Option<i32> {
    if quicksearch_core::win::is_elevated() {
        return None;
    }
    eprintln!("quicksearch-service: {what} needs an admin terminal.");
    Some(3)
}

pub fn install() -> i32 {
    if let Some(c) = need_admin("--install") {
        return c;
    }
    match install_inner() {
        Ok(dir) => {
            println!("Installed to {} and started.", dir.display());
            println!("Search from any terminal with:  & \"{}\" <query>", dir.join("qs.exe").display());
            println!("Open the search window with:  & \"{}\"", dir.join("quicksearch.exe").display());
            0
        }
        Err(e) => {
            eprintln!("quicksearch-service: install failed: {e}");
            1
        }
    }
}

/// Copies `from` over `to`. A running exe (an open Quick Search window) can't be overwritten but can
/// be renamed, so on failure the old one moves to `<name>.old` first; it's deleted next time.
fn copy_over(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let old = to.with_file_name(format!("{}.old", to.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_file(&old);
    if std::fs::copy(from, to).is_ok() {
        return Ok(());
    }
    std::fs::rename(to, &old)?;
    std::fs::copy(from, to).map(|_| ())
}

fn install_inner() -> Result<PathBuf, String> {
    let here = std::env::current_exe().map_err(|e| e.to_string())?;
    let src = here.parent().ok_or("no folder for this exe")?.to_path_buf();
    for f in FILES {
        if !src.join(f).exists() {
            return Err(format!("{} is missing next to quicksearch-service.exe (build them all: cargo build --release)", f));
        }
    }
    let dir = install_dir();
    let scm = open_scm()?;
    let existing = open_service(&scm)?;
    if let Some(svc) = &existing {
        println!("Stopping the running service...");
        stop_service(svc)?;
    }

    if !same_dir(&src, &dir) {
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        for f in FILES {
            copy_over(&src.join(f), &dir.join(f)).map_err(|e| format!("can't copy {f} to {}: {e}", dir.display()))?;
        }
    }
    // Quoted, so a path with spaces can't be hijacked by C:\Program.exe.
    let cmd = wide(&format!("\"{}\"", dir.join("quicksearch-service.exe").display()));
    let svc = match existing {
        Some(svc) => {
            let ok = unsafe {
                ChangeServiceConfigW(
                    svc.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    cmd.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    wide(DISPLAY_NAME).as_ptr(),
                )
            };
            if ok == 0 {
                return Err(os_err("can't update the service"));
            }
            svc
        }
        None => {
            let h = unsafe {
                CreateServiceW(
                    scm.0,
                    wide(SERVICE_NAME).as_ptr(),
                    wide(DISPLAY_NAME).as_ptr(),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    cmd.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(), // LocalSystem
                    std::ptr::null(),
                )
            };
            if h.is_null() {
                let e = unsafe { GetLastError() };
                return Err(if e == ERROR_SERVICE_EXISTS {
                    "the service exists but can't be opened".into()
                } else {
                    os_err("can't create the service")
                });
            }
            Sc(h)
        }
    };

    allow_users_to_start_and_stop(&svc)?;

    let mut desc = wide(DESCRIPTION);
    let d = SERVICE_DESCRIPTIONW { lpDescription: desc.as_mut_ptr() };
    unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, &d as *const _ as *const _) };
    // Restart after 5 s, 30 s, then 2 min if it crashes; reset the count after a day.
    let mut actions = [
        SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5_000 },
        SC_ACTION { Type: SC_ACTION_RESTART, Delay: 30_000 },
        SC_ACTION { Type: SC_ACTION_RESTART, Delay: 120_000 },
    ];
    let fa = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: std::ptr::null_mut(),
        lpCommand: std::ptr::null_mut(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, &fa as *const _ as *const _) };
    // Also restart after a start that failed with an error, not only after a crash.
    let flag = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
    unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &flag as *const _ as *const _) };

    if unsafe { StartServiceW(svc.0, 0, std::ptr::null()) } == 0 {
        return Err(os_err("installed, but can't start the service"));
    }
    Ok(dir)
}

/// The service starts on demand: the window (or `qs`) starts it and the window stops it when it
/// quits, so it uses no memory while Quick Search is closed. That needs signed-in users to be
/// allowed to start and stop it. This is Windows' default service DACL with start (RP) and stop
/// (WP) added for interactive users (IU); they still can't change or delete it.
const SERVICE_SDDL: &str =
    "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPWPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";

fn allow_users_to_start_and_stop(svc: &Sc) -> Result<(), String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a NUL-terminated SDDL string; `sd` is freed with LocalFree below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(SERVICE_SDDL).as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut())
    } == 0
    {
        return Err(os_err("can't build the service's permissions"));
    }
    let ok = unsafe { SetServiceObjectSecurity(svc.0, DACL_SECURITY_INFORMATION, sd) };
    unsafe { LocalFree(sd) };
    if ok == 0 { Err(os_err("can't set the service's permissions")) } else { Ok(()) }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

pub fn uninstall() -> i32 {
    if let Some(c) = need_admin("--uninstall") {
        return c;
    }
    let res = (|| -> Result<(), String> {
        let scm = open_scm()?;
        match open_service(&scm)? {
            Some(svc) => {
                stop_service(&svc)?;
                if unsafe { DeleteService(svc.0) } == 0 {
                    return Err(os_err("can't delete the service"));
                }
                println!("Service removed.");
            }
            None => println!("The service wasn't installed."),
        }
        let dir = install_dir();
        let here = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
        if here.is_some_and(|h| same_dir(&h, &dir)) {
            println!("Run --uninstall from another copy to remove {} (this exe is in it).", dir.display());
        } else if dir.exists() {
            for f in FILES {
                let _ = std::fs::remove_file(dir.join(f));
                let _ = std::fs::remove_file(dir.join(format!("{f}.old")));
            }
            match std::fs::remove_dir(&dir) {
                Ok(()) => println!("Removed {}.", dir.display()),
                Err(e) => println!("Couldn't remove {}: {e}", dir.display()),
            }
        }
        let data =
            std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData")).join("QuickSearch");
        if data.exists() {
            match std::fs::remove_dir_all(&data) {
                Ok(()) => println!("Removed the saved index in {}.", data.display()),
                Err(e) => println!("Couldn't remove {}: {e}", data.display()),
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("quicksearch-service: uninstall failed: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn service_permissions_parse() {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
        let mut sd = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                super::wide(super::SERVICE_SDDL).as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
        unsafe { LocalFree(sd) };
    }
}
