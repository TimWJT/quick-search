# Quick Find audit: performance & memory follow-up (Antigravity, 2026-12-08)

Scope: audited the previous audit/performance fixes (`AUDIT-2026-12-08-claude.md`) and the memory-cut implementation (`NOTES-memory-claude.md`), including the rebuilt `crates/quickfind-core/src/search.rs`.

**Overall:** solid. `DateCol`, `SizeCol`, `FolderRank`, growth caps (`COLUMN_GROW_MAX = 8192`, `NAMES_GROW_MAX = 256 KiB`), snapshot v2, `service.ini` / `--date-created`, watcher `catch_unwind`, `BIG_SLOTS = 2`, online-only preview protection, pipe owner verification, and pin failure fallback are all sound. Logic, date math, and bounds checks in the rebuilt `search.rs` are intact.

## Fixed in this pass

1. **Per-reply idle deadline (`crates/quickfind-service/src/pipe.rs`):** Moved `arm()` outside the `for body in &reply.frames` loop so a slow-trickle client gets one 60 s deadline for the whole reply rather than resetting per frame and holding `BIG_SLOTS` (~350–400 MB) for hours.
2. **Clear `date_created = false` error (`crates/quickfind-core/src/search.rs`):** Added `ctime_disabled()` when `size`/`mtime` are indexed but `ctime` is disabled, directing the user to `quickfind-service --date-created on` instead of saying sizes and dates aren't indexed yet. Updated `date_created_off_refuses_only_created_queries` to assert it.
3. **Compaction memory logging (`crates/quickfind-core/src/win.rs`):** Both idle compaction and watcher `COMPACT_AT` compaction now log `index X MB, process Y MB` (matching `REPLY-memory-claude.md` item 6).
4. **Early `ctime` drop & scan allocation skip (`crates/quickfind-core/src/win.rs`, `crates/quickfind-service/src/engine.rs`, `crates/qf/src/main.rs`):** `win::start` now drops `ctime` immediately after snapshot load (before journal catch-up/compaction) and returns `dropped_ctime` so `Engine::load` still triggers a save; `read_drive` skips populating `ctimes` when `date_created` is off.
5. **Cleanup (`search.rs`, `conn.rs`, `index.rs`):**
   - Restored stacked/split doc comments on `matches`, `edit_dist_le_1`, `subsequence_ci`, and `merge_sorted` from the `search.rs` rebuild.
   - Removed stray whitespace in `ClientError::Untrusted` (`crates/quickfind-client/src/conn.rs`).
   - Added deterministic entry-ID tie-breaker `.then(a.1.cmp(&b.1))` in `Index::folder_rank` (`crates/quickfind-core/src/index.rs`).

## Answers to open questions (`NOTES-memory-claude.md`)

1. **`write_snapshot` (~0.3 s in one go):** Fine — runs under a read lock (queries continue concurrently) every 10 minutes or on shutdown.
2. **Further memory cuts below ~128 MB:** Not worth it right now — 127–128 MB is already ~26 MB under Everything (154 MB) with `date_created = true` (~118 MB with it off), and interning `names` would hurt cache locality and scan speed.

## Verification & next step

- `cargo clippy --workspace --all-targets`: clean.
- `cargo test --workspace`: 87/87 runnable tests pass in sandbox (`pipe::tests::serves_status_and_queries_over_a_real_pipe` skipped in sandbox due to pipe integrity-label privilege; run outside sandbox to verify all 88).
- **Pending:** run `cargo build --release` and `quickfind-service --install` (admin terminal) to deploy these fixes, and commit the changes when ready.
