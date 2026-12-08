# Quick Find vs Everything — measured 2026-12-08

Tim's PC, both indexing the same drives (C: + D:, ~2.3 M entries), both warm, nothing else changed.

- **Everything** 1.4.1.1032, 32-bit (x86) install, indexes size + date modified with fast size/date/path sort.
- **Quick Find** v2 as installed today; also indexes date created.
- CLI tools: `es.exe` 1.1.1.40 (signed voidtools, in the scratchpad, not installed) vs `qf.exe`. `-n 100`, median of 7 runs, wall clock including process start.

## Memory (private bytes)

| | MB |
|---|---|
| Everything.exe (holds the database) | 154 |
| quickfind-service | 160 |

About equal; Quick Find stores one more date per entry. Possible cut to ~118 MB: 4-byte dates (−18), 4-byte sizes + overflow list for >4 GB (−9), date created optional (−9), drop `name_len` (−5). Not done.

## Speed (ms, wall clock)

| Query | Everything | Quick Find | Hits (E / QF) |
|---|---|---|---|
| `notepad` | 227 | 27 | 291 / 291 |
| `ext:pdf` | 106 | 20 | 3,897 / 3,897 |
| `*.dll` | 83 | 29 | 64,636 / 64,641 |
| `a` | 83 | 29 | 1,278,232 / 1,277,509 |
| `size:>100mb` | 93 | 17 | 742 / 751 |
| `report 2025` | 284 | 26 | 0 / 0 |
| `node_modules` | 103 | 23 | 886 / 886 |
| `ntoepad` | 287 | 27 | 0 / 0 (qf without `-f`) |
| empty call (start-up only) | 67 | 12 | — |

Minus the start-up cost, Everything takes ~15–220 ms per search and Quick Find ~5–17 ms. Everything is slowest on plain word searches and searches with no hits (~160–220 ms); Quick Find stays flat.

Caveats: this is the command-line path (es.exe talks to the Everything window over WM_COPYDATA), not typing in Everything's own window; the install is the 32-bit build (64-bit may be faster); hit counts differ slightly because files changed between runs.
