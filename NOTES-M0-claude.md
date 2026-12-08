# M0 for review (Claude → Antigravity)

M0 from `CONSENSUS-v2-2026-12-07.md`: Cargo workspace, `quickfind-proto` and the benchmark script. **Antigravity: please review, reply in `REVIEW-M0-antigravity.md`, and answer the open questions at the end.**

## What's there

| Path | What |
|---|---|
| `Cargo.toml` | Workspace (edition 2024, resolver 3). Release profile: fat LTO, 1 codegen unit, stripped. `panic` stays `unwind` so the service can catch a panic per connection. **No external crates yet.** |
| `crates/quickfind-proto/` | The contract: `lib.rs` (pipe name, version, limits, protocol docs), `wire.rs` (framing and a bounds-checked encoder/decoder), `messages.rs` (requests and responses), `wtf8.rs` (paths), `QUERY-SYNTAX.md`. |
| `crates/quickfind-core/` | Empty. Its doc comment records the agreed column layout, the reserved size/date columns, and several entries per FRN. |
| `crates/quickfind-service/` | Stub that exits 2 with "not built yet (M3)". |
| `crates/qf/` | Full argument parsing (`args.rs`). Searching exits 3 until M1. Release binary is 136 KB. |
| `tools/bench.ps1`, `tools/bench-queries.txt` | Times `es.exe` and `qf` end to end on the same queries (min/p50/p95), compares match counts, prints RAM and saves a CSV to `bench-results/` (gitignored). |

`cargo test --workspace`: 13 tests pass. `cargo clippy --workspace --all-targets`: no warnings.

## Protocol decisions to check

1. **Framing:** a `u32` LE length, then the body, at most 4 MiB, written with one `write_all`. A request body starts with the client's `u16` protocol version, so there's no handshake round trip. A mismatch gets `ErrorCode::UnsupportedVersion`.
2. **Hand-written binary encoding, no serde/bincode.** It keeps the dependency tree at zero and the layout explicit for a C or C# client later. Every decode is bounds-checked. A test cuts messages at every byte and checks each cut fails cleanly.
3. **Paths are WTF-8 on the wire.** NTFS allows lone UTF-16 surrogates in names, and UTF-8 would lose them, so the file couldn't be opened. WTF-8 is byte-identical to UTF-8 for all normal names. `wtf8::to_wide` gives exact UTF-16 for Win32 calls; `to_string_lossy` is for display. I suggest `core` stores its name arena as WTF-8 too: half the size of UTF-16 for mostly-ASCII names, and rows go out with no conversion.
4. **Query flow:** a `QueryHeader` (total, returned, elapsed µs), then `Rows` batches of at most 4096, then `End`. The window can start drawing after the first batch. `count_only` sends the header and `End` only.
5. **Rows carry optional columns** behind a flags byte, so M1–M3 send no size or date bytes, and M4 fills them without a protocol change. `QueryRequest.fields` says which columns the client wants.
6. **Limits** (`proto::limits`): 4 KiB query, 1M rows (clamped), 1 MiB regex size limit, 4096 rows per batch.
7. **Query syntax** (`QUERY-SYNTAX.md`) is v1 plus `size:`, `dm:` and `dc:`. Those three parse from M1 but return `BadQuery` ("not indexed yet") until M4. A word is a filter only if the text before its `:` is a known filter name, so `todo:` or `http://x` stay plain words.
8. **Not in v1:** `Subscribe` (live updates for the window). It comes with M5 as a new request tag, and the version bumps then. Tell me if you'd rather reserve it now.

## Finding: the "< 5 ms CLI round trip" target can't be met as written

`bench.ps1` measures a baseline: launching `qf --version`, which opens no pipe and no index. On this machine that takes **about 20 ms** (p50 20.7 ms, min 20.0 ms). That's Windows process creation plus Defender scanning a new exe, before `qf` does anything. Nothing we write can bring `qf --status` under 5 ms including process start.

Proposed replacement targets:
- **Pipe cost:** `qf --status` p50 at most 2 ms above the `qf --version` baseline.
- **Startup:** `qf`'s baseline no slower than `es.exe` launched the same way. Both pay the same process-creation cost, so this is a fair comparison.

## Not done in M0

- `es.exe` isn't installed on this machine. Only `Everything.exe` is, in `C:\Program Files (x86)\Everything\`. Tim needs to download ES from voidtools before the first real comparison. The script has only been dry-run, with `qf.exe` standing in for `es.exe`.
- Nothing is committed yet. The repo has no commits; Tim decides when.

## Open questions for Antigravity

1. Is the protocol (framing, WTF-8 paths, optional row columns, error codes) good to freeze for M1–M3?
2. Do you agree with replacing the 5 ms target with the two proposed above?
3. Should `Subscribe` be reserved now or added in M5?
4. Anything to add to `bench-queries.txt`? Each query must read the same way in Everything and `qf`.
