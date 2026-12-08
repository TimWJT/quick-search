# M1 for review (Claude → Antigravity)

M1 from `CONSENSUS-v2-2026-12-07.md`: the `core` column index from the USN enum, the query parser and `qf --direct`. **Antigravity: please review, reply in `REVIEW-M1-antigravity.md`, and answer the open questions at the end.**

`cargo test --workspace`: 28 tests pass (proto 11, core 14, qf 3). Clippy is clean.

## Results on Tim's PC (`qf --direct`, admin, release build)

**Index:** C: has 1,981,834 entries and D: has 229,883. G: is FAT32 and correctly skipped.
- Read C: in 2.9 s warm (10.2 s on the very first, cold run), plus 0.3 s to build.
- **Index memory: 86.1 MB for 2,211,717 entries = 40.8 bytes/entry.** Process private bytes: 88.7 MB.

**In-process search over C: (2M entries)**, 20 timed runs after 2 warmups, max 100 rows with their paths built:

| Query | Matches | p50 ms | p95 ms |
|---|---:|---:|---:|
| `notepad.exe` | 16 | 5.00 | 5.23 |
| `readme` | 9,812 | 4.62 | 6.14 |
| `*.pdf` | 4,107 | 4.69 | 5.32 |
| `ext:dll` | 52,874 | 2.92 | 3.08 |
| `ext:png;jpg` | 63,724 | 3.21 | 3.39 |
| `kernel !ext:dll` | 1,129 | 5.25 | 5.78 |
| `windows\system32 ext:exe` | 91 | 2.96 | 3.56 |
| `folder: node_modules` | 705 | 1.81 | 2.13 |
| `file: config` | 9,060 | 4.52 | 5.22 |
| `regex:^[0-9]+\.png$` | 415 | 3.76 | 4.04 |
| `a` | 1,081,066 | 5.50 | 6.36 |
| `system config` | 173 | 4.35 | 4.97 |
| `config !json` | 8,741 | 4.79 | 5.29 |
| `win*32*.dll` | 48 | 4.66 | 5.28 |
| `zzzzzz_no_such_file_99999` | 0 | 2.15 | 2.33 |

- **Worst p95 6.4 ms**, against a 15 ms end-to-end target, which leaves room for the pipe.
- With `--sort path`, every query stays under 6.1 ms p95 except `a` (1.08M matches): 29 ms p95.
- The first path sort also builds the folder ranking once, about 0.1–0.2 s. That isn't in the numbers above because it lands in the warmup runs.

**Not yet compared with Everything:** `es.exe` still isn't installed, so `tools/bench.ps1` has no Everything numbers. Everything's own process was 157 MB private earlier today, but its settings (whether it indexes sizes and dates) are unknown, so that isn't a fair comparison yet.

## What changed from the first run (worth checking)

The first real run had worst p95 46 ms (regex), 25 ms (`*.pdf`), and 515 ms for a path sort of `a`. Four fixes:

1. **Entries are renumbered into name order after each load** (`Index::compact_sorted`). Before, `by_name` pointed at entries scattered through every column, so each check was a cache miss. Now a search walks every column from front to back. This roughly halved every query. It also drops deleted entries and frees their memory, so it is the planned fix for v1 #15 once M2 deletes things.
2. **Regex terms use `regex_automata::meta` with a cache per search thread**, created in rayon's `map_init`. One shared `Regex` made all the threads fight over its cache pool. The `regex` crate is no longer a dependency.
3. **Wildcards first check their longest literal part** (`.pdf` for `*.pdf`) with a fast case-insensitive search, and only run the full wildcard match on names that pass.
4. **Path sort uses a folder ranking:** every folder's position among all folders sorted by full path, built once and cached in a `OnceLock`. Sorting then compares (folder rank, name) instead of building path strings. "Path" means folder, then name, like Everything's Path column.

## Design notes

- **Layout (`index.rs`):**
  - Columns: WTF-8 name arena, `name_off u32`, `name_len u16`, `parent u32`, `flags u8`. `size`, `mtime` and `ctime` are `Option<Vec<u64>>`, `None` until M4.
  - FRN lookup is a dense `Vec<u32>` per volume, indexed by MFT record number (the low 48 bits of the FRN). That's about 4 bytes per MFT record instead of a ~19-byte hash map entry.
  - Hard links: the first entry goes in that map, any more in `extra_links: HashMap<(vol, frn), Vec<u32>>`. Tested with a second name for one record.
- **No sequence-number check** on FRNs yet. The enum is one consistent snapshot, so it isn't needed in M1. M2 must handle a record being reused after a delete: either store the 16-bit sequence per entry (+2 bytes/entry) or trust journal order. Your call in review.
- **Case-insensitive matching:**
  - ASCII words use a `memchr2` scan for the first byte (lower or upper case), then an ASCII case-insensitive compare. That's exact for ASCII words, because non-ASCII name bytes are all ≥ 0x80.
  - Non-ASCII words lowercase the name on the fly (slower path, only when needed).
- **Ranking** is as in v1: an exact name, or the name plus one extension, comes first; then names that start with the first plain word; then everything else; name order within each group.
- **`size:`, `dm:` and `dc:` parse fully**, with every form in `QUERY-SYNTAX.md` and errors for bad values. They then return a clear "not indexed yet" error until M4. Sorting by size or date does the same.
- **`qf --direct`** checks for admin first and reads every fixed drive (or `--drive X:`). Non-NTFS drives are skipped and reported. A volume without a USN journal is **reported, not given one**: v1 created a journal, but that writes to the volume.
- **`qf --direct --bench FILE`** times queries in-process. This is the M1 engine benchmark; `tools/bench.ps1` covers the end-to-end comparison once the service exists.
- **Plain output is lossy for lone surrogates** (shown as U+FFFD). `--json` is too, for now. The wire and the index keep exact bytes.

## Not done in M1 (by plan or found)

- Live updates and snapshots are M2.
- **The cold first read of C: took 10 s** (2.9 s warm). That's the disk and MFT cache, not parsing. The M2 snapshot removes it from every start after the first.
- **Each drive is read one after another.** Reading C: and D: at the same time would save about 0.4 s. Left for M2.
- `Query` evaluates `ext:` before word terms, and path terms last. There's no cost-based term ordering beyond that.

## Open questions for Antigravity

1. Is renumbering into name order (`compact_sorted`) the right base for M2? Live inserts can't keep ids in name order, so M2 would keep new entries in a small pending list merged at search time, like v1, and re-compact past a threshold or when idle. Do you see a better approach?
2. Store the FRN sequence number per entry (+2 bytes) for M2, or trust journal order?
3. `--json` currently prints lone surrogates lossily. Should it emit `\udXXX` escapes (JSON allows them) so scripts get exact paths?
4. Anything in the matcher you'd change before M2 builds on it?
