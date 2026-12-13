//! Parses query text (syntax: `crates/quicksearch-proto/QUERY-SYNTAX.md`) into matchers.

use std::fmt;

use quicksearch_proto::{QueryOptions, limits};
use regex_automata::Input;
use regex_automata::meta::{self, Regex};
use regex_automata::util::syntax;

/// One regex cache per regex term, per search thread. Sharing one `Regex` across threads
/// without them makes the threads fight over its internal cache pool.
pub(crate) type Caches = Vec<meta::Cache>;

/// A query the service can't run: bad syntax, a bad regex, or a filter on data not indexed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError(pub String);

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for QueryError {}

fn err<T>(msg: impl Into<String>) -> Result<T, QueryError> {
    Err(QueryError(msg.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Any,
    Files,
    Folders,
}

/// A parsed query, ready to match.
#[derive(Debug)]
pub struct Query {
    /// Name terms first, then path terms (building a path costs more).
    pub(crate) terms: Vec<Term>,
    /// Lowercased extensions; `None` = any, empty = nothing can match (two filters that
    /// can't both hold, like `ext:pdf ext:jpg` or `file: folder:`).
    pub(crate) ext_in: Option<Vec<Vec<u8>>>,
    pub(crate) ext_out: Vec<Vec<u8>>,
    pub(crate) kind: Kind,
    /// `hidden:` → only hidden or system entries; `!hidden:` → none of them; `None` = both.
    pub(crate) hidden: Option<bool>,
    /// ASCII-lowercased first plain word, for relevance ranking.
    pub(crate) rank: Option<Vec<u8>>,
    /// `size:`, `dm:`, `dc:`. Parsed now, evaluated once M4 fills the columns.
    pub(crate) meta: Vec<MetaFilter>,
    /// Number of regex terms (each has a cache slot).
    pub(crate) regexes: usize,
    /// With `QueryOptions::fuzzy`: the plain name words, lowercased and joined with spaces.
    /// Few exact matches → names that contain these letters in order are added (like fzf).
    pub(crate) fuzzy: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Term {
    pub(crate) m: Matcher,
    pub(crate) negate: bool,
    /// Match the full path instead of the name.
    pub(crate) path: bool,
    /// A positive plain name word (no wildcards): the part fuzzy matching replaces.
    pub(crate) word: bool,
}

#[derive(Debug)]
pub(crate) enum Matcher {
    /// Lowercase ASCII needle, ASCII case-insensitive.
    AsciiCi(Vec<u8>),
    /// Exact bytes (match case).
    Exact(Vec<u8>),
    /// Lowercased non-ASCII needle: full Unicode lowercase compare (slower).
    UnicodeCi(String),
    /// ASCII `*`/`?` pattern over the whole name or path. `must` is its longest literal run
    /// (lowercased unless `case`), checked first: most names fail that cheap test.
    Glob { pat: Vec<u8>, case: bool, must: Vec<u8> },
    /// `slot` indexes this term's cache in [`Caches`].
    Regex { re: Regex, slot: usize },
}

impl Matcher {
    #[inline]
    pub(crate) fn is_match(&self, hay: &[u8], caches: &mut Caches) -> bool {
        match self {
            Matcher::AsciiCi(n) => contains_ascii_ci(hay, n),
            Matcher::Exact(n) => memchr::memmem::find(hay, n).is_some(),
            Matcher::UnicodeCi(n) => quicksearch_proto::wtf8::to_string_lossy(hay).to_lowercase().contains(n.as_str()),
            Matcher::Glob { pat, case, must } => {
                let pre = if *case { memchr::memmem::find(hay, must).is_some() } else { contains_ascii_ci(hay, must) };
                pre && glob(pat, hay, *case)
            }
            Matcher::Regex { re, slot } => re.search_with(&mut caches[*slot], &Input::new(hay).earliest(true)).is_some(),
        }
    }
}

/// The longest run of non-wildcard bytes in an ASCII glob.
fn longest_literal(pat: &[u8], case: bool) -> Vec<u8> {
    let run = pat.split(|&c| c == b'*' || c == b'?').max_by_key(|r| r.len()).unwrap_or(&[]);
    if case { run.to_vec() } else { run.to_ascii_lowercase() }
}

/// Substring search, ASCII case-insensitive. `needle` must already be lowercase ASCII. Exact for
/// ASCII needles: non-ASCII name bytes are all >= 0x80 and can't equal an ASCII byte.
#[inline]
pub(crate) fn contains_ascii_ci(hay: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if hay.len() < needle.len() {
        return false;
    }
    if rest.is_empty() && hay.len() < 64 {
        // One byte in a short name: a plain loop beats setting up memchr2.
        return if first.is_ascii_lowercase() { hay.iter().any(|&c| c | 0x20 == first) } else { hay.contains(&first) };
    }
    let last_start = hay.len() - needle.len();
    let upper = first.to_ascii_uppercase();
    let mut from = 0;
    while from <= last_start {
        let Some(i) = memchr::memchr2(first, upper, &hay[from..=last_start]) else {
            return false;
        };
        let at = from + i;
        if hay[at + 1..at + needle.len()].eq_ignore_ascii_case(rest) {
            return true;
        }
        from = at + 1;
    }
    false
}

#[inline]
fn utf8_len(b: u8) -> usize {
    match b {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// Whole-string wildcard match. `pat` is ASCII; `?` matches one character (not one byte).
pub(crate) fn glob(pat: &[u8], s: &[u8], case: bool) -> bool {
    let eq = |a: u8, b: u8| {
        if case { a == b } else { a.eq_ignore_ascii_case(&b) }
    };
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < pat.len() {
            match pat[pi] {
                b'*' => {
                    star = Some((pi, si));
                    pi += 1;
                    continue;
                }
                b'?' => {
                    pi += 1;
                    si = (si + utf8_len(s[si])).min(s.len());
                    continue;
                }
                c if eq(c, s[si]) => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((sp, ss)) => {
                let next = (ss + utf8_len(s[ss])).min(s.len());
                star = Some((sp, next));
                pi = sp + 1;
                si = next;
            }
            None => return false,
        }
    }
    pat[pi..].iter().all(|&c| c == b'*')
}

// ---- size: / dm: / dc: ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetaKind {
    Size,
    Modified,
    Created,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MetaFilter {
    pub(crate) kind: MetaKind,
    pub(crate) negate: bool,
    pub(crate) spec: MetaSpec,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MetaSpec {
    /// Inclusive byte range.
    Size {
        lo: Option<u64>,
        hi: Option<u64>,
    },
    Date {
        op: Op,
        a: DatePoint,
        b: Option<DatePoint>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
    Range,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DatePoint {
    /// A day, month or year (local time); a partial date covers the whole period.
    Abs { y: u16, m: Option<u8>, d: Option<u8> },
    /// An age: `n` days, weeks, months or years.
    Age { n: u32, unit: u8 },
    /// today, yesterday, thisweek, lastweek, thismonth, lastmonth, thisyear, lastyear.
    Named(&'static str),
}

fn split_op(v: &str) -> (Op, &str) {
    for (p, op) in [(">=", Op::Ge), ("<=", Op::Le), (">", Op::Gt), ("<", Op::Lt), ("=", Op::Eq)] {
        if let Some(rest) = v.strip_prefix(p) {
            return (op, rest);
        }
    }
    (Op::Eq, v)
}

fn parse_bytes(v: &str) -> Result<u64, QueryError> {
    let v = v.trim().to_ascii_lowercase();
    let split = v.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    let mult: u64 = match unit {
        "" | "b" => 1,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        "t" | "tb" => 1 << 40,
        _ => {
            return err(format!("size: unknown unit '{unit}' (use b, kb, mb, gb or tb)"));
        }
    };
    let n: f64 = num.parse().map_err(|_| QueryError(format!("size: '{v}' is not a size")))?;
    Ok((n * mult as f64).round() as u64)
}

fn parse_size(v: &str) -> Result<MetaSpec, QueryError> {
    if let Some((a, b)) = v.split_once("..") {
        let (lo, hi) = (parse_bytes(a)?, parse_bytes(b)?);
        if lo > hi {
            return err(format!("size: range {v} is backwards"));
        }
        return Ok(MetaSpec::Size { lo: Some(lo), hi: Some(hi) });
    }
    let (op, rest) = split_op(v);
    let n = parse_bytes(rest)?;
    Ok(match op {
        Op::Eq | Op::Range => MetaSpec::Size { lo: Some(n), hi: Some(n) },
        Op::Gt => MetaSpec::Size { lo: Some(n.saturating_add(1)), hi: None },
        Op::Ge => MetaSpec::Size { lo: Some(n), hi: None },
        Op::Lt => MetaSpec::Size {
            lo: None,
            hi: if n == 0 {
                return err("size:<0 matches nothing");
            } else {
                Some(n - 1)
            },
        },
        Op::Le => MetaSpec::Size { lo: None, hi: Some(n) },
    })
}

const NAMED_DATES: [&str; 8] = ["today", "yesterday", "thisweek", "lastweek", "thismonth", "lastmonth", "thisyear", "lastyear"];

fn parse_point(v: &str, filter: &str) -> Result<DatePoint, QueryError> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(&n) = NAMED_DATES.iter().find(|&&n| n == v) {
        return Ok(DatePoint::Named(n));
    }
    if let Some(unit @ (b'd' | b'w' | b'm' | b'y')) = v.bytes().last()
        && v.len() > 1
        && v[..v.len() - 1].bytes().all(|c| c.is_ascii_digit())
    {
        let n = v[..v.len() - 1].parse().map_err(|_| QueryError(format!("{filter}: '{v}' is too large")))?;
        return Ok(DatePoint::Age { n, unit });
    }
    let parts: Vec<&str> = v.split('-').collect();
    let num = |s: &str, lo: u32, hi: u32, what: &str| -> Result<u32, QueryError> {
        match s.parse::<u32>() {
            Ok(n) if (lo..=hi).contains(&n) && !s.is_empty() => Ok(n),
            _ => err(format!("{filter}: '{s}' is not a valid {what} in '{v}'")),
        }
    };
    if parts.is_empty() || parts.len() > 3 || parts[0].len() != 4 {
        return err(format!("{filter}: '{v}' isn't a date. Use YYYY, YYYY-MM, YYYY-MM-DD, an age like 7d, or today, yesterday, thisweek…"));
    }
    let y = num(parts[0], 1601, 9999, "year")? as u16;
    let m = parts.get(1).map(|s| num(s, 1, 12, "month")).transpose()?.map(|x| x as u8);
    let d = match (m, parts.get(2)) {
        (Some(month), Some(s)) => {
            let max_d = days_in_month(y, month);
            Some(num(s, 1, max_d as u32, "day")? as u8)
        }
        _ => None,
    };
    Ok(DatePoint::Abs { y, m, d })
}

fn days_in_month(y: u16, m: u8) -> u8 {
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 31,
    }
}

fn parse_date(v: &str, filter: &str) -> Result<MetaSpec, QueryError> {
    if let Some((a, b)) = v.split_once("..") {
        return Ok(MetaSpec::Date { op: Op::Range, a: parse_point(a, filter)?, b: Some(parse_point(b, filter)?) });
    }
    let (op, rest) = split_op(v);
    Ok(MetaSpec::Date { op, a: parse_point(rest, filter)?, b: None })
}

// ---- Parsing -------------------------------------------------------------------------------

/// Splits on whitespace; `"..."` keeps spaces inside one token.
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn build_regex(pattern: &str, case: bool, slot: &mut usize) -> Result<Matcher, QueryError> {
    let re = Regex::builder()
        // utf8(false): names are WTF-8, so a regex must be able to run over non-UTF-8 bytes.
        .syntax(syntax::Config::new().case_insensitive(!case).utf8(false))
        .configure(
            meta::Config::new()
                .nfa_size_limit(Some(limits::REGEX_SIZE_LIMIT))
                .hybrid_cache_capacity(limits::REGEX_SIZE_LIMIT)
                .utf8_empty(false),
        )
        .build(pattern)
        .map_err(|e| QueryError(format!("bad regex: {e}")))?;
    let m = Matcher::Regex { re, slot: *slot };
    *slot += 1;
    Ok(m)
}

fn word_matcher(word: &str, case: bool, slot: &mut usize) -> Result<Matcher, QueryError> {
    if word.contains(['*', '?']) {
        if word.is_ascii() {
            let pat = word.as_bytes().to_vec();
            return Ok(Matcher::Glob { must: longest_literal(&pat, case), pat, case });
        }
        let mut rx = String::from("(?s)^");
        for c in word.chars() {
            match c {
                '*' => rx.push_str(".*"),
                '?' => rx.push('.'),
                c => rx.push_str(&regex_syntax::escape(&c.to_string())),
            }
        }
        rx.push('$');
        return build_regex(&rx, case, slot);
    }
    if case {
        return Ok(Matcher::Exact(word.as_bytes().to_vec()));
    }
    let lower = word.to_lowercase();
    Ok(if lower.is_ascii() { Matcher::AsciiCi(lower.into_bytes()) } else { Matcher::UnicodeCi(lower) })
}

fn ext_list(v: &str) -> Vec<Vec<u8>> {
    v.split([';', ',', '|']).map(|e| e.trim_start_matches(['*', '.']).to_lowercase().into_bytes()).filter(|e| !e.is_empty()).collect()
}

impl Query {
    pub fn parse(text: &str, opts: QueryOptions) -> Result<Query, QueryError> {
        if text.len() > limits::MAX_QUERY_BYTES {
            return err(format!("query is {} bytes; the limit is {}", text.len(), limits::MAX_QUERY_BYTES));
        }
        let mut q = Query {
            terms: Vec::new(),
            ext_in: None,
            ext_out: Vec::new(),
            kind: Kind::Any,
            hidden: None,
            rank: None,
            meta: Vec::new(),
            regexes: 0,
            fuzzy: None,
        };
        let case = opts.match_case;

        if opts.regex {
            if !text.trim().is_empty() {
                let path = opts.match_path || text.contains("\\\\");
                q.terms.push(Term { m: build_regex(text, case, &mut q.regexes)?, negate: false, path, word: false });
            }
            return Ok(q);
        }

        let mut fuzzy_words = String::new();
        for raw in tokenize(text) {
            let (negate, token) = match raw.strip_prefix('!') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, raw.as_str()),
            };

            if let Some((name, value)) = token.split_once(':') {
                match name.to_ascii_lowercase().as_str() {
                    "ext" => {
                        let list = ext_list(value);
                        if list.is_empty() {
                            return err("ext: needs at least one extension, like ext:pdf or ext:jpg;png");
                        }
                        if negate {
                            q.ext_out.extend(list);
                        } else {
                            // Like every other filter, a second `ext:` narrows: `ext:pdf;jpg ext:jpg`
                            // is .jpg only, `ext:pdf ext:jpg` matches nothing. One `ext:` lists
                            // alternatives (`ext:pdf;jpg`).
                            q.ext_in = Some(match q.ext_in.take() {
                                None => list,
                                Some(had) => had.into_iter().filter(|x| list.contains(x)).collect(),
                            });
                        }
                        continue;
                    }
                    k @ ("file" | "files" | "folder" | "folders") => {
                        let files = k.starts_with("file") != negate;
                        let kind = if files { Kind::Files } else { Kind::Folders };
                        if q.kind != Kind::Any && q.kind != kind {
                            // Files only and folders only: nothing is both.
                            q.ext_in = Some(Vec::new());
                        }
                        q.kind = kind;
                        if !value.is_empty() && q.add_word(value, false, case, opts.match_path)? {
                            if !fuzzy_words.is_empty() {
                                fuzzy_words.push(' ');
                            }
                            fuzzy_words.push_str(&value.to_lowercase());
                        }
                        continue;
                    }
                    "hidden" if value.is_empty() => {
                        q.hidden = Some(!negate);
                        continue;
                    }
                    "regex" => {
                        if !value.is_empty() {
                            let path = opts.match_path || value.contains("\\\\");
                            q.terms.push(Term { m: build_regex(value, case, &mut q.regexes)?, negate, path, word: false });
                        }
                        continue;
                    }
                    "size" => {
                        q.meta.push(MetaFilter { kind: MetaKind::Size, negate, spec: parse_size(value)? });
                        continue;
                    }
                    k @ ("dm" | "dc") => {
                        let kind = if k == "dm" { MetaKind::Modified } else { MetaKind::Created };
                        q.meta.push(MetaFilter { kind, negate, spec: parse_date(value, k)? });
                        continue;
                    }
                    _ => {} // not a filter name: a plain word with a colon
                }
            }
            if q.add_word(token, negate, case, opts.match_path)? {
                if !fuzzy_words.is_empty() {
                    fuzzy_words.push(' ');
                }
                fuzzy_words.push_str(&token.to_lowercase());
            }
        }
        // Cheap name terms first, then path terms.
        q.terms.sort_by_key(|t| t.path);
        if opts.fuzzy && q.terms.iter().any(|t| t.word) {
            q.fuzzy = Some(fuzzy_words);
        }
        Ok(q)
    }

    /// Returns true if it added a positive plain name word (see [`Term::word`]).
    fn add_word(&mut self, token: &str, negate: bool, case: bool, match_path: bool) -> Result<bool, QueryError> {
        let word = token.replace('/', "\\");
        if word.is_empty() || word.chars().all(|c| c == '*') {
            return Ok(false); // "*" alone matches everything
        }
        let path = match_path || word.contains('\\');
        let m = word_matcher(&word, case, &mut self.regexes)?;
        if !negate && !path && self.rank.is_none() && !word.contains(['*', '?']) {
            self.rank = Some(word.to_ascii_lowercase().into_bytes());
        }
        let plain = !negate && !path && !word.contains(['*', '?']);
        self.terms.push(Term { m, negate, path, word: plain });
        Ok(plain)
    }

    /// Fresh regex caches for one search thread.
    pub(crate) fn caches(&self) -> Caches {
        let mut out: Vec<Option<meta::Cache>> = (0..self.regexes).map(|_| None).collect();
        for t in &self.terms {
            if let Matcher::Regex { re, slot } = &t.m {
                out[*slot] = Some(re.create_cache());
            }
        }
        out.into_iter().map(|c| c.expect("every regex slot has a term")).collect()
    }

    /// True if the query uses `size:`, `dm:` or `dc:`.
    pub fn uses_metadata(&self) -> bool {
        !self.meta.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Query {
        Query::parse(s, QueryOptions::default()).unwrap()
    }

    #[test]
    fn hidden_filter() {
        assert_eq!(p("notes").hidden, None);
        assert_eq!(p("notes hidden:").hidden, Some(true));
        assert_eq!(p("notes !hidden:").hidden, Some(false));
        assert_eq!(p("!hidden:").terms.len(), 0);
    }

    #[test]
    fn substring_ci() {
        assert!(contains_ascii_ci(b"Kernel32.DLL", b"32.dll"));
        assert!(contains_ascii_ci(b"abc", b""));
        assert!(!contains_ascii_ci(b"ab", b"abc"));
        assert!(contains_ascii_ci(b"aaab", b"aab"));
        assert!(!contains_ascii_ci("Ünïcødé".as_bytes(), b"u"));
    }

    #[test]
    fn globs() {
        assert!(glob(b"*.pdf", b"Report.PDF", false));
        assert!(!glob(b"*.pdf", b"Report.PDF", true));
        assert!(glob(b"report?.txt", b"report1.txt", false));
        assert!(glob(b"?.txt", "é.txt".as_bytes(), false));
        assert!(!glob(b"report?.txt", b"report.txt", false));
        assert!(glob(b"win*32*.dll", b"WinSCard32x.dll", false));
        assert!(glob(b"a*b*c", b"aXbYbZc", false));
        assert!(!glob(b"a*b*c", b"aXbYbZ", false));
        assert!(glob(b"**", b"", false));
    }

    #[test]
    fn a_second_filter_narrows() {
        assert_eq!(p("ext:pdf;jpg ext:jpg;png").ext_in, Some(vec![b"jpg".to_vec()]));
        assert_eq!(p("alpha ext:pdf ext:jpg").ext_in, Some(vec![]));
        assert_eq!(p("ext:pdf ext:pdf").ext_in, Some(vec![b"pdf".to_vec()]));
        assert_eq!(p("folder: file:").ext_in, Some(vec![]));
    }

    #[test]
    fn parses_words_and_filters() {
        let q = p("report \"annual report\" ext:pdf;.docx !ext:tmp file: !draft windows/system32 todo:");
        assert_eq!(q.ext_in, Some(vec![b"pdf".to_vec(), b"docx".to_vec()]));
        assert_eq!(q.ext_out, vec![b"tmp".to_vec()]);
        assert_eq!(q.kind, Kind::Files);
        assert_eq!(q.rank.as_deref(), Some(&b"report"[..]));
        // report, "annual report", !draft, todo: (plain word), windows\system32 (path, last)
        assert_eq!(q.terms.len(), 5);
        assert!(q.terms[4].path && !q.terms[0].path);
        assert!(q.terms.iter().any(|t| t.negate));
        assert_eq!(p("!folder:").kind, Kind::Files);
        assert_eq!(p("!file:").kind, Kind::Folders);
        assert_eq!(p("folder: !file:").ext_in, None, "both mean folders");
        assert_eq!(p("*").terms.len(), 0);
        assert_eq!(p("file:config").terms.len(), 1);
    }

    #[test]
    fn parses_metadata_filters() {
        let q = p("size:>1mb size:1k..2k dm:today dm:<7d dc:2026-01..2026-03 !size:0");
        assert_eq!(q.meta.len(), 6);
        assert_eq!(q.meta[0].spec, MetaSpec::Size { lo: Some((1 << 20) + 1), hi: None });
        assert_eq!(q.meta[1].spec, MetaSpec::Size { lo: Some(1024), hi: Some(2048) });
        assert!(q.meta[5].negate);
        for bad in ["ext:", "!ext:;", "size:", "size:5zb", "size:2k..1k", "dm:2026-13", "dm:soon", "dc:26-01-01", "regex:(", "size:<0"] {
            assert!(Query::parse(bad, QueryOptions::default()).is_err(), "{bad} should fail");
        }
    }

    #[test]
    fn regex_option_takes_whole_text() {
        let q = Query::parse("foo bar", QueryOptions { regex: true, ..Default::default() }).unwrap();
        assert_eq!(q.terms.len(), 1);
        assert!(q.terms[0].m.is_match(b"xfoo barx", &mut q.caches()));
        // Regexes run over non-UTF-8 (WTF-8) names. `.` matches only whole characters, so a
        // lone surrogate needs `(?-u:.)`; plain parts of the pattern still match around it.
        let q = Query::parse("regex:^a.*b$", QueryOptions::default()).unwrap();
        assert!(!q.terms[0].m.is_match(b"A\xed\xa0\x80b", &mut q.caches()));
        let q = Query::parse("regex:^a(?-u:.)+b$", QueryOptions::default()).unwrap();
        assert!(q.terms[0].m.is_match(b"A\xed\xa0\x80b", &mut q.caches()));
    }
}
