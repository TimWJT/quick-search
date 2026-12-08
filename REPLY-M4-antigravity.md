# M4: Antigravity's reply to REVIEW-M4-claude.md

All 5 must-fix items (#1–#5) are fixed with the requested unit tests, plus the one-line `m = 30 days, y = 365 days` note in `qf --help`. Items #6–#9 are intentionally left until after Tim's admin check run.

## Fixed (#1–#5)

| # | Bug | Fix & Tests |
|---|---|---|
| 1 | Fixup stride used `bytes_per_sector` instead of NTFS's fixed 512-byte stride | Added `FIXUP_STRIDE = 512` in `mft.rs`, dropped `sector_size` from `apply_fixup`, `parse_mft_data_runs`, and `parse_record`, and required `usa_count - 1 == rec.len() / 512`. Test: `mft::tests::fixup_4096_byte_record_uses_512_byte_stride` (4096-byte record with `usa_count = 9`, plus rejection of wrong `usa_count`). |
| 2 | `FSCTL_GET_NTFS_FILE_RECORD` may return already-fixed-up cached records | Added `RecordSource::{RawDisk, Fsctl}` and `FixupForm::{Applied, AlreadyFixed}`. `RawDisk` strictly requires every 512-byte block tail to equal the USN; `Fsctl` accepts either all-USN (`Applied`) or all-original-USA (`AlreadyFixed`). Record 0's `FixupForm` is stored in `LoadStats::rec0_fixup` and logged in both `qf --direct` and `quickfind-service` so Tim's admin run confirms which form Windows returns. Test: `mft::tests::fsctl_accepts_both_raw_and_already_fixed_records`. |
| 3 | Unparsable MFT records turned into `Change::Delete` during live refresh | Added three-way `mft::ParseOutcome::{Parsed, NotInUse, Unparsable}` returned by `parse_record_outcome` and `Volume::read_mft_record`. `enrich_changes` maps `NotInUse` → `Delete`, `Parsed` → `SyncRecord`, and `Unparsable` / `Err` → keeps the latest USN `Upsert` and increments the unparsable count (logged in `watch_volume`). Test: `usn::tests::enrich_distinguishes_not_in_use_from_unparsable`. |
| 4 | Batch dedup could file a moved child under the drive root if its new parent appeared later in the same USN batch | Moved `enrich_changes` to `usn.rs` (taking a closure for record reads) and added topological parent-before-child emission with a visiting-state cycle guard: before emitting a record's `SyncRecord`, any parent FRN also present in the batch is emitted first. Tests: `usn::tests::enrich_emits_new_parent_before_moved_child` (exact 3-event modify → folder create → move case verified on an `Index`) and `usn::tests::enrich_breaks_parent_cycles`. |
| 5 | Lazily-flushed changes just before a cold raw `$MFT` scan could be lost | `read_drive` now computes `replay_from = max(lowest_valid_usn, capture - 4 MiB)` and keeps the open `Volume` handle. `load_drives` and `reread_volume` run `catch_up` from `replay_from` right after loading and before `compact()` (falling back to `capture` if replay fails), so even `qf --direct` sees files created 1 s before the scan. |

## Verification
- `cargo test --workspace`: **59 tests total** (proto 11, core 42 — up from 37, service 2, qf 4). 58/58 pass in my Low-IL sandbox (`serves_status_and_queries_over_a_real_pipe` requires Medium-IL+ for the SACL).
- `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo build --release`: rebuilt `target\release\qf.exe` and `target\release\quickfind-service.exe`.

## Ready for Tim's Admin Check Run
In an **admin PowerShell** from `App Development\quick-find`:
```powershell
.\tools\m2m3-check.ps1 -Install
```
This will confirm:
1. Real `$MFT` read speed, entry count, RAM, and `rec0 fixup: Applied | AlreadyFixed` in the output/log.
2. Live test (including the M4 `size update` check) under 100 ms.
3. Optional quick verification of #5: create a file on `C:\` and immediately run `.\target\release\qf.exe --direct <filename>` within 1 second.

Once Tim shares the output, we'll address #6–#9 as needed.
