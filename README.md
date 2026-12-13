# Quick Search

Instant NTFS file and folder search for Windows, written in Rust.

Quick Search indexes every file, folder, hard link, size, and timestamp straight from the raw NTFS `$MFT` and follows live changes through the USN journal. A lightweight LocalSystem background service holds the index in memory and answers queries over a secured local named pipe; both the native Win32 search window (`quicksearch.exe`) and the CLI (`qs.exe`) run completely unelevated.

## Architecture

| Crate | Binary / Role |
|---|---|
| `quicksearch-core` | Columnar in-memory index, raw `$MFT` parser, USN journal watcher, atomic xxHash3 snapshot, query engine (exact, wildcard, regex, metadata filters, noise downranking, fuzzy + transposition typo matching) |
| `quicksearch-proto` | Zero-dependency binary wire protocol (v2) with WTF-8 path preservation |
| `quicksearch-client` | Shared pipe client, per-user frecency table (`%LOCALAPPDATA%\QuickSearch\frecency.tsv`), client-side pin confirmation |
| `quicksearch-service` | `quicksearch-service.exe` — LocalSystem Windows service, secured named pipe (`\\.\pipe\QuickSearch`), `--install` / `--uninstall` |
| `qs` | `qs.exe` — fast unelevated CLI for terminal & script searches |
| `quicksearch-ui` | `quicksearch.exe` — native Win32 search window (`LVS_OWNERDATA` virtual list), preview pane, system tray, global hotkey (`Alt+Space`), Settings screen, Explorer context menu & drag-out |

## Install

Download **`QuickSearch-*-setup.exe`** from the [latest GitHub release](https://github.com/TimWJT/quick-search/releases/latest) and run it (admin permission is required to install the read-only `QuickSearch` indexing service). It installs to `C:\Program Files\QuickSearch\`, optionally adds `qs.exe` to your `PATH`, and launches Quick Search.

Installed copies automatically check GitHub Releases for updates once a day (or on demand via **Check for updates** in the tray menu) and verify the ECDSA P-256 signature before installing.

## Build from Source

Requires Rust 1.85+ (Windows x64):

```powershell
cargo build --release
```

Install and start the service (run in an **elevated / admin PowerShell**):

```powershell
.\target\release\quicksearch-service.exe --install
```

This copies `quicksearch-service.exe`, `qs.exe`, and `quicksearch.exe` into `C:\Program Files\QuickSearch\` and registers the `QuickSearch` Windows service. It starts on demand, not with Windows: the window starts it when it opens and stops it on tray Quit, and `qs` starts it if it isn't running.

To uninstall (admin PowerShell):

```powershell
.\target\release\quicksearch-service.exe --uninstall
```

## Usage

### Search Window (`quicksearch.exe`)

Launch `C:\Program Files\QuickSearch\quicksearch.exe` (or `--tray` to start minimized to the tray).

- **Global hotkey:** `Alt+Space` opens and closes the window (falls back to `Ctrl+Alt+F`, then `Ctrl+Alt+Space`, if another app owns it). Change it in **Settings → Shortcut**.
- **Settings** (⚙, `Ctrl+,` or the tray menu): theme (dark, light, match Windows) and accent colour, row size, preview pane, columns, the type filter bar (order, which types show), folders never shown in results, typo tolerance, hidden files, startup and tray options, sounds, and every keyboard shortcut.
- **Type filters:** All, Images, Files, Folders, Documents, Code, Video (plus Audio, Archives, Apps if turned on), with result counts; `Alt+1`..`Alt+9`. The **Filter** button adds Modified and Size filters.
- **Open:** `Enter` (or double-click) · **Show in folder:** `Ctrl+Enter` (or right-click) · **Open terminal here:** `Ctrl+Shift+T` · **Properties:** `Alt+Enter` · **Open result #1–#9:** `Ctrl+1`..`Ctrl+9`
- **Copy:** `Ctrl+C` (full path, or double-click the folder) · `Ctrl+Shift+C` (folder path) · `Ctrl+Shift+N` (file name)
- **Moving around:** `Ctrl+L` (search box) · `Ctrl+Tab` / `Ctrl+Shift+Tab` (next / previous result) · `Space` (show / hide preview) · `↑` / `↓` in an empty box (past searches) · `Esc` (clear search, then filters, then hide)
- **Undo / redo:** `Ctrl+Z` / `Ctrl+Y` for the search, filters and settings · **Size:** `Ctrl+plus` / `Ctrl+minus` / `Ctrl+0`
- **Shift+right-click:** Explorer's own menu; drag rows into Explorer or other apps.

### Command Line (`qs.exe`)

Works from any unelevated terminal:

```powershell
qs notepad.exe
qs "annual report" ext:pdf;docx !draft
qs size:>100mb --sort size-desc -n 10 --json
qs dm:today --sort dm-desc --stats
qs dc:<7d ext:rs
qs -f ntoepad            # fuzzy + transposition typo matching
qs --status              # service health, memory, and drive status
```

Full query syntax is documented in [crates/quicksearch-proto/QUERY-SYNTAX.md](crates/quicksearch-proto/QUERY-SYNTAX.md).

## Security & Notes

- **Pipe security:** Local-only (`PIPE_REJECT_REMOTE_CLIENTS`), Medium integrity (`S:(ML;;NW;;;ME)`), DACL `SY`/`BA`/`AU`, `FILE_FLAG_FIRST_PIPE_INSTANCE` anti-squatting on the service side and a pipe-owner check on the client side (refuses a pipe not owned by `SYSTEM` or `Administrators`, so a program squatting the name while the service is stopped can't feed fake results), client `SECURITY_IDENTIFICATION` (no impersonation), read-only protocol with capped query/regex/result limits.
- **Snapshot security:** Stored in `%ProgramData%\QuickSearch\index.qfi` with explicit non-inherited `SYSTEM` + `Administrators` ACL, owner verification, atomic temp+rename writes, xxHash3 checksum, and full bounds validation on load.
- **Per-user privacy:** Open history (`frecency.tsv`) stays in `%LOCALAPPDATA%\QuickSearch\` and is never sent to or stored by the service.
- **Multi-user PCs:** The service indexes all NTFS drives as `SYSTEM`, and every signed-in user can query it. So any account on the PC (including a guest or a second user) can see the **names** of every file on every drive, including files in other users' profiles and admin-only folders. It can't read their contents. Everything works the same way. Fine for a one-person PC; on a shared PC, don't install it, or limit the pipe DACL to one user.
- **Open files:** Sizes of files currently held open for writing (e.g. active logs or databases) update in the index once the handle closes, matching NTFS USN journal semantics and Everything.
- **Memory:** about 55 bytes per file (≈128 MB for 2.3 M files). Sizes are exact up to 1 TiB; dates are kept to the second (1970–2106). Turning off date created saves about 9 MB more: run `quicksearch-service --date-created off` in an admin terminal (it restarts the service; `dc:` and sorting by date created then stop working). `--date-created on` turns it back on and rereads the drives once.
- **Non-NTFS drives:** FAT32, exFAT, and drives inaccessible to `SYSTEM` (such as per-user virtual cloud drives) are skipped and listed in `qs --status`.

## License

Copyright (c) 2026 TimWJT. All rights reserved. The source is public to read and review; see [LICENSE](LICENSE).
