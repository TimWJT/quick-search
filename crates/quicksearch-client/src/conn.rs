//! Talking to `quicksearch-service` over the pipe.

use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use quicksearch_proto::wire::{read_frame, write_frame};
use quicksearch_proto::{ErrorCode, ErrorReply, PIPE_NAME, QueryHeader, Request, Response, Row, StatusReply};

/// Why the service couldn't answer.
#[derive(Debug)]
pub enum ClientError {
    /// No service listening (not installed or not running).
    NotRunning,
    Io(io::Error),
    Protocol(String),
    /// The service speaks another protocol version (installed from a different build).
    WrongVersion,
    /// The service answered with an error.
    Service(ErrorReply),
    /// Something other than the Quick Search service owns the pipe (not SYSTEM or Administrators).
    Untrusted,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(
                f,
                "the Quick Search service isn't running. Install it with `quicksearch-service --install` in an admin terminal, \
                 or start it with `Start-Service QuickSearch`."
            ),
            Self::Io(e) => write!(f, "talking to the service failed: {e}"),
            Self::Protocol(e) => write!(f, "the service sent something unexpected: {e}"),
            Self::WrongVersion => write!(
                f,
                "the Quick Search service is from a different build than this program. Reinstall it from the same build with `quicksearch-service --install` in an admin terminal."
            ),
            Self::Service(e) => write!(f, "{}", e.message),
            Self::Untrusted => write!(
                f,
                "another program is pretending to be the Quick Search service, so its answers were ignored. Start the real one with `Start-Service QuickSearch` in an admin terminal."
            ),
        }
    }
}

impl ClientError {
    /// The exit code: 4 for a bad query, 3 for anything that means Quick Search isn't available.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Service(ErrorReply { code: ErrorCode::BadQuery | ErrorCode::QueryTooLong, .. }) => 4,
            _ => 3,
        }
    }
}

/// True if the pipe's owner is SYSTEM (the service) or Administrators (`--console` in an
/// elevated terminal). When the service is stopped, any program could create the pipe name,
/// but an ordinary user can't make SYSTEM or Administrators the owner of what it creates.
fn owned_by_system_or_admins(f: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{
        IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    let mut owner: PSID = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the handle is open for the call; `owner` points into `sd`, which is freed after use.
    unsafe {
        let r = GetSecurityInfo(
            f.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        );
        if r != ERROR_SUCCESS {
            return false;
        }
        let ok =
            !owner.is_null() && (IsWellKnownSid(owner, WinLocalSystemSid) != 0 || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0);
        LocalFree(sd);
        ok
    }
}

#[derive(Debug)]
pub struct Conn {
    f: File,
    buf: Vec<u8>,
    desynced: bool,
}

impl Conn {
    /// Connects, waiting up to 2 s if every pipe instance is busy. If the service isn't
    /// running, starts it and waits up to 10 s for its pipe (see [`crate::service`]).
    pub fn open() -> Result<Conn, ClientError> {
        use std::os::windows::fs::OpenOptionsExt;
        // SECURITY_IDENTIFICATION: whoever owns the pipe may learn who we are, but can't act as us.
        const SECURITY_IDENTIFICATION: u32 = 1 << 16;
        // FILE_READ_DATA | FILE_WRITE_DATA | READ_CONTROL | SYNCHRONIZE.
        // Explicitly avoids GENERIC_WRITE (which requests FILE_CREATE_PIPE_INSTANCE).
        const CLIENT_ACCESS: u32 = 0x0012_0003;
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PIPE_BUSY: i32 = 231;
        let mut until = Instant::now() + Duration::from_secs(2);
        // Set once the service was asked to start: until then, a missing pipe means "start it".
        let mut started: Option<Instant> = None;
        loop {
            match std::fs::OpenOptions::new().access_mode(CLIENT_ACCESS).security_qos_flags(SECURITY_IDENTIFICATION).open(PIPE_NAME) {
                Ok(f) => {
                    if !owned_by_system_or_admins(&f) {
                        return Err(ClientError::Untrusted);
                    }
                    let mut c = Conn { f, buf: Vec::new(), desynced: false };
                    if started.is_some() {
                        // Just started: it loads its saved index first (~0.2 s).
                        c.wait_ready(Duration::from_secs(10))?;
                    }
                    return Ok(c);
                }
                Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => match started {
                    None if crate::service::start() => {
                        started = Some(Instant::now());
                        until = Instant::now() + Duration::from_secs(10);
                    }
                    Some(t) if t.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(10)),
                    _ => return Err(ClientError::NotRunning),
                },
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(ClientError::Io(e)),
            }
        }
    }

    fn send(&mut self, r: &Request) -> Result<(), ClientError> {
        if self.desynced {
            return Err(ClientError::Protocol("connection was left mid-response; reconnect".into()));
        }
        write_frame(&mut self.f, &r.encode()).map_err(ClientError::Io)
    }

    fn recv(&mut self) -> Result<Response, ClientError> {
        match read_frame(&mut self.f, &mut self.buf) {
            Ok(true) => {}
            Ok(false) => return Err(ClientError::Protocol("the connection closed".into())),
            Err(e) => return Err(ClientError::Io(e)),
        }
        let decoded = Response::decode(&self.buf).map_err(|e| match e {
            quicksearch_proto::wire::WireError::VersionMismatch { .. } => ClientError::WrongVersion,
            e => ClientError::Protocol(e.to_string()),
        })?;
        match decoded {
            Response::Error(e) if e.code == ErrorCode::UnsupportedVersion => Err(ClientError::WrongVersion),
            Response::Error(e) => Err(ClientError::Service(e)),
            r => Ok(r),
        }
    }

    /// Waits, up to `within`, while the service is still loading its index (queries answer
    /// [`ErrorCode::NotReady`] until then). Past `within` it returns that `NotReady` error, and
    /// any other error at once: it never says ready when the service isn't.
    pub fn wait_ready(&mut self, within: Duration) -> Result<(), ClientError> {
        let probe = quicksearch_proto::QueryRequest {
            text: "quicksearch-ready-probe".into(),
            max: 0,
            options: quicksearch_proto::QueryOptions { count_only: true, ..Default::default() },
            ..Default::default()
        };
        let until = Instant::now() + within;
        loop {
            let r = self.query(&probe, |_| Ok(())).map(|_| ());
            if !retry_probe(&r, Instant::now() < until) {
                return r;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn status(&mut self) -> Result<StatusReply, ClientError> {
        self.send(&Request::Status)?;
        match self.recv()? {
            Response::Status(s) => Ok(s),
            r => Err(ClientError::Protocol(format!("expected status, got {r:?}"))),
        }
    }

    /// One count per type text, in one request (see [`Request::Counts`]). An older service
    /// answers `ClientError::Service` with [`ErrorCode::BadRequest`].
    pub fn counts(&mut self, c: &quicksearch_proto::CountsRequest) -> Result<Vec<u64>, ClientError> {
        self.send(&Request::Counts(c.clone()))?;
        match self.recv()? {
            Response::Counts(n) if n.len() == c.types.len() => Ok(n),
            r => Err(ClientError::Protocol(format!("expected counts, got {r:?}"))),
        }
    }

    /// Runs a query, handing each row to `row` as it arrives. Returns the header.
    pub fn query(
        &mut self,
        q: &quicksearch_proto::QueryRequest,
        mut row: impl FnMut(&Row) -> io::Result<()>,
    ) -> Result<QueryHeader, ClientError> {
        self.send(&Request::Query(q.clone()))?;
        let header = match self.recv()? {
            Response::QueryHeader(h) => h,
            r => {
                return Err(ClientError::Protocol(format!("expected a query header, got {r:?}")));
            }
        };
        loop {
            match self.recv()? {
                Response::Rows(rows) => {
                    for r in &rows {
                        if row(r).is_err() {
                            // Output closed (e.g. `| select -first 5`): stop reading and mark
                            // this connection desynced so it isn't reused mid-response.
                            self.desynced = true;
                            return Ok(header);
                        }
                    }
                }
                Response::End => return Ok(header),
                r => return Err(ClientError::Protocol(format!("expected rows, got {r:?}"))),
            }
        }
    }
}

/// Whether a readiness probe should ask again: only while the service says it's still loading
/// and there's time left.
fn retry_probe(r: &Result<(), ClientError>, time_left: bool) -> bool {
    time_left && is_not_ready(r)
}

/// The service answered that it's still loading its index.
pub fn is_not_ready<T>(r: &Result<T, ClientError>) -> bool {
    matches!(r, Err(ClientError::Service(e)) if e.code == ErrorCode::NotReady)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_never_reports_ready_on_timeout() {
        let not_ready = || Err(ClientError::Service(ErrorReply { code: ErrorCode::NotReady, message: String::new() }));
        assert!(retry_probe(&not_ready(), true));
        assert!(!retry_probe(&not_ready(), false), "out of time: returned as the error it is");
        assert!(!retry_probe(&Ok(()), true));
        let other = Err(ClientError::Service(ErrorReply { code: ErrorCode::Internal, message: String::new() }));
        assert!(!retry_probe(&other, true), "an unexpected error is returned, not retried");
    }

    /// A file this test creates is owned by the user running it: untrusted, unless the test runs
    /// elevated (then Administrators owns it).
    #[test]
    fn own_objects_are_not_trusted() {
        let path = std::env::temp_dir().join(format!("qs-owner-test-{}", std::process::id()));
        let f = File::create(&path).unwrap();
        let elevated = std::process::Command::new("net").arg("session").output().is_ok_and(|o| o.status.success());
        assert_eq!(owned_by_system_or_admins(&f), elevated);
        drop(f);
        let _ = std::fs::remove_file(path);
    }
}
