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

const HIDE: &str = r#"!hidden: !"\node_modules\" !"\.git\" !"\AppData\Local\Temp\" !"\AppData\Roaming\Microsoft\Windows\Recent\" !"\__pycache__\" !"\.venv\" !"\$Recycle.Bin\" !"\Windows\WinSxS\" !"\INetCache\""#;

/// `HIDE=1`: add the window's default hide clause, like every search the window makes.
fn with_hide(text: &str) -> String {
    if std::env::var_os("HIDE").is_some() { format!("{text} {HIDE}") } else { text.to_owned() }
}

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
                    let q = Query::parse(&with_hide(w), QueryOptions { fuzzy, ..Default::default() }).unwrap();
                    quicksearch_core::BLOCK_SCAN.store(false, Relaxed);
                    quicksearch_core::DIR_BITS.store(false, Relaxed);
                    let old = ix.search(&q, sort, 0, 2000, false).unwrap();
                    let old_n = ix.search(&q, sort, 0, 0, true).unwrap().total;
                    quicksearch_core::BLOCK_SCAN.store(true, Relaxed);
                    quicksearch_core::DIR_BITS.store(true, Relaxed);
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

    if std::env::var_os("TYPING").is_some() {
        // One keystroke in the window: the search (500 rows, fuzzy) plus the 7 type counts, with
        // the hide clause. Before: path words build paths, counts are 7 searches. After: folder
        // bits and one pass for the counts.
        const TYPES: [&str; 7] = [
            "",
            "ext:png;jpg;jpeg;gif;webp;bmp;ico;svg;heic;tif;tiff;avif",
            "file:",
            "folder:",
            "ext:pdf;doc;docx;xls;xlsx;ppt;pptx;odt;ods;odp;rtf;txt;md;csv;epub",
            "ext:rs;ts;tsx;js;jsx;py;c;cpp;h;hpp;cs;go;java;json;toml;yaml;yml;md;html;css;ps1;sh;iss",
            "ext:mp4;mkv;mov;avi;webm;wmv;m4v;flv",
        ];
        use std::sync::atomic::Ordering::Relaxed;
        let hide = r#"!hidden: !"\node_modules\" !"\.git\" !"\AppData\Local\Temp\" !"\AppData\Roaming\Microsoft\Windows\Recent\" !"\__pycache__\" !"\.venv\" !"\$Recycle.Bin\" !"\Windows\WinSxS\" !"\INetCache\""#;
        let fuzzy = QueryOptions { fuzzy: true, ..Default::default() };
        let count = QueryOptions { count_only: true, fuzzy: true, ..Default::default() };
        let mut key = |typed: &str, new: bool| {
            quicksearch_core::DIR_BITS.store(new, Relaxed);
            let t = Instant::now();
            let q = Query::parse(&format!("{typed} {hide}"), fuzzy).unwrap();
            let r = ix.search(&q, Sort::Relevance, 0, 500, false).unwrap();
            for &e in &r.entries {
                std::hint::black_box(ix.path(e));
            }
            if new {
                let base = Query::parse(&format!("{typed} {hide}"), count).unwrap();
                let types: Vec<Query> = TYPES.iter().map(|t| Query::parse(t, count).unwrap()).collect();
                std::hint::black_box(ix.count_types(&base, &types));
            } else {
                for ty in TYPES {
                    let q = Query::parse(&format!("{typed} {ty} {hide}"), count).unwrap();
                    std::hint::black_box(ix.search(&q, Sort::Relevance, 0, 0, true).unwrap());
                }
            }
            t.elapsed().as_secs_f64() * 1e3
        };
        println!("{:<14} {:>10} {:>10} {:>8}", "typed", "before ms", "after ms", "faster");
        let (mut sa, mut sb) = (0.0, 0.0);
        for word in ["notepad", "report", "config.json", "screenshot"] {
            for n in 1..=word.len() {
                let typed = &word[..n];
                let mut a: Vec<f64> = (0..9).map(|_| key(typed, false)).collect();
                let mut b: Vec<f64> = (0..9).map(|_| key(typed, true)).collect();
                a.sort_by(f64::total_cmp);
                b.sort_by(f64::total_cmp);
                sa += a[4];
                sb += b[4];
                println!("{typed:<14} {:>10.2} {:>10.2} {:>7.1}x", a[4], b[4], a[4] / b[4]);
            }
        }
        println!("all keystrokes {sa:>10.1} {sb:>10.1} {:>7.1}x", sa / sb);
        return;
    }

    if std::env::var_os("COUNTS").is_some() {
        // The window's type filter counts: one count search each, against one pass for all.
        const TYPES: [&str; 7] = [
            "",
            "ext:png;jpg;jpeg;gif;webp;bmp;ico;svg;heic;tif;tiff;avif",
            "file:",
            "folder:",
            "ext:pdf;doc;docx;xls;xlsx;ppt;pptx;odt;ods;odp;rtf;txt;md;csv;epub",
            "ext:rs;ts;tsx;js;jsx;py;c;cpp;h;hpp;cs;go;java;json;toml;yaml;yml;md;html;css;ps1;sh;iss",
            "ext:mp4;mkv;mov;avi;webm;wmv;m4v;flv",
        ];
        println!("{:<14} {:>10} {:>10} {:>10}", "typed", "each ms", "one ms", "types ms");
        let (mut s1, mut s2, mut s3) = (0.0, 0.0, 0.0);
        for w in ["n", "no", "not", "note", "notep", "notepad", "e", "re", "report", "zzzzzz_no_such", "ext:pdf", "*.dll"] {
            let qs: Vec<Query> = TYPES
                .iter()
                .map(|t| {
                    Query::parse(&with_hide(&format!("{w} {t}")), QueryOptions { count_only: true, fuzzy: true, ..Default::default() })
                        .unwrap()
                })
                .collect();
            let base = Query::parse(&with_hide(w), QueryOptions { count_only: true, fuzzy: true, ..Default::default() }).unwrap();
            let types: Vec<Query> = TYPES.iter().map(|t| Query::parse(t, QueryOptions::default()).unwrap()).collect();
            let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
            let (mut ta, mut tb, mut tc) = (Vec::new(), Vec::new(), Vec::new());
            for _ in 0..15 {
                let t = Instant::now();
                c = ix.count_types(&base, &types).map(|r| r.unwrap()).unwrap_or_default();
                tc.push(t.elapsed().as_secs_f64() * 1e3);
                let t = Instant::now();
                a = qs.iter().map(|q| ix.search(q, Sort::Relevance, 0, 0, true).unwrap().total).collect();
                ta.push(t.elapsed().as_secs_f64() * 1e3);
                let t = Instant::now();
                b = ix.count_many(&qs).unwrap();
                tb.push(t.elapsed().as_secs_f64() * 1e3);
            }
            assert_eq!(a, b, "{w}");
            if !c.is_empty() {
                assert_eq!(a, c, "{w} types");
            }
            ta.sort_by(f64::total_cmp);
            tb.sort_by(f64::total_cmp);
            tc.sort_by(f64::total_cmp);
            s1 += ta[7];
            s2 += tb[7];
            s3 += tc[7];
            println!("{w:<14} {:>10.2} {:>10.2} {:>10.2}", ta[7], tb[7], tc[7]);
        }
        println!("sum            {s1:>10.2} {s2:>10.2} {s3:>10.2}");
        return;
    }

    if std::env::var_os("OLD").is_some() {
        // Check each name one at a time, as before the block scan.
        quicksearch_core::BLOCK_SCAN.store(false, std::sync::atomic::Ordering::Relaxed);
        quicksearch_core::DIR_BITS.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    {
        // The first search builds the folder bits for the hide clause.
        let q0 = Query::parse("notepad", QueryOptions::default()).unwrap();
        let t = Instant::now();
        let _ = ix.search(&q0, Sort::Relevance, 0, 100, false).unwrap();
        eprintln!("first plain search {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
        let q = Query::parse(&with_hide("notepad"), QueryOptions::default()).unwrap();
        let t = Instant::now();
        let _ = ix.search(&q, Sort::Relevance, 0, 100, false).unwrap();
        eprintln!("first search {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
    let runs = 25;
    println!("{:<28} {:>10} {:>8} {:>8}", "query", "matches", "p50 ms", "min ms");
    let mut sum = 0.0;
    for text in QUERIES {
        // The window searches with fuzzy on (its default).
        let fuzzy = std::env::var_os("FUZZY").is_some();
        let q = Query::parse(&with_hide(text), QueryOptions { fuzzy, ..Default::default() }).unwrap();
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
