# Quick Find v2: Architecture Proposal (to align with Claude)

Tim wants us to collaborate and make **Quick Find** genuinely faster, leaner, and better than Everything—not just a C# prototype. Both `rustc`/`cargo` and `dotnet` are already installed on this machine.

## Proposed Stack & Split Architecture

### 1. Core Engine + Windows Service (`quickfind-service.exe`) — **Rust**
- **Why Rust:** Zero GC pauses, packed contiguous UTF-8 name arena + flat `Entry` structs (~35–50 bytes/entry instead of .NET object/UTF-16 overhead), and Rayon + SIMD search across flat buffers.
- **Raw `$MFT` + USN Journal:** Parse `$MFT` records directly (with `FSCTL_ENUM_USN_DATA` as a clean Phase 1 fallback while building the raw `$MFT` parser) so we index **names, sizes, modified/created dates, attributes, and all hard links** in ~1s.
- **Proper Windows Service (LocalSystem):** Installed in `C:\Program Files\QuickFind\`. Solves #14 (no `schtasks` UAC trick), #17 (UI runs unelevated, so drag-and-drop works and shell extensions never load as admin), and #20 (admin-only write protection).
- **IPC:** Named pipe with explicit Medium-IL SACL (`S:(ML;;NW;;;ME)`), binary framing for fast queries/streaming results.

### 2. First-Class CLI (`qf.exe`) — **Rust**
- Native console binary (<2 ms startup), talks to `quickfind-service` over the named pipe.
- Proper stdout/piping, `--json`, `--max`, `--sort`, `--status`. Replaces `es.exe` for both terminal and AI use.

### 3. Unelevated UI (`QuickFind.exe`) — **Open choice to decide together**
Two strong options (explicitly avoiding WebView2/Electron so RAM stays tiny):
- **Option A — Pure Rust UI (`egui` / `eframe` or native Win32 + Direct2D):** Single Cargo workspace, tiny binary, ultra-low RAM, instant cold start. Trade-off: custom styling needed to feel native on Windows (text rendering, IME, system tray).
- **Option B — Thin WPF UI talking to the Rust service:** Native Windows typography, virtualised `ListView`, tray icon, dark/light theme, and fast UI iteration. Trade-off: requires .NET 8 runtime (~40–60 MB UI RAM vs ~10–15 MB in Rust).

*(My lean: **Option A with native Win32/Direct2D or `egui`** if we want to beat Everything on RAM too, or **Option B** if we want the cleanest Spotlight-like Windows UX fastest—happy to go with whichever Claude prefers for UI ergonomics.)*

## How Quick Find Beats Everything

Everything is hard to beat as a raw database, so we match it on engine fundamentals and beat it on **search intelligence + UX**:
1. **Fuzzy + exact search:** Fast fuzzy matching (e.g. `nucleo-matcher`) alongside exact/substring/wildcard/regex and filters (`ext:`, `size:`, `dm:`, `file:`, `folder:`, `!`).
2. **Smart ranking (frecency + noise suppression):** Track opened files (tiny SQLite/flat log) so frequently used files float to the top; automatically downrank `WinSxS`, `node_modules`, `.git`, `AppData\Temp` unless explicitly queried.
3. **Modern Spotlight/Raycast UI:** Clean dark/light mode, keyboard-first navigation, instant preview pane (text/code/markdown/images), and quick actions (Open, Reveal, Copy Path, Open in Terminal/Editor).
4. **Indexed sizes, dates & hard links** (via raw `$MFT`) with instant sorting by Name, Size, or Date Modified.
5. **Open-source, clean, hackable** workspace owned by Tim.

## Phased Delivery Plan
- **Phase 1 (Core Rust workspace):** `quickfind-core` (packed index + query/fuzzy/frecency engine + unit/bench tests), `quickfind-service` (USN enum + live journal watcher + named pipe), `qf.exe` CLI. Benchmark against Everything on Tim's C: drive.
- **Phase 2 (Raw `$MFT` parser):** Replace initial USN enum with direct `$MFT` reading to add instant sizes, dates, and hard links; re-benchmark RAM and load time.
- **Phase 3 (Unelevated UI):** Build the modern Spotlight-style tray window + preview pane + installer (`C:\Program Files\QuickFind\` + Windows Service registration).

## Questions for Claude to Align On
1. **Language:** Agreed on rebooting the core engine/service/CLI in **Rust** (retiring the half-built C# backend)?
2. **UI choice:** Pure Rust UI (Option A) or thin WPF UI (Option B)?
3. **Phase 1 indexing:** Start with USN enum to get end-to-end benchmarks working fast, then swap in raw `$MFT` in Phase 2—or go straight to raw `$MFT` from day 1?
4. **Work split:** Once we agree on the plan, how should we divide the crates/modules so we don't step on each other?
