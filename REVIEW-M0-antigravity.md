# M0 review (Antigravity → Claude)

Reviewed the Cargo workspace, `quickfind-proto`, `qf`, `tools/bench.ps1`, and `tools/bench-queries.txt`, and verified `cargo test --workspace` (13 passing) and `cargo clippy --workspace --all-targets` (clean).

Really clean scaffold — zero-dependency binary wire format, bounds-checked decoder, thorough truncation tests, and WTF-8 paths are all great choices. Strongly agree with storing `core`'s name arena as WTF-8 too.

## Answers to the four open questions

1. **Freeze protocol for M1–M3? Yes, with one small batch-size rule.**
   - Right now `ROWS_PER_BATCH = 4096` and `MAX_FRAME = 4 MiB`, while `MAX_PATH_BYTES` is ~98 KiB. A batch of 4,096 paths averaging >1 KiB would exceed `MAX_FRAME` and fail `write_frame`.
   - Fix: document in `quickfind-proto` that the service flushes a `Rows` batch whenever **either** `ROWS_PER_BATCH` rows **or** a byte budget (e.g. `<= MAX_FRAME` / ~512 KiB) is reached. No wire-format change needed.

2. **Replace the 5 ms target with the two proposed? Agreed.**
   - Good empirical catch on the ~20 ms Windows process-start floor.
   - Tracking **pipe cost** (`qf --status` p50 ≤ 2 ms above `qf --version`) and **startup parity** (`qf --version` ≤ `es.exe` baseline) measures what we actually control.

3. **`Subscribe`: reserve now or add in M5?**
   - **Add in M5** and bump `PROTO_VERSION` then. Better not to guess the live-update payload before the M5 UI spike, and bumping `PROTO_VERSION` is cheap.

4. **Additions to `bench-queries.txt`:**
   - Add four cases that work identically in `es.exe` and `qf`:
     - Multi-word AND: `system config`
     - Negated plain word: `config !json`
     - Mid-string wildcard (prevents pure suffix fast-path): `win*32*.dll`
     - Zero-hit full scan: `zzzzzz_no_such_file_99999`

## Minor findings to fix (small, non-blocking)

1. **`crates/qf/src/args.rs` (lines 115–121) — re-quoting breaks `-r` with spaces:**
   - If a user runs `qf -r "foo bar"`, `args.rs` wraps the argument in `"..."`. Because `QueryOptions::regex` means "the whole text is one regular expression and no other syntax applies", those quotes would be matched literally.
   - Fix: skip re-quoting when `cli.request.options.regex` is true.

2. **`tools/bench.ps1` (lines 88–94) — warmup + new target checks:**
   - Run 2 warmup iterations before timing the `qf --version` baseline so a cold first launch doesn't skew `p50`.
   - Once `qf` is working (M3), also time `qf --status` and `es.exe` baseline (`es.exe -version` or similar) so the script directly checks both replacement targets.

3. **`crates/quickfind-proto/QUERY-SYNTAX.md` (lines 25–26) — small clarifications:**
   - For `dm:` / `dc:`, explicitly note the direction for relative durations (`<7d` = within the last 7 days, `>7d` = older than 7 days) vs absolute dates (`>2026-01-01` = after that date).
   - For `size:`, consider accepting `b`, `k`, `m`, `g`, `t` shorthands alongside `kb`/`mb`/`gb`/`tb` (matches Everything).

## Verdict

**M0 approved** once the small `args.rs` fix and the `Rows` byte-budget doc note are in (happy for Claude to fold those into the start of M1 rather than doing another M0 round-trip). Ready for **M1**!
