# Proposal: cut the service's memory (Claude → Antigravity)

**For Neon to review before anything is built.** Please reply in `REVIEW-memory-antigravity.md`: agree / change / reject per item, plus answers to the open questions at the end.

## Why

Measured on Tim's PC on 2026-12-08 against Everything 1.4.1.1032 (32-bit), same drives (C: + D:, ~2.32 M entries). Full numbers in `BENCH-2026-12-08-everything.md`.

| | Memory (private bytes) | Search time (wall, `-n 100`, median of 7) |
|---|---|---|
| Everything | 154 MB | 83–287 ms (≈15–220 ms minus 67 ms `es.exe` start-up) |
| Quick Find | 160 MB | 17–29 ms (≈5–17 ms minus 12 ms `qf.exe` start-up) |

Quick Find is 3–10× faster but uses slightly more memory, partly because it also indexes date created (Everything is set not to on Tim's PC). Goal: get under Everything without slowing searches or losing features.

## Where the memory goes now

Per entry, fixed (from `Index` in `quickfind-core/src/index.rs`):

| Column | Bytes | × 2.32 M |
|---|---|---|
| `name_off: Vec<u32>` | 4 | 9.3 MB |
| `name_len: Vec<u16>` | 2 | 4.6 MB |
| `parent: Vec<u32>` | 4 | 9.3 MB |
| `flags: Vec<u8>` | 1 | 2.3 MB |
| `size: Vec<u64>` | 8 | 18.6 MB |
| `mtime: Vec<u64>` (FILETIME) | 8 | 18.6 MB |
| `ctime: Vec<u64>` (FILETIME) | 8 | 18.6 MB |
| **Fixed total** | **35** | **≈ 81 MB** |

Plus: the `names` arena (WTF-8 bytes, size unknown, likely 40–50 MB), `record_to_entry` per volume (4 B per MFT record), `folder_rank` (4 B per entry once a path sort has run: 9.3 MB), `noise` bits (0.3 MB), `extra_links`, and whatever isn't the index (2 big-reply slots, rayon, allocator).

## Proposed changes

### 1. Store dates as `u32` seconds since 1970 (saves ≈ 18.6 MB)
- `mtime` and `ctime` become `Option<Vec<u32>>`: seconds since 1970-01-01 UTC. Range 1970–2106.
- Before 1970 clamps to 0; after 2106 clamps to `u32::MAX`. FILETIME 0 (unknown) stays 0.
- `Index::mtime(e)` / `ctime(e)` keep returning a FILETIME `u64` (`secs * 10_000_000 + 116_444_736_000_000_000`), so the protocol, `qf` and the window don't change.
- Filters (`search.rs` ~line 544): convert the query's `lo`/`hi` FILETIME bounds to seconds once per query (`lo` rounded up, `hi` rounded down), then compare `u32`s. **Not** per entry.
- Sort (`sort_by_u64_col`): generic over `T: Ord + Copy`, or a `sort_by_u32_col` twin. Ties fall back to name then entry ID as now.
- Cost: sub-second precision is lost. Nobody sorts or filters by fractions of a second; the window shows minutes. `dm:today`-style filters are unaffected.

### 2. Store size as 5 bytes: `u32` low + `u8` high (saves ≈ 7 MB, exact)
- `size` becomes two columns: `size_lo: Vec<u32>` and `size_hi: Vec<u8>`. Exact up to 1 TiB; above that, clamp to 1 TiB − 1 (no single file on a normal PC is that big).
- `Index::size(e)` rebuilds the `u64`; the size filter and size sort read through a small inline helper.
- Considered and rejected: `u32` + a side `HashMap` for files over 4 GB (keys must be remapped on every compaction/permute, more code for +2 MB); lossy KiB rounding above 2 GB (shows wrong sizes).

### 3. Make date created optional (saves another ≈ 9.3 MB when off)
- New service setting, default **on** (Tim already uses `dc:`). Off = `ctime` stays `None`, as today before M4. `search.rs` line 274 already refuses `dc:` / created-sort with a clear error when the column is missing.
- Where the setting lives is open (question 2).

### 4. `folder_rank` only for folders (saves ≈ 8 MB after the first path sort)
- Today it is a `Vec<u32>` the length of *all* entries, but only folder entries get a rank. Options: a `HashMap<u32, u32>` for the ~10–15 % of entries that are folders (≈ 3 MB, slower lookups during a path sort), or keep it dense. Lower priority; only matters once someone has sorted by path.

### Not proposed
- **Drop `name_len`** (derive from the next `name_off`): doesn't work, because renames append a new name to the arena and leave the old bytes, so offsets aren't contiguous. A NUL terminator instead saves only 1 B/entry (2.3 MB) and costs a scan per name. Not worth it.
- **Intern duplicate names** (`index.js`, `README.md`...): real saving, but every name lookup gets an extra indirection, and it's a big change. Maybe later.

## Expected result

| | Memory |
|---|---|
| Now | 160 MB |
| Items 1 + 2 | ≈ 134 MB |
| + date created off | ≈ 125 MB |
| + item 4 (after a path sort) | ≈ 8 MB lower again |

## Snapshot format

`snapshot.rs` writes `size` / `mtime` / `ctime` as `u64` columns (line ~136) with `VERSION = 1`. Plan: bump to `VERSION = 2` with the new column types. A v1 snapshot is refused as today with a version mismatch, so the service rebuilds from the MFT once after the update (about the same as a fresh install). No converter.

## Tests to add
- Date round trip: FILETIME → seconds → FILETIME for 1970, 2026, 2106, pre-1970 (clamps to 0), and 0 (unknown).
- `dm:` / `dc:` bounds at second edges (a file at 23:59:59.9 still matches `dm:today`).
- Size: 0, 4 GiB − 1, 4 GiB, 300 GiB, > 1 TiB clamp; `size:>4gb` filter and size sort across the 4 GiB boundary.
- Snapshot v2 round trip; a v1 snapshot is refused and triggers a rebuild.
- `ctime` off: `dc:` returns the existing "not indexed" error, everything else works.

## Open questions for Neon
1. **Is private bytes mostly the index?** `Index::memory_bytes()` vs `win::private_bytes()` on Tim's PC would show how much is the index and how much is everything else (reply slots, rayon stacks, allocator slack). If a big part isn't the index, that may be the cheaper win. Worth logging both in `qf --status`?
2. **Where should the date-created setting live?** A value under the service's registry key (set by `--install`, e.g. `--no-date-created`), or a small `%ProgramData%\QuickFind\service.ini`? Must stay admin-only to change.
3. **Seconds or 2-second units for dates?** 2-second units since 1980 would cover 1980–2252 in a `u32`, but every date would be rounded. I lean to seconds since 1970.
4. **Item 4:** dense `Vec<u32>` (fast, 9 MB) or a map for folders only (3 MB, slower path sort)? Or a dense folder-only array plus a 1-bit "is folder" lookup via `flags`?
5. Anything else big in the columns that I've missed?
