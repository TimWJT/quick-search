//! Rules for when a result row may be acted on, and what a file operation really did. Kept
//! free of windows and shell calls so the timing rules can be tested on their own.

/// Whether the rows on screen belong to the search in the box. While a newer search is due
/// or loading, the rows are from an older one and nothing may open, move or delete them.
pub fn rows_current(generation: u64, loaded_generation: u64, search_due: bool) -> bool {
    !search_due && loaded_generation == generation
}

/// Enter pressed before a search's results came in: open (or show in its folder) its top
/// result once they do. Tied to that one search, so a later search can't trigger it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingOpen {
    pub generation: u64,
    pub in_folder: bool,
}

/// What to do when a first page arrives: run the queued Enter only if it was for this very
/// search, the window is still showing and there is a row to open.
pub fn take_pending(pending: &mut Option<PendingOpen>, batch_generation: u64, visible: bool, rows: usize) -> Option<bool> {
    let p = pending.take()?;
    (p.generation == batch_generation && visible && rows > 0).then_some(p.in_folder)
}

/// What a copy, move, duplicate or recycle actually did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpReport {
    /// Items asked for.
    pub requested: usize,
    /// Items known to be done.
    pub done: usize,
    /// The user cancelled Windows' dialog (or Windows skipped some items).
    pub cancelled: bool,
    /// `done` is checked, not assumed (false: some items may or may not have been done).
    pub known: bool,
}

impl OpReport {
    pub fn all_done(&self) -> bool {
        self.known && !self.cancelled && self.done == self.requested
    }

    /// The status line for it, e.g. "Moved 2 of 3 items into Docs (1 skipped)".
    /// `verb` is past tense ("Moved"), `tail` follows the count (" into Docs", " to the Recycle Bin").
    pub fn message(&self, verb: &str, tail: &str) -> String {
        let n = self.requested;
        if self.all_done() {
            return format!("{verb} {}{tail}", plural(n));
        }
        if !self.known {
            // Never a count here: it could be anything from none to all of them.
            return format!("Couldn't confirm what was {}: check the folder", verb.to_lowercase());
        }
        if self.done == 0 {
            return if self.cancelled { "Cancelled: nothing changed".to_owned() } else { format!("Nothing {}", verb.to_lowercase()) };
        }
        let skipped = n - self.done.min(n);
        let why = if self.cancelled { "cancelled" } else { "skipped" };
        format!("{verb} {} of {}{tail} ({skipped} {why})", self.done, plural(n))
    }
}

/// For a copy or duplicate, which leaves its sources in place: `queued` items Windows accepted,
/// `performed` the operation ran without an error, `aborted` Windows says some were cancelled or
/// skipped. It can only be counted when nothing went wrong.
pub fn copy_report(requested: usize, queued: usize, performed: bool, aborted: bool) -> OpReport {
    if queued == 0 {
        OpReport { requested, done: 0, cancelled: aborted, known: true }
    } else if performed && !aborted {
        OpReport { requested, done: queued, cancelled: false, known: true }
    } else {
        OpReport { requested, done: 0, cancelled: aborted, known: false }
    }
}

/// One source of a move or recycle. `before` / `after`: whether it was there before the
/// operation and after it (`None`: couldn't tell, e.g. access denied).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removal {
    pub queued: bool,
    pub before: Option<bool>,
    pub after: Option<bool>,
}

/// For a move or recycle: an item is done only if Windows accepted it, it was there before and
/// is gone after. An item that was missing all along or never accepted is not done. One that
/// can't be checked makes the whole count unknown.
///
/// `performed`: the operation ran without an error. `aborted`: Windows says some items were
/// cancelled or skipped (`None`: couldn't ask). If it failed for any reason other than a cancel,
/// or couldn't say, a source that's gone may have gone some other way: the count is unknown.
pub fn removal_report(items: &[Removal], performed: bool, aborted: Option<bool>) -> OpReport {
    let requested = items.len();
    let cancelled = aborted == Some(true);
    let trusted = aborted.is_some() && (performed || cancelled);
    let mut done = 0;
    for r in items.iter().filter(|r| r.queued) {
        if !trusted {
            return OpReport { requested, done: 0, cancelled, known: false };
        }
        match (r.before, r.after) {
            (Some(true), Some(false)) => done += 1,
            (Some(false), _) | (Some(true), Some(true)) => {}
            _ => return OpReport { requested, done: 0, cancelled, known: false },
        }
    }
    OpReport { requested, done, cancelled, known: true }
}

/// The path pieces a "Never show results from" folder hides: `node_modules` hides anything
/// under a folder of that name (`\node_modules\`), `C:\Temp` hides that one folder.
pub fn exclude_needles(excludes: &[String]) -> Vec<String> {
    excludes
        .iter()
        .filter_map(|f| {
            // `C:/Temp` is `C:\Temp`, as in a search.
            let f = f.replace('/', "\\");
            let f = f.trim().trim_matches('\\').replace('"', "");
            if f.is_empty() {
                return None;
            }
            let lead = if f.contains(':') { "" } else { "\\" };
            Some(format!("{lead}{f}\\"))
        })
        .collect()
}

/// Whether `path` is inside one of the folders `needles` hide (as `exclude_needles` gives them).
pub fn is_excluded(path: &str, needles: &[String]) -> bool {
    let path = path.to_lowercase();
    needles.iter().any(|n| path.contains(&n.to_lowercase()))
}

/// The search box text, with an unfinished `"phrase` closed, so the filters added after it
/// (hidden files, excluded folders, type) stay filters instead of becoming part of the phrase.
pub fn close_quote(text: &str) -> String {
    if text.matches('"').count() % 2 == 1 { format!("{text}\"") } else { text.to_owned() }
}

/// Whether the typed text has its own `hidden:` or `!hidden:`, which then wins over the
/// "Show hidden files" setting.
pub fn mentions_hidden(text: &str) -> bool {
    let mut quoted = false;
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
            cur.push(c);
        } else if c.is_whitespace() && !quoted {
            tokens.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    tokens.push(cur);
    tokens.iter().any(|t| t.trim_start_matches(['!', '-']).eq_ignore_ascii_case("hidden:"))
}

fn plural(n: usize) -> String {
    if n == 1 { "1 item".to_owned() } else { format!("{n} items") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_from_an_older_search_are_not_current() {
        assert!(rows_current(4, 4, false));
        assert!(!rows_current(5, 4, false), "a newer search is loading");
        assert!(!rows_current(4, 4, true), "typed text not searched yet");
    }

    #[test]
    fn pending_open_runs_only_for_its_own_search_while_shown() {
        let mut p = Some(PendingOpen { generation: 7, in_folder: true });
        assert_eq!(take_pending(&mut p, 7, true, 3), Some(true));
        assert!(p.is_none());

        let mut p = Some(PendingOpen { generation: 7, in_folder: false });
        assert_eq!(take_pending(&mut p, 8, true, 3), None, "a replacement search");
        let mut p = Some(PendingOpen { generation: 7, in_folder: false });
        assert_eq!(take_pending(&mut p, 7, false, 3), None, "window hidden meanwhile");
        let mut p = Some(PendingOpen { generation: 7, in_folder: false });
        assert_eq!(take_pending(&mut p, 7, true, 0), None, "no results");
        assert_eq!(take_pending(&mut None, 7, true, 3), None);
    }

    const GONE: Removal = Removal { queued: true, before: Some(true), after: Some(false) };
    const MISSING: Removal = Removal { queued: false, before: Some(false), after: Some(false) };

    #[test]
    fn a_move_with_a_missing_item_reports_the_true_count() {
        // Two cut files, one already gone before the paste: Windows accepts one and moves it.
        // The missing one is absent afterwards too, but it was never moved.
        let r = removal_report(&[MISSING, GONE], true, Some(false));
        assert!(!r.all_done());
        assert_eq!(r.message("Moved", " into Docs"), "Moved 1 of 2 items into Docs (1 skipped)");
        // Even if Windows had accepted it.
        let r = removal_report(&[Removal { queued: true, ..MISSING }, GONE], true, Some(false));
        assert_eq!(r.done, 1);
    }

    #[test]
    fn an_item_that_cant_be_checked_makes_the_count_unknown() {
        let denied = Removal { queued: true, before: Some(true), after: None };
        let r = removal_report(&[GONE, denied], true, Some(false));
        assert!(!r.known && !r.all_done());
        assert_eq!(r.message("Moved", " into Docs"), "Couldn't confirm what was moved: check the folder");
        let r = removal_report(&[Removal { queued: true, before: None, after: Some(false) }], true, Some(false));
        assert!(!r.known);
        // Not accepted by Windows: left out of the count, so it doesn't matter that it can't be read.
        assert!(removal_report(&[GONE, Removal { queued: false, before: None, after: None }], true, Some(false)).known);
    }

    #[test]
    fn excluded_folders_match_like_the_search_clause() {
        let n = exclude_needles(&["node_modules".into(), "C:\\Temp\\".into(), "  ".into()]);
        assert_eq!(n, vec!["\\node_modules\\".to_owned(), "C:\\Temp\\".to_owned()]);
        assert!(is_excluded("D:\\code\\app\\Node_Modules\\x.js", &n));
        assert!(is_excluded("c:\\temp\\a.txt", &n));
        assert!(!is_excluded("D:\\code\\node_modules_backup.txt", &n));
        assert!(!is_excluded("D:\\Temp\\a.txt", &n));
        let n = exclude_needles(&["C:/Temp".into(), "a/b/".into()]);
        assert!(is_excluded("C:\\Temp\\test.txt", &n));
        assert!(is_excluded("D:\\x\\a\\b\\c.txt", &n));
    }

    #[test]
    fn an_unfinished_quote_is_closed() {
        assert_eq!(close_quote("\"alpha"), "\"alpha\"");
        assert_eq!(close_quote("\"alpha\""), "\"alpha\"");
        assert_eq!(close_quote("alpha"), "alpha");
        assert_eq!(close_quote("\"a b\" \"c"), "\"a b\" \"c\"");
    }

    #[test]
    fn typed_hidden_is_found() {
        assert!(mentions_hidden("notes hidden:"));
        assert!(mentions_hidden("!HIDDEN: notes"));
        assert!(!mentions_hidden("hidden notes"));
        assert!(!mentions_hidden("\"x hidden:\""));
    }

    #[test]
    fn a_failed_operation_is_unconfirmed() {
        // Windows reports an error (not a cancel) and a source is gone: maybe moved, maybe
        // removed by something else. Nothing is claimed and the clipboard is kept.
        let r = removal_report(&[GONE], false, Some(false));
        assert!(!r.known && !r.all_done());
        assert_eq!(r.message("Moved", " into Docs"), "Couldn't confirm what was moved: check the folder");
        // It ran, but asking whether anything was skipped failed.
        assert!(!removal_report(&[GONE], true, None).known);
        // Nothing queued: nothing happened, whatever Windows says.
        assert!(removal_report(&[MISSING], false, None).known);
    }

    #[test]
    fn a_full_move_is_done() {
        let r = removal_report(&[GONE, GONE, GONE], true, Some(false));
        assert!(r.all_done());
        assert_eq!(r.message("Moved", " into Docs"), "Moved 3 items into Docs");
    }

    #[test]
    fn cancelling_after_the_first_item_says_so() {
        let stayed = Removal { queued: true, before: Some(true), after: Some(true) };
        let r = removal_report(&[GONE, stayed, stayed], false, Some(true));
        assert_eq!(r.message("Moved", " to the Recycle Bin"), "Moved 1 of 3 items to the Recycle Bin (2 cancelled)");
        let r = removal_report(&[stayed, stayed, stayed], false, Some(true));
        assert_eq!(r.message("Moved", ""), "Cancelled: nothing changed");
    }

    #[test]
    fn a_copy_is_counted_only_when_nothing_went_wrong() {
        assert!(copy_report(2, 2, true, false).all_done());
        let r = copy_report(2, 1, true, false);
        assert_eq!(r.message("Pasted", " into Docs"), "Pasted 1 of 2 items into Docs (1 skipped)");
        let r = copy_report(2, 2, false, true);
        assert!(!r.known);
        assert_eq!(r.message("Pasted", " into Docs"), "Couldn't confirm what was pasted: check the folder");
        assert_eq!(copy_report(2, 0, false, false).message("Duplicated", ""), "Nothing duplicated");
    }
}
