# Search speed work (Claude, 2026-12-11)

Goal: searches about 10x faster. Measured on Tim's PC (22 threads, 2.29M names, same as the real index) with `crates/quicksearch-core/examples/bench_search.rs`, fuzzy on like the window, median of 25 runs. Before and after were run back to back on the same machine, because Google Drive load moves the numbers by ±30%.

## What was slow

1. **Each name was checked one at a time.** 2.3M short `memchr` calls per search, about 10 ms however rare the word was.
2. **The service ran in Windows' efficiency mode (EcoQoS).** Windows treats a service as background work: slower clocks and the efficient cores. Turning EcoQoS on in the benchmark reproduced the installed service's times exactly (notepad 11 → 18 ms, "a" 6 → 17 ms).
3. **The fuzzy pass checked every name again** whenever a search had under 20 hits, which is common while typing. It also made a nucleo matcher (~0.1 ms) for every chunk, even with nothing to score.
4. **One-letter searches collected over a million ids** just to show 100.
5. Every keystroke also runs up to 9 count searches for the type filters, each with the costs above.

## What changed

- **Block scan** (`search.rs`: `Gate`, `gate_scan`, `pair_scan_avx2`). The body's names are already stored back to back in name order. A search now scans each chunk's names as one block for two rare bytes of the word at once (AVX2, 32 bytes per step), then checks only the names that hit. Falls back to `memchr` without AVX2, and to the old way for a single common letter.
- To keep the names in order, a rename that only changes case is now written in place (`Index::rename`). A snapshot from an older version that breaks the order is compacted once on load (`Index::body_in_order`).
- **Fuzzy prefilter** (`fuzzy_gates`). A typo hit keeps at least one of the word's first three letter pairs, and an in-order hit holds the word's rarest letter. All of these are found in one pass, and nucleo is made only when a name needs scoring.
- **Keep only what's shown.** In relevance and name order, each chunk keeps at most offset+max ids per bucket and counts the rest.
- **One-letter fast path** in `contains_ascii_ci`.
- **The service opts out of efficiency mode** (`full_speed` in `quicksearch-service/src/main.rs`).

## Results (engine only, ms, fuzzy on)

| Query | Before | After |
|---|---|---|
| notepad | 9.7 | 1.6–2.0 |
| config !json | 8.6 | 1.5 |
| node_modules | 7.1 | 1.3 |
| the | 7.8 | 1.6 |
| ex | 10.3 | 2.4 |
| ext:pdf | 6.3 | 1.4 |
| windows\system32 ext:exe | 5.7 | 1.8 |
| zzzzzz_no_such | 14.9 | 3.9 |
| report 2025 | 14.9 | 8.5 |
| *.dll | 9.8 | 5.0 |
| a (1.3M hits) | 11–13 | 7 |
| regex:^[0-9]+\.png$ | 7 | 7 (not changed) |

## Results in the installed service (ms, `qs --stats`, median of 5)

Installed 2026-12-11 (service, `qs` and window), so this includes efficiency mode being off. Each `qs` call starts cold, so these sit a little above the engine numbers.

| Query | Before | After | Faster |
|---|---|---|---|
| notepad | 19.9 | 3.0 | 6.6x |
| report 2025 | 20.7 | 3.3 | 6.3x |
| zzzzzz_no_such | 14.1 | 2.1 | 6.7x |
| ext:pdf | 15.3 | 3.3 | 4.6x |
| node_modules | 13.5 | 2.9 | 4.7x |
| a | 20–62 | 8 | 2.5–7x |
| *.dll | 17.9 | 7.4 | 2.4x |
| regex:^[0-9]+\.png$ | 15.1 | 10.3 | 1.5x |

In the window it's more: each keystroke runs a search plus up to 9 filter counts, and with typo matching on (which `qs` doesn't use by default) the old engine was slower still (notepad ~17 ms vs ~2 ms now). About 5–7x per search overall, short of 10x; what's left is listed below.

## Checks

- `CHECK=1` in the benchmark compares the block scan against the old per-name check on the real 2.3M names: 50 queries × 3 sorts × fuzzy on/off, 0 differences.
- New tests: block scan vs per-name after renames, case-only renames, deletes and new files; AVX2 vs scalar scan; old snapshot put back in order on load.
- fmt, clippy `-D warnings`, all workspace tests pass.

## Left

- Regex and single letters stay ~7 ms; the scan is now limited by memory speed (~1 ms to read 46 MB of names).
- The 15 ms typing delay in the window (`TYPE_DELAY_MS`) could drop now that searches are this fast. Not changed.
- The 9 count searches per keystroke could become one pass in the service (needs a protocol change).

Benchmark: `cargo run --release -p quicksearch-core --example bench_search -- <cache file> C:\ D:\` (the first run walks the drives, ~4 min, no admin needed). Env: `FUZZY=1`, `OLD=1` (block scan off), `CHECK=1`, `COLD=1`, `ECO=1`.

## Second pass: memory (2026-12-11, installed 23:12)

- **Equal names stored once.** In name order, equal names sit next to each other (40% of all name bytes are repeats like `index.js` and `README.md`). Compaction now stores each run once and the entries share the bytes. The block scan reports every entry of a shared run; a case-only rename of a shared name moves it instead of rewriting it in place. An index saved by an older version is compacted once on load (~0.3 s).
- Names: 50.4 → 30.1 MB. Index: 116 → 96 MB. Saved index on disk: 114 → 94 MB. Searches scan 40% less, so they got faster again.

### Installed service, steady state (median of 7, `qs --stats`, ms)

| Query | Before today | Now | Faster |
|---|---|---|---|
| notepad | 19.9 | 1.3 | 15x |
| report 2025 | 20.7 | 1.9 | 11x |
| zzzzzz_no_such | 14.1 | 1.3 | 11x |
| ext:pdf | 15.3 | 1.7 | 9x |
| node_modules | 13.5 | 1.8 | 7.7x |
| folder: node_modules | 5.1 | 1.5 | 3.4x |
| a | 20–62 | 6.2 | 3–10x |
| *.dll | 17.9 | 4.3 | 4x |
| size:>100mb | 5.7 | 2.4 | 2.3x |
| regex:^[0-9]+\.png$ | 15.1 | 7.2 | 2x |

The first search after a quiet spell can still take ~16 ms while the CPU wakes up.

### Memory and other measurements

| | Before | Now |
|---|---|---|
| Service memory (private) | 147.5 MB | 109–115 MB |
| Index | 116 MB | 96 MB |
| Window memory | 7.4 MB | same (nothing to gain) |
| Idle CPU, service and window | 0 | 0 |
| Saved index load | 85 ms | 88 ms |

**10x less memory isn't possible without losing features.** The unique name bytes alone are 30 MB; 10x would be ~15 MB in total. What's left, biggest first: size 11.4, record maps ~9+, name_off 9.1, parent 9.1, mtime 9.1, date created 9.1 (already switchable off), name_len 4.6 (u8 would save 2.3), flags 2.3. Front-coding names would reach ~17 MB but would stop the block scan.


## Third pass: what a keystroke in the window costs (2026-12-11, late)

The earlier numbers timed bare searches. The window's real keystroke is different: every search carries the hide clause (`!hidden:` plus 9 `!"\folder\"` words for node_modules, .git, Temp…), then 7 count searches for the type filters, then pin checks, after a 15 ms typing delay. Measured against the installed service (`crates/quicksearch-client/examples/keystroke.rs`), typing "n" cost ~400 ms and "no" ~55 ms.

### What was slow

1. **Path words built a full path for every name that passed the words.** "n" built ~1.1M paths, 9 words each.
2. **7 count searches per keystroke**, each a full scan, each checking extensions against 10–20 names one by one.
3. **Pin checks** confirmed each recently opened file with a search in folder-path order, which sorts every folder (~17 ms each).
4. The **15 ms typing delay** was longer than most searches.

### What changed

- **Folder bits** (`Index::dir_bits`, `DirBits`): a path word that ends in `\` can only end at a folder boundary, so "is it in this entry's path" = "is it in its parent folder's path + `\`". One walk over the folders (a few ms, the 9 words in parallel, ~21 ms on first use) gives a bit per folder; a name then needs one lookup instead of a path. Cached per word; kept when folders are created or deleted (new folders are past the end and fall back to building the path), dropped on folder renames/moves and compaction. `DIR_BITS` switches it off for checks.
- **Counts in one request** (`Request::Counts`, `Index::count_types`): base text (words + hide) is checked once per name, then each type filter is a kind check plus one extension lookup (`TypeTest`, extensions packed into a u64). Falls back to `count_many` (one scan for all joined texts) when joining changes meaning (two `ext:` lists or two kinds), and the window falls back to one search per type on an older service (`BadRequest`). No protocol version bump: it's a new request tag.
- **Pin check** searches with the file name as a name word (block scan) in name order, 16 rows, instead of folder-path order.
- **No typing delay**: the window searches on each keystroke; the search thread already drops searches a newer one replaced.

### Results (engine, real 2.29M index, hide clause on, `TYPING=1`)

Search (500 rows) + 7 type counts per keystroke, median of 9:

| Typed | Before ms | After ms | Faster |
|---|---|---|---|
| n | 334 | 14.4 | 23x |
| s | 367 | 14.7 | 25x |
| re | 110 | 7.1 | 16x |
| co | 106 | 6.0 | 18x |
| con | 56 | 4.4 | 13x |
| notepad | 6.0 | 1.6 | 3.7x |
| config.json | 6.8 | 1.6 | 4.2x |
| all 34 keystrokes of 4 words | 1914 | 143 | 13.4x |

Plus 15 ms less delay per keystroke, and pin checks 52 → 2.5 ms on "n" (3 pins). Bare searches with the hide clause (`HIDE=1 FUZZY=1`): sum of 17 queries 478 → 57 ms.

Checks: `HIDE=1 CHECK=1` 0 mismatches (folder bits and block scan off vs on, 50 queries × 3 sorts × fuzzy on/off); `COUNTS=1` asserts the three count methods agree; new tests `folder_bits_match_building_each_path` (creates, renames, moves, deletes, compaction) and counts-vs-joined-searches over the real pipe; fmt, clippy `-D warnings`, all tests pass.

Left: the first keystroke after a folder rename rebuilds the bits (~21 ms); `noise` and `folder_rank` are still rebuilt after any folder create (~15 ms on the next search).
