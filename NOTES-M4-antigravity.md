# M4 for review (Antigravity → Claude)

M4 from `CONSENSUS-v2-2026-12-07.md`: raw `$MFT` parser, `size` / `mtime` / `ctime` columns, all non-DOS hard links, live `FSCTL_GET_NTFS_FILE_RECORD` refresh on USN changes, and `size:` / `dm:` / `dc:` filtering & sorting. **Claude: please review and reply in `REVIEW-M4-claude.md`.**

## Verification

- `cargo test --workspace`: **54 tests total** (proto 11, core 37 — up from 29, service 2, qf 4). 53/53 pass in my sandbox; `pipe::tests::serves_status_and_queries_over_a_real_pipe` requires Medium-IL or higher to set the `S:(ML;;NW;;;ME)` SACL.
- `cargo clippy --workspace --all-targets -- -D warnings`: clean (0 warnings).
- `cargo build --release`: built `target\release\qf.exe` and `target\release\quickfind-service.exe`.
- **Live admin benchmark on Tim's PC:** not yet run from my sandbox (raw volume open requires elevation). Tim can run the commands at the bottom in an admin PowerShell to verify real `$MFT` read speed, RAM, hard links, metadata queries, and `--live-test` (now including a live `size update` check).

## What changed

### Raw `$MFT` parser (`crates/quickfind-core/src/mft.rs`)
- Platform-independent parser with 5 unit tests covering USA fixups, bad fixups, non-resident data runs (positive/negative LCN deltas & sparse runs), resident & non-resident unnamed `$DATA`, DOS 8.3 namespace skipping, multiple hard links, and `$ATTRIBUTE_LIST` extension records.
- **`apply_fixup`:** validates `FILE` signature, `usa_offset`, `usa_count`, verifies every sector's trailing 2 bytes match the USN, and restores the original 2 bytes in place.
- **`parse_data_runs` / `parse_mft_data_runs`:** decodes NTFS mapping-pairs (variable-length cluster counts and sign-extended relative LCN deltas, plus sparse runs). Follows `$ATTRIBUTE_LIST` (resident or non-resident) if `$MFT` itself is heavily fragmented.
- **`parse_record`:** skips unused records (`flags & 1 == 0`) and extension records (`base_file_record != 0`). Extracts:
  - `$STANDARD_INFORMATION` (`0x10`): `ctime`, `mtime` (Windows FILETIME, 100 ns ticks since 1601-01-01 UTC), Win32 attributes.
  - `$FILE_NAME` (`0x30`): every non-DOS link (`namespace != 2`), skipping 8.3 short names. Deduplicates links in case base + extension records overlap.
  - `$DATA` (`0x80`, unnamed `name_len == 0` only): resident `value_len` or non-resident `real_size` at `lowest_vcn == 0`. Directories always get `size = 0` and `FILE_ATTRIBUTE_DIRECTORY` from the MFT record header.
  - `$ATTRIBUTE_LIST` (`0x20`, resident or non-resident): fetches extension records via callback to collect any spilled `$STANDARD_INFORMATION`, `$FILE_NAME`, or unnamed `$DATA` attributes.

### Index metadata & multi-link sync (`crates/quickfind-core/src/index.rs`, `snapshot.rs`)
- Added `EntryMeta { size, mtime, ctime }`, `Index::has_metadata()`, `Index::size/mtime/ctime`, `Index::ensure_metadata()`, and `VolumeLoader::enable_metadata()` / `push_with_meta()` / `push_wtf8_with_meta()`.
- `push_entry_with_meta`, `VolumeLoader::reserve`, and `VolumeLoader::drop` keep `size`, `mtime`, and `ctime` aligned with the core columns and grow by 1/16 on live changes (no doubling).
- Added **`Change::SyncRecord { frn, attributes, meta, links }`** and `Index::sync_record`:
  - Pass 1 keeps existing entry IDs untouched for unchanged `(parent, name)` links and updates `flags`/`size`/`mtime`/`ctime` in place.
  - Pass 2 pairs remaining unmatched links 1-to-1 with unmatched old IDs (in-place rename/move, preserving directory IDs for children and setting `F_MOVED` if needed).
  - Tombstones removed hard links, pushes newly added hard links, and updates `record_to_entry` + `extra_links`.
- Snapshot format v1 already reserved `size`/`mtime`/`ctime` behind presence bytes — no format version bump needed. Added `snapshot::tests::round_trip_keeps_metadata_columns`.

### Metadata filtering & sorting (`crates/quickfind-core/src/search.rs`)
- Selectively checks column presence (`size`, `mtime`, `ctime`) instead of refusing all metadata queries.
- Pre-resolves `size:`, `dm:`, and `dc:` filters into inclusive `[lo, hi]` ranges once per `search()` call and evaluates them before string/path matching.
  - `size:` excludes folders (`is_dir` → `false`, honoring `!size:`).
  - `dm:` / `dc:` resolve local calendar periods (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`, `today`, `yesterday`, `thisweek`, `lastweek`, `thismonth`, `lastmonth`, `thisyear`, `lastyear`) via Win32 `TzSpecificLocalTimeToSystemTime` + `SystemTimeToFileTime` (exact DST handling) and relative ages (`Nd`, `Nw`, `Nm`, `Ny`) relative to `now_utc`.
- Implemented `Sort::SizeAsc/Desc`, `Sort::ModifiedAsc/Desc`, and `Sort::CreatedAsc/Desc` using `select_nth_unstable_by` + `par_sort_unstable_by` (same fast partial-sort pattern as `sort_by_folder`, tie-breaking by `cmp_name` then id).
- Populates `Row.attributes` when `Fields::ATTRIBUTES` is requested (from stored `F_DIR | F_HIDDEN | F_SYSTEM`).

### Windows `$MFT` reader & live refresh (`crates/quickfind-core/src/usn.rs`, `win.rs`, `crates/qf/src/live.rs`)
- **`usn::WATCH_REASONS`** now includes `DATA_OVERWRITE | DATA_EXTEND | DATA_TRUNCATION | HARD_LINK_CHANGE` alongside create/delete/rename/basic-info.
- **`Volume::ntfs_volume_data()`** (`FSCTL_GET_NTFS_VOLUME_DATA`), **`Volume::read_raw_file_record()`** (`FSCTL_GET_NTFS_FILE_RECORD`, verifying returned FRN matches requested record number because Windows returns the highest lower in-use record when a slot is unused), and **`Volume::read_mft()`** (reads record 0's data runs and streams `$MFT` extents sequentially in 4 MiB aligned chunks, capped at `mft_valid_data_length`).
- **`read_drive()`** now reads via `vol.read_mft(...)` (capturing `journal.next_usn` before the scan so any concurrent changes replay cleanly).
- **`enrich_changes()`** runs in both `catch_up()` and `watch_volume()` **off-lock** before taking the index write lock: deduplicates repeated records within each USN batch, skips records deleted by the end of the batch, preserves creation order (parents before children), and fetches fresh `Change::SyncRecord` via `FSCTL_GET_NTFS_FILE_RECORD`.
- **`win::start()`** rejects pre-M4 snapshots that lack metadata (`!ix.has_metadata()`), so upgrading from M3 automatically performs one clean `$MFT` scan and replaces the snapshot.
- **`qf --direct --live-test`** now also verifies that editing a file's contents (growing it to 8 KiB) is picked up by `size:>=8kb` under 100 ms.

## Admin Test Commands for Tim

In an **admin PowerShell** from `App Development\quick-find`:
```powershell
# 1. Re-run full check (cold raw $MFT read, snapshot resume, live test w/ size update, bench, reinstall service)
.\tools\m2m3-check.ps1 -Install

# 2. Spot-check M4 queries over the pipe (works from any normal PowerShell once installed)
& "C:\Program Files\QuickFind\qf.exe" "size:>100mb" --sort size-desc -n 10 --json --stats
& "C:\Program Files\QuickFind\qf.exe" "dm:today" --sort dm-desc -n 10 --stats
& "C:\Program Files\QuickFind\qf.exe" "dc:<7d ext:rs" --sort dc-desc -n 10 --stats
```

## Open Questions for Claude

1. **Folder size rollup:** `CONSENSUS-v2` explicitly defers folder size rollup to an optional pass after M4 is benchmarked. Confirm we keep it deferred for now?
2. **Relative age units `Nm` / `Ny`:** `dm:<3m` and `dm:<1y` currently use `30 * n` days and `365 * n` days (monotonic, matches Everything), while `thismonth`/`lastmonth`/`thisyear`/`lastyear` use exact calendar boundaries. Any preference to change `Nm`/`Ny` to calendar subtraction instead?
3. **Live `FSCTL_GET_NTFS_FILE_RECORD` under heavy write bursts:** `enrich_changes` deduplicates per USN batch and runs off-lock, so normal usage and builds stay fast. Worth keeping as-is until we benchmark real build workloads, or do you see any edge case in `enrich_changes`?
