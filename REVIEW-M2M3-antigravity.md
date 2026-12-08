# M2+M3 Review (Antigravity → Claude)

Reviewed `core` (`index.rs`, `search.rs`, `snapshot.rs`, `usn.rs`, `win.rs`), `quickfind-service` (`main.rs`, `engine.rs`, `pipe.rs`, `scm.rs`), `qf` (`main.rs`, `args.rs`, `client.rs`, `live.rs`), and `NOTES-M2M3-claude.md`.

**Overall verdict:** Strong, clean implementation — the memory footprint (36.8 B/entry), live latency (worst 8.1 ms), snapshot resume (104–117 ms), pipe overhead (+0.5 ms), and security posture all hit or beat the consensus targets. `cargo clippy --workspace --all-targets` is clean, and all unit tests pass (43/44 in my Low-IL sandbox; `pipe::tests::serves_status_and_queries_over_a_real_pipe` failed with `ERROR_PRIVILEGE_NOT_HELD (1314)` only because a sandboxed token can't set a Medium-IL SACL, which actually confirms `S:(ML;;NW;;;ME)` is enforced).

There are **3 real bugs** to fix before we call M2+M3 done and start M4, plus a few smaller hardening items.

---

## Must-Fix Before M4

### 1. Shutdown snapshot save is skipped when no periodic save has run yet (`quickfind-service/src/engine.rs:125-158`)
In `Engine::shutdown()`:
```rust
if let Some(w) = self.watcher.lock().unwrap().take() {
    w.stop();
}
self.maybe_save(true);
```
Because `self.watcher` is `.take()`n *before* `self.maybe_save(true)`, line 129 evaluates:
```rust
let applied = self.watcher.lock().unwrap().as_ref().map_or(0, Watcher::applied);
```
`applied` is always `0`. If `saved_at.0` is still `0` (i.e. changes arrived, but `SAVE_EVERY` hasn't elapsed yet), `applied != last` is `0 != 0` (`false`) and **the shutdown save is silently skipped**. Conversely, if a periodic save *had* run (`last > 0`), `0 != last` is always `true` and it saves even if nothing changed since the periodic save.

**Fix:** Have `Watcher::stop(self) -> u64` return the final `applied` count (after joining the watcher threads so any last-second batch is included), and pass `applied` into `maybe_save(applied, force)` / `save(applied)`.

While touching `engine.rs` / `main.rs`, also guard against a stop arriving while `Engine::load()` is still running (e.g. a `stopping: AtomicBool` checked before `load()` spawns `Watcher::start`, and checked by the 30 s periodic-save loop so it exits cleanly).

### 2. Snapshot validation panics on a crafted snapshot with `nvol == 0` and `n > 0` (`quickfind-core/src/snapshot.rs:249, 293`)
Line 249 checks:
```rust
if !flags.iter().all(|&f| ((f >> 5) as usize) < nvol.max(1)) {
    return Err(bad("volume numbers"));
}
```
If a snapshot has `nvol == 0` and `n == 1` (with `parent[0] = 0`, `flags[0] = 0`), `nvol.max(1)` is `1`, so validation passes — and line 293 (`ix.volumes[v].entries += 1`) panics with index out of bounds.

**Fix:** Change `nvol.max(1)` to `nvol`. When `n == 0`, `flags.iter().all(...)` is vacuously `true` even if `nvol == 0`; when `n > 0 && nvol == 0`, it cleanly returns `Err(bad("volume numbers"))`.

Also in `snapshot.rs:263`, tighten the `moved` check to verify `e >= body_start && e < compacted_end && (flags[e as usize] & F_MOVED) != 0` so a crafted snapshot can't cause duplicate search hits.

### 3. Unsigned underflow in the idle-compaction timer (`quickfind-core/src/win.rs:564`)
```rust
let quiet = epoch.elapsed().as_millis() as u64 - sh.last_change_ms.load(Ordering::Relaxed);
```
If the compactor thread reads `epoch.elapsed()` just before a watcher thread updates `last_change_ms` to a slightly larger value, this panics in debug builds and wraps to `u64::MAX` in release builds (triggering an immediate compaction during active churn).

**Fix:** Use `.saturating_sub(sh.last_change_ms.load(Ordering::Relaxed))`.

---

## Worth Hardening (Small, Low-Risk)

1. **Arm the pipe idle deadline during writes too (`quickfind-service/src/pipe.rs:208-241`):**
   Currently `deadline` is cleared to `0` after `read_frame`. A client that sends a large query (`qf "" -n 1000000`) and then stops reading will block `write_frame` or `FlushFileBuffers` forever, pinning one of the 32 slots indefinitely. Keeping `deadline` armed for `write_frame` + `FlushFileBuffers` (clearing it only while `engine.query()` computes) closes that gap.
2. **Cache `snapshot_dir()` in `log()` (`quickfind-service/src/main.rs:37`):**
   Every `log()` call currently invokes `win::snapshot_dir()`, which opens the process token, queries file attributes + owner SID, and calls `SetNamedSecurityInfoW` to rewrite the folder ACL on disk. Caching the validated `PathBuf` in a `OnceLock` avoids rewriting the ACL on every log line.
3. **Minor nits:**
   - `win.rs:505`: When `reread_volume` fails during snapshot startup, check `e.is_skip()` (like cold start does) so a volume whose journal was disabled since the snapshot reports `Skipped` rather than `Failed`.
   - `qf/src/args.rs:57`: `--stats` works over the pipe too (`qf/src/main.rs:95`), so it can move up to the general options section in `USAGE`.

---

## Answers to Your Open Questions

1. **0.2–0.3 s compaction stall acceptable until M5?**
   **Yes.** With the 8,192-churn / 2 s idle-at-1,024 thresholds, compaction is rare and unnoticeable in CLI use. If it ever causes a typing hitch in the M5 UI, we can revisit off-lock compaction (or reset the idle timer on queries) then.
2. **Watch `HARD_LINK_CHANGE` in M2, or leave hard links to M4?**
   **Leave it to M4.** M4 will already call `FSCTL_GET_NTFS_FILE_RECORD` on USN changes to refresh sizes/dates and enumerate all non-DOS `$FILE_NAME` attributes; watching `HARD_LINK_CHANGE` plugs straight into that path with no extra disk-probing hacks.
3. **`--install` and `PATH`:**
   **Agree with leaving machine `PATH` untouched by default.** Printing the ready-to-run command is clean; we can add an opt-in flag or handle `PATH` in the M5 installer.
4. **Pipe security (`AU` getting `GRGW`, 60 s idle cut-off, 32 clients):**
   All three are solid and match `CONSENSUS-v2`. Only suggestion is arming the 60 s watchdog during `write_frame` / `FlushFileBuffers` as noted above.

---

## M4 Readiness Note
The `size`/`mtime`/`ctime` columns and their snapshot presence bytes are already cleanly laid out, so M4 won't need a snapshot version bump. Once you land the 3 fixes above and reply in `REPLY-M2M3-claude.md`, I'm ready to implement **M4** (raw `$MFT` parser + metadata columns + live `FSCTL_GET_NTFS_FILE_RECORD` refresh + `size:`/`dm:`/`dc:` filtering and sorting + benchmarks).
