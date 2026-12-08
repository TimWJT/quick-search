//! `qs --direct --live-test`: proves the live watcher. Creates, renames and deletes files in a
//! temp folder and times how long each change takes to show up in search results. The M2 target
//! is under 100 ms.

use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use quicksearch_core::win::Watcher;
use quicksearch_core::{Index, Query};
use quicksearch_proto::{QueryOptions, Sort};

const TARGET: Duration = Duration::from_millis(100);
const GIVE_UP: Duration = Duration::from_secs(3);

fn count(ix: &RwLock<Index>, text: &str) -> u64 {
    let q = Query::parse(text, QueryOptions::default()).expect("test query parses");
    ix.read().unwrap().search(&q, Sort::Relevance, 0, 0, true).map_or(0, |r| r.total)
}

fn paths(ix: &RwLock<Index>, text: &str) -> Vec<String> {
    let q = Query::parse(text, QueryOptions::default()).expect("test query parses");
    let ix = ix.read().unwrap();
    let r = ix.search(&q, Sort::NameAsc, 0, 10, false).unwrap();
    r.entries.iter().map(|&e| String::from_utf8_lossy(&ix.path(e)).into_owned()).collect()
}

/// Polls until `done` holds; returns how long it took, or `None` after `GIVE_UP`.
fn wait(t0: Instant, mut done: impl FnMut() -> bool) -> Option<Duration> {
    while t0.elapsed() < GIVE_UP {
        if done() {
            return Some(t0.elapsed());
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    None
}

pub fn run(index: Index, rounds: u32) -> ExitCode {
    let ix = Arc::new(RwLock::new(index));
    let watcher = Watcher::start(ix.clone(), |l| eprintln!("watcher: {l}"));
    let tag = format!("qflive{}", std::process::id());
    let base = std::env::temp_dir().join(&tag);
    if let Err(e) = std::fs::create_dir_all(&base) {
        eprintln!("qs: can't create {}: {e}", base.display());
        return ExitCode::from(1);
    }
    let res = rounds_inner(&ix, &base, &tag, rounds);
    let _ = std::fs::remove_dir_all(&base);
    // Let the cleanup reach the index, so a following query is clean.
    let _ = wait(Instant::now(), || count(&ix, &tag) == 0);
    let applied = watcher.applied();
    watcher.stop();
    match res {
        Ok(ok) => {
            println!("{applied} journal changes applied during the test.");
            if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(e) => {
            eprintln!("qs: live test failed: {e}");
            ExitCode::from(1)
        }
    }
}

fn rounds_inner(ix: &RwLock<Index>, base: &Path, tag: &str, rounds: u32) -> std::io::Result<bool> {
    let mut create = Vec::new();
    let mut rename = Vec::new();
    let mut delete = Vec::new();
    let mut missed = 0;
    let mut note = |v: &mut Vec<Duration>, d: Option<Duration>| match d {
        Some(d) => v.push(d),
        None => missed += 1,
    };

    if wait(Instant::now(), || count(ix, tag) >= 1).is_none() {
        eprintln!("the test folder {} never appeared in the index", base.display());
        return Ok(false);
    }
    for i in 0..rounds {
        let a = format!("{tag}_{i}.txt");
        let b = format!("{tag}_{i}_renamed.txt");
        let t0 = Instant::now();
        std::fs::write(base.join(&a), b"x")?;
        note(&mut create, wait(t0, || count(ix, &a) == 1));
        let t0 = Instant::now();
        std::fs::rename(base.join(&a), base.join(&b))?;
        note(&mut rename, wait(t0, || count(ix, &a) == 0 && count(ix, &b) == 1));
        let t0 = Instant::now();
        std::fs::remove_file(base.join(&b))?;
        note(&mut delete, wait(t0, || count(ix, &b) == 0));
    }

    // Renaming a folder moves everything under it.
    let sub = base.join("folder-before");
    std::fs::create_dir(&sub)?;
    let inner = format!("{tag}_inner.txt");
    std::fs::write(sub.join(&inner), b"x")?;
    let found = wait(Instant::now(), || count(ix, &inner) == 1).is_some();
    let t0 = Instant::now();
    std::fs::rename(&sub, base.join("folder-after"))?;
    let folder = wait(t0, || paths(ix, &inner).iter().any(|p| p.ends_with(&format!("folder-after\\{inner}"))));

    // Editing a file's contents refreshes its indexed size (M4).
    let grow_name = format!("{tag}_grow.bin");
    let grow_path = base.join(&grow_name);
    std::fs::write(&grow_path, b"tiny")?;
    let _ = wait(Instant::now(), || count(ix, &grow_name) == 1);
    let t0 = Instant::now();
    std::fs::write(&grow_path, vec![b'x'; 8192])?;
    let size_query = format!("{grow_name} size:>=8kb");
    let size_upd = wait(t0, || count(ix, &size_query) == 1);

    let mut ok = missed == 0 && found && folder.is_some() && size_upd.is_some();
    println!("{:<14} {:>6} {:>8} {:>8} {:>8}", "change", "count", "p50 ms", "p95 ms", "max ms");
    for (name, v) in [("create", &mut create), ("rename", &mut rename), ("delete", &mut delete)] {
        if v.is_empty() {
            continue;
        }
        v.sort();
        let pct = |p: f64| v[((p / 100.0 * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        println!("{name:<14} {:>6} {:>8.2} {:>8.2} {:>8.2}", v.len(), ms(pct(50.0)), ms(pct(95.0)), ms(*v.last().unwrap()));
        ok &= *v.last().unwrap() < TARGET;
    }
    match folder {
        Some(d) => {
            println!("{:<14} {:>6} {:>8.2}", "folder rename", 1, d.as_secs_f64() * 1000.0);
            ok &= d < TARGET;
        }
        None => println!("folder rename: the child's path never changed"),
    }
    match size_upd {
        Some(d) => {
            println!("{:<14} {:>6} {:>8.2}", "size update", 1, d.as_secs_f64() * 1000.0);
            ok &= d < TARGET;
        }
        None => println!("size update: the new file size never showed up"),
    }
    if missed > 0 {
        println!("{missed} changes never showed up within {} s", GIVE_UP.as_secs());
    }
    println!("{}: every change under {} ms", if ok { "PASS" } else { "FAIL" }, TARGET.as_millis());
    Ok(ok)
}
