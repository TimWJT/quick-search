# Everyday-use audit (Claude, 2026-12-09)

The earlier audits covered security, the service and releases. This one checks what a normal user hits day to day, in the shipped 1.0.0 window code (`HEAD`) and the uncommitted dark redesign.

## Fixed

1. **Drag-out never worked.** `SHCreateDataObject` with no parent folder gives no `CF_HDROP`, so Explorer, the desktop and other apps refused every drop. Now built from a shell item array (`BHID_DataObject`). Committed and pushed (`89769c4`).
2. **White box over the Folder column on hover.** `LVS_EX_LABELTIP` shows cut-off text in a white tooltip over the selected row. Removed. (The redesign never had it.)
3. **Enter right after typing could open the wrong file.** Enter opened row 0 of whatever was on screen, which could still be the previous search (or the recent list) while the 15 ms typing delay or the query was in flight. Now, when nothing is selected by hand and the rows are stale, Enter starts the search at once and opens the top result when it arrives. Typing again cancels it; a failed search drops it.
4. **Double-clicking empty space opened result #1.** `NM_DBLCLK` with no row under the mouse fell back to the first row. Now ignored unless `iItem >= 0`.

Fixes 2-4 are in both the hotfix build (`HEAD` + fixes) and the redesign's `ui.rs` (uncommitted). clippy `-D warnings` clean on both; UI tests pass.

## Checked and fine

- Installer update path: `--quit` + mutex wait before copying, service stopped first, silent update relaunches the tray app as the signed-in user.
- Hotkey falls back from the saved key to Ctrl+Alt+F, then Ctrl+Alt+Space. The tray tooltip shows which one is held.
- Esc clears, then hides. Close hides to the tray. Explorer restarts re-add the tray icon.
- Window position is clamped onto a visible monitor; DPI changes rebuild the fonts.

## Small, not fixed

- Clicking the tray icon while the window is open never hides it: the click makes the taskbar the foreground window first, so it always shows.
- File icons are cached by extension, so every `.exe`, `.lnk` and `.ico` shows the generic icon instead of its own.
- Right-clicking empty space opens the menu for the previous selection.
- Ctrl+1..9 has the same stale-rows timing as Enter (rare: it's used after looking at the list).

## Still not tried by hand

Drag-out, Ctrl+Alt+F, the new Enter behaviour, a real in-app update (needs a 1.0.1 release), and the whole redesign.
