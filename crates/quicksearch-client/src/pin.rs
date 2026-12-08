//! Pinning frecent files above the service's results.
//!
//! The client picks candidates from its own [`Frecency`] table, then asks the service to
//! confirm each one: the original query plus the candidate's full path as a path word. A
//! candidate is pinned only if that comes back with exactly its path, so a pinned file still
//! exists and passes every filter in the query. The service never learns that the path was
//! opened before; it only sees one more query.

use quicksearch_proto::{QueryRequest, Row, Sort};

use crate::conn::{ClientError, Conn};
use crate::frecency::{self, Frecency, eq_path};

/// Pinning applies to relevance order, on the first page, for queries that return rows.
pub fn applies(r: &QueryRequest) -> bool {
    r.sort == Sort::Relevance && r.offset == 0 && !r.options.count_only && !r.options.regex && r.max > 0
}

/// The rows to pin for `r`, best first: candidates already in `page` cost nothing; others are
/// confirmed with one small query each.
pub fn pinned(conn: &mut Conn, table: &Frecency, r: &QueryRequest, page: &[Row]) -> Result<Vec<Row>, ClientError> {
    if !applies(r) {
        return Ok(Vec::new());
    }
    let cands = table.candidates(
        &r.text,
        r.options.regex,
        r.options.match_case,
        r.options.match_path,
        frecency::now(),
        frecency::MAX_PINS.min(r.max as usize),
    );
    let mut out = Vec::new();
    for path in cands {
        if let Some(row) = page.iter().find(|row| eq_path(&row.path, &path)) {
            out.push(row.clone());
            continue;
        }
        if let Some(row) = confirm(conn, r, &path)? {
            out.push(row);
        }
    }
    Ok(out)
}

/// Asks the service whether `path` matches `r`. `Ok(None)`: it doesn't, or it's gone.
fn confirm(conn: &mut Conn, r: &QueryRequest, path: &[u8]) -> Result<Option<Row>, ClientError> {
    let Ok(p) = std::str::from_utf8(path) else {
        return Ok(None);
    }; // a lone surrogate: skip
    if p.contains('"') {
        return Ok(None);
    }
    let mut q = r.clone();
    q.text = format!("\"{p}\" {}", r.text);
    // PathAsc guarantees the exact path `p` sorts before any longer descendant path `p\...`.
    q.sort = Sort::PathAsc;
    q.max = 1;
    q.offset = 0;
    q.options.fuzzy = false;
    let mut found = None;
    let res = conn.query(&q, |row| {
        if found.is_none() && eq_path(&row.path, path) {
            found = Some(row.clone());
        }
        Ok(())
    });
    match res {
        Ok(_) => Ok(found),
        // The path made the query too long or unparsable: just don't pin it.
        Err(ClientError::Service(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `pins` first, then `rows` without them, at most `max` in all.
pub fn merge(pins: Vec<Row>, rows: Vec<Row>, max: usize) -> Vec<Row> {
    let mut out = pins;
    let n = out.len();
    for row in rows {
        if out.len() >= max {
            break;
        }
        if !out[..n].iter().any(|p| eq_path(&p.path, &row.path)) {
            out.push(row);
        }
    }
    out.truncate(max);
    out
}
