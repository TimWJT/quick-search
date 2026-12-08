---
name: run-quick-search
description: How to launch and click-test Quick Search's window (search, pins, recent list, right-click menu). Use when Tim asks to run, try or test Quick Search.
---

# Run Quick Search (verified 2026-12-08)

Installed at `C:\Program Files\QuickSearch` (service `quicksearch-service.exe` runs as a Windows service; window `quicksearch.exe`, class `QuickSearchWindow`). Opens record to Tim's real frecency table `%LOCALAPPDATA%\QuickSearch\frecency.tsv`: only open throwaway files.

1. Test files in the agent scratchpad, e.g. `<scratchpad>\qftest\src\qfpintest_{alpha,beta,gamma,...}.txt` plus an empty `qftest\dragtest`. The service indexes them within seconds.
2. Show the window: `Start-Process "C:\Program Files\QuickSearch\quicksearch.exe"` (single instance, brings the running window forward). The hotkey is Ctrl+Alt+F (Ctrl+Alt+Space opens Claude's quick-entry popup on this PC).
3. request_access with `"C:/Program Files/QuickSearch/quicksearch.exe"` (forward slashes; "quicksearch", "Quick Search" and the backslash path don't resolve). File Explorer is granted at click tier only (no right-click/drag/typing into it).
4. Screenshots: the computer-use `screenshot` is blank on this PC. Use GDI from PowerShell (`SetProcessDPIAware`, `Graphics.CopyFromScreen`, save PNG at 0.5 scale, Read it). Screen is 3200x2000; computer-use coords = physical px / 2.304 (half-scale PNG px x 0.868).
5. Keys: computer-use `key` aborts ("user interrupt"). Send keys with `keybd_event` from PowerShell, and ALWAYS check `GetForegroundWindow` class is `QuickSearchWindow` first: an Escape that lands on the Claude window stops the session. `left_click`, `right_click` and `type` from computer-use work. Ctrl+A in the box works; triple-click does not select the text.
6. Checks that passed:
   - Pins: search `qfpintest`, click a lower row, Enter → Notepad opens it (close via the tab X). Retype `qfpintest` (and `qfpin`) → that file is first, bold, status "1 you opened before, on top". Empty box → "Recently opened" lists it.
   - Right-click a row → Explorer's menu with "Open folder location" and "Copy full path" on top. "Open folder location" opens Explorer at the folder with the file selected (check with `Shell.Application` `Windows()` → `LocationURL` + `Document.SelectedItems()`). Close it with the tab X.
   - Drag-out to Explorer: not verified yet.
7. Clean up: close Notepad/Explorer windows you opened, delete the scratch folder, leave Quick Search running.
