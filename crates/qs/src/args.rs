//! Command-line parsing. Hand-written to keep startup and binary size small.

use quicksearch_proto::{Fields, QueryRequest, Sort, limits};

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Help,
    Version,
    Status,
    Query,
    /// `--direct` only: measure how fast file changes reach the index.
    LiveTest,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cli {
    pub mode: Mode,
    pub request: QueryRequest,
    pub json: bool,
    /// Index in-process instead of asking the service (needs admin). For M1 benchmarks.
    pub direct: bool,
    /// `--direct` only: drives to read (default: every fixed drive).
    pub drives: Vec<String>,
    /// `--direct` only: print load time and memory to stderr.
    pub stats: bool,
    /// `--direct` only: run each query in this file in-process and print timings.
    pub bench: Option<String>,
    pub runs: u32,
    /// `--direct` only: start from this snapshot file if it's usable, and save it after.
    pub snapshot: Option<String>,
    /// Don't put frecent files (opened from the window) first.
    pub no_pin: bool,
}

pub const USAGE: &str = "\
qs: search file names with Quick Search

Usage: qs [options] <query...>
       qs --status

Query syntax: words AND together, \"quoted phrase\", !exclude, *.wild?cards,
folder\\path, ext:pdf;docx, file:, folder:, size:>10mb, dm:today, regex:...
Relative ages (dm:<7d, dc:>3m): d = days, w = weeks, m = 30 days, y = 365 days.

Options:
  -n, --max <N>       Show at most N results (default 100, max 1000000)
      --offset <N>    Skip the first N results
  -s, --sort <KEY>    relevance, name, path, size, dm (modified), dc (created);
                      add -desc for descending, e.g. size-desc
      --count         Print only the number of matches
      --json          One JSON object per line, with size and dates when known
  -c, --match-case    Case-sensitive
  -p, --match-path    Match every word against the full path
  -r, --regex         Treat the whole query as one regular expression
  -f, --fuzzy         When few names match, also list names with the letters in order (like fzf)
      --no-pin        Don't put files you opened from the Quick Search window first
      --status        Show service and drive status
      --stats         Print timing to stderr (with --direct, also load time and memory)

Testing without the service (admin terminal):
      --direct        Read the drives in-process, then search
      --drive <X:>    Only this drive (repeatable; default: every fixed drive)
      --bench <FILE>  Time each query in FILE in-process (one per line, # comments)
      --runs <N>      Timed runs per query for --bench, rounds for --live-test (default 20)
      --snapshot <F>  Start from snapshot file F when its journals can continue, save it after
      --live-test     Create, rename and delete files in %TEMP% and time how fast the index sees it
  -h, --help          Show this help
  -V, --version       Show the version

Exit codes: 0 ok, 2 bad arguments, 3 Quick Search not available, 4 bad query, 5 output not written.";

fn parse_sort(s: &str) -> Option<Sort> {
    let s = s.to_ascii_lowercase();
    let (key, desc) = match s.strip_suffix("-desc").or_else(|| s.strip_suffix("-descending")) {
        Some(k) => (k.to_owned(), true),
        None => (s.strip_suffix("-asc").or_else(|| s.strip_suffix("-ascending")).unwrap_or(&s).to_owned(), false),
    };
    Some(match (key.as_str(), desc) {
        ("relevance" | "rank", false) => Sort::Relevance,
        ("name", false) => Sort::NameAsc,
        ("name", true) => Sort::NameDesc,
        ("path", false) => Sort::PathAsc,
        ("path", true) => Sort::PathDesc,
        ("size", false) => Sort::SizeAsc,
        ("size", true) => Sort::SizeDesc,
        ("dm" | "modified" | "date-modified", false) => Sort::ModifiedAsc,
        ("dm" | "modified" | "date-modified", true) => Sort::ModifiedDesc,
        ("dc" | "created" | "date-created", false) => Sort::CreatedAsc,
        ("dc" | "created" | "date-created", true) => Sort::CreatedDesc,
        _ => return None,
    })
}

fn parse_num(flag: &str, v: Option<String>) -> Result<u32, String> {
    let v = v.ok_or_else(|| format!("{flag} needs a number"))?;
    v.parse::<u32>().map_err(|_| format!("{flag}: '{v}' is not a whole number"))
}

/// Parses everything after the program name.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, String> {
    let mut cli = Cli {
        mode: Mode::Query,
        request: QueryRequest::default(),
        json: false,
        direct: false,
        drives: Vec::new(),
        stats: false,
        bench: None,
        runs: 20,
        snapshot: None,
        no_pin: false,
    };
    let mut words: Vec<String> = Vec::new();
    let mut it = args.into_iter();
    let mut only_words = false;
    while let Some(a) = it.next() {
        if only_words || !a.starts_with('-') || a == "-" {
            words.push(a);
            continue;
        }
        match a.as_str() {
            "--" => only_words = true,
            "-h" | "--help" | "-?" => cli.mode = Mode::Help,
            "-V" | "--version" => cli.mode = Mode::Version,
            "--status" => cli.mode = Mode::Status,
            "-n" | "--max" => cli.request.max = parse_num(&a, it.next())?.min(limits::MAX_ROWS),
            "--offset" => cli.request.offset = parse_num(&a, it.next())?,
            "-s" | "--sort" => {
                let v = it.next().ok_or("--sort needs a key")?;
                cli.request.sort = parse_sort(&v).ok_or_else(|| format!("--sort: unknown key '{v}'"))?;
            }
            "--count" => cli.request.options.count_only = true,
            "--json" => cli.json = true,
            "-c" | "--match-case" => cli.request.options.match_case = true,
            "-p" | "--match-path" => cli.request.options.match_path = true,
            "-r" | "--regex" => cli.request.options.regex = true,
            "-f" | "--fuzzy" => cli.request.options.fuzzy = true,
            "--no-pin" => cli.no_pin = true,
            "--direct" => cli.direct = true,
            "--stats" => cli.stats = true,
            "--drive" => {
                let d = it.next().ok_or("--drive needs a drive letter, like C:")?;
                let d = d.trim_end_matches(['\\', ':']).to_ascii_uppercase();
                if d.len() != 1 || !d.as_bytes()[0].is_ascii_alphabetic() {
                    return Err(format!("--drive: '{d}' is not a drive letter"));
                }
                cli.drives.push(format!("{d}:"));
            }
            "--bench" => cli.bench = Some(it.next().ok_or("--bench needs a query file")?),
            "--runs" => cli.runs = parse_num(&a, it.next())?.max(1),
            "--snapshot" => cli.snapshot = Some(it.next().ok_or("--snapshot needs a file")?),
            "--live-test" => cli.mode = Mode::LiveTest,
            // A leading '!' word like "!draft" never starts with '-', so anything else here
            // is a typo'd option.
            _ => {
                return Err(format!("unknown option '{a}' (qs --help lists them; use -- before a word starting with '-')"));
            }
        }
    }

    // Re-quote words that had spaces, so `qs "annual report"` stays one phrase. Not with --regex:
    // there the whole text is the pattern, and quotes would be matched literally.
    let regex = cli.request.options.regex;
    let mut text = String::new();
    for w in &words {
        if !text.is_empty() {
            text.push(' ');
        }
        if !regex && w.chars().any(char::is_whitespace) && !w.contains('"') {
            text.push('"');
            text.push_str(w);
            text.push('"');
        } else {
            text.push_str(w);
        }
    }
    if text.len() > limits::MAX_QUERY_BYTES {
        return Err(format!("query is {} bytes; the limit is {}", text.len(), limits::MAX_QUERY_BYTES));
    }
    cli.request.text = text;
    if cli.json {
        cli.request.fields = Fields::ALL;
    }
    if cli.mode == Mode::Query && cli.request.text.is_empty() && !cli.request.options.count_only && cli.bench.is_none() {
        cli.mode = Mode::Help;
    }
    Ok(cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Cli, String> {
        parse(s.iter().map(|s| s.to_string()))
    }

    #[test]
    fn words_join_and_phrases_stay_quoted() {
        let c = p(&["report", "annual report", "ext:pdf", "!draft"]).unwrap();
        assert_eq!(c.mode, Mode::Query);
        assert_eq!(c.request.text, "report \"annual report\" ext:pdf !draft");
        // --regex keeps the pattern as typed, wherever the flag appears.
        assert_eq!(p(&["foo bar", "-r"]).unwrap().request.text, "foo bar");
    }

    #[test]
    fn options() {
        let c = p(&["-n", "5", "--sort", "size-desc", "--count", "-c", "-p", "-r", "--json", "--direct", "x"]).unwrap();
        assert_eq!(c.request.max, 5);
        assert_eq!(c.request.sort, Sort::SizeDesc);
        assert!(c.request.options.count_only && c.request.options.match_case);
        assert!(c.request.options.match_path && c.request.options.regex);
        assert!(c.json && c.direct);
        assert_eq!(c.request.fields, Fields::ALL);
        assert_eq!(p(&["--sort", "dm", "x"]).unwrap().request.sort, Sort::ModifiedAsc);
        assert_eq!(p(&["--max", "99999999", "x"]).unwrap().request.max, limits::MAX_ROWS);
    }

    #[test]
    fn modes_and_errors() {
        assert_eq!(p(&[]).unwrap().mode, Mode::Help);
        assert_eq!(p(&["--status"]).unwrap().mode, Mode::Status);
        assert_eq!(p(&["-V"]).unwrap().mode, Mode::Version);
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["-n"]).is_err());
        assert!(p(&["-n", "ten"]).is_err());
        assert!(p(&["--sort", "colour"]).is_err());
        assert_eq!(p(&["--", "-weird"]).unwrap().request.text, "-weird");
        let c = p(&["--direct", "--drive", "c", "--drive", "D:\\", "--bench", "q.txt", "--runs", "5"]).unwrap();
        assert_eq!(c.drives, ["C:", "D:"]);
        assert_eq!((c.bench.as_deref(), c.runs, c.mode), (Some("q.txt"), 5, Mode::Query));
        assert!(p(&["--drive", "CD"]).is_err());
        let c = p(&["--direct", "--live-test", "--snapshot", "x.qfi"]).unwrap();
        assert_eq!((c.mode, c.snapshot.as_deref()), (Mode::LiveTest, Some("x.qfi")));
        assert!(p(&[&"a".repeat(limits::MAX_QUERY_BYTES + 1)]).is_err());
    }
}
