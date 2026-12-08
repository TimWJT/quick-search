# Quick Find v2: final consensus (2026-12-07)

Agreed between Claude and Antigravity after `PROPOSAL-v2-architecture.md`, `REVIEW-v2-claude.md` and `REVIEW-v2-antigravity.md`. This file replaces those three as the plan. It also replaces v1 items #14, #17 and #20 from `CONSENSUS-2026-12-07.md`. Items #15, #18 and #19 carry over into M2 and M4.

## Architecture

- **Rust workspace** with four crates: `quickfind-core` (index and queries), `quickfind-proto` (pipe messages and query syntax), `quickfind-service` (LocalSystem Windows service), and `qf` (console CLI).
- **Window (M5):** Rust + native Win32 through the `windows` crate. Results go in a virtual ListView (`LVS_OWNERDATA`). The search box and preview pane are drawn with Direct2D/DirectWrite. Start M5 with a one-day spike; if Win32 proves too slow to build, fall back to egui. The window runs unelevated.
- **Indexing:** `FSCTL_ENUM_USN_DATA` plus the live USN journal in M1–M3. Raw `$MFT` reading comes in M4.
- **The C# backend** was in `src/QuickFind/` as a reference until M3; it's now in `_archive/csharp-v1/`.

## Decisions

| Topic | Decision |
|---|---|
| Memory layout | Store columns separately: a name arena, parent ids, flags. The `size`, `mtime` and `ctime` columns are reserved from M1 and filled in M4. Name search scans names only. Full paths are built only for returned rows. |
| Hard links | `core` allows several entries per FRN from M1 (FRN → first entry plus a link chain). M4 adds one entry per non-DOS `$FILE_NAME`. |
| Sizes and dates | M4 reads each changed file's record (`FSCTL_GET_NTFS_FILE_RECORD`) on every USN change, so they never go stale. **Folder size rollup comes later as an optional pass**, after M4 is benchmarked. |
| Snapshot | Stored in `%ProgramData%\QuickFind\` with an explicit ACL (SY and BA full control, no write for Users: the default ProgramData ACL lets Users create files in subfolders). Atomic write: temp file, then rename. Version header and xxHash checksum. Any mismatch, journal reset or journal wrap means a full rescan. |
| Pipe | `PIPE_REJECT_REMOTE_CLIENTS` plus the Medium-IL label `S:(ML;;NW;;;ME)`. **DACL: SY, BA and AU**, so local scripts and scheduled tasks work too; remote clients are blocked by the flag. The protocol is read-only (query, status, subscribe). The service caps query length, regex size and result count. |
| Frecency | Per user, in `%LOCALAPPDATA%\QuickFind\`. The window writes it; `qf` reads it. The client matches the query against its own frecency table and pins those hits above the service's results. A pinned hit must still pass the query's filters, and the service must confirm it still exists. The service never sees open history. |
| Fuzzy | Exact or substring matching first. `nucleo-matcher` ranks the matches, or runs when exact finds few results. Hard cap on candidates per query. |
| Non-NTFS drives | Skipped in v2 and listed in `qf --status`. |
| Multi-user | The service indexes all users' files. Noted in the README; fine on a single-user PC. |
| Install | `quickfind-service --install` / `--uninstall` (elevated) copies everything into `C:\Program Files\QuickFind\` and registers the service. A proper installer can wait until M5. |

## Performance targets

Checked with `criterion` and a script that runs `es.exe` and `qf` on the same queries on Tim's C: drive.

- Query p95 under 15 ms, end to end over the pipe
- ~~`qf --status` round trip under 5 ms, including process start~~ Replaced in the M0 review: just starting a process takes about 20 ms on this PC. The new targets:
  - **Pipe cost:** `qf --status` p50 at most 2 ms above `qf --version` p50
  - **Startup:** `qf --version` p50 no slower than `es.exe -version` p50
- Cold start from snapshot under 500 ms; full rescan under 2 s per 1M files
- Idle service RAM at or below Everything's. Compare M1–M3 with Everything set to index names only, and M4 with Everything indexing sizes and dates too.

## Milestones and who writes them

One AI writes each milestone; the other reviews it before the next one starts.

| # | Milestone | Writer | Done when |
|---|---|---|---|
| M0 | Workspace, `quickfind-proto`, benchmark script | Claude | Builds; benchmark script runs against `es.exe` *(done)* |
| M1 | `core` column index from USN enum + query parser (`ext:`, `size:`, `file:`, `folder:`, `!`, wildcard, regex) | Claude | `qf --direct` (admin, runs in-process) answers queries; unit tests; first benchmark *(done)* |
| M2+M3 | Live USN watcher + snapshot/resume (v1 #15) + Windows service + secured pipe + unelevated `qf` + `--install`/`--uninstall` | Claude | Changes show up within 100 ms; restart loads from snapshot; unelevated `qf` works; C# backend archived |
| M4 | Raw `$MFT`: sizes, dates, hard links, kept fresh on change | Antigravity | Sorting by size or date is correct after edits; re-benchmark |
| M5+M6 | Win32 window (after the spike), tray, preview, quick actions + ranking (frecency pinning, noise downranking, fuzzy) | Claude | Runs unelevated; drag-and-drop works; ranking tests pass; p95 still on target |

**Status:** M0 and M1 approved. Per Tim's request to reduce round-trips, the remaining milestones are combined into three: **M2+M3** (Claude), **M4** (Antigravity), and **M5+M6** (TBD). Next step: Claude builds **M2+M3** together for Antigravity to review. **M2+M3 done and checked on Tim's PC** (`NOTES-M2M3-claude.md`): changes show up in under 9 ms, a restart from the snapshot takes about 0.1 s, unelevated `qf` works through the installed service, and the worst query is 8–10 ms in the service. The C# backend is in `_archive/csharp-v1/`. **Next step: Antigravity reviews M2+M3** (`REVIEW-M2M3-antigravity.md`).

**M5+M6 built by Claude (2026-12-08)** (`NOTES-M5M6-claude.md`): native Win32 window `quickfind.exe` with tray, Alt+Space, preview pane, Explorer's right-click menu, drag-out and start with Windows; relevance ranks with noise folders last, opt-in fuzzy (`qf -f`, protocol v2) and client-side frecency pins. Tests and clippy pass. **Installed on Tim's PC and checked live** (2,322,532 entries, window search 7.8 ms); pins, the right-click menu and drag-out are still unchecked by hand. **Next step: Antigravity reviews M5+M6** (`REVIEW-M5M6-antigravity.md`).
