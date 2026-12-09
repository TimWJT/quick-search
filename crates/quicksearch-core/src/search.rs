//! Running a [`Query`] over an [`Index`].

use std::cmp::Ordering;

use quicksearch_proto::{Fields, Row, Sort, limits};
use rayon::prelude::*;

use crate::index::{F_DELETED, F_DIR, F_HIDDEN, F_MOVED, F_SYSTEM, Index, cmp_name};
use crate::query::{Caches, DatePoint, Kind, MetaFilter, MetaKind, MetaSpec, Op, Query, QueryError};

/// Entries per parallel chunk of the body.
const CHUNK: usize = 1 << 15;
/// Relevance buckets: (exact, starts-with, other) × (normal, noise).
const BUCKETS: usize = 6;
/// The fuzzy pass runs when the words match fewer names than this exactly.
const FUZZY_BELOW: usize = 20;
/// The fuzzy pass stops collecting after this many candidates (keeps a typo'd query fast).
const FUZZY_CANDIDATES: usize = 50_000;
/// At most this many fuzzy results are added.
const FUZZY_MAX: usize = 25;

/// Matching entries after sorting, `offset` and `max`.
#[derive(Debug, Default)]
pub struct SearchResult {
    /// Every match, before `offset` and `max`.
    pub total: u64,
    pub entries: Vec<u32>,
}

fn not_indexed() -> QueryError {
    QueryError("Sizes and dates aren't indexed yet, so size:, dm:, dc: and sorting by size or date don't work until they are.".into())
}

fn ctime_disabled() -> QueryError {
    QueryError(
        "Date created isn't indexed (turned off in service.ini). Run `quicksearch-service --date-created on` in an admin terminal to enable it."
            .into(),
    )
}

/// 100 ns FILETIME ticks per day.
const TICKS_PER_DAY: u64 = 86_400 * 10_000_000;

/// Pre-resolved metadata filter: an inclusive `[lo, hi]` range over bytes or FILETIME ticks.
#[derive(Debug, Clone, Copy)]
struct ResolvedMeta {
    kind: MetaKind,
    negate: bool,
    lo: u64,
    hi: u64,
}

/// Time context for resolving local-time date filters (`dm:` / `dc:`).
#[derive(Clone, Copy)]
pub(crate) struct TimeCtx {
    now_utc: u64,
    today_local: (u16, u8, u8),
    local_midnight_to_utc: fn(u16, u8, u8) -> u64,
}

impl TimeCtx {
    fn now() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
            use windows_sys::Win32::System::Time::{
                FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
            };

            fn local_to_utc(y: u16, m: u8, d: u8) -> u64 {
                let local = SYSTEMTIME {
                    wYear: y,
                    wMonth: m as u16,
                    wDayOfWeek: 0,
                    wDay: d as u16,
                    wHour: 0,
                    wMinute: 0,
                    wSecond: 0,
                    wMilliseconds: 0,
                };
                let mut utc = local;
                unsafe {
                    if TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) != 0 {
                        let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
                        if SystemTimeToFileTime(&utc, &mut ft) != 0 {
                            return ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
                        }
                    }
                }
                civil_to_filetime_utc(y, m, d)
            }

            let dur = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            let now_utc = (dur.as_secs() + 11_644_473_600) * 10_000_000 + (dur.subsec_nanos() as u64 / 100);
            let ft = FILETIME { dwLowDateTime: now_utc as u32, dwHighDateTime: (now_utc >> 32) as u32 };
            let today_local = unsafe {
                let mut utc_st: SYSTEMTIME = std::mem::zeroed();
                let mut local_st: SYSTEMTIME = std::mem::zeroed();
                if FileTimeToSystemTime(&ft, &mut utc_st) != 0
                    && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) != 0
                {
                    (local_st.wYear, local_st.wMonth as u8, local_st.wDay as u8)
                } else {
                    days_to_civil((dur.as_secs() / 86_400) as i64)
                }
            };
            TimeCtx { now_utc, today_local, local_midnight_to_utc: local_to_utc }
        }
        #[cfg(not(windows))]
        {
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let now_utc = (secs + 11_644_473_600) * 10_000_000;
            let today_local = days_to_civil((secs / 86_400) as i64);
            TimeCtx { now_utc, today_local, local_midnight_to_utc: civil_to_filetime_utc }
        }
    }
}

/// Converts a UTC civil date (Y, M, D) at 00:00:00 to Windows FILETIME ticks.
fn civil_to_filetime_utc(y: u16, m: u8, d: u8) -> u64 {
    let days = civil_to_days(y as i64, m as i64, d as i64);
    // 1601-01-01 is -134774 days from 1970-01-01.
    let ft_days = (days + 134_774).max(0) as u64;
    ft_days.saturating_mul(TICKS_PER_DAY)
}

/// Howard Hinnant's `days_from_civil` (days since 1970-01-01).
fn civil_to_days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of `civil_to_days`: days since 1970-01-01 -> (Y, M, D).
fn days_to_civil(z: i64) -> (u16, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y.clamp(1601, 9999) as u16, m as u8, d as u8)
}

fn add_days((y, m, d): (u16, u8, u8), delta: i64) -> (u16, u8, u8) {
    days_to_civil(civil_to_days(y as i64, m as i64, d as i64) + delta)
}

/// Day of week with Monday = 0, Sunday = 6.
fn weekday_mon0((y, m, d): (u16, u8, u8)) -> i64 {
    // 1970-01-01 was Thursday (3 in Mon=0).
    (civil_to_days(y as i64, m as i64, d as i64) + 3).rem_euclid(7)
}

fn next_month(y: u16, m: u8) -> (u16, u8, u8) {
    if m == 12 { (y.saturating_add(1), 1, 1) } else { (y, m + 1, 1) }
}

fn prev_month(y: u16, m: u8) -> (u16, u8, u8) {
    if m == 1 { (y.saturating_sub(1).max(1601), 12, 1) } else { (y, m - 1, 1) }
}

fn age_ticks(n: u32, unit: u8) -> u64 {
    let days: u64 = match unit {
        b'd' => n as u64,
        b'w' => (n as u64).saturating_mul(7),
        b'm' => (n as u64).saturating_mul(30),
        b'y' => (n as u64).saturating_mul(365),
        _ => 0,
    };
    days.saturating_mul(TICKS_PER_DAY)
}

/// Resolves a non-age `DatePoint` to an inclusive `[start, end]` FILETIME range.
fn resolve_period(p: &DatePoint, ctx: TimeCtx) -> (u64, u64) {
    let to_ft = ctx.local_midnight_to_utc;
    let (ty, tm, td) = ctx.today_local;
    let (start_ymd, end_ymd) = match p {
        DatePoint::Abs { y, m: None, d: None } => ((*y, 1, 1), (y.saturating_add(1), 1, 1)),
        DatePoint::Abs { y, m: Some(m), d: None } => ((*y, *m, 1), next_month(*y, *m)),
        DatePoint::Abs { y, m: Some(m), d: Some(d) } => ((*y, *m, *d), add_days((*y, *m, *d), 1)),
        DatePoint::Abs { y, m: None, d: Some(_) } => ((*y, 1, 1), (y.saturating_add(1), 1, 1)),
        DatePoint::Named("today") => ((ty, tm, td), add_days((ty, tm, td), 1)),
        DatePoint::Named("yesterday") => (add_days((ty, tm, td), -1), (ty, tm, td)),
        DatePoint::Named("thisweek") => {
            let mon = add_days((ty, tm, td), -weekday_mon0((ty, tm, td)));
            (mon, add_days(mon, 7))
        }
        DatePoint::Named("lastweek") => {
            let this_mon = add_days((ty, tm, td), -weekday_mon0((ty, tm, td)));
            (add_days(this_mon, -7), this_mon)
        }
        DatePoint::Named("thismonth") => ((ty, tm, 1), next_month(ty, tm)),
        DatePoint::Named("lastmonth") => (prev_month(ty, tm), (ty, tm, 1)),
        DatePoint::Named("thisyear") => ((ty, 1, 1), (ty.saturating_add(1), 1, 1)),
        DatePoint::Named("lastyear") => ((ty.saturating_sub(1).max(1601), 1, 1), (ty, 1, 1)),
        DatePoint::Named(_) | DatePoint::Age { .. } => ((ty, tm, td), add_days((ty, tm, td), 1)),
    };
    let s = to_ft(start_ymd.0, start_ymd.1, start_ymd.2);
    let e = to_ft(end_ymd.0, end_ymd.1, end_ymd.2).saturating_sub(1);
    (s, e.max(s))
}

/// Date bounds in FILETIME -> the stored seconds they cover (see `cols.rs`). Once per query, so
/// the scan compares plain integers.
fn to_stored_units(m: ResolvedMeta) -> ResolvedMeta {
    match m.kind {
        MetaKind::Size => m,
        MetaKind::Modified | MetaKind::Created => ResolvedMeta { lo: crate::cols::secs_lo(m.lo), hi: crate::cols::secs_hi(m.hi), ..m },
    }
}

fn resolve_meta(f: &MetaFilter, ctx: TimeCtx) -> ResolvedMeta {
    let (lo, hi) = match &f.spec {
        MetaSpec::Size { lo, hi } => (lo.unwrap_or(0), hi.unwrap_or(u64::MAX)),
        MetaSpec::Date { op, a, b } => match (op, a, b) {
            (Op::Range, DatePoint::Age { n: na, unit: ua }, Some(DatePoint::Age { n: nb, unit: ub })) => {
                let ca = ctx.now_utc.saturating_sub(age_ticks(*na, *ua));
                let cb = ctx.now_utc.saturating_sub(age_ticks(*nb, *ub));
                (ca.min(cb), ca.max(cb))
            }
            (Op::Range, a, Some(b)) => {
                let (sa, ea) = match a {
                    DatePoint::Age { n, unit } => {
                        let c = ctx.now_utc.saturating_sub(age_ticks(*n, *unit));
                        (c, c)
                    }
                    _ => resolve_period(a, ctx),
                };
                let (sb, eb) = match b {
                    DatePoint::Age { n, unit } => {
                        let c = ctx.now_utc.saturating_sub(age_ticks(*n, *unit));
                        (c, c)
                    }
                    _ => resolve_period(b, ctx),
                };
                (sa.min(sb), ea.max(eb))
            }
            (op, DatePoint::Age { n, unit }, _) => {
                // Relative ages compare age, which runs opposite to timestamps:
                // `<7d` = newer than (now - 7d); `>7d` = older than (now - 7d).
                let cutoff = ctx.now_utc.saturating_sub(age_ticks(*n, *unit));
                match op {
                    Op::Lt => (cutoff.saturating_add(1), u64::MAX),
                    Op::Le | Op::Eq | Op::Range => (cutoff, u64::MAX),
                    Op::Gt => (0, cutoff.saturating_sub(1)),
                    Op::Ge => (0, cutoff),
                }
            }
            (op, p, _) => {
                let (s, e) = resolve_period(p, ctx);
                match op {
                    Op::Eq | Op::Range => (s, e),
                    Op::Gt => (e.saturating_add(1), u64::MAX),
                    Op::Ge => (s, u64::MAX),
                    Op::Lt => (0, s.saturating_sub(1)),
                    Op::Le => (0, e),
                }
            }
        },
    };
    ResolvedMeta { kind: f.kind, negate: f.negate, lo, hi }
}

impl Index {
    /// Runs `q`. Results come out in `sort` order; relevance puts exact and starts-with name
    /// matches first, each group in name order.
    pub fn search(&self, q: &Query, sort: Sort, offset: u32, max: u32, count_only: bool) -> Result<SearchResult, QueryError> {
        self.search_with_time(q, sort, offset, max, count_only, TimeCtx::now())
    }

    pub(crate) fn search_with_time(
        &self,
        q: &Query,
        sort: Sort,
        offset: u32,
        max: u32,
        count_only: bool,
        time: TimeCtx,
    ) -> Result<SearchResult, QueryError> {
        let needs_size = matches!(sort, Sort::SizeAsc | Sort::SizeDesc) || q.meta.iter().any(|m| m.kind == MetaKind::Size);
        let needs_mtime = matches!(sort, Sort::ModifiedAsc | Sort::ModifiedDesc) || q.meta.iter().any(|m| m.kind == MetaKind::Modified);
        let needs_ctime = matches!(sort, Sort::CreatedAsc | Sort::CreatedDesc) || q.meta.iter().any(|m| m.kind == MetaKind::Created);
        if (needs_size && self.size.is_none()) || (needs_mtime && self.mtime.is_none()) {
            return Err(not_indexed());
        }
        if needs_ctime && self.ctime.is_none() {
            return Err(if self.has_metadata() { ctime_disabled() } else { not_indexed() });
        }
        let meta: Vec<ResolvedMeta> = q.meta.iter().map(|f| resolve_meta(f, time)).map(to_stored_units).collect();

        // Relevance: exact, starts-with, other (when there's a word to rank by), each split into
        // normal then noise. Other orders use one bucket.
        let relevance = sort == Sort::Relevance;
        let ranked = relevance && q.rank.is_some();
        if relevance {
            self.noise(); // build it once, before the parallel scan
        }
        let bucket = |e: u32, r: u8| {
            if !relevance {
                return 0;
            }
            let r = if ranked { r as usize } else { 0 };
            r * 2 + self.is_noise(e) as usize
        };

        // The sorted body, in parallel chunks, skipping tombstones and renamed entries.
        let chunks: Vec<(u32, u32)> =
            (self.body_start..self.compacted_end).step_by(CHUNK).map(|s| (s, (s + CHUNK as u32).min(self.compacted_end))).collect();
        let skip = F_DELETED | F_MOVED;
        // Added or renamed since the last compaction: few, scanned on their own and merged in.
        let pending: Vec<u32> =
            (self.compacted_end..self.flags.len() as u32).chain(self.moved.iter().copied()).filter(|&e| self.is_live(e)).collect();

        if count_only {
            let body: u64 = chunks
                .par_iter()
                .map_init(
                    || (Vec::new(), q.caches()),
                    |(buf, caches), &(s, e)| {
                        (s..e)
                            .filter(|&id| self.flags[id as usize] & skip == 0 && self.matches(id, q, &meta, buf, caches, false).is_some())
                            .count() as u64
                    },
                )
                .sum();
            let (mut buf, mut caches) = (Vec::new(), q.caches());
            let tail = pending.iter().filter(|&&e| self.matches(e, q, &meta, &mut buf, &mut caches, false).is_some()).count() as u64;
            return Ok(SearchResult { total: body + tail, entries: Vec::new() });
        }

        // Each chunk keeps its matches in name order, split by rank.
        let per_chunk: Vec<[Vec<u32>; BUCKETS]> = chunks
            .par_iter()
            .map_init(
                || (Vec::new(), q.caches()),
                |(buf, caches), &(s, e)| {
                    let mut out: [Vec<u32>; BUCKETS] = Default::default();
                    for id in s..e {
                        if self.flags[id as usize] & skip != 0 {
                            continue;
                        }
                        if let Some(r) = self.matches(id, q, &meta, buf, caches, false) {
                            out[bucket(id, r)].push(id);
                        }
                    }
                    out
                },
            )
            .collect();
        let mut extra: [Vec<u32>; BUCKETS] = Default::default();
        {
            let (mut buf, mut caches) = (Vec::new(), q.caches());
            for &e in &pending {
                if let Some(r) = self.matches(e, q, &meta, &mut buf, &mut caches, false) {
                    extra[bucket(e, r)].push(e);
                }
            }
        }
        let by_name = |a: &u32, b: &u32| cmp_name(self.name(*a), self.name(*b)).then(a.cmp(b));

        let mut total: usize =
            per_chunk.iter().map(|b| b.iter().map(Vec::len).sum::<usize>()).sum::<usize>() + extra.iter().map(Vec::len).sum::<usize>();
        let mut all = Vec::with_capacity(total);
        for (r, ex) in extra.iter_mut().enumerate() {
            let from = all.len();
            for c in &per_chunk {
                all.extend_from_slice(&c[r]);
            }
            if !ex.is_empty() {
                ex.sort_unstable_by(by_name);
                merge_sorted(&mut all, from, ex, by_name);
            }
        }
        drop(per_chunk);

        if relevance
            && offset == 0
            && total < FUZZY_BELOW
            && let Some(pattern) = &q.fuzzy
        {
            let more = self.fuzzy(q, pattern, &meta, &chunks, &pending, &all);
            total += more.len();
            all.extend(more);
        }

        let want = (offset as usize).saturating_add(max.min(limits::MAX_ROWS) as usize).min(all.len());
        match sort {
            Sort::Relevance | Sort::NameAsc => {}
            Sort::NameDesc => all.reverse(),
            Sort::PathAsc | Sort::PathDesc => self.sort_by_folder(&mut all, want, sort == Sort::PathDesc),
            Sort::SizeAsc | Sort::SizeDesc => {
                let c = self.size.as_ref().unwrap();
                self.sort_by_key(&mut all, want, |e| c.get(e as usize), sort == Sort::SizeDesc);
            }
            Sort::ModifiedAsc | Sort::ModifiedDesc => {
                let c = self.mtime.as_ref().unwrap();
                self.sort_by_key(&mut all, want, |e| c.raw(e as usize) as u64, sort == Sort::ModifiedDesc);
            }
            Sort::CreatedAsc | Sort::CreatedDesc => {
                let c = self.ctime.as_ref().unwrap();
                self.sort_by_key(&mut all, want, |e| c.raw(e as usize) as u64, sort == Sort::CreatedDesc);
            }
        }
        all.truncate(want);
        let entries = all.split_off((offset as usize).min(all.len()));
        Ok(SearchResult { total: total as u64, entries })
    }

    /// Names that hold the pattern's letters in order (like fzf) and pass every other part of
    /// the query, best nucleo score first, leaving out `exact`. Scans in parallel; stops
    /// collecting after [`FUZZY_CANDIDATES`] and returns at most [`FUZZY_MAX`].
    fn fuzzy(&self, q: &Query, pattern: &str, meta: &[ResolvedMeta], chunks: &[(u32, u32)], pending: &[u32], exact: &[u32]) -> Vec<u32> {
        use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
        use std::sync::atomic::{AtomicUsize, Ordering as AtOrd};

        // Prefilter each ASCII word independently so multi-word queries match in any order;
        // non-ASCII words skip the ASCII prefilter and go straight to nucleo.
        let ascii_words: Vec<Vec<u8>> =
            pattern.split_whitespace().filter(|w| w.is_ascii()).map(|w| w.bytes().map(|b| b.to_ascii_lowercase()).collect()).collect();
        let single_ascii: Option<Vec<u8>> = if !pattern.contains(' ') && pattern.is_ascii() && pattern.len() >= 4 {
            Some(pattern.bytes().map(|b| b.to_ascii_lowercase()).collect())
        } else {
            None
        };
        if pattern.trim().len() < 2 {
            return Vec::new();
        }
        let max_nucleo_len = pattern.len().saturating_mul(4).saturating_add(16);
        let pat = Pattern::new(pattern, CaseMatching::Ignore, Normalization::Smart, AtomKind::Fuzzy);
        let found = AtomicUsize::new(0);
        let skip = F_DELETED | F_MOVED;
        let new_state = || (Vec::new(), q.caches(), nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT), Vec::new());
        let scan = |(buf, caches, matcher, utf32): &mut (Vec<u8>, Caches, nucleo_matcher::Matcher, Vec<char>),
                    ids: &mut dyn Iterator<Item = u32>| {
            let mut out = Vec::new();
            for id in ids {
                if found.load(AtOrd::Relaxed) >= FUZZY_CANDIDATES {
                    break;
                }
                let name = self.name(id);
                // Damerau-Levenshtein edit-distance <= 1 on stem/name catches transpositions
                // like "ntoepad" -> "notepad.exe" that subsequence matching misses.
                let typo_hit = single_ascii.as_deref().is_some_and(|w| {
                    let stem = memchr::memrchr(b'.', name).map_or(name, |dot| &name[..dot]);
                    edit_dist_le_1(stem, w) || edit_dist_le_1(name, w)
                });
                if typo_hit {
                    if self.matches(id, q, meta, buf, caches, true).is_some() {
                        found.fetch_add(1, AtOrd::Relaxed);
                        out.push((id, u32::MAX));
                    }
                    continue;
                }
                if name.len() > max_nucleo_len
                    || !ascii_words.iter().all(|w| subsequence_ci(name, w))
                    || self.matches(id, q, meta, buf, caches, true).is_none()
                {
                    continue;
                }
                let text = String::from_utf8_lossy(name);
                if let Some(score) = pat.score(nucleo_matcher::Utf32Str::new(&text, utf32), matcher) {
                    found.fetch_add(1, AtOrd::Relaxed);
                    out.push((id, score));
                }
            }
            out
        };
        let mut scored: Vec<(u32, u32)> = chunks
            .par_iter()
            .map_init(new_state, |st, &(s, e)| scan(st, &mut (s..e).filter(|&id| self.flags[id as usize] & skip == 0)))
            .flatten()
            .collect();
        scored.extend(scan(&mut new_state(), &mut pending.iter().copied()));
        if !exact.is_empty() {
            let have: std::collections::HashSet<u32> = exact.iter().copied().collect();
            scored.retain(|(id, _)| !have.contains(id));
        }
        let cmp = |a: &(u32, u32), b: &(u32, u32)| {
            b.1.cmp(&a.1)
                .then_with(|| self.is_noise(a.0).cmp(&self.is_noise(b.0)))
                .then_with(|| self.name(a.0).len().cmp(&self.name(b.0).len()))
                .then_with(|| cmp_name(self.name(a.0), self.name(b.0)))
                .then(a.0.cmp(&b.0))
        };
        if scored.len() > FUZZY_MAX {
            scored.select_nth_unstable_by(FUZZY_MAX - 1, cmp);
            scored.truncate(FUZZY_MAX);
        }
        scored.sort_unstable_by(cmp);
        scored.into_iter().map(|(id, _)| id).collect()
    }

    fn sort_by_key(&self, all: &mut [u32], want: usize, key: impl Fn(u32) -> u64 + Sync, desc: bool) {
        if want == 0 {
            return;
        }
        let cmp = |a: &u32, b: &u32| -> Ordering {
            let va = key(*a);
            let vb = key(*b);
            let primary = if desc { vb.cmp(&va) } else { va.cmp(&vb) };
            primary.then_with(|| cmp_name(self.name(*a), self.name(*b))).then(a.cmp(b))
        };
        if want < all.len() {
            all.select_nth_unstable_by(want - 1, cmp);
        }
        all[..want].par_sort_unstable_by(cmp);
    }

    /// Folder path, then name (like Everything's Path column). Only the first `want` end up
    /// sorted; the rest are cut anyway.
    fn sort_by_folder(&self, all: &mut [u32], want: usize, desc: bool) {
        if want == 0 {
            return;
        }
        let rank = self.folder_rank();
        let folder = |e: u32| match self.parent[e as usize] {
            crate::index::NONE => 0, // a volume root sorts before everything in it
            p => rank.get(p) as u64 + 1,
        };
        let cmp = |a: &u32, b: &u32| -> Ordering {
            let o = folder(*a).cmp(&folder(*b)).then_with(|| cmp_name(self.name(*a), self.name(*b))).then(a.cmp(b));
            if desc { o.reverse() } else { o }
        };
        if want < all.len() {
            all.select_nth_unstable_by(want - 1, cmp);
        }
        all[..want].par_sort_unstable_by(cmp);
    }

    /// `None` if `e` doesn't match; otherwise its rank: 0 exact name, 1 starts with, 2 other.
    /// With `skip_words`, plain name words are left out (the fuzzy pass scores those itself).
    #[inline]
    fn matches(
        &self,
        e: u32,
        q: &Query,
        meta: &[ResolvedMeta],
        path_buf: &mut Vec<u8>,
        caches: &mut Caches,
        skip_words: bool,
    ) -> Option<u8> {
        let flags = self.flags[e as usize];
        let dir = flags & F_DIR != 0;
        match q.kind {
            Kind::Files if dir => return None,
            Kind::Folders if !dir => return None,
            _ => {}
        }
        if let Some(want) = q.hidden
            && (flags & (F_HIDDEN | F_SYSTEM) != 0) != want
        {
            return None;
        }
        for f in meta {
            let ok = match f.kind {
                MetaKind::Size => {
                    if dir {
                        false
                    } else {
                        let v = self.size.as_ref().unwrap().get(e as usize);
                        v >= f.lo && v <= f.hi
                    }
                }
                MetaKind::Modified => {
                    let v = self.mtime.as_ref().unwrap().raw(e as usize) as u64;
                    v >= f.lo && v <= f.hi
                }
                MetaKind::Created => {
                    let v = self.ctime.as_ref().unwrap().raw(e as usize) as u64;
                    v >= f.lo && v <= f.hi
                }
            };
            if ok == f.negate {
                return None;
            }
        }
        let name = self.name(e);

        if q.ext_in.is_some() || !q.ext_out.is_empty() {
            let ext = if dir { None } else { memchr::memrchr(b'.', name).map(|i| &name[i + 1..]) };
            let has = |list: &[Vec<u8>]| ext.is_some_and(|x| list.iter().any(|want| ext_eq(x, want)));
            if let Some(want) = &q.ext_in
                && !has(want)
            {
                return None;
            }
            if has(&q.ext_out) {
                return None;
            }
        }

        let mut have_path = false;
        for t in &q.terms {
            if skip_words && t.word {
                continue;
            }
            let hay: &[u8] = if t.path {
                if !have_path {
                    self.path_into(e, path_buf);
                    have_path = true;
                }
                path_buf
            } else {
                name
            };
            if t.m.is_match(hay, caches) == t.negate {
                return None;
            }
        }

        let Some(rank) = &q.rank else { return Some(2) };
        if name.len() >= rank.len() && name[..rank.len()].eq_ignore_ascii_case(rank) {
            let rest = &name[rank.len()..];
            // "notes" counts as exact for "notes.md" (one extension, nothing else).
            if rest.is_empty() || (rest[0] == b'.' && !rest[1..].contains(&b'.')) {
                return Some(0);
            }
            return Some(1);
        }
        Some(2)
    }

    /// One result row for the wire. Optional columns are filled only when asked for and known.
    pub fn row(&self, e: u32, fields: Fields) -> Row {
        let i = e as usize;
        let want = |f: Fields| fields.contains(f);
        let attributes = if fields.contains(Fields::ATTRIBUTES) {
            let f = self.flags[i];
            let mut a = 0u32;
            if f & F_HIDDEN != 0 {
                a |= 0x2;
            }
            if f & F_SYSTEM != 0 {
                a |= 0x4;
            }
            if f & F_DIR != 0 {
                a |= 0x10;
            }
            Some(a)
        } else {
            None
        };
        Row {
            path: self.path(e),
            is_dir: self.is_dir(e),
            size: self.size.as_ref().filter(|_| want(Fields::SIZE)).map(|c| c.get(i)),
            modified: self.mtime.as_ref().filter(|_| want(Fields::MODIFIED)).map(|c| c.get(i)),
            created: self.ctime.as_ref().filter(|_| want(Fields::CREATED)).map(|c| c.get(i)),
            attributes,
        }
    }
}

/// True if `hay` and `needle` (lowercase ASCII) are within Damerau-Levenshtein distance 1
/// (one substitution, insertion, deletion, or adjacent transposition), ASCII case-insensitively.
fn edit_dist_le_1(hay: &[u8], needle: &[u8]) -> bool {
    let (hl, nl) = (hay.len(), needle.len());
    if hl.abs_diff(nl) > 1 {
        return false;
    }
    let min_len = hl.min(nl);
    let mut i = 0;
    while i < min_len && hay[i].to_ascii_lowercase() == needle[i] {
        i += 1;
    }
    if i == min_len {
        return true;
    }
    if hl == nl {
        // Substitution or adjacent transposition.
        if hay[i + 1..].eq_ignore_ascii_case(&needle[i + 1..]) {
            return true;
        }
        i + 1 < hl
            && hay[i].to_ascii_lowercase() == needle[i + 1]
            && hay[i + 1].to_ascii_lowercase() == needle[i]
            && hay[i + 2..].eq_ignore_ascii_case(&needle[i + 2..])
    } else if hl + 1 == nl {
        hay[i..].eq_ignore_ascii_case(&needle[i + 1..])
    } else {
        hay[i + 1..].eq_ignore_ascii_case(&needle[i..])
    }
}

/// True if `needle` (lowercase ASCII bytes, or any other bytes as-is) appears in `hay` in
/// order, ASCII case-insensitively. Cheap prefilter for the fuzzy pass.
fn subsequence_ci(hay: &[u8], needle: &[u8]) -> bool {
    let mut it = needle.iter();
    let Some(mut want) = it.next() else { return true };
    for &b in hay {
        if b.to_ascii_lowercase() == *want {
            match it.next() {
                Some(w) => want = w,
                None => return true,
            }
        }
    }
    false
}

/// Merges the sorted `extra` (a few entries) into the sorted run `all[from..]` (maybe millions):
/// a binary search per extra entry, then one pass of moves from the back. No name comparisons
/// beyond the searches.
fn merge_sorted(all: &mut Vec<u32>, from: usize, extra: &[u32], cmp: impl Fn(&u32, &u32) -> Ordering) {
    let pos: Vec<usize> = extra.iter().map(|x| from + all[from..].partition_point(|y| cmp(y, x) == Ordering::Less)).collect();
    let n = all.len();
    all.resize(n + extra.len(), 0);
    let (mut src_end, mut dst_end) = (n, n + extra.len());
    for j in (0..extra.len()).rev() {
        let p = pos[j];
        let len = src_end - p;
        all.copy_within(p..src_end, dst_end - len);
        dst_end -= len + 1;
        all[dst_end] = extra[j];
        src_end = p;
    }
}

/// `want` is lowercase.
fn ext_eq(ext: &[u8], want: &[u8]) -> bool {
    if ext.is_ascii() {
        ext.eq_ignore_ascii_case(want)
    } else {
        quicksearch_proto::wtf8::to_string_lossy(ext).to_lowercase().as_bytes() == want
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::{find, sample};
    use quicksearch_proto::QueryOptions;

    fn names(ix: &Index, text: &str, sort: Sort) -> Vec<String> {
        let q = Query::parse(text, QueryOptions::default()).unwrap();
        let r = ix.search(&q, sort, 0, 1000, false).unwrap();
        assert_eq!(r.total as usize, r.entries.len());
        r.entries.iter().map(|&e| String::from_utf8(ix.name(e).to_vec()).unwrap()).collect()
    }

    fn paths(ix: &Index, text: &str) -> Vec<String> {
        let q = Query::parse(text, QueryOptions::default()).unwrap();
        let r = ix.search(&q, Sort::Relevance, 0, 1000, false).unwrap();
        r.entries.iter().map(|&e| String::from_utf8(ix.path(e)).unwrap()).collect()
    }

    #[test]
    fn relevance_puts_exact_then_prefix_then_rest() {
        let ix = sample();
        // "notes.md" and folder "Notes" are exact; nothing starts with "notes" beyond them.
        assert_eq!(names(&ix, "notes", Sort::Relevance), ["Notes", "notes.md"]);
        assert_eq!(names(&ix, "kernel", Sort::Relevance), ["kernel32.dll", "kernelbase.dll"]);
        assert_eq!(names(&ix, "report", Sort::Relevance), ["report-draft.docx", "annual report.pdf"]);
    }

    #[test]
    fn noise_folders_sort_last_within_a_rank() {
        let ix = sample();
        // Name order would put C:\Windows\System32\notepad.exe first.
        assert_eq!(names(&ix, "ext:exe", Sort::Relevance), ["np.exe", "notepad.exe"]);
        assert_eq!(names(&ix, "ext:exe", Sort::NameAsc), ["notepad.exe", "np.exe"]);
        // node_modules anywhere is noise; rank still comes first.
        assert_eq!(names(&ix, "ext:md", Sort::Relevance), ["notes.md", "readme.md"]);
        assert_eq!(names(&ix, "readme", Sort::Relevance), ["readme.md"]);
        let nm = ix.search(&Query::parse("node_modules", QueryOptions::default()).unwrap(), Sort::Relevance, 0, 10, false).unwrap();
        assert!(ix.is_noise(nm.entries[0]));
        assert!(!ix.is_noise(find(&ix, "Tim")));
    }

    #[test]
    fn fuzzy_adds_in_order_letter_matches_after_exact_ones() {
        let ix = sample();
        let fuzzy = QueryOptions { fuzzy: true, ..Default::default() };
        let run = |text: &str, opts: QueryOptions| -> Vec<String> {
            let q = Query::parse(text, opts).unwrap();
            let r = ix.search(&q, Sort::Relevance, 0, 100, false).unwrap();
            assert_eq!(r.total as usize, r.entries.len());
            r.entries.iter().map(|&e| String::from_utf8(ix.name(e).to_vec()).unwrap()).collect()
        };
        assert!(run("krnlbs", QueryOptions::default()).is_empty());
        assert_eq!(run("krnlbs", fuzzy), ["kernelbase.dll"]);
        // Other filters still apply.
        assert_eq!(run("krnl ext:dll", fuzzy), ["kernel32.dll", "kernelbase.dll"]);
        assert!(run("krnl ext:md", fuzzy).is_empty());
        // Exact matches first, then fuzzy ones, no repeats.
        let got = run("note", fuzzy);
        assert_eq!(&got[..3], ["Notes", "notes.md", "notepad.exe"]);
        assert_eq!(got.iter().filter(|n| *n == "notes.md").count(), 1);
        // Not for other orders, regex, or later pages.
        let q = Query::parse("krnlbs", fuzzy).unwrap();
        assert!(ix.search(&q, Sort::NameAsc, 0, 100, false).unwrap().entries.is_empty());
        assert!(ix.search(&q, Sort::Relevance, 1, 100, false).unwrap().entries.is_empty());
        assert!(run("krnlbs", QueryOptions { regex: true, ..fuzzy }).is_empty());
    }

    #[test]
    fn filters() {
        let ix = sample();
        assert_eq!(names(&ix, "ext:dll", Sort::NameAsc), ["kernel32.dll", "kernelbase.dll"]);
        assert_eq!(names(&ix, "kernel !ext:dll", Sort::NameAsc), Vec::<String>::new());
        assert_eq!(names(&ix, "*.png", Sort::NameAsc), ["123.png", "photo 2026.PNG"]);
        assert_eq!(names(&ix, "folder: n", Sort::NameAsc), ["node_modules", "Notes", "Windows"]);
        assert_eq!(names(&ix, "file: config", Sort::NameAsc), ["config.json", "system.config"]);
        assert_eq!(names(&ix, "config !json", Sort::NameAsc), ["system.config"]);
        assert_eq!(names(&ix, "regex:^[0-9]+\\.png$", Sort::NameAsc), ["123.png"]);
        assert_eq!(names(&ix, "\"annual report\"", Sort::NameAsc), ["annual report.pdf"]);
        assert_eq!(names(&ix, "ünï", Sort::NameAsc), ["Ünïcødé.txt"]);
        assert_eq!(names(&ix, "zzzzzz_no_such_file", Sort::NameAsc), Vec::<String>::new());
        assert_eq!(names(&ix, "win*32*.dll", Sort::NameAsc), Vec::<String>::new());
        assert_eq!(names(&ix, "kern*32*.dll", Sort::NameAsc), ["kernel32.dll"]);
    }

    #[test]
    fn path_terms_and_hard_links() {
        let ix = sample();
        assert_eq!(paths(&ix, "windows\\system32 ext:exe"), ["C:\\Windows\\System32\\notepad.exe"]);
        assert_eq!(paths(&ix, "users/tim/notes\\annual"), ["C:\\Users\\Tim\\Notes\\annual report.pdf"]);
        // Both names of the hard-linked record are found.
        assert_eq!(names(&ix, "ext:exe", Sort::NameAsc), ["notepad.exe", "np.exe"]);
        // match_path: every word matches the full path.
        let q = Query::parse("tim md", QueryOptions { match_path: true, ..Default::default() }).unwrap();
        let r = ix.search(&q, Sort::NameAsc, 0, 100, false).unwrap();
        assert_eq!(r.total, 2); // notes.md, readme.md
    }

    #[test]
    fn sorting_offset_and_count() {
        let ix = sample();
        let all = names(&ix, "", Sort::NameAsc);
        assert_eq!(all.len(), 20);
        let desc = names(&ix, "", Sort::NameDesc);
        assert_eq!(desc, all.iter().rev().cloned().collect::<Vec<_>>());

        let q = Query::parse("", QueryOptions::default()).unwrap();
        let page = ix.search(&q, Sort::NameAsc, 5, 3, false).unwrap();
        assert_eq!(page.total, 20);
        assert_eq!(page.entries.len(), 3);
        assert_eq!(ix.name(page.entries[0]), all[5].as_bytes());
        assert_eq!(ix.search(&q, Sort::NameAsc, 0, 0, true).unwrap().total, 20);
        assert!(ix.search(&q, Sort::NameAsc, 50, 10, false).unwrap().entries.is_empty());

        // Path sort: by folder, then name. C:\ files first.
        let q = Query::parse("ext:md;exe", QueryOptions::default()).unwrap();
        let r = ix.search(&q, Sort::PathAsc, 0, 2, false).unwrap();
        assert_eq!(r.total, 4);
        let got: Vec<Vec<u8>> = r.entries.iter().map(|&e| ix.path(e)).collect();
        assert_eq!(got, [b"C:\\Users\\Tim\\notes.md".to_vec(), b"C:\\Users\\Tim\\np.exe".to_vec()]);
    }

    #[test]
    fn live_changes_are_found_in_order() {
        use crate::index::tests::up;
        let mut ix = sample();
        ix.apply(0, &[up(500, 106, "aaa notes.txt", false, true), up(501, 106, "zzz notes.txt", false, true)]);
        ix.apply(0, &[up(117, 106, "notes-config.json", false, false)]); // body rename
        ix.apply(0, &[crate::index::Change::Delete { frn: 107 }]); // notes.md
        let want = ["Notes", "notes-config.json", "aaa notes.txt", "zzz notes.txt"];
        assert_eq!(names(&ix, "notes", Sort::Relevance), want);
        let mut sorted = want.to_vec();
        sorted.sort_by_key(|s| s.to_lowercase());
        assert_eq!(names(&ix, "notes", Sort::NameAsc), sorted);
        let q = Query::parse("notes", QueryOptions::default()).unwrap();
        assert_eq!(ix.search(&q, Sort::NameAsc, 0, 0, true).unwrap().total, 4);
        assert!(names(&ix, "regex:^config", Sort::NameAsc).is_empty(), "the old name is gone");
        // Same answers after compacting.
        ix.compact();
        assert_eq!(names(&ix, "notes", Sort::Relevance), want);
    }

    #[test]
    fn merge_inserts_in_order() {
        let cmp = |a: &u32, b: &u32| a.cmp(b);
        let mut all = vec![99, 1, 3, 5, 7];
        merge_sorted(&mut all, 1, &[0, 4, 4, 8], cmp);
        assert_eq!(all, [99, 0, 1, 3, 4, 4, 5, 7, 8]);
        let mut all = vec![2];
        merge_sorted(&mut all, 1, &[1, 3], cmp);
        assert_eq!(all, [2, 1, 3]);
    }

    #[test]
    fn metadata_is_refused_until_m4() {
        let ix = sample();
        let q = Query::parse("size:>1mb", QueryOptions::default()).unwrap();
        assert!(ix.search(&q, Sort::Relevance, 0, 10, false).is_err());
        let q = Query::parse("x", QueryOptions::default()).unwrap();
        assert!(ix.search(&q, Sort::SizeDesc, 0, 10, false).is_err());
    }

    #[test]
    fn metadata_filters_and_sorting() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(true);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let ft = |y, m, d| civil_to_filetime_utc(y, m, d) + 3600 * 10_000_000; // 01:00 UTC
        // Today in this test: 2026-12-07 12:00 UTC (Monday)
        let ctx = TimeCtx {
            now_utc: civil_to_filetime_utc(2026, 12, 7) + 12 * 3600 * 10_000_000,
            today_local: (2026, 12, 7),
            local_midnight_to_utc: civil_to_filetime_utc,
        };
        let m = |size, mtime, ctime| crate::EntryMeta { size, mtime, ctime };
        l.push_with_meta(100, 5, &w("Docs"), 0x10, m(0, ft(2026, 12, 7), ft(2025, 1, 1)));
        l.push_with_meta(101, 100, &w("tiny.txt"), 0, m(500, ft(2026, 12, 7), ft(2026, 12, 6)));
        l.push_with_meta(102, 100, &w("medium.bin"), 0, m(5 << 20, ft(2026, 12, 3), ft(2026, 11, 15)));
        l.push_with_meta(103, 100, &w("huge.iso"), 0, m(2 << 30, ft(2025, 6, 10), ft(2025, 6, 10)));
        l.finish();

        let run = |text: &str, sort: Sort| -> Vec<String> {
            let q = Query::parse(text, QueryOptions::default()).unwrap();
            let r = ix.search_with_time(&q, sort, 0, 100, false, ctx).unwrap();
            r.entries.iter().map(|&e| String::from_utf8(ix.name(e).to_vec()).unwrap()).collect()
        };

        // Size filters (folders never match size:)
        assert_eq!(run("size:>1mb", Sort::SizeDesc), ["huge.iso", "medium.bin"]);
        assert_eq!(run("size:0..1kb", Sort::SizeAsc), ["tiny.txt"]);
        assert_eq!(run("!size:>1mb", Sort::NameAsc), ["Docs", "tiny.txt"]);

        // Date filters: named, relative age, absolute, range
        assert_eq!(run("dm:today", Sort::NameAsc), ["Docs", "tiny.txt"]);
        assert_eq!(run("dm:<7d", Sort::ModifiedDesc), ["Docs", "tiny.txt", "medium.bin"]);
        assert_eq!(run("dm:>7d", Sort::NameAsc), ["huge.iso"]);
        assert_eq!(run("dc:2026-11..2026-12", Sort::CreatedAsc), ["medium.bin", "tiny.txt"]);
        assert_eq!(run("dm:2025", Sort::NameAsc), ["huge.iso"]);
    }

    #[test]
    fn clamped_sizes_and_dates_match_nothing_past_the_clamp() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(true);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let m = |size, mtime| crate::EntryMeta { size, mtime, ctime: mtime };
        // 3 TiB (stored as 1 TiB - 1) and a date in 2200 (stored as 2106-02-07).
        l.push_with_meta(100, 5, &w("vast.img"), 0, m(3 << 40, civil_to_filetime_utc(2200, 1, 1)));
        l.push_with_meta(101, 5, &w("normal.txt"), 0, m(4 << 30, civil_to_filetime_utc(2026, 12, 8)));
        l.finish();
        let run = |text: &str| -> Vec<String> {
            let q = Query::parse(text, QueryOptions::default()).unwrap();
            let r = ix.search(&q, Sort::SizeDesc, 0, 100, false).unwrap();
            r.entries.iter().map(|&e| String::from_utf8(ix.name(e).to_vec()).unwrap()).collect()
        };
        assert_eq!(run("size:>2tb"), Vec::<String>::new());
        assert_eq!(run("size:>500gb"), ["vast.img"]);
        assert_eq!(run("size:>=4gb"), ["vast.img", "normal.txt"], "4 GiB exactly crosses the low/high split");
        assert_eq!(run("dm:2150"), Vec::<String>::new());
        assert_eq!(run("dm:2026"), ["normal.txt"]);
        assert_eq!(ix.size(find(&ix, "vast.img")), Some(crate::cols::SIZE_MAX));
    }

    #[test]
    fn date_created_off_refuses_only_created_queries() {
        let mut ix = Index::new();
        let mut l = ix.load_volume("C:");
        l.enable_metadata(false);
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let t = civil_to_filetime_utc(2026, 12, 8);
        l.push_with_meta(100, 5, &w("a.txt"), 0, crate::EntryMeta { size: 10, mtime: t, ctime: t });
        l.finish();
        assert!(ix.has_metadata() && !ix.has_ctime());
        let q = |t: &str| Query::parse(t, QueryOptions::default()).unwrap();
        let err = ix.search(&q("dc:2026"), Sort::Relevance, 0, 10, false).unwrap_err();
        assert!(err.0.contains("--date-created on"), "{err}");
        let err = ix.search(&q("a"), Sort::CreatedAsc, 0, 10, false).unwrap_err();
        assert!(err.0.contains("--date-created on"), "{err}");
        assert_eq!(ix.search(&q("dm:2026"), Sort::ModifiedDesc, 0, 10, false).unwrap().total, 1);
        assert_eq!(ix.row(find(&ix, "a.txt"), Fields::ALL).created, None);
    }

    #[test]
    fn noise_cache_does_not_panic_after_file_creates() {
        use crate::index::tests::up;
        let mut ix = sample();
        // Populate the noise cache with a relevance search.
        assert!(!names(&ix, "notes", Sort::Relevance).is_empty());
        // Add 70 plain files (no folders, so reset_folder_caches isn't called), crossing a 64-entry word boundary.
        let batch: Vec<_> = (0..70u64).map(|k| up(1000 + k, 106, &format!("extra_notes_{k}.txt"), false, true)).collect();
        ix.apply(0, &batch);
        // Must not panic when checking is_noise on the new tail entries.
        let hits = names(&ix, "extra_notes_69", Sort::Relevance);
        assert_eq!(hits, ["extra_notes_69.txt"]);
    }

    #[test]
    fn fuzzy_catches_transpositions_and_multiword_order() {
        let ix = sample();
        let fuzzy = |text: &str| -> Vec<String> {
            let q = Query::parse(text, QueryOptions { fuzzy: true, ..Default::default() }).unwrap();
            let r = ix.search(&q, Sort::Relevance, 0, 100, false).unwrap();
            r.entries.iter().map(|&e| String::from_utf8(ix.name(e).to_vec()).unwrap()).collect()
        };
        // Adjacent transposition: "ntoepad" -> "notepad.exe"
        let hits = fuzzy("ntoepad");
        assert_eq!(hits.first().map(String::as_str), Some("notepad.exe"));
        // Multi-word fuzzy in reverse order: "md notes" -> "notes.md"
        assert!(fuzzy("md notes").contains(&"notes.md".to_owned()));
    }
}
