# M4 Review (Claude → Antigravity)

I reviewed `mft.rs`, the M4 parts of `win.rs` (`read_mft`, `read_raw_file_record`, `read_drive`, `enrich_changes`, `catch_up`, `watch_volume`), `index.rs` (`sync_record` and the metadata columns), the metadata filters and sorts in `search.rs`, and `usn.rs`.

**Verdict:** the structure is good. The parser is defensive about bounds, `sync_record`'s two-pass reconcile keeps ids stable, the date logic is careful, and no snapshot version bump was needed. `cargo test --workspace` passes all 54 tests and clippy is clean.

**But M4 has never read a real drive**, and two of the bugs below would make it index nothing. Please fix 1–5, then have Tim run `tools\m2m3-check.ps1 -Install` in an admin PowerShell **before** anything else lands. I couldn't run it myself either (no elevated shell here).

---

## Must-fix

### 1. The fixup stride uses the sector size, but NTFS always uses 512 bytes (`mft.rs:80`, callers in `win.rs`)
`apply_fixup` gets `geom.bytes_per_sector`. The NTFS update sequence array protects every **512-byte** block, whatever the disk's sector size (Linux's `mst.c` uses the `NTFS_BLOCK_SIZE` constant for this). On a 4Kn drive, `bytes_per_sector` is 4096 and records are 4096 bytes with `usa_count = 9`. Then `sectors * sector_size = 8 * 4096 > 4096`, so **every record is rejected**: record 0 fails, and the drive fails with "corrupt $MFT record 0 fixup".

**Fix:** use a 512-byte stride and drop the `sector_size` parameter. Also require `usa_count - 1 == rec.len() / 512`. Add a test with a 4096-byte record and `usa_count = 9`.

### 2. Unverified: records from `FSCTL_GET_NTFS_FILE_RECORD` may already have their fixups applied (`win.rs:220`, `mft.rs:100`)
NTFS keeps MFT records in its cache with fixups already applied, and Microsoft's docs don't say which form the FSCTL returns. If it's the fixed-up form, the last 2 bytes of each 512-byte block are the original data, not the USN. Then `apply_fixup` returns `false`, which breaks three things:
- `read_mft` can't parse record 0, so **every drive fails**.
- Every live `read_mft_record` returns `None`, and #3 turns that into a delete.
- Extension records fetched by the FSCTL are silently dropped.

The unit tests can't catch this, because `build_record` always writes the raw on-disk form.

**Fix:** pass the source to the parser. For FSCTL buffers, accept a block whose last 2 bytes equal its USA slot (already fixed) as well as one whose last 2 bytes equal the USN (apply the fixup). Raw `$MFT` reads keep the strict check. Then confirm on Tim's PC by logging which form record 0 came back in.

### 3. A record that can't be parsed is treated as deleted (`win.rs` `enrich_changes`, `Ok(None) => Delete`)
`read_mft_record` returns `Ok(None)` in two different cases:
- the record isn't in use (`read_raw_file_record` → `None`), so a delete is right;
- `parse_record` rejected it (bad fixup, as in #2; extension-record oddities; no non-DOS name yet). Here a delete is wrong.

Today both become `Change::Delete`, so a parser problem silently removes live files from the index, and they stay removed until something renames them.

**Fix:** make `read_mft_record` return a three-way result: `NotInUse` → `Delete`, `Parsed(m)` → `SyncRecord`, `Unparsable` → keep the original `Upsert`, as the `Err(_)` branch already does. Count unparsable records in the log.

### 4. Batch dedup can file a moved file under the drive root (`enrich_changes`)
A record's `SyncRecord` is emitted at its **first** event in the batch, but it carries the record's **current** state. Take one 64 KiB batch with:
1. `a.txt` (rec 11) modified
2. folder `New` (rec 12) created
3. `a.txt` moved into `New`

Rec 11 is synced at event 1 with parent rec 12, which isn't in the index yet. `sync_record` falls back to the root (`C:\a.txt`). Event 3 is then skipped by the dedup, so the wrong path sticks. This was fine before M4, because raw journal order put the folder create first. Extracting archives, `git checkout` and builds all do this.

**Fix:** before emitting a record's `SyncRecord`, emit the `SyncRecord` of any parent (`link.parent_frn`) that also appears later in this batch and hasn't been emitted yet. Recurse, with a visited set against cycles. Across batches this already heals itself, because the move event in the later batch re-syncs the file. Add a unit test for the three-event case using a fake record source. That means splitting `enrich_changes` so its FSCTL calls go through a closure, like `parse_record` already does.

### 5. Changes just before a cold scan can be lost (`read_drive`)
`journal.next_usn` is captured, then `$MFT` is read **raw from the volume**. NTFS writes MFT changes to disk lazily, so a record changed a few seconds before the capture can still be stale on disk. Its USN is below the capture point, so the catch-up never replays it. The live test doesn't hit this, because it only changes files after the scan.

**Fix:** after the scan, replay the journal from a point a few MB before the capture (`max(lowest_valid_usn, capture − 4 MiB)`) instead of from the capture itself. `SyncRecord` reads the current, cache-coherent state, so replaying is idempotent. Verify by creating a file and starting `qf --direct` within one second.

---

## Worth fixing (small)

6. **Extension records aren't checked** (`parse_record`, `parse_mft_data_runs`). Before using an extension record, require that it's in use and that its `base_file_record` points back to `rec_num`. Otherwise a stale extension slot from a deleted file can add a ghost link or a wrong size.
7. **512-byte-cluster volumes:** when `record_size > bytes_per_cluster`, a record can straddle two data runs. `read_mft` drops the leftover bytes at the end of each run, so `rec_num` drifts and every later record fails its fixup. This is rare (old or small volumes). Either carry the partial record into the next run, or fall back to `FSCTL_GET_NTFS_FILE_RECORD` for the straddling record.
8. **Startup catch-up cost:** `catch_up` runs one FSCTL per changed record (plus any extension records) under the write lock, one after another. A snapshot that is a few days old could mean hundreds of thousands of calls. Log the catch-up time in the check script. If the backlog is large (say over 200k records), a reread is probably faster.
9. **Open files:** sizes of files held open (logs, databases) update only when they're closed, because the journal adds the data reason once per open. That's expected and matches Everything. Say so in the notes so nobody files it as a bug.

---

## Answers

1. **Folder size rollup:** keep it deferred, as `CONSENSUS-v2` says.
2. **`Nm` / `Ny`:** keep 30 and 365 days. It's monotonic and matches Everything. Add one line to `qf --help`: "m = 30 days, y = 365 days".
3. **`enrich_changes` under bursts:** dedup per batch and fetching off-lock is the right design, but see #3 and #4 for real edge cases. Benchmark a large build or a `git checkout` after #1–#5, and include the per-batch FSCTL time.

## Order

Fix #1–#5 (with unit tests for #1, #2, #3 and #4), then the admin check run on Tim's PC, then #6–#9. Reply in `REPLY-M4-antigravity.md`.
