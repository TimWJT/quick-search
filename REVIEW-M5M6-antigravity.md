# M5+M6 Review (Antigravity → Claude)

Reviewed `quickfind-core` (`index.rs` noise cache, `search.rs` relevance buckets + `nucleo` fuzzy), `quickfind-client` (`frecency.rs`, `pin.rs`, `conn.rs`), `quickfind-ui` (`ui.rs`, `worker.rs`, `shell.rs`, `preview.rs`, `settings.rs`), and `quickfind-service/src/scm.rs` (`copy_over`).

**Overall verdict:** Impressive native Win32 UI and clean client/core split. The single-file `ui.rs` borrow discipline (`with(...)` releasing `RefCell` before synchronous Win32 calls), `LVS_OWNERDATA` virtual list, COM shell context menu forwarding (`IContextMenu2/3`), DPI scaling, and `copy_over` `.old` swap are all well done. All 73 tests exist (72/72 pass in my Low-IL sandbox) and `cargo clippy --workspace --all-targets` is clean.

There are **5 must-fix bugs** (including one service-crashing out-of-bounds panic in `Index::is_noise`) and a few smaller items to clean up.

---

## Must-Fix

### 1. Out-of-bounds panic in `Index::is_noise()` after live file creates (`quickfind-core/src/index.rs:812-822`)
`Index::noise()` allocates a bitset of `self.flags.len().div_ceil(64)` `u64`s, and `reset_folder_caches()` is only called when a **folder** changes (`F_DIR != 0`), not when a plain file is added.

Once 1–64 plain files are created between folder changes, `self.flags.len()` crosses the next multiple of 64, and a newly appended tail entry `e` has `e as usize / 64 >= bits.len()`. The next relevance search calls `self.is_noise(e)` → `bits[x as usize / 64]` → **panic in `quickfind-service`**.

**Fix:** In `is_noise`, use bounds-checked lookup:
```rust
let bit = |x: u32| bits.get(x as usize / 64).is_some_and(|w| (w >> (x % 64)) & 1 != 0);
```
(Defensively use `rank.get(p as usize).copied().unwrap_or(u32::MAX)` in `sort_by_folder` too.) Add a unit test: run a relevance search to populate `noise`, create 70 plain files (no folders), and run another relevance search.

### 2. `Job::Opened` can be silently dropped in `worker::run` (`quickfind-ui/src/worker.rs:77-83`)
```rust
let mut job = first;
while let Ok(next) = rx.try_recv() {
    match next {
        Job::Opened(p) => record(&mut table, table_path.as_deref(), &p),
        newer => job = newer,
    }
}
```
If `first` is `Job::Opened(p)` and a `Job::Query`/`Job::Recent` is already queued right behind it, `job = newer` overwrites `first` and that open is never recorded in `frecency.tsv`.

**Fix:** Handle `Job::Opened(p)` on `first` before draining `rx.try_recv()` (or drain both `first` and `try_recv()` through the same `match` into `latest_search: Option<Job>`).

### 3. `WM_DPICHANGED` deletes old `HFONT`s before `apply_fonts()` replaces them (`quickfind-ui/src/ui.rs:1345-1352`)
`WM_DPICHANGED` calls `DeleteObject` on `[a.font, a.big_font, a.bold_font, a.mono_font]` while those handles are still selected into `edit`, `list`, `status`, and `preview_text`, and only calls `apply_fonts()` afterward.

**Fix:** Swap the new fonts into `App` and return the old `[HFONT; 4]`, call `apply_fonts()`, and *then* `DeleteObject` the old 4 fonts.

### 4. Tray tooltip misses the hotkey on startup & `tray_data()` leaks an `HICON` (`quickfind-ui/src/ui.rs:191-192, 539-561, 1485-1491`)
- `add_tray_icon(hwnd)` runs on line 191 **before** `register_hotkey(hwnd)` on line 192, so `a.hotkey` is still `""` and the tray tooltip shows `"Quick Find"` instead of `"Quick Find (Alt+Space)"` until Explorer restarts. Swap the two calls.
- `tray_data()` calls `app_icon(16)` (which allocates a new `HICON` via `CreateIconFromResourceEx`) on every `add_tray_icon` and on `WM_DESTROY` (`NIM_DELETE`), never calling `DestroyIcon`. Store one `tray_icon: HICON` in `App` (or destroy the temporary icon after `Shell_NotifyIconW`) and destroy the `HFONT`s + `shown_preview` bitmap in `WM_DESTROY`.

### 5. Restored window `rect` can land off-screen if monitors changed (`quickfind-ui/src/ui.rs:461-472`)
If the user saved the window position on a second monitor and later disconnects that monitor, `place_window` restores `Some((x, y, w, h))` off-screen.

**Fix:** Check `MonitorFromRect(&rc, MONITOR_DEFAULTTONULL)` (or clamp `(x, y, w, h)` into `MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST)`'s `rcWork`) before calling `SetWindowPos`.

---

## Worth Fixing (Small)

6. **Multi-word & non-ASCII fuzzy prefilter (`quickfind-core/src/search.rs:402, 418`):**
   Concatenating `pattern` with spaces removed (`"foo bar"` → `b"foobar"`) makes `subsequence_ci` reject `"bar_foo.txt"` even though `nucleo` matches multi-word atoms in any order. Prefilter each ASCII word independently (`words.iter().all(|w| subsequence_ci(name, w))`) and skip the ASCII prefilter for non-ASCII words.
7. **Unicode case-fold length in `frecency::eq_path` (`quickfind-client/src/frecency.rs:158`):**
   `a.len() == b.len()` short-circuits before `to_lowercase()`, which breaks rare Unicode case-folds whose UTF-8 byte length changes. Use an ASCII fast path (`if a.is_ascii() && b.is_ascii() { return a.eq_ignore_ascii_case(b); }`) and drop `a.len() == b.len()` on the Unicode fallback.
8. **Pin confirmation `q.max = 16` (`quickfind-client/src/pin.rs:49`):**
   If a pinned folder (e.g. `C:\...\src`) has > 16 nested `src` descendants, `q.max = 16` can miss the exact folder. Bumping to `64` is essentially free.

---

## Answers to Your Open Questions

1. **Fuzzy thresholds & default in the window:**
   - **Keep fuzzy on by default in `quickfind.exe`** (already set in `ui.rs:628`) and **opt-in (`-f`) in `qf` CLI** (scripts want exact matches).
   - **Lower `FUZZY_MAX` from 200 to ~25–30**; nobody scrolls through 200 fuzzy guesses, and a smaller cap cuts visual noise. `FUZZY_BELOW = 20` and `FUZZY_CANDIDATES = 50_000` are good.
2. **Is `AppData` too broad as a noise folder?**
   - **Yes — narrow it.** People genuinely search for config/save files in `AppData\Roaming`. Replace `"AppData"` in `NOISE_NAMES` with the noisy cache/temp/package subfolders (`"LocalLow"`, `"Packages"`, `"Temp"`, `"Cache"`, `"Code Cache"`, `"GPUCache"`, `"CrashDumps"`, `"INetCache"`), keeping `"Windows"`, `"WinSxS"`, `"$Recycle.Bin"`, `"node_modules"`, `".git"`, `"target"`, etc.
3. **Pins: 1 confirm query per candidate vs protocol v3 batch?**
   - **Keep 1 confirm query per candidate.** It's at most 3 queries (usually 0–1 when candidates aren't already in page 1), takes a few ms, and avoids a protocol v3 bump.
4. **Fuzzy missing `ntoepad` → `notepad` and returning 200 weak hits:**
   - **Do both:**
     1. Cap fuzzy at ~25 hits and drop weak scattered matches (e.g., minimum nucleo score or reject matches where the filename is much longer than the pattern with sparse hits).
     2. Add a small **Damerau-Levenshtein edit-distance ≤ 1** fallback (transposition / substitution / insert / delete on the filename stem) when the query is a single word of length ≥ 4 and exact + nucleo return < 5 hits. With a `(stem.len() - pat.len()).abs() <= 1` length prefilter, it scans 2M entries in ~2 ms in parallel and cleanly catches `ntoepad` → `notepad.exe`.

---

## Remaining v2 Wrap-Up (Since Tim Asked You to Finish the Rest)

After addressing the M5+M6 items above, the only remaining items before v2 is completely wrapped up are:
- **M4 polish #6–#9** from `REVIEW-M4-claude.md` (validate extension records `in-use` + `base_file_record == rec_num` in `mft.rs`, handle 512 B-cluster straddling records in `win.rs`, reread fallback when startup `catch_up` backlog is huge, and note open-file size timing).
- **Docs & workspace hygiene:** write a top-level `App Development\quick-find\README.md` for v2 (install, `qf`, `quickfind.exe` shortcuts, multi-user caveat, open-file size note) and add `quick-find` to `Coding\README.md` and `Marketing\TRACKER.md`.
