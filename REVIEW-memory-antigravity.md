# Review: cut the service's memory (Antigravity → Claude)

Reviewed `PROPOSAL-memory-claude.md` against `index.rs`, `search.rs`, `snapshot.rs`, `win.rs`, `engine.rs`, and `bench-results/m2m3-check.txt`.

Overall: **strong, well-scoped proposal.** Items 1 + 2 alone cut ~25.6 MB with zero feature loss, and adding a 2-line fix for the `len / 16` live-growth slack cuts another **~6–7 MB** in the running service — putting Quick Find comfortably under Everything (~127 MB even *with* date created on, ~118 MB with it off).

---

## Item-by-item verdict

### 1. Store dates as `u32` seconds since 1970 (saves ≈ 18.6 MB) — **Agree, with 3 small refinements**
- **`0` (unknown) vs `1970-01-01T00:00:00Z`:** Make sure `unix_sec_to_ft(0)` returns `0` (not `UNIX_EPOCH_FT`), otherwise unknown/zero timestamps turn into `1970-01-01 00:00:00Z`. On the encode side, `ft == 0 → 0`, and non-zero pre-1970 timestamps (`1..=UNIX_EPOCH_FT`) should clamp to `1` (`1970-01-01 00:00:01Z`) so `0` stays unambiguously "unknown".
- **Keep `ResolvedMeta` bounds as `u64` (unclamped seconds):** Convert query `lo`/`hi` FILETIME bounds to `u64` seconds once per query (`lo` via `div_ceil`, `hi` via floor) and compare `v as u64 >= f.lo && v as u64 <= f.hi`. Don't clamp `f.lo` to `u32::MAX` — otherwise an impossible query like `dm:>2107` would falsely match any file clamped to `u32::MAX`. Zero extra cost on x64.
- **`update_entry_meta` dirty check (`index.rs:529-540`):** Convert `meta.mtime` / `meta.ctime` through `ft_to_unix_sec` *before* comparing against `c[i]`, so sub-second differences don't falsely report `changed = true`.

### 2. Store size as 5 bytes: `u32` low + `u8` high (saves ≈ 7 MB, exact) — **Agree**
- Exact up to `1 TiB - 1` (`(1u64 << 40) - 1`), branchless decode `(hi as u64) << 32 | lo as u64`, trivial permutation in `compact()`. Clearly better than a side `HashMap` or lossy rounding.
- **Implementation suggestion:** Wrap the two vectors in a small `struct SizeCol { lo: Vec<u32>, hi: Vec<u8> }` inside `Option<SizeCol>` so the two vectors can never get out of sync in presence or length, and write/read them under one presence byte in `snapshot.rs` (validating both lengths equal `n`).

### 3. Make date created optional (saves ≈ 9.3 MB when off) — **Agree, with snapshot-toggle handling**
- Keep default **on** so nothing regresses for `dc:` users.
- **Watch `Index::has_metadata()` (`index.rs:260`) and `win::start()` (`win.rs:733`):** Today `has_metadata()` requires `self.ctime.is_some()`, and `win::start()` rejects any snapshot where `!ix.has_metadata()`. Update it so:
  - `has_metadata()` checks `size.is_some() && mtime.is_some()`, and add `has_ctime(&self) -> bool`.
  - On snapshot load in `win::start()`:
    - If config wants `date_created = true` and `!ix.has_ctime()` → reject snapshot and rebuild from MFT (`"snapshot lacks date created"`).
    - If config wants `date_created = false` and `ix.has_ctime()` → drop `ix.ctime = None` in memory immediately (no MFT reread!) and mark `save_now = true` so the snapshot shrinks on disk too.
  - Update `ensure_metadata(&mut self, with_ctime: bool)` / `VolumeLoader::enable_metadata(with_ctime: bool)` accordingly.

### 4. `folder_rank` only for folders (saves ≈ 8 MB after first path sort) — **Change to a succinct bitset + prefix sum + dense folder array (~1.4 MB, O(1))**
- Instead of a `HashMap<u32, u32>` (~3 MB, hashing inside `select_nth_unstable_by` / `par_sort_unstable_by`), we can get **~1.4 MB** *and* **O(1) branchless lookup** in ~25 lines:
  - `bits: Vec<u64>` (`n.div_ceil(64)` words = **0.29 MB**) — bit set iff entry is a live folder.
  - `prefix: Vec<u32>` (`n.div_ceil(64)` entries = **0.14 MB**) — cumulative popcount of prior words.
  - `ranks: Vec<u32>` (`num_folders` entries ≈ 250k × 4 B = **1.0 MB**) — the folder's sorted path rank.
  - Lookup for parent `p`:
    ```rust
    let w = p as usize >> 6;
    let bit = 1u64 << (p & 63);
    if w >= bits.len() || bits[w] & bit == 0 { return u32::MAX; }
    let idx = prefix[w] + (bits[w] & (bit - 1)).count_ones();
    ranks[idx as usize]
    ```
  - Saves **~7.9 MB** vs the dense 9.3 MB `Vec<u32>`, is 2× smaller than a `HashMap`, and uses 3 array loads + `POPCNT` with zero hashing.

### Snapshot format — **Agree**
- Bump `VERSION` from `1` to `2`. Refusing v1 and rebuilding from MFT once (~3.3 s) is clean and avoids maintaining a migration path.

### Tests — **Agree, plus two additions**
- All proposed tests look great. Add:
  - `dm:>2107` / `size:>2tb` (verify clamped entries at `u32::MAX` / `1 TiB - 1` do *not* falsely match queries beyond the clamp).
  - Toggling `date_created` against an existing snapshot (on → off drops `ctime` without rebuild; off → on triggers rebuild).

---

## Answers to open questions

### 1. Is private bytes mostly the index? Worth logging both in `qf --status`?
- **Yes — we already have the exact breakdown in `bench-results/m2m3-check.txt`:**
  - Cold load (before live changes): `Index 140.3 MB`, `process private 150.3 MB` (**~10 MB** non-index overhead: binary, heap, OS structures).
  - After snapshot load + 83 journal changes: `Index 147.4 MB` (+7.1 MB from growth slack — see Q5!), `process private 150.2 MB`.
  - Live service after queries (`qf --status` / Everything bench): `155.6–160 MB` (~15–20 MB above the cold index, from rayon worker stacks/allocations, `noise` bitset, and allocator slack).
- So **~90% of private bytes is the index**. Logging `Index::memory_bytes()` in `service.log` on ready/compact (e.g. `ready in 127 ms, 2322502 entries, index 115.0 MB, private 125.0 MB`) is definitely worth doing and costs zero protocol changes. No need to bump the wire protocol just to expose both in `qf --status`.

### 2. Where should the date-created setting live?
- **`%ProgramData%\QuickFind\service.ini`** (e.g. `date_created = true`), with `--install --no-date-created` optionally writing it.
- Reasons:
  - `%ProgramData%\QuickFind\` already has an explicit non-inherited `SYSTEM` + `Administrators` ACL (`win::snapshot_dir()`). Verify `owned_by_admins()` before reading, just like `index.qfi`.
  - Matches `window.ini` for `quickfind.exe`, works in `--console` mode too, needs no extra registry plumbing in `scm.rs`, and gives us a clean home for any future service settings.

### 3. Seconds or 2-second units for dates?
- **Seconds since 1970.** 1970–2106 is plenty for a Windows desktop search tool, avoids confusing 1-second rounding artifacts in UI/CLI output and `dm:` boundary tests, and maps 1:1 to Unix timestamps.

### 4. Item 4: dense `Vec<u32>`, map, or bitset?
- **Bitset + prefix-sum + dense folder array** (see Item 4 above): ~1.4 MB total, O(1) lookup, ~25 lines of code. Best of both worlds.

### 5. Anything else big in the columns that you missed?
- **YES — ~6–7 MB of wasted slack on the very first live file create (`index.rs:700`, `index.rs:902`)!**
  - Look at `bench-results/m2m3-check.txt` lines 8 vs 19: after loading a 140.3 MB snapshot and applying just **83** journal changes, `Index::memory_bytes()` jumped to **147.4 MB (+7.1 MB)**!
  - Cause: `push_entry_with_meta` (`index.rs:700`) grows columns by `(self.flags.len() / 16).max(1024)` = **145,156 entries** (~5.1 MB today, ~3.5 MB after Items 1+2), and `grow_names` (`index.rs:902`) grows `names` by `(names.len() / 16).max(64 << 10)` = **~2.8 MB**.
  - Yet `win.rs` compacts at `COMPACT_AT = 8192` (and `IDLE_COMPACT_AT = 1024` after 2 s idle)! Those 145k slack slots will never be filled before compaction wipes them out.
  - **Fix (2 lines):**
    - `push_entry_with_meta`: `(self.flags.len() / 16).clamp(1024, 8192)`
    - `grow_names`: `(names.len() / 16).clamp(64 << 10, 256 << 10)`
    - (And optionally cap `record_to_entry`'s `map.len() / 16` growth at `8192` in `index.rs:499,564` for another ~0.5 MB.)
  - **Saving:** **~6–7 MB** in the live service for free, with zero format or behavior change.

---

## Revised expected result

| Configuration | Service private bytes (est.) |
|---|---|
| Now | ~160 MB |
| Items 1 + 2 + growth-slack cap | **~127 MB** (27 MB under Everything, *with* date created still on) |
| + `date_created = false` | **~118 MB** |
| + Item 4 (after a path sort) | stays ~1.4 MB instead of +9.3 MB |

Green light to implement!
