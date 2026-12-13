# Quick Search query syntax (protocol v2)

The service parses `QueryRequest.text` with these rules. `quicksearch-core` implements them in M1. This file is part of the protocol contract, so change it only by agreement.

The syntax matches v1 (the C# version) and stays close to Everything's, so `es.exe` and `qs` can be benchmarked on the same queries.

## Words

| Syntax | Meaning |
|---|---|
| `report draft` | Space-separated words must all match (AND). Each word matches anywhere in the **name**, case-insensitive. |
| `"annual report"` | Quotes keep spaces inside one word. |
| `!draft` | Exclude names that match. `!` works in front of any word or filter. |
| `*.pdf`, `report?.txt` | `*` and `?` wildcards match the **whole name**. `*` on its own matches everything and is ignored. |
| `windows\system32` or `windows/system32` | A word containing `\` or `/` matches the **full path**. |
| `regex:^\d+\.png$` | A regular expression on the name, or on the full path if it contains `\\`. Linear-time engine, size limit `REGEX_SIZE_LIMIT`. |

## Filters

| Syntax | Meaning |
|---|---|
| `ext:pdf;docx` | Extension is one of these (`;`, `,` or `\|` separate them; a leading `.` or `*.` is ignored). `!ext:` excludes. Like every filter, a second `ext:` narrows: `ext:pdf;jpg ext:jpg` is `.jpg` only, and `ext:pdf ext:jpg` matches nothing. |
| `file:` / `files:` | Files only. `!file:` means folders only. |
| `folder:` / `folders:` | Folders only. `!folder:` means files only. `file: folder:` matches nothing. |
| `hidden:` | Hidden or system entries only. `!hidden:` leaves them out. In the window, a typed `hidden:` or `!hidden:` wins over the "Show hidden files" setting. |
| `size:>10mb`, `size:<1k`, `size:1mb..5mb`, `size:0` | Size in bytes. Units `b`, `k`/`kb`, `m`/`mb`, `g`/`gb`, `t`/`tb`, in powers of 1024 (same as Everything). Comparisons: `>`, `>=`, `<`, `<=`, `=` (the default), and `a..b` for an inclusive range. Folders have no size, so they never match until folder sizes exist. |
| `dm:today`, `dm:yesterday`, `dm:thisweek`, `dm:>2026-01-01`, `dm:2026-01..2026-03`, `dm:<7d` | Date modified, local time. Dates are `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; a partial date covers its whole year or month. Comparisons are the same as `size:`. |
| | **Absolute dates compare dates:** `dm:>2026-01-01` means after that date, `dm:<2026-01-01` before it. |
| | **Relative ages compare age:** `Nd`, `Nw`, `Nm`, `Ny` (days, weeks, months, years). `dm:<7d` means less than 7 days old (changed within the last 7 days). `dm:>7d` means more than 7 days old. Note this runs the opposite way to dates: `<` means more recent. |
| `dc:` | Date created, same forms as `dm:`. |

The `size:`, `dm:` and `dc:` filters parse from M1 but only match once M4 fills those columns. Until then the service answers them with `BadQuery` and a message saying sizes and dates aren't indexed yet.

## Options (`QueryOptions`, not text)

- `match_case`: words compare case-sensitively.
- `match_path`: every plain word matches against the full path.
- `regex`: the whole text is one regular expression and no other syntax applies.
- `fuzzy` (protocol v2, bit `0x10`; `qs -f`): with relevance order, when the plain name words match fewer than 20 names exactly, the service adds up to 25 names that contain the words' letters in order (like fzf), after the exact matches. Filters still apply. Ignored with `regex` and with other sort orders. Fuzzy matches ignore `match_case`, are added only to the first page (`offset` 0), and the type filter counts include exact matches only.

## Relevance order

With `Sort::Relevance` and at least one plain word, results come in three ranks: **exact name**, **name starts with the word**, **anything else**. Within each rank, names inside noise folders come after the rest; they are never hidden. Noise folders are `$Recycle.Bin`, `node_modules`, `.git`, `.svn`, `.hg`, `__pycache__`, `.cache`, `.gradle`, `.nuget`, `.cargo`, `.rustup`, `.vs`, `WinSxS`, `AppData`, `Temp` and `System Volume Information` anywhere, and `Windows`, `Windows.old`, `$WINDOWS.~BT`, `$WinREAgent`, `ProgramData`, `Recovery` and `$SysReset` directly under a drive root (`NOISE_NAMES` and `NOISE_AT_ROOT` in `quicksearch-core`).

**Pinning is client-side, not part of the protocol.** The window keeps `%LOCALAPPDATA%\QuickSearch\frecency.tsv` (files opened from it, with counts and times) and pins up to 3 of them above the first page of a relevance query. A file is pinned only after the service confirms it with one more ordinary query (the original text plus its full path), so a pin still exists and passes every filter. The service never learns what was opened.

## Not in v1

- OR (`a | b`) and grouping with `< >`.
- Content search.
- `parent:`, `depth:`, `attrib:`.

A word counts as a filter only when the text before its first `:` is one of the filter names above. Anything else, such as `todo:` or `http://x`, is a plain word. A new filter name therefore changes the meaning of queries that used it as a plain word, so add new names sparingly and note them here.
