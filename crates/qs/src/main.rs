//! `qs`: Quick Search's command line. Talks to `quicksearch-service` over the pipe, or searches
//! in-process with `--direct` (needs admin).

mod args;
#[cfg(windows)]
mod live;

use std::io::{self, BufWriter, Write};
use std::process::ExitCode;
use std::time::Instant;

use quicksearch_core::{Index, Query};
use quicksearch_proto::{QueryRequest, Row};

fn main() -> ExitCode {
    let cli = match args::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("qs: {e}");
            return ExitCode::from(2);
        }
    };
    match cli.mode {
        args::Mode::Help => {
            println!("{}", args::USAGE);
            ExitCode::SUCCESS
        }
        args::Mode::Version => {
            println!("qs {} (protocol {})", env!("CARGO_PKG_VERSION"), quicksearch_proto::PROTO_VERSION);
            ExitCode::SUCCESS
        }
        _ if cli.direct => direct(&cli),
        args::Mode::LiveTest => {
            eprintln!("qs: --live-test needs --direct (it reads the drives in-process).");
            ExitCode::from(2)
        }
        _ if cli.bench.is_some() => {
            eprintln!("qs: --bench needs --direct (it times the engine in-process; tools\\bench.ps1 times the service).");
            ExitCode::from(2)
        }
        _ => service(&cli),
    }
}

#[cfg(not(windows))]
fn service(_: &args::Cli) -> ExitCode {
    eprintln!("qs: Quick Search only runs on Windows.");
    ExitCode::from(3)
}

#[cfg(windows)]
fn service(cli: &args::Cli) -> ExitCode {
    let fail = |e: quicksearch_client::ClientError| {
        eprintln!("qs: {e}");
        ExitCode::from(e.exit_code())
    };
    let mut conn = match quicksearch_client::Conn::open() {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    if cli.mode == args::Mode::Status {
        let s = match conn.status() {
            Ok(s) => s,
            Err(e) => return fail(e),
        };
        println!(
            "Quick Search service {}: {} entries, {:.1} MB",
            s.service_version,
            group(s.total_entries),
            s.memory_bytes as f64 / 1048576.0
        );
        for v in &s.volumes {
            let state = match v.state {
                quicksearch_proto::VolumeState::Indexing => "indexing",
                quicksearch_proto::VolumeState::Ready => "ready",
                quicksearch_proto::VolumeState::Skipped => "skipped",
                quicksearch_proto::VolumeState::Failed => "failed",
            };
            let detail = if v.detail.is_empty() { String::new() } else { format!("  ({})", v.detail) };
            println!("  {:<4} {:<6} {:<9} {:>12} entries{detail}", v.root, v.filesystem, state, group(v.entries));
        }
        return ExitCode::SUCCESS;
    }
    let r = &cli.request;
    // Started a moment ago by someone else and still loading its index: wait for it, like the
    // window does, instead of failing on the first request.
    let ready = |conn: &mut quicksearch_client::Conn| conn.wait_ready(std::time::Duration::from_secs(10));
    let out = io::stdout();
    let mut w = BufWriter::with_capacity(1 << 16, out.lock());
    // Frecent files the window opened go first (read-only here; only the window records).
    let pins = match quicksearch_client::frecency::default_path() {
        Some(p) if !cli.no_pin && quicksearch_client::pin::applies(r) => {
            let table = quicksearch_client::Frecency::load(&p);
            let mut got = quicksearch_client::pin::pinned(&mut conn, &table, r, &[]);
            if quicksearch_client::is_not_ready(&got) {
                if let Err(e) = ready(&mut conn) {
                    return fail(e);
                }
                got = quicksearch_client::pin::pinned(&mut conn, &table, r, &[]);
            }
            match got {
                Ok(pins) => pins,
                Err(e) => return fail(e),
            }
        }
        _ => Vec::new(),
    };
    let mut shown = 0usize;
    // A write that failed for a reason other than the reader closing early (`| select -first 5`).
    let mut write_err: Option<io::Error> = None;
    let print = |w: &mut BufWriter<_>, row: &quicksearch_proto::Row| -> io::Result<()> {
        if cli.json { write_json(w, row) } else { writeln!(w, "{}", row.path_lossy()) }
    };
    let max = r.max as usize;
    for row in pins.iter().take(max) {
        if let Err(e) = print(&mut w, row) {
            return write_failed(e);
        }
        shown += 1;
    }
    let mut attempt = 0;
    let header = loop {
        let res = conn.query(r, |row| {
            if pins.iter().any(|p| quicksearch_client::frecency::eq_path(&p.path, &row.path)) {
                return Ok(());
            }
            if shown >= max {
                return Err(io::Error::other("enough rows")); // stops reading
            }
            shown += 1;
            print(&mut w, row).inspect_err(|e| {
                if e.kind() != io::ErrorKind::BrokenPipe {
                    write_err = Some(io::Error::new(e.kind(), e.to_string()));
                }
            })
        });
        attempt += 1;
        if attempt == 1 && quicksearch_client::is_not_ready(&res) {
            if let Err(e) = ready(&mut conn) {
                return fail(e);
            }
            continue;
        }
        match res {
            Ok(h) => break h,
            Err(e) => return fail(e),
        }
    };
    if let Some(e) = write_err {
        return write_failed(e);
    }
    let flushed = (|| -> io::Result<()> {
        if r.options.count_only {
            writeln!(w, "{}", header.total)?;
        }
        w.flush()
    })();
    if let Err(e) = flushed {
        return write_failed(e);
    }
    if cli.stats {
        eprintln!("{} matches, {} shown, {:.2} ms in the service", group(header.total), shown, header.elapsed_us as f64 / 1000.0);
    }
    ExitCode::SUCCESS
}

/// Output couldn't be written (a full disk, say): exit with an error so a script doesn't take
/// a cut-off export as complete. A reader that closed early (broken pipe) isn't an error.
#[cfg(windows)]
fn write_failed(e: io::Error) -> ExitCode {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return ExitCode::SUCCESS;
    }
    eprintln!("qs: couldn't write the results: {e}");
    ExitCode::from(5)
}

#[cfg(not(windows))]
fn direct(_: &args::Cli) -> ExitCode {
    eprintln!("qs: --direct only works on Windows.");
    ExitCode::from(3)
}

#[cfg(windows)]
fn direct(cli: &args::Cli) -> ExitCode {
    use quicksearch_core::win;

    if !win::is_elevated() {
        eprintln!("qs: --direct reads the drives directly, which needs an admin terminal.");
        return ExitCode::from(3);
    }
    let drives = if cli.drives.is_empty() { win::fixed_drives() } else { cli.drives.clone() };
    let snap = cli.snapshot.as_ref().map(std::path::PathBuf::from);
    let mut lines = Vec::new();
    let t = Instant::now();
    let (index, why, _, results) = win::start(snap.as_deref(), &drives);
    if let Some(p) = &snap {
        lines.push(match &why {
            None => format!("snapshot {} used", p.display()),
            Some(w) => format!("snapshot {} not used: {w}", p.display()),
        });
    }
    for (d, r) in &results {
        lines.push(match r {
            win::DriveStart::Resumed { changes } => {
                format!("{d}  resumed from the snapshot, {changes} journal changes applied")
            }
            win::DriveStart::Read(s) => format!(
                "{d}  {:>10} entries  read {:>6} ms  build {:>5} ms  (rec0 fixup: {:?})",
                group(s.entries),
                s.read.as_millis(),
                s.build.as_millis(),
                s.rec0_fixup
            ),
            win::DriveStart::Skipped(e) | win::DriveStart::Failed(e) => format!("{d}  {e}"),
        });
    }
    let load_ms = t.elapsed().as_millis();
    let mem = format!(
        "{} entries in {load_ms} ms. Index {:.1} MB ({:.1} bytes/entry), process private {:.1} MB",
        group(index.len()),
        index.memory_bytes() as f64 / 1048576.0,
        index.memory_bytes() as f64 / index.len().max(1) as f64,
        win::private_bytes() as f64 / 1048576.0
    );

    if let Some(p) = &snap {
        let t = Instant::now();
        match index.save_snapshot(p) {
            Ok(()) => lines.push(format!("snapshot saved to {} in {} ms", p.display(), t.elapsed().as_millis())),
            Err(e) => lines.push(format!("snapshot save to {} failed: {e}", p.display())),
        }
    }

    if cli.mode == args::Mode::Status {
        for l in &lines {
            println!("{l}");
        }
        println!("{mem}");
        return ExitCode::SUCCESS;
    }
    if cli.stats {
        for l in &lines {
            eprintln!("{l}");
        }
        eprintln!("{mem}");
    }
    if index.is_empty() {
        for l in &lines {
            eprintln!("qs: {l}");
        }
        eprintln!("qs: no drive could be read.");
        return ExitCode::from(3);
    }
    if cli.mode == args::Mode::LiveTest {
        for l in &lines {
            eprintln!("{l}");
        }
        eprintln!("{mem}");
        return live::run(index, cli.runs);
    }
    match &cli.bench {
        Some(file) => bench(&index, file, &cli.request, cli.runs),
        None => query(&index, cli),
    }
}

fn query(index: &Index, cli: &args::Cli) -> ExitCode {
    let r = &cli.request;
    let q = match Query::parse(&r.text, r.options) {
        Ok(q) => q,
        Err(e) => {
            eprintln!("qs: {e}");
            return ExitCode::from(4);
        }
    };
    let res = match index.search(&q, r.sort, r.offset, r.max, r.options.count_only) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("qs: {e}");
            return ExitCode::from(4);
        }
    };
    let out = io::stdout();
    let mut w = BufWriter::with_capacity(1 << 16, out.lock());
    let written = (|| -> io::Result<()> {
        if r.options.count_only {
            writeln!(w, "{}", res.total)?;
            return w.flush();
        }
        for &e in &res.entries {
            let row = index.row(e, r.fields);
            if cli.json { write_json(&mut w, &row)? } else { writeln!(w, "{}", row.path_lossy())? }
        }
        w.flush()
    })();
    // A closed pipe (e.g. `qs x | select -first 5`) isn't an error; anything else is.
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => write_failed(e),
    }
}

fn write_json(w: &mut impl Write, row: &Row) -> io::Result<()> {
    w.write_all(b"{\"path\":\"")?;
    write_json_str(w, &row.path)?;
    write!(w, "\",\"dir\":{}", row.is_dir)?;
    for (k, v) in [("size", row.size), ("modified", row.modified), ("created", row.created)] {
        if let Some(v) = v {
            write!(w, ",\"{k}\":{v}")?;
        }
    }
    w.write_all(b"}\n")
}

/// Writes WTF-8 as JSON string content. Lone surrogates become `\udXXX` escapes, which JSON
/// allows, so scripts get the exact path back.
fn write_json_str(w: &mut impl Write, wtf8: &[u8]) -> io::Result<()> {
    let mut wide = Vec::new();
    quicksearch_proto::wtf8::to_wide(wtf8, &mut wide);
    for c in char::decode_utf16(wide.iter().copied()) {
        match c {
            Ok('"') => w.write_all(b"\\\"")?,
            Ok('\\') => w.write_all(b"\\\\")?,
            Ok(c) if (c as u32) < 0x20 => write!(w, "\\u{:04x}", c as u32)?,
            Ok(c) => write!(w, "{c}")?,
            Err(e) => write!(w, "\\u{:04x}", e.unpaired_surrogate())?,
        }
    }
    Ok(())
}

fn bench(index: &Index, file: &str, req: &QueryRequest, runs: u32) -> ExitCode {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("qs: can't read {file}: {e}");
            return ExitCode::from(2);
        }
    };
    println!("In-process search, {runs} runs each, max {} rows (paths built for them)", req.max);
    println!("{:<34} {:>10} {:>9} {:>9} {:>9}", "query", "matches", "min ms", "p50 ms", "p95 ms");
    let mut worst = 0f64;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let q = match Query::parse(line, req.options) {
            Ok(q) => q,
            Err(e) => {
                println!("{line:<34} error: {e}");
                continue;
            }
        };
        let once = || -> Result<(u64, f64), quicksearch_core::QueryError> {
            let t = Instant::now();
            let r = index.search(&q, req.sort, req.offset, req.max, false)?;
            let rows: usize = r.entries.iter().map(|&e| index.row(e, req.fields).path.len()).sum();
            std::hint::black_box(rows);
            Ok((r.total, t.elapsed().as_secs_f64() * 1000.0))
        };
        let mut times = Vec::new();
        let mut total = 0;
        let mut failed = None;
        for i in 0..runs + 2 {
            match once() {
                Ok((n, ms)) => {
                    total = n;
                    if i >= 2 {
                        times.push(ms); // the first two are warmup
                    }
                }
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = failed {
            println!("{line:<34} error: {e}");
            continue;
        }
        times.sort_by(f64::total_cmp);
        let pct = |p: f64| times[((p / 100.0 * times.len() as f64).ceil() as usize).clamp(1, times.len()) - 1];
        worst = worst.max(pct(95.0));
        println!("{line:<34} {:>10} {:>9.2} {:>9.2} {:>9.2}", group(total), times[0], pct(50.0), pct(95.0));
    }
    println!("Worst p95: {worst:.2} ms (target: under 15 ms end to end, pipe included)");
    ExitCode::SUCCESS
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_keeps_lone_surrogates() {
        let mut path = Vec::new();
        // a, lone high surrogate, ", \, then a rocket emoji as a proper surrogate pair
        quicksearch_proto::wtf8::from_wide(&[b'a' as u16, 0xD800, b'"' as u16, b'\\' as u16, 0xD83D, 0xDE80], &mut path);
        let mut out = Vec::new();
        super::write_json_str(&mut out, &path).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "a\\ud800\\\"\\\\\u{1F680}");
    }
    #[cfg(windows)]
    #[test]
    fn only_a_closed_reader_is_not_a_write_error() {
        use std::io;
        use std::process::ExitCode;
        assert_eq!(super::write_failed(io::Error::from(io::ErrorKind::BrokenPipe)), ExitCode::SUCCESS);
        assert_eq!(super::write_failed(io::Error::other("disk full")), ExitCode::from(5));
    }
}
