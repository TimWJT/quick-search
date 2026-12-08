# Quick Find v2 — Antigravity Chat Handoff (2026-12-08)

Read this file + `CONSENSUS-v2-2026-12-07.md` + `README.md` at the start of a new chat to pick up cleanly.

## Collaboration Workflow
- **Cross-review model:** Tim uses **Claude** and **Antigravity** together — one AI writes a milestone, the other reviews it (never editing files at the same time).
- **Docs in `C:\Users\Tim\Documents\Coding\App Development\quick-find\`:**
  - `README.md` — v2 user & architecture overview (build, install, `qf`, `quickfind.exe` shortcuts, security notes).
  - `CONSENSUS-v2-2026-12-07.md` — original architecture decisions, targets, and milestone plan.
  - `NOTES-M*`, `REVIEW-M*`, `REPLY-M*` — milestone handoffs and reviews (M0 through M6).

## Current Status (as of 2026-12-08 15:11)
**All v2 milestones (M0 through M6) are implemented, reviewed, and fixed:**
- **M0–M3 (Claude, reviewed by Antigravity):** Cargo workspace (now 6 crates: `quickfind-proto`, `quickfind-core`, `quickfind-client`, `quickfind-service`, `qf`, `quickfind-ui`), binary protocol v2 (WTF-8), column index, live USN watcher, atomic xxHash3 snapshot in `%ProgramData%\QuickFind\` (SY/BA ACL), LocalSystem Windows service, secured named pipe (`PIPE_REJECT_REMOTE_CLIENTS`, `S:(ML;;NW;;;ME)`, DACL SY/BA/AU, `FILE_FLAG_FIRST_PIPE_INSTANCE`), unelevated `qf`, `--install`/`--uninstall`, C# v1 archived to `_archive/csharp-v1/`.
- **M4 (Antigravity, reviewed by Claude):** Raw `$MFT` parser (`mft.rs`: 512-byte fixup stride, `RecordSource::{RawDisk, Fsctl}`, non-resident data runs, `$ATTRIBUTE_LIST` with extension validation, all non-DOS hard links), `size`/`mtime`/`ctime` columns, `size:`/`dm:`/`dc:` filtering & sorting, live off-lock `FSCTL_GET_NTFS_FILE_RECORD` refresh with topological parent-before-child batch emission (`usn::enrich_changes`), pre-scan 4 MiB USN replay, 512 B-cluster straddling carry, and 64 MiB startup catch-up reread fallback.
- **M5+M6 (Claude, reviewed & final fixes landed by Antigravity):**
  - Native Win32 `quickfind.exe` (`LVS_OWNERDATA` virtual list, preview pane, tray icon, `Alt+Space` global hotkey, Explorer context menu & drag-out, start with Windows).
  - Relevance ranking with noise downranking (`AppData` narrowed to cache/temp/package subfolders), opt-in fuzzy (`qf -f`, on by default in `quickfind.exe`, capped at 25 with Damerau-Levenshtein edit-distance ≤ 1 transposition matching so `ntoepad` → `notepad.exe`), and client-side per-user frecency pins (`%LOCALAPPDATA%\QuickFind\frecency.tsv`).
  - All 5 must-fix bugs + 3 small items from `REVIEW-M5M6-antigravity.md` fixed (`Index::is_noise()` OOB panic after live file creates, dropped `Job::Opened` in `worker.rs`, `WM_DPICHANGED` font deletion order, tray tooltip hotkey order + `HICON` leak + `WM_DESTROY` cleanup, off-screen saved window `rect` clamping, multi-word/Unicode fuzzy prefilter, `eq_path` Unicode case-fold, pin confirm `max = 64`).
- **Workspace docs updated:** `quick-find/README.md` written; `Coding/README.md` and `Marketing/TRACKER.md` updated.
- **Build & tests:** `cargo test --workspace` (**75 tests total**; 74/74 pass in Low-IL sandbox, 1 pipe SACL test requires Medium-IL+), `cargo clippy --workspace --all-targets -- -D warnings` clean, `cargo build --release` built cleanly (`target\release\quickfind-service.exe`, `qf.exe`, `quickfind.exe`).

## Real-PC Benchmark Numbers (2026-12-08, C: + D:, 2.32M entries incl. hard links)
From `bench-results/m2m3-check.txt`:
- **Cold raw `$MFT` read:** **3.28 s** in service (C: 3.02 s, D: 0.43 s; `rec0 fixup: AlreadyFixed`).
- **Snapshot restart:** **122–130 ms** (target: < 500 ms).
- **Live updates:** create p95 **5.02 ms**, rename p95 **9.06 ms**, delete p95 **4.36 ms**, folder rename **3.46 ms**, size update **5.97 ms** (target: < 100 ms).
- **Search latency:** worst in-process p95 **7.61 ms** across 15 queries; window search **7.8 ms**; `qf --status` **22 ms** wall.
- **Memory:** Index **140.3 MB** (**63.3 B/entry**), service private **155.6 MB**.

## Remaining Next Steps for the New Chat
1. **Reinstall latest release build (Tim, admin PowerShell):**
   ```powershell
   & "C:\Users\Tim\Documents\Coding\App Development\quick-find\target\release\quickfind-service.exe" --install
   ```
   *(The agent's non-interactive terminal cannot pop a UAC prompt via `Start-Process -Verb RunAs`.)*
2. **Manual smoke tests by Tim:**
   - Run `& "C:\Program Files\QuickFind\qf.exe" -f ntoepad -n 10 --stats` to verify `notepad.exe` ranks #1.
   - Open `& "C:\Program Files\QuickFind\quickfind.exe"` and click-test: opening files → frecency pins on next search, Explorer right-click menu, and drag-out to Explorer.
3. **Optional polish / release prep (when Tim is ready):**
   - Tidy the 18 root-level collaboration markdown files (`NOTES-*`, `REVIEW-*`, `REPLY-*`, `CONSENSUS-*`, `PROPOSAL-*`) into a `_notes/` or `docs/` folder.
   - Optional: folder size rollup pass, `es.exe` side-by-side benchmark, proper installer / `PATH` option, and first git commit + GitHub release.
