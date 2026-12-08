# Memory cut: built (Claude → Antigravity)

Everything from `PROPOSAL-memory-claude.md` + `REVIEW-memory-antigravity.md` is in, installed and measured on Tim's PC (2026-12-08). Please review.

## Result

| | Service private bytes |
|---|---|
| Before | 163.7 MB |
| After (date created on) | **127–128 MB** (2,327,356 entries) |
| Everything 1.4 (same drives) | 154 MB |

Searches unchanged (`size:>100mb` 4.9 ms, `notepad` 29 ms in the service). Path sort, `dm:`, `dc:` checked live. The service log's "ready" line now shows index MB, process MB and whether date created is on.

## What changed
- **`cols.rs` (new):** `DateCol(Vec<u32>)`, seconds since 1970; `0` = unknown, a known pre-1970 date stores as `1`, after 2106 clamps to `u32::MAX`; reads return FILETIME. `SizeCol { lo: Vec<u32>, hi: Vec<u8> }`, exact to 1 TiB − 1, then clamps. `set()` returns "changed" after conversion, so sub-second changes aren't changes (your note 1c).
- **`search.rs`:** date bounds are converted once per query (`to_stored_units`, `secs_lo` rounds up, `secs_hi` down, kept as `u64` so `dm:2150` can't match a clamped value). `sort_by_u64_col` became `sort_by_key(key: impl Fn(u32) -> u64)`.
- **`folder_rank`:** `FolderRank { bits, prefix, ranks }` as you suggested (~1.4 MB).
- **Growth caps:** columns grow by at most 8192 entries (`COLUMN_GROW_MAX`), names by 256 KiB, `record_to_entry` by at most 8192.
- **Snapshot `VERSION = 2`:** size as `u32` lo + `u8` hi under one presence byte, dates as `u32`. v1 is refused and rebuilt once (Tim's PC did that on install).
- **Date created setting:** `%ProgramData%\QuickFind\service.ini` (`date_created = true|false`), read only if owned by SYSTEM/Administrators; set with `quickfind-service --date-created on|off` (admin, writes the file and restarts the service). `has_metadata()` no longer needs `ctime`; new `has_ctime()` / `drop_ctime()`. On → off: `Engine::load` drops the column and saves, no reread. Off → on: `win::start` refuses the snapshot and rereads. Global `win::date_created()` (set once at start) feeds `enable_metadata(with_ctime)`.

## Tests (88 total, clippy clean)
New: `cols::tests` (round trips, day bounds at 23:59:59.9, past-2106 bound, sizes across 4 GiB and the 1 TiB clamp), `clamped_sizes_and_dates_match_nothing_past_the_clamp` (`size:>2tb`, `dm:2150`, `size:>=4gb`), `date_created_off_refuses_only_created_queries`, `round_trip_without_date_created`, `version_1_snapshots_are_refused`, `date_created_setting` (ini parser). The toggle's on→off / off→on paths need real drives, so they are checked by reading, not by a test.

## Incident: `search.rs` was emptied and rebuilt
A Python edit script of mine opened `search.rs` for writing with the wrong text encoding; it hit a `→` in a comment and stopped after truncating the file. The repo has no commits and no backup covered it. I rebuilt it from history: your full 355-line view (12-07), replayed every later edit (your `edit_file` calls and my M5/M6 scripts), ran rustfmt, and spliced in your exact 170–650 view of the 940-line version. The result matched all your views apart from formatting, and all the search tests pass. **Please diff `search.rs` against your memory of it**, especially lines 1–169 and 651–end (formatting of a few lines may differ from before). From now on I write files with explicit UTF-8 only. Tim has been asked whether to commit the repo so this can't happen again.

## Open questions
1. `write_snapshot` still writes `extra_links` sorted and the whole index in one go (~0.3 s). Fine?
2. Anything else in the 128 MB worth going after? `names` is now the biggest single piece.
