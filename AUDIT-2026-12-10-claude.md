# Quick Search full audit (Claude, 2026-12-10)

Covers `main` at `3fb63b0` (2.1.0 + file actions, resizable columns, Settings search). Earlier audits already covered the service, pipe, snapshot and release path; this one re-checks those for changes and goes through what's new since 2.0.

## Checks run

- `cargo clippy --workspace --all-targets -D warnings`: clean.
- `cargo test --workspace`: 95/95 pass (unelevated).
- `cargo fmt --all --check`: clean.
- Working tree clean, nothing unpushed. `cargo audit` isn't installed, so dependencies weren't scanned.
- Service, core, client, `qs` and installer: unchanged since the 2026-12-08 audit apart from the `hidden:` filter (small, tested).

## Findings

### High

1. **Ctrl+V in the search box can copy or move files somewhere you didn't pick.** If the clipboard holds files (Explorer's Copy or Cut puts only files on it, no text), Ctrl+V in the search box doesn't paste text: it pastes the files into the folder of the selected result, or the **top** result when nothing is selected (`ui.rs:3280`, `paste_files` at `ui.rs:2759`). With an empty box the top row is a recent file. So: cut a file in Explorer, open Quick Search, press Ctrl+V to paste a name, and the file is **moved** into some other folder with no question asked. A toast says where, and Explorer's Ctrl+Z undoes it, but it's easy to miss.
   Fix: in the search box, Ctrl+V should never paste files. In the list, only paste when a row is actually selected (no top-row fallback), and ask first for a cut (move).

### Medium

2. **Default hotkey Alt+Space takes over Windows' own shortcut.** Alt+Space opens every window's system menu (Move, Size, Minimize, Close). Registering it globally breaks that in all apps, and it clashes with PowerToys Run. Fine if you chose this on purpose; otherwise consider Ctrl+Space or Alt+Shift+Space for new installs.
3. **After a cut-and-paste the files stay on the clipboard.** Explorer clears the clipboard after pasting cut files. Here it stays, so a second Ctrl+V tries to move files that are already gone and shows "Couldn't paste there".

### Low

4. **Past searches can't be turned off or cleared.** The last 30 searches are saved in plain text in `searches.txt` next to `window.ini`. There's no switch in Settings and no "Clear" button.
5. **Ctrl+C with nothing selected copies the top result.** Harmless, but it also puts that file on the clipboard, which feeds finding 1.
6. **Still open from earlier audits:** the update installer is written to `%TEMP%` and run later (small swap window); tray-icon click never hides an open window; icons cached by extension, so `.exe`/`.lnk` show a generic icon; right-click on empty space opens the menu for the old selection; other users' open windows block a silent update.

## Checked and fine

- **Delete key:** only when the list has focus, only selected rows (no top-row fallback), Recycle Bin via `IFileOperation` with Explorer undo; can be switched off.
- **Duplicate and paste:** rename on collision, so nothing is ever overwritten; Windows' own progress and error dialogs.
- **Clipboard code:** `CF_HDROP` layout correct, memory freed when `SetClipboardData` fails, file list capped at 10,000.
- **Settings file:** written to a temp file then renamed; column widths clamped on load.
- **Sounds:** generated once per volume and cached, fast repeats skipped.
- **`hidden:` filter:** parsed and tested, done in the service.

## Not tried by hand

Ctrl+Z/Y, sounds, dragging Filter bar rows, folder-open staying open, Esc-hide off, Start/taskbar icon, the new file actions in the installed app.

## Fixed the same day (not committed yet)

- **1:** Ctrl+V in the search box now only ever pastes text. Ctrl+V in the list only pastes when a row is selected (no top-row fallback), and pasting cut files asks "Move N items into this folder?" first.
- **3:** after cut files are pasted, the clipboard is cleared (only if it still holds those same files), like Explorer.
- **5:** now harmless: Ctrl+C on the top result can no longer lead to a paste you didn't pick.
- Checks: fmt, clippy `-D warnings` clean, UI tests pass. Not run in the real window yet.

## Second pass (2026-12-11): the rest of the app

Went through the search engine, journal watcher, service, CLI, installer and the Settings screen.

### Medium

7. **The open/close shortcut can stop working.** While you change it in Settings > Shortcut, the old shortcut is switched off so pressing it records instead of hiding (`sheet.rs:2123`). It only comes back when the editor or Settings closes (`end_edit`). Hiding the window doesn't close either: click the X, or click another app with "Click away hides" on, and the shortcut stays off until you reopen Quick Search from the tray and close Settings.
   Fix: `hide()` in `ui.rs` should end the key editor first.

### Low

8. **Uninstall clears per-user data for whoever ran the uninstaller.** `{localappdata}\QuickSearch` and `%TEMP%\QuickSearch-update` are the elevated account's folders. On a PC where a standard user gets an admin to type the password, the standard user's searches, pins and settings stay behind. No effect on a one-person PC.
9. **Unchecking "Add qs.exe to PATH" on a reinstall doesn't remove it.** The installer only adds the PATH entry, never removes it outside uninstall.

### Checked and fine

- **Journal reader (`usn.rs`):** every record bounds-checked against its length before reading; bad records end the parse.
- **Batch merging:** a file deleted and recreated in one batch, or moved into a new folder, comes out in the right order; cycle guard on parents.
- **Search:** sorting or filtering on size or dates when that data isn't indexed returns a clear error instead of panicking (`search.rs:291`).
- **Service:** a watcher panic poisons the index lock, but the process exits and Windows restarts it; the snapshot is never saved after a panic; saves hold only a read lock, so searches keep running.
- **CLI (`qs`):** piping into `head` or `select -first` stops cleanly without an error; `--direct` refuses without admin.
- **Installer:** stops the app and service before copying, the PATH edit removes only its own entry, the Run key is cleaned up on uninstall.
- **Settings shortcut editor:** a new global shortcut is test-registered first, with a clear message if another app has it.
- **7 fixed (not committed yet):** `hide()` now ends the key editor first, so the open/close shortcut comes back on whenever the window hides. `hide()` is the only place the window is hidden. fmt, clippy and UI tests pass; not run in the real window.
