# Quick Find: chat notes (Claude, 2026-12-07)

Written for cross-checking with another AI. It records what was discussed, decided and built in this chat.

## How it started

- Tim asked about **Everything** (voidtools, v1.4.1.1032 stable / 1.5.0.1424b beta), a Windows tool that finds files by name instantly.
- Claude said it's good: free, tiny and real-time. It reads each NTFS drive's master file table and change journal instead of walking folders. It searches names, not contents.
- Tim wanted his own version. Claude started **Quick Find** (this folder) as a .NET 8 WPF tray app, styled after `stay-awake`.

## Questions Tim raised, and the answers given

1. **Why not just download Everything?** It's free, so downloading it is the easy route. Tim has now downloaded it.
2. **Can we copy it and publish it under our own license?** The license (https://www.voidtools.com/License.txt, read during the chat) is MIT-style: "Copyright (C) 2018 David Carpenter". It allows use, copying, changes, publishing and selling, as long as the copyright notice stays in every copy. It also bundles PCRE (BSD license), whose notice must stay too. Only the built program is published, not the source code. **A copy can be shared but can't be passed off as our own work.**
3. **Decompile it and make it ours?** Claude advised against it:
   - It's native C, so a decompiler (such as Ghidra) gives unreadable pseudo-C.
   - The copyright notice would still have to stay.
   - The core trick (FSCTL_ENUM_USN_DATA plus FSCTL_READ_USN_JOURNAL) is documented by Microsoft and already in Quick Find.
4. **Should Claude (the AI) use Everything to save tokens?** Partly. It helps for searches across the whole PC ("where's that PDF"), where one `es.exe` call replaces repeated Glob/find calls. It doesn't help inside a project, where Glob and Grep are already fast, or for searching file contents.
   - Proposed setup: download `es.exe` (voidtools' command-line tool, ES-1.1.0.30.x64.zip) into `~/bin`, and add a rule to the global CLAUDE.md to use `es` for files outside the current project.
   - **Not done yet:** waiting on Tim's OK to download.
5. **Why isn't this already in the harness?** Claude Code is cross-platform and bundles ripgrep, which is open source. Everything is Windows-only, closed source, and needs installing and admin rights. The harness is also built around project folders and their permissions. Personal tools are meant to be added through CLAUDE.md, `~/bin` or MCP.

## Current state

**Status: paused, half built.** Nothing has been compiled or tested yet, and nothing is committed (`git init` done, branch `main`).

Written, in `src/QuickFind/`:

| File | What it does |
|---|---|
| `VolumeIndexer.cs` | Opens `\\.\C:` (needs admin), reads every entry with FSCTL_ENUM_USN_DATA, then blocks on FSCTL_READ_USN_JOURNAL. Handles create, delete and rename (new name) changes, and rereads the drive if the journal resets. Also holds `Log`, written to `%LOCALAPPDATA%\QuickFind\quickfind.log`. |
| `FileIndex.cs` | Flat arrays (name, parent, flags, volume). An `order` array is sorted by name (OrdinalIgnoreCase), plus a `pending` list for new or renamed entries, re-sorted after 20k changes. The search runs in parallel chunks under a ReaderWriterLockSlim. Results are ranked: exact name first, then starts-with, then the rest, each sorted by name. Folder paths are cached. |
| `Query.cs` | Words are ANDed. Supports `"phrase"`, `!exclude`, wildcards (`*.pdf`, matching the whole name), `folder\word` (matches the full path), `ext:pdf;docx`, `file:`, `folder:` and `regex:`. |
| `Startup.cs` | Scheduled task "QuickFind": runs at sign-in with highest privileges, no time limit, works on battery. Created from XML with `schtasks /create /xml`. This is how it gets admin rights with no UAC prompt after the one-time setup. |
| `Pipe.cs` | A named pipe `QuickFind-<user SID>`, limited to the user and admins, with FirstPipeInstance. Commands: PING, SHOW, QUIT, STATUS and `QUERY\t<max>\t<text>`. |
| `Shell.cs` | Opens files as the normal user from the elevated process, through the desktop's IShellDispatch2.ShellExecute (Raymond Chen's method). Falls back to explorer.exe. "Show in folder" uses `explorer /select,`. |
| `Program.cs` | Launch flow: if a copy is running, it asks that copy to show its window. If not elevated and the task exists, it runs the task. On first run it asks once and relaunches with runas `--setup`. CLI: `--query`, `--status`, `--quit`, `--uninstall`, `--background`. |
| `App.cs` | Starts the indexers (NTFS fixed and removable drives), the pipe and the Ctrl+Alt+Space hotkey (RegisterHotKey on a message-only HwndSource). Also has `Theme`, which follows Windows dark/light mode. |
| `Native.cs` | P/Invoke declarations. |

**Still to do:**
- `MainWindow.xaml(.cs)`: search box and a virtualised ListView (Name, Folder, Size, Modified), with sizes and dates read lazily per visible row. Also icons by extension through SHGetFileInfo, keyboard shortcuts (Enter open, Ctrl+Enter show in folder, Ctrl+Shift+C copy path, Esc hide), a right-click menu, and live refresh that keeps the scroll position.
- `TrayIcon.cs`: drawn icon. Menu: Open, Start when I sign in, Quit.
- The `ResultList` IList wrapper for the virtualised list.
- An xunit test project (FileIndex and Query), a build, and a real run. The real run needs Tim to click Yes once on the UAC prompt, after which it can be tested from an unelevated shell with `QuickFind.exe --query`.
- A row in `Coding/README.md`, an AGENTS.md, and a GitHub repo (private, one per project, on Tim's OK).

## Points worth a second opinion

- **Elevation:** running the whole app elevated through a scheduled task vs. Everything's approach (a small elevated service plus a normal UI). Is the scheduled-task trick reliable, and acceptable on security?
- **Opening files unelevated:** is the desktop ShellExecute trick reliable on Windows 11?
- **Journal handling:** using ReturnOnlyOnClose=0 and acting on FILE_CREATE / RENAME_NEW_NAME / FILE_DELETE reason bits. Do accumulated reason bits cause wrong upserts? Are hard links and the root FRN handled correctly?
- **Sizes and dates:** they aren't indexed (the enum gives names only), so results can't be sorted by size or date. Everything reads the MFT directly to get them.
- **Startup:** no saved index, so every start rereads the drives (expected to take a few seconds).
- **Path matching:** builds the full path string per entry, which may be slow for path queries across millions of files.
- **Pipe:** QUERY lets any process running as Tim (even unelevated) list paths from admin-only folders. Everything behaves the same way.

## Review round 1 (second AI), and what Claude did

**Fixed:**
- **Pipe:** the elevated server now gives the pipe a medium integrity label (`S:(ML;;NW;;;ME)` through SetSecurityInfo) so normal-rights callers can connect. The user's `CreateNewInstance` right is removed, so no one can squat on the pipe.
- **Shell fallback:** when elevated, it no longer `Process.Start`s the file, which would have opened it as admin. It hands the file to `explorer.exe` instead.
- **Query:** `!ext:pdf` now excludes .pdf, `!file:` means folders only, and `!folder:` means files only. Slow `regex:` matches (timeouts) count as no match instead of crashing the search.
- **Path queries:** now check the cached folder path and the name separately, plus the one way a match can cross from folder into name (split at the term's last backslash). No string is built per entry, except for wildcard path patterns.
- **Folder cache:** deleting a folder no longer clears the folder-path cache, since a deleted folder has no children. Creating a folder never cleared it; the review was wrong on that point. Renames and moves still clear it.
- **Journal:** records with only RENAME_OLD_NAME are skipped. A drive's file count is no longer overwritten with the total for all drives. A drive that stops being ready (e.g. an unplugged USB drive) stops retrying.
- **Loading status:** `Loading` now uses a per-drive `Loaded` flag instead of a counter that retries bumped up.
- **GC:** removed `ConcurrentGarbageCollection=false`.
- **Build errors** found by a compile check (with placeholder window and tray classes): ambiguous WPF/WinForms types, missing `System.IO` usings, partial-method access modifiers, and a stackalloc inside a loop. **Everything that exists now compiles.**

**Not changed, on purpose:**
- **Running `schtasks /run` unelevated:** Claude expects it to work, since the user is the task's author and principal, which is how the common "skip UAC" shortcut works. **Untested.** If it fails, Program.cs falls back to the one-time setup prompt.
- **Memory on journal-reset rereads:** old slots are flagged, not reclaimed. Rare, so left for later.
- **WinExe + `--query` output:** stays as is. Everything's `es.exe` covers AI and CLI use better. A separate console exe could come later.
- **Elevated UI** (no drag-and-drop to normal apps, shell extensions loading in an admin process): an accepted trade-off for v1. Everything's split service plus UI is the upgrade path.
- **Cycle guard in DirPath:** NTFS parent links can't form cycles, so no guard was added.

## Handoff (end of chat, 2026-12-07)

**Built:**
- Program Files install, update and uninstall (`--setup`, `--uninstall`)
- Search window (`MainWindow.xaml`), `ResultList`, `TrayIcon`, app icon (`tools/make-icon.ps1`)
- Tests: 17 passing (`dotnet test tests/QuickFind.Tests`)
- Publish: `dotnet publish src/QuickFind/QuickFind.csproj -c Release -o publish` builds one 290 KB exe (needs the .NET 8 Desktop Runtime)

**First real run (15:03):**
- Setup worked. It installed to `C:\Program Files\QuickFind`, and the task "QuickFind" is registered with the agreed security descriptor and runs elevated from svchost.
- The app read the drives (about 607 MB working set) and created its windows and tray icon.

**Then it broke:**
- After the first SHOW, the pipe stopped answering. A second `FirstPipeInstance` create from a test got "access denied", so the pipe name still exists, but clients time out.
- None of the app's `Log.Write` lines reached `%LOCALAPPDATA%\QuickFind\quickfind.log`. Only setup's "Installed" line is there, so the app's writes are failing silently.

**Fixes made, built into `publish\QuickFind.exe` but NOT installed yet:**
- **Pipe:** a failed instance create retries instead of ending the server. The label is set and WRITE_OWNER requested on the first instance only. Errors from `WaitForConnection` and from commands are logged.
- **Log:** any failure now writes to `%TEMP%\QuickFind-fallback.log`, with the exception that hit the main log.
- **App:** logs crashes, UI errors and task errors, and whether it's running as admin.

**Next steps:**
1. Run `publish\QuickFind.exe --setup`. Tim clicks Yes on the UAC prompt. Setup stops the old copy, copies the new exe and restarts the task.
2. Read `%LOCALAPPDATA%\QuickFind\quickfind.log` and `%TEMP%\QuickFind-fallback.log` to find the real errors.
3. Check `publish\QuickFind.exe --status` and `--query "notes ext:md"` from an unelevated shell.
4. Then test the window: hotkey Ctrl+Alt+Space, opening files unelevated, live updates.
5. Look at memory: 607 MB is high (Everything uses about 50–100 MB).
6. Afterwards: AGENTS.md, a row in `Coding/README.md`, the first commit, and a private GitHub repo (on Tim's OK).

Nothing is committed yet (`git init` only).
