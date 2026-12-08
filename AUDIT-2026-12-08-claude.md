# Quick Find audit (Claude, 2026-12-08)

Scope: the whole v2 workspace as it stands after Neon's M5+M6 review fixes (applied 11:30). This covers security of the SYSTEM service and its pipe, protocol decoding, the index and journal watcher, snapshot loading, the client, and the window's Win32 code. Checked against the installed build on Tim's PC where a finding could be measured.

**Overall:** solid. Protocol decoding is bounds-checked and size-capped, the pipe is local-only with a sensible DACL and an integrity label, the snapshot folder is locked down and a damaged snapshot is refused, journal changes are applied parents-first, and the window's unsafe code (list text buffers, bitmaps, fonts, icons) is careful. Neon's 5 must-fix items and 3 smaller ones are all in. **3 findings were worth fixing (now fixed, installed and checked, see the end)**, plus 4 smaller ones still open.

## Fix these

### 1. One panic while the index is locked breaks the service until restart, and nothing restarts it
`index.write().unwrap()` in the watcher (`win.rs` `watch_volume`, around line 938) and the compactor (line 846) have no `catch_unwind`. If `Index::apply`, `sync_record` or `compact` panics while holding the write lock:
- the `RwLock` is poisoned, so every later `index.read().unwrap()` panics: every query and `--status` (`engine.rs`) and every snapshot save;
- each connection's panic is caught (`pipe.rs`), so the **process stays up**. The restart-on-failure policy set at install therefore never fires;
- the watcher thread is gone, so live updates stop too.

The result is a service that is running but answers nothing until someone restarts it by hand, and the log only says "a connection panicked". This isn't theoretical: Neon's review just found such a panic (`is_noise` out of bounds after creating files), and every bug of that kind would end up here.

**Fix:** wrap the body of the watcher loop and the compactor in `catch_unwind`. On a panic, log it with the message, then `std::process::exit(1)` so the SCM restart policy brings the service back from the snapshot. (An alternative is to rebuild the volume in place with `reread_volume` after clearing the poison with `PoisonError::into_inner`, but exiting is simpler and also covers a half-applied batch.) Also log panic messages in `pipe.rs`, not just "a connection panicked".

### 2. Any local user can make the service hold gigabytes of memory
`Engine::query` builds every frame of a result in memory before sending (by design, so a slow client never blocks the watcher). One query may ask for `MAX_ROWS` = 1,000,000 rows with full paths, and up to 32 clients can do so at once. A client that stops reading keeps its buffers until `IDLE_LIMIT` (60 s) passes with no whole frame written; one that reads about 8 KB/s can keep them for hours.

**Measured on Tim's PC:** 4 `qf -n 1000000 e` clients that stop reading took the service from 178 MB to **879 MB** (about 175 MB each). With 32 clients that would be about 5.6 GB in a SYSTEM process.

**Fix (any of these):** keep only the matched entry ids (4 bytes each) and build each 4,096-row batch from them, either under a short read lock per batch or from a path snapshot taken once. Or cap the total buffered bytes across all clients (for example 256 MB) and answer `NotReady` beyond it. Separately, make the idle deadline absolute per reply (for example 60 s for the whole reply) instead of per frame.

### 3. The preview downloads cloud-only files (OneDrive files-on-demand)
`preview.rs` reads the first 64 KB of text-like files (`text_excerpt`) and asks the shell for a thumbnail. On a cloud-only placeholder (an OneDrive folder on C:, which *is* indexed, unlike G:), opening the file makes Windows download it. Arrowing through results can therefore download files, or stall the preview thread on a slow download. Everything and Explorer's preview avoid this.

**Fix:** use the attributes the preview already gets from `metadata`. If `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (0x400000), `FILE_ATTRIBUTE_RECALL_ON_OPEN` (0x40000) or `FILE_ATTRIBUTE_OFFLINE` (0x1000) is set, skip the text read and ask for the thumbnail with `SIIGBF_INCACHEONLY`. Show "Online-only file" in the details instead.

## Smaller (fixed 2026-12-08, second pass: see "Smaller items fixed" at the end)

4. **Every signed-in user can list every file name on every drive.** The pipe allows Authenticated Users (agreed in `CONSENSUS-v2`), and the service indexes as SYSTEM, so a second account or a guest sees names in other users' profiles and admin-only folders. Everything works the same way. Fine for a one-person PC, but the README should say it plainly; if it matters later, limit the DACL to the interactive user or filter results by the caller's access.
5. **The client doesn't check who owns the pipe.** When the service is stopped, any process can create `\\.\pipe\QuickFind`, and the window would show its made-up paths (Enter then opens whatever path it chose). The service side is protected by `FILE_FLAG_FIRST_PIPE_INSTANCE`, the client side isn't. **Fix:** after connecting, `GetNamedPipeServerProcessId` and check it is the QuickFind service's PID (`QueryServiceStatusEx`) or a SYSTEM process; refuse otherwise.
6. **Alt+Space is Windows' own shortcut** for the window menu (Move, Size, Close) in every app, and PowerToys Run uses it too. Registering it globally takes that away everywhere while Quick Find runs. Consider `Ctrl+Alt+Space` (already the fallback) as the default, or say so in the README.
7. **A failed pin check fails the whole search.** In `worker.rs` `run_query`, `pin::pinned(...)?` turns a pipe error during a pin confirmation into an error for the search, though the rows already arrived. Showing the rows without pins would be kinder. It is retried once, so this is rare.

## Checked and fine

- Protocol: `Dec` bounds-checks every read; frames capped at 4 MiB; query text 4 KiB; unknown sort, option bits and fields refused; trailing bytes refused. A wrong-version request gets `UnsupportedVersion`.
- Pipe: `PIPE_REJECT_REMOTE_CLIENTS`, DACL SY/BA full + AU read/write, Medium mandatory label with no-write-up (Low-IL processes refused), first-instance flag against squatting, 32-client cap with a busy reply.
- Snapshot: `%ProgramData%\QuickFind` re-secured to SYSTEM + Administrators, refused if it's a link or owned by someone else; xxh3 checksum plus range checks on every id and offset, so a bad file means a reread, never a crash.
- Journal: V0 read request, so records are always V2. Bad records end a batch's parse but don't panic. Parents are emitted before children within a batch, with a cycle guard. Repeat reasons are deduplicated.
- Index: `path_into` caps depth at 256 and the noise builder stops on a parent cycle, so a damaged parent chain can't hang a query. Columns grow by 1/16.
- Install: `ChangeServiceConfigW` / `CreateServiceW` use a quoted path; restart-on-failure is set; a running window's exe is swapped via `.old`.
- Window: `LVN_GETDISPINFO` copies are capped to `cchTextMax - 1` and NUL-terminated; preview bitmaps are deleted on every replace and on a stale generation; fonts are swapped before the old ones are deleted; one tray icon is reused and destroyed on exit. Pins confirmed by the service (max 64), not duplicated on later pages (`apply_batch` filters them), and `merge` doesn't drop service rows.
- Test side effects: no `QuickFind` value was left in the HKCU Run key by today's test runs.

## Fixed (same day)

`cargo test --workspace`: 78 pass (5 new). Clippy clean. Reinstalled on Tim's PC and checked against the live service.

1. **Panics while following changes** (`win.rs` `guarded`, `Watcher::failed`; `service/main.rs`; `engine.rs`). Each watcher thread and the compactor now run inside `catch_unwind`. A panic is logged with its message and marks the watcher failed. Within 100 ms the service's background loop sees that, logs "following changes failed; exiting so Windows restarts the service" and exits with code 1. The existing failure actions then restart it 5 s later, from the last snapshot plus the journal. A failed index is never saved, either periodically or at shutdown. Panics in connections now log their message too. Test: `win::tests::a_panicking_watcher_is_caught_and_marked_failed`.
2. **Reply memory** (`engine.rs` `Reply`, `SMALL_REPLY`, `BIG_SLOTS`). A reply may grow to 8 MB freely. Past that it needs one of 2 big-reply slots, first come first served, held until the reply is sent. Without a slot it stops building and answers `NotReady` ("busy sending other large results"). Worst case is now about 32 × 8 MB + 2 × 200 MB. A first try with one shared byte budget was dropped: when 4 big queries built at the same moment, each saw the others' half-built replies and all 4 were refused. Test: `pipe::tests::big_replies_held_at_once_are_capped`. **Live:** the same 4 stalled `qf -n 1000000 e` clients now give 2 results and 2 "busy" replies, peak 499 MB (was 879 MB with 4 and unbounded with more). A normal search answered meanwhile, and memory went back to 155 MB after.
3. **Online-only files in the preview** (`preview.rs`). Size, dates and attributes now come from `GetFileAttributesExW`, which never opens the file. If it is a cloud placeholder (`OFFLINE`, `RECALL_ON_OPEN` or `RECALL_ON_DATA_ACCESS`), the preview skips the text read, asks only for a cached thumbnail (`SIIGBF_INCACHEONLY`), names the type from the extension, and shows "Online-only file: not downloaded for the preview". Test: `preview::tests::cloud_placeholders_are_online_only`. **Live:** a normal text file still previews with type, size, dates and text. Tim's PC has no online-only files right now, so the placeholder path is checked by the test only.


## Smaller items fixed (second pass, 2026-12-08)

4. **Multi-user listing:** not changed in code (same model as Everything); the README's "Multi-user PCs" note now says plainly that any signed-in account sees every file *name* on every drive, and what to do on a shared PC.
5. **Pipe owner check** (`quickfind-client/src/conn.rs`): after connecting, the client reads the pipe's owner (`GetSecurityInfo`) and refuses it unless it is `SYSTEM` (the service) or `Administrators` (`--console` in an elevated terminal), with a new `ClientError::Untrusted`. Used the owner instead of the service PID so `--console` still works; an ordinary user can't make either SID the owner of a pipe it creates. Test: `conn::tests::own_objects_are_not_trusted`. **Live:** the new `qf` still talks to the installed service.
6. **Hotkey default** is now `Ctrl+Alt+Space` (`settings.rs`); `hotkey=Alt+Space` in `window.ini` still works, and the README says what it takes over.
7. **Pin check failure** (`worker.rs` `run_query`): a failed `pin::pinned` now keeps the rows and just skips the pins.

Tests 79/79, clippy clean. New release build copied to `target\release`; installed and checked live (service answers, window holds Ctrl+Alt+Space).
