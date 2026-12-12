# Quick Search vs Everything — measured 2026-12-12

Tim's PC, same drives (~2.3 M entries), both warm. Quick Search = branch `on-demand-service` (2.2.0 + on-demand service) as installed today. Everything 1.4.1.1032 (32-bit install). `tools\bench.ps1`, 20 runs per query, wall clock including process start; `es.exe` 1.1.0.30 x64 (signed voidtools, scratchpad, not installed). Raw output: `bench-results\bench-2026-12-12-everything.txt`.

## Speed (median ms, including ~22 ms / ~16 ms process start for es / qs)

| Query | Everything | Quick Search |
|---|---|---|
| notepad.exe | 35 | 18 |
| readme | 38 | 19 |
| *.pdf | 26 | 19 |
| ext:dll | 26 | 20 |
| ext:png;jpg | 27 | 24 |
| kernel !ext:dll | 38 | 20 |
| windows\system32 ext:exe | 81 | 19 |
| folder: node_modules | 27 | 19 |
| file: config | 34 | 20 |
| regex:^[0-9]+\.png$ | 92 | 24 |
| a (1.2 M hits) | 32 | 26 |
| system config | 38 | 20 |
| config !json | 36 | 20 |
| win*32*.dll | 27 | 20 |
| zzzzzz_no_such_file_99999 | 30 | 18 |

Start-up alone: `es -version` 22 ms, `qs --version` 16 ms, pipe round trip 0.5 ms. Minus start-up, Everything takes ~4–70 ms per search and Quick Search ~2–10 ms. Biggest gaps: path words (81 vs 19) and regex (92 vs 24).

Totals differ slightly on most queries (files changed between runs, and small syntax differences: `windows\system32` 725 vs 865, `win*32*.dll` 47 vs 43). Not looked into.

## Memory

| | Everything | Quick Search |
|---|---|---|
| In use, RAM (working set) | 149 MB | ~100 MB (59 MB at bench end, partly still trimmed) |
| Reserved (private bytes) | 142 MB | 107 MB |
| Idle 10+ min, RAM | 149 MB (no trim) | 3.7 MB |
| App quit | 0 + 2.5 MB helper service | 0 (service stops) |
| Window / tray part | (same process) | 8 MB private |

## Not measured

Typing in each app's own window (es talks to Everything's window over WM_COPYDATA, so this is the command-line path only), and first search after starting from closed (Quick Search measured 0.2–0.7 s; Everything's cold start not timed).
