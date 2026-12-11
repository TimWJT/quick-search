//! In-process search benchmark that needs no admin rights.
//!
//! The first run walks the given drives with the normal file APIs (slow, a few minutes) and
//! saves the result to `<cache>`. Later runs load that file and time the queries.
//!
//! `cargo run --release -p quicksearch-core --example bench_search -- <cache> [C:\ D:\ ...]`

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use quicksearch_core::proto::{QueryOptions, Sort};
use quicksearch_core::{EntryMeta, Index, Query};

const QUERIES: &[&str] = &[
    "notepad",
    "e",
    "s",
    "re",
    "ex",
    "the",
    "ext:pdf",
    "*.dll",
    "a",
    "size:>100mb",
    "report 2025",
    "node_modules",
    "folder: node_modules",
    r"regex:^[0-9]+\.png$",
    "zzzzzz_no_such",
    "windows\\system32 ext:exe",
    "config !json",
];

fn build(roots: &[String]) -> Index {
    let mut ix = Index::new();
    for root in roots {
        let label = root.trim_end_matches('\\').to_owned();
        let t = Instant::now();
        let mut l = ix.load_volume(&label);
        l.enable_metadata(true);
        let mut next: u64 = 1000;
        let mut stack: Vec<(PathBuf, u64)> = vec![(PathBuf::from(format!("{label}\\")), 5)];
        while let Some((dir, frn)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for ent in rd.flatten() {
                let Ok(md) = ent.metadata() else { continue };
                next += 1;
                let name: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(ent.file_name().as_os_str()).collect();
                let meta = EntryMeta { size: md.file_size(), mtime: md.last_write_time(), ctime: md.creation_time() };
                l.push_with_meta(next, frn, &name, md.file_attributes(), meta);
                // Don't follow junctions or symlinks.
                if md.is_dir() && md.file_attributes() & 0x400 == 0 {
                    stack.push((ent.path(), next));
                }
            }
        }
        let n = l.finish();
        eprintln!("{label}: {n} entries in {:.1} s", t.elapsed().as_secs_f64());
    }
    ix
}

#[repr(C)]
struct PowerThrottling {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn SetProcessInformation(process: isize, class: i32, info: *const PowerThrottling, size: u32) -> i32;
}

/// `ECO=1`: run like Windows runs a background process (EcoQoS: slower, efficient cores).
fn maybe_eco() {
    if std::env::var_os("ECO").is_some() {
        let info = PowerThrottling { version: 1, control_mask: 1, state_mask: 1 };
        // ProcessPowerThrottling = 4
        let ok = unsafe { SetProcessInformation(GetCurrentProcess(), 4, &info, std::mem::size_of::<PowerThrottling>() as u32) };
        eprintln!("EcoQoS on: {}", ok != 0);
    }
}

fn main() {
    maybe_eco();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cache = Path::new(args.first().expect("usage: bench_search <cache> [roots...]"));
    let ix = if let Ok(bytes) = std::fs::read(cache) {
        let t = Instant::now();
        let mut ix = Index::read_snapshot(&bytes).expect("cache file is a snapshot");
        eprintln!("snapshot {:.1} MB read in {} ms", bytes.len() as f64 / 1e6, t.elapsed().as_millis());
        drop(bytes);
        let t = Instant::now();
        if std::env::var_os("RECOMPACT").is_some() {
            ix.compact();
        }
        eprintln!("compacted in {} ms", t.elapsed().as_millis());
        if std::env::var_os("RESAVE").is_some() {
            let mut v = Vec::new();
            let t = Instant::now();
            ix.write_snapshot(&mut v).unwrap();
            eprintln!("snapshot now {:.1} MB, written in {} ms", v.len() as f64 / 1e6, t.elapsed().as_millis());
            let t = Instant::now();
            let _ = Index::read_snapshot(&v).unwrap();
            eprintln!("and read back in {} ms", t.elapsed().as_millis());
        }
        ix
    } else {
        let ix = build(&args[1..]);
        let mut f = std::io::BufWriter::new(std::fs::File::create(cache).unwrap());
        ix.write_snapshot(&mut f).unwrap();
        ix
    };
    eprintln!("{} entries, index {:.1} MB", ix.len(), ix.memory_bytes() as f64 / 1e6);
    if std::env::var_os("MEM").is_some() {
        // Build the lazy parts a search and a path sort would.
        let q = Query::parse("x", QueryOptions::default()).unwrap();
        let _ = ix.search(&q, Sort::Relevance, 0, 10, false);
        let _ = ix.search(&q, Sort::PathAsc, 0, 10, false);
        for (k, b) in ix.memory_report() {
            println!("{k:<12} {:>7.1} MB", b as f64 / 1e6);
        }
        println!("total        {:>7.1} MB", ix.memory_bytes() as f64 / 1e6);
        println!("process      {:>7.1} MB (private bytes)", quicksearch_core::win::private_bytes() as f64 / 1e6);
        // How much repeats and shared starts would save (the body is in name order).
        let (mut total, mut dedup, mut front, mut uniq, mut short) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut prev: Vec<u8> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for e in 0..ix.flags_len() as u32 {
            let n = ix.name(e);
            total += n.len();
            if n.len() < 256 {
                short += 1;
            }
            if n != prev.as_slice() {
                dedup += n.len();
                let common = n.iter().zip(&prev).take_while(|(a, b)| a == b).count();
                front += n.len() - common + 1;
            }
            if seen.insert(n.to_vec()) {
                uniq += n.len();
            }
            prev = n.to_vec();
        }
        println!(
            "names {:.1} MB, adjacent repeats removed {:.1} MB, all repeats removed {:.1} MB, front coded {:.1} MB, unique names {}, under 256 bytes {short}",
            total as f64 / 1e6,
            dedup as f64 / 1e6,
            uniq as f64 / 1e6,
            front as f64 / 1e6,
            seen.len()
        );
        return;
    }

    if std::env::var_os("CHECK").is_some() {
        // Same results with and without the block scan, for many queries.
        use std::sync::atomic::Ordering::Relaxed;
        let words = [
            "notepad",
            "readme",
            "config",
            "a",
            "e",
            "zz",
            "qq",
            "x",
            "dll",
            ".",
            "-",
            "_",
            "1",
            "2025",
            "report",
            "node",
            "win",
            "sys",
            "Tim",
            "TIM",
            "photo",
            "img_",
            "copy",
            "(1)",
            "ü",
            "ext:pdf",
            "ext:PNG",
            "*.dll",
            "*.txt",
            "win*32",
            "file: config",
            "folder: src",
            "case: Windows",
            "case: windows",
            "notes !md",
            "config !json",
            "readme.md",
            "package.json",
            "index",
            "test",
            "zzzzzz_no_such",
            "size:>100mb exe",
            "a b",
            "the",
            "q",
            "j",
            "v",
            "k",
            "dm:2025 report",
            "windows\\system32 kernel",
        ];
        let mut bad = 0;
        for w in words {
            for sort in [Sort::Relevance, Sort::NameAsc, Sort::SizeDesc] {
                for fuzzy in [false, true] {
                    let q = Query::parse(w, QueryOptions { fuzzy, ..Default::default() }).unwrap();
                    quicksearch_core::BLOCK_SCAN.store(false, Relaxed);
                    let old = ix.search(&q, sort, 0, 2000, false).unwrap();
                    let old_n = ix.search(&q, sort, 0, 0, true).unwrap().total;
                    quicksearch_core::BLOCK_SCAN.store(true, Relaxed);
                    let new = ix.search(&q, sort, 0, 2000, false).unwrap();
                    let new_n = ix.search(&q, sort, 0, 0, true).unwrap().total;
                    if old.total != new.total || old.entries != new.entries || old_n != new_n {
                        bad += 1;
                        println!("MISMATCH {w:?} {sort:?} fuzzy={fuzzy}: {} vs {}, counts {old_n} vs {new_n}", old.total, new.total);
                    }
                }
            }
        }
        println!("check done: {bad} mismatches");
        return;
    }

    if std::env::var_os("OLD").is_some() {
        // Check each name one at a time, as before the block scan.
        quicksearch_core::BLOCK_SCAN.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    let runs = 25;
    println!("{:<28} {:>10} {:>8} {:>8}", "query", "matches", "p50 ms", "min ms");
    let mut sum = 0.0;
    for text in QUERIES {
        // The window searches with fuzzy on (its default).
        let fuzzy = std::env::var_os("FUZZY").is_some();
        let q = Query::parse(text, QueryOptions { fuzzy, ..Default::default() }).unwrap();
        let mut times = Vec::new();
        let mut total = 0;
        let cold = std::env::var_os("COLD").is_some();
        for _ in 0..runs {
            if cold {
                // Like a person typing: the thread pool has gone idle between searches.
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            let t = Instant::now();
            let r = ix.search(&q, Sort::Relevance, 0, 100, false).unwrap();
            // The service also builds a row (full path) for each shown result.
            for &e in &r.entries {
                std::hint::black_box(ix.path(e));
            }
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            total = r.total;
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        sum += times[runs / 2];
        println!("{text:<28} {total:>10} {:>8.2} {:>8.2}", times[runs / 2], times[0]);
    }
    println!("sum of p50: {sum:.2} ms");
}
