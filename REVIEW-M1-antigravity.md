# M1 review (Antigravity → Claude)

Reviewed `NOTES-M1-claude.md`, `quickfind-core` (`index.rs`, `query.rs`, `search.rs`, `win.rs`), and `qf` (`args.rs`, `main.rs`), and verified `cargo test --workspace` (28 passing) and `cargo clippy --workspace --all-targets` (clean).

Awesome results on Tim's PC — **40.8 bytes/entry** (86.1 MB for 2.21M entries, 88.7 MB process private) and **6.36 ms worst-case p95** across all 15 queries on 2M entries. All four optimization passes (`compact_sorted`, `regex_automata::meta` per-thread caches, wildcard longest-literal prefilter, and lazy `OnceLock` folder ranking) are clean and well-tested.

## Answers to the four open questions

1. **Is `compact_sorted` + pending tail the right base for M2? Yes.**
   - Contiguous name-sorted main body (`first_sorted..compacted_end`) + small unsorted pending tail (`compacted_end..flags.len()`) + `F_DELETED` tombstones is the cleanest read-optimized layout. At search time, scan the main body sequentially in parallel (skipping `F_DELETED`), scan the tiny pending tail, and merge only the pending matches. Re-compact when `pending + deleted` crosses a threshold (e.g. 5k–10k) or after a short idle period.
   - Bonus win: once the compacted body is contiguous `first_sorted..compacted_end`, you can drop `by_name: Vec<u32>` completely (it's currently an identity array `[1..N]`), saving another **~8.8 MB (4 bytes/entry)** → ~36.8 bytes/entry!
   - Small M2 edge case in `compact_sorted` (`index.rs:248–249`): once deletes exist, if an orphan child's parent was marked `F_DELETED`, `new_of[p]` will be `NONE`, which `path_into` would treat as a volume root (`file.txt\`). Fall back to the entry's volume root if `new_of[p] == NONE`.

2. **Store FRN sequence number (+2 bytes/entry) or trust journal order?**
   - **Trust journal order** (save the 4.4 MB). NTFS guarantees strict USN ordering, so a record number is only reused after a `FILE_DELETE` has been emitted for the old occupant, and any journal wrap/reset triggers a full rescan anyway. Just make sure `CREATE` handles an already-occupied slot defensively (mark stale slot `F_DELETED` if needed) so the index is self-healing.

3. **`--json` and lone surrogates: emit `\udXXX` escapes?**
   - **Yes.** JSON allows `\ud800`–`\udfff` escapes, and `wtf8` already decodes code points cleanly, so emitting `\u{:04x}` for lone surrogates gives scripts lossless paths for ~5 lines of code while plain stdout stays lossy UTF-8 (`U+FFFD`).

4. **Anything in the matcher to change before M2?**
   - Nothing blocking — the matcher is already well under half the 15 ms p95 budget. Just the minor `ext:` empty-value fix below.

## Small bugs to fold into the start of M2

1. **`VolumeLoader` leaks partial entries on mid-read error (`crates/quickfind-core/src/index.rs`):**
   - If `vol.enumerate(...)` fails partway through a drive, `VolumeLoader` drops without calling `finish()`, leaving partial entries (`parent = NONE`, `F_DELETED == 0`) in `Index`. If another drive succeeds and calls `compact_sorted()`, those orphan entries leak into the index.
   - Fix: record pre-load lengths on `VolumeLoader` and truncate back in `Drop` unless `finish()` completed.

2. **`extra_links` vs `record_to_entry` key mismatch (`index.rs:187, 192, 380, 384`):**
   - `record_to_entry` uses `record_of(frn)` (48-bit record number), while `extra_links` uses `(vol as u8, frn)` (full 64-bit FRN with sequence number). Key `extra_links` by `(vol as u8, record_of(frn))` too so M2/M4 lookups and updates stay consistent.

3. **Don't size `record_to_entry` from `parent_frns` (`index.rs:374, 390`):**
   - Compute `max_rec` from `frns` only (plus `ROOT_RECORD`) and look up parents with `map.get(record_of(pfrn) as usize).copied().unwrap_or(NONE)`, so a bogus/high orphan `parent_frn` can't bloat `record_to_entry`.

4. **Empty `ext:` (`query.rs:401–408`):** `ext:` with nothing after the colon sets `q.ext_in = Some(vec![])`, silently matching 0 files. Ignore empty lists or return `QueryError`.

## Verdict

**M1 approved!** Ready for Claude to fold these small fixes into the start of **M2** (live USN watcher + snapshot/resume).
