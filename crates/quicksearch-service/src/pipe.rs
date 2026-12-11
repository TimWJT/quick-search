//! The named pipe server.
//!
//! Security (agreed in `CONSENSUS-v2`):
//! - `PIPE_REJECT_REMOTE_CLIENTS`: only this PC.
//! - DACL: SYSTEM and Administrators full control, Authenticated Users read/write.
//! - Integrity label Medium with no-write-up, so Low-integrity (sandboxed) processes can't connect.
//! - `FILE_FLAG_FIRST_PIPE_INSTANCE` on the first instance, so the service refuses to start
//!   if another process already owns the pipe name (pipe squatting).
//! - The protocol is read-only; requests are size-capped by `quicksearch-proto`.
//!
//! One thread per connection, at most [`MAX_CLIENTS`]. A client that stays silent for
//! [`IDLE_LIMIT`] mid-connection is disconnected, so it can't hold a slot forever.

use std::fs::File;
use std::io;
use std::mem::ManuallyDrop;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(doc)]
use quicksearch_proto::PIPE_NAME;
use quicksearch_proto::wire::{WireError, read_frame, write_frame};
use quicksearch_proto::{ErrorCode, ErrorReply, Request, Response, limits};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::engine::{Engine, Reply};
use crate::log;

/// DACL: SYSTEM and Administrators full control; Authenticated Users read/write data +
/// attributes + READ_CONTROL + SYNCHRONIZE (`0x0012019b`), explicitly OMITTING
/// `FILE_CREATE_PIPE_INSTANCE` (`0x0004`, which `GW` would include) so non-admins cannot
/// attach a second server instance to the pipe while the service is running.
pub const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0012019b;;;AU)S:(ML;;NW;;;ME)";
const WAKE_ACCESS: u32 = 0x0010_0003; // FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE
pub const MAX_CLIENTS: usize = 32;
pub const IDLE_LIMIT: Duration = Duration::from_secs(60);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// One live connection, for the idle watchdog.
#[derive(Debug)]
struct Client {
    thread: JoinHandle<()>,
    /// Milliseconds since `epoch` after which a pending read is cancelled; 0 while busy.
    deadline_ms: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
}

#[derive(Debug)]
pub struct Server {
    name: String,
    stop: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl Server {
    /// Creates the first pipe instance (failing if the name is taken) and starts listening.
    /// `name` is [`PIPE_NAME`] except in tests.
    pub fn start(engine: Arc<Engine>, name: &str) -> io::Result<Server> {
        Self::start_with(engine, name, PIPE_SDDL)
    }

    /// [`Server::start`] with another security descriptor (tests run as a plain user, who
    /// needs create-instance rights that [`PIPE_SDDL`] only gives SYSTEM and Administrators).
    fn start_with(engine: Arc<Engine>, name: &str, sddl: &'static str) -> io::Result<Server> {
        let first = create_instance(name, true, sddl)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (s, n) = (stop.clone(), name.to_owned());
        let listener = std::thread::Builder::new().name("pipe".into()).spawn(move || listen(&n, sddl, first, &engine, &s))?;
        Ok(Server { name: name.to_owned(), stop, listener: Some(listener) })
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.listener.take() {
            while !t.is_finished() {
                unsafe { CancelSynchronousIo(t.as_raw_handle() as HANDLE) };
                // Also wake ConnectNamedPipe by connecting once ourselves with SECURITY_ANONYMOUS
                // so SYSTEM never offers an impersonation token on the wakeup connection.
                let _ = std::fs::OpenOptions::new().access_mode(WAKE_ACCESS).security_qos_flags(0).open(&self.name);
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = t.join();
        }
    }
}

struct Pipe(HANDLE);
unsafe impl Send for Pipe {}

impl Pipe {
    fn into_file(self) -> File {
        let me = ManuallyDrop::new(self);
        unsafe { File::from_raw_handle(me.0 as _) }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn create_instance(name: &str, first: bool, sddl: &str) -> io::Result<Pipe> {
    let mut sd = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
    let h = unsafe {
        CreateNamedPipeW(
            wide(name).as_ptr(),
            PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 },
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 << 10,
            4 << 10,
            0,
            &sa,
        )
    };
    let err = io::Error::last_os_error();
    unsafe { LocalFree(sd) };
    if h == INVALID_HANDLE_VALUE {
        return Err(err);
    }
    Ok(Pipe(h))
}

fn listen(name: &str, sddl: &str, first: Pipe, engine: &Arc<Engine>, stop: &AtomicBool) {
    let epoch = Instant::now();
    let clients: Arc<Mutex<Vec<Client>>> = Arc::default();
    let active = Arc::new(AtomicUsize::new(0));

    // Idle watchdog.
    let (c2, s2) = (clients.clone(), Arc::new(AtomicBool::new(false)));
    let s3 = s2.clone();
    let watchdog = std::thread::spawn(move || {
        while !s3.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            let now = epoch.elapsed().as_millis() as u64;
            let mut cs = c2.lock().unwrap();
            cs.retain(|c| !c.done.load(Ordering::SeqCst));
            for c in cs.iter() {
                let d = c.deadline_ms.load(Ordering::SeqCst);
                if d != 0 && now > d {
                    unsafe { CancelSynchronousIo(c.thread.as_raw_handle() as HANDLE) };
                }
            }
        }
    });

    let mut next = Some(first);
    while !stop.load(Ordering::SeqCst) {
        let pipe = match next.take() {
            Some(p) => p,
            None => match create_instance(name, false, sddl) {
                Ok(p) => p,
                Err(e) => {
                    log(&format!("can't create a pipe instance: {e}"));
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            },
        };
        let ok = unsafe { ConnectNamedPipe(pipe.0, std::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        // From here the File owns (and closes) the handle.
        let file = pipe.into_file();
        if !ok || stop.load(Ordering::SeqCst) {
            continue;
        }
        if active.load(Ordering::SeqCst) >= MAX_CLIENTS {
            let mut f = file;
            let _ = write_frame(&mut f, &busy());
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let deadline = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let (eng, act, dl, dn) = (engine.clone(), active.clone(), deadline.clone(), done.clone());
        let spawned = std::thread::Builder::new().name("client".into()).spawn(move || {
            let r = std::panic::catch_unwind(AssertUnwindSafe(|| serve(file, &eng, &dl, epoch)));
            if let Err(p) = r {
                log(&format!("a connection panicked ({}); the service carries on", quicksearch_core::win::panic_text(&*p)));
            }
            dn.store(true, Ordering::SeqCst);
            act.fetch_sub(1, Ordering::SeqCst);
        });
        match spawned {
            Ok(t) => clients.lock().unwrap().push(Client { thread: t, deadline_ms: deadline, done }),
            Err(e) => {
                active.fetch_sub(1, Ordering::SeqCst);
                log(&format!("can't start a client thread: {e}"));
            }
        }
    }
    s2.store(true, Ordering::SeqCst);
    let _ = watchdog.join();
    // Let running clients finish their current reply.
    let until = Instant::now() + Duration::from_secs(2);
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < until {
        for c in clients.lock().unwrap().iter().filter(|c| !c.done.load(Ordering::SeqCst)) {
            unsafe { CancelSynchronousIo(c.thread.as_raw_handle() as HANDLE) };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn busy() -> Vec<u8> {
    Response::Error(ErrorReply { code: ErrorCode::NotReady, message: "Quick Search is busy with other clients. Try again.".into() })
        .encode()
}

/// Answers requests on one connection until the client closes it.
fn serve(mut f: File, engine: &Engine, deadline: &AtomicU64, epoch: Instant) {
    let mut buf = Vec::new();
    // The watchdog cancels a read or write that makes no progress for `IDLE_LIMIT`: a client
    // that stops reading its results would otherwise hold a slot forever.
    let arm = || deadline.store(epoch.elapsed().as_millis() as u64 + IDLE_LIMIT.as_millis() as u64, Ordering::SeqCst);
    loop {
        arm();
        let got = read_frame(&mut f, &mut buf);
        // Off while the query runs: that's our time, not the client's.
        deadline.store(0, Ordering::SeqCst);
        match got {
            Ok(true) => {}
            _ => break, // closed, cancelled for idling, or a bad frame
        }
        // A large query reply holds a big-reply slot until it's sent.
        let reply = match Request::decode(&buf) {
            Ok(Request::Status) => Reply::small(vec![Response::Status(engine.status()).encode()]),
            Ok(Request::Query(q)) => engine.query(&q),
            Ok(Request::Counts(c)) => engine.counts(&c),
            Err(e) => {
                let (code, message) = match &e {
                    WireError::VersionMismatch { got, want } => {
                        (ErrorCode::UnsupportedVersion, format!("this service speaks protocol {want}, the client {got}"))
                    }
                    WireError::TooLarge { field: "query text", .. } => {
                        (ErrorCode::QueryTooLong, format!("the query is over {} bytes", limits::MAX_QUERY_BYTES))
                    }
                    _ => (ErrorCode::BadRequest, e.to_string()),
                };
                Reply::small(vec![Response::Error(ErrorReply { code, message }).encode()])
            }
        };
        // One deadline for the whole reply so a trickle client can't hold a big-reply slot for hours.
        arm();
        for body in &reply.frames {
            if write_frame(&mut f, body).is_err() {
                return;
            }
        }
    }
    let h = f.as_raw_handle() as HANDLE;
    arm();
    unsafe {
        FlushFileBuffers(h);
        DisconnectNamedPipe(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quicksearch_core::Index;
    use quicksearch_proto::{QueryOptions, QueryRequest, Sort};

    fn engine() -> Arc<Engine> {
        Engine::with_index(index())
    }

    fn index() -> Index {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        l.push(100, 5, &w("Users"), 0x10);
        l.push(101, 100, &w("notes.md"), 0);
        l.push(102, 100, &w("Notes"), 0x10);
        for k in 0..5000u64 {
            l.push(200 + k, 102, &w(&format!("file{k}.txt")), 0);
        }
        l.finish();
        ix
    }

    #[test]
    fn big_replies_held_at_once_are_capped() {
        // 5,000 rows with paths are about 160 KB. With "small" at 64 KB each one needs a
        // big-reply slot: two get one, a third is told to try again, small ones always pass.
        let e = Engine::with_index_and_small_reply(index(), 64 << 10);
        let big = QueryRequest { text: "file".into(), max: 10_000, sort: Sort::NameAsc, ..Default::default() };
        let small = QueryRequest { max: 10, ..big.clone() };
        let busy = |r: &Reply| matches!(Response::decode(&r.frames[0]), Ok(Response::Error(ref x)) if x.code == ErrorCode::NotReady);
        let first = e.query(&big);
        let second = e.query(&big);
        let third = e.query(&big);
        assert!(!busy(&first) && !busy(&second) && busy(&third), "a third big reply must wait");
        assert!(first.frames.iter().map(Vec::len).sum::<usize>() > 64 << 10);
        assert!(!busy(&e.query(&small)), "small replies need no slot");
        drop(first);
        assert!(!busy(&e.query(&big)), "a slot comes back once its reply is sent");
        drop((second, third));
    }

    /// Retries "all instances busy", like `qs` does: the next instance appears right after a
    /// client connects.
    fn connect(name: &str) -> File {
        for _ in 0..400 {
            match std::fs::OpenOptions::new().access_mode(0x0012_0003).open(name) {
                Ok(f) => return f,
                Err(e) if e.raw_os_error() == Some(231) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("{e}"),
            }
        }
        panic!("pipe stayed busy");
    }

    fn ask(f: &mut File, req: &[u8]) -> Vec<Response> {
        write_frame(f, req).unwrap();
        let mut out = Vec::new();
        let mut buf = Vec::new();
        loop {
            assert!(read_frame(f, &mut buf).unwrap());
            let r = Response::decode(&buf).unwrap();
            let last = matches!(r, Response::End | Response::Status(_) | Response::Error(_) | Response::Counts(_));
            out.push(r);
            if last {
                return out;
            }
        }
    }

    #[test]
    fn serves_status_and_queries_over_a_real_pipe() {
        let name = format!(r"\\.\pipe\QuickSearch-test-{}", std::process::id());
        // Production's DACL plus full control for the pipe's owner (the user running the test),
        // who otherwise can't create the second instance.
        const TEST_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012019b;;;AU)S:(ML;;NW;;;ME)";
        let server = Server::start_with(engine(), &name, TEST_SDDL).unwrap();
        // The name is ours: a second server can't take it.
        assert!(create_instance(&name, true, TEST_SDDL).is_err());

        let mut a = connect(&name);
        let mut b = connect(&name); // two clients at once
        match &ask(&mut a, &Request::Status.encode())[..] {
            [Response::Status(s)] => assert_eq!(s.total_entries, 5003),
            r => panic!("{r:?}"),
        }
        let q = QueryRequest { text: "notes".into(), sort: Sort::Relevance, ..Default::default() };
        let rs = ask(&mut b, &Request::Query(q).encode());
        let Response::QueryHeader(h) = &rs[0] else { panic!("{rs:?}") };
        assert_eq!((h.total, h.returned), (2, 2));
        let Response::Rows(rows) = &rs[1] else { panic!("{rs:?}") };
        assert_eq!(rows[0].path, br"C:\Users\Notes");
        assert!(matches!(rs[2], Response::End));

        // Many rows come in several batches.
        let q = QueryRequest { text: "file".into(), max: 5000, ..Default::default() };
        let rs = ask(&mut a, &Request::Query(q).encode());
        let rows: usize = rs.iter().map(|r| if let Response::Rows(v) = r { v.len() } else { 0 }).sum();
        assert_eq!(rows, 5000);
        assert!(rs.len() > 3);

        // Type filter counts in one request match counting each joined text, including texts
        // that can't be split (two ext: lists, two kinds).
        for base in ["file", "notes", "file ext:txt", "folder: users", "regex:^file1"] {
            let types: Vec<String> = ["", "folder:", "file:", "ext:txt;md", "!ext:txt"].iter().map(|t| t.to_string()).collect();
            let c = quicksearch_proto::CountsRequest { base: base.into(), options: QueryOptions::default(), types: types.clone() };
            let rs = ask(&mut a, &Request::Counts(c).encode());
            let [Response::Counts(got)] = &rs[..] else { panic!("{rs:?}") };
            for (t, &n) in types.iter().zip(got) {
                let text = format!("{base} {t}");
                let q = QueryRequest { text, options: QueryOptions { count_only: true, ..Default::default() }, ..Default::default() };
                let rs = ask(&mut a, &Request::Query(q).encode());
                assert!(matches!(&rs[..], [Response::QueryHeader(h), Response::End] if h.total == n), "{base} + {t}: {n} vs {rs:?}");
            }
        }

        // Count only, a bad query, a bad version, garbage.
        let q =
            QueryRequest { text: "file".into(), options: QueryOptions { count_only: true, ..Default::default() }, ..Default::default() };
        let rs = ask(&mut a, &Request::Query(q).encode());
        assert!(matches!(&rs[..], [Response::QueryHeader(h), Response::End] if h.total == 5000));
        let q = QueryRequest { text: "regex:(".into(), ..Default::default() };
        assert!(matches!(&ask(&mut a, &Request::Query(q).encode())[..], [Response::Error(e)] if e.code == ErrorCode::BadQuery));
        let mut old = Request::Status.encode();
        old[0] = 99;
        assert!(matches!(&ask(&mut a, &old)[..], [Response::Error(e)] if e.code == ErrorCode::UnsupportedVersion));
        let [v0, v1] = quicksearch_proto::PROTO_VERSION.to_le_bytes();
        assert!(matches!(&ask(&mut b, &[v0, v1, 77])[..], [Response::Error(e)] if e.code == ErrorCode::BadRequest));
        // The connection still works after an error.
        assert!(matches!(&ask(&mut b, &Request::Status.encode())[..], [Response::Status(_)]));

        drop((a, b));
        server.stop();
        assert!(std::fs::OpenOptions::new().read(true).write(true).open(&name).is_err(), "gone after stop");
    }
}
