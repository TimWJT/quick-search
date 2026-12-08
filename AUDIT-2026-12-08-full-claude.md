# Quick Find full audit (Claude, 2026-12-08, evening)

Scope: everything in the repo at `5da772d` (all six crates, installer, release workflow, signing scripts, README), plus the installed copy in `C:\Program Files\QuickFind` and the running service.

**Overall:** the code is in good shape. Pipe hardening, snapshot validation, the bounded protocol decoder, watcher panic handling and the reply-size caps all hold up. The real problems are around shipping it: the installed copy is out of date, the release pipeline would fail on first use, and the local release script can't pass its own tests.

## Checks run

| Check | Result |
|---|---|
| `cargo clippy --workspace --all-targets` | Clean |
| `cargo test --workspace --no-fail-fast` (unelevated) | 88 pass, **1 fails**: `pipe::tests::serves_status_and_queries_over_a_real_pipe` (see 3) |
| `cargo fmt --all --check` | 14 hunks off in 8 files (see 8) |
| Pinned GitHub Action commits (`gh api`) | checkout, upload-artifact, download-artifact OK; **action-gh-release pin doesn't exist** (see 2) |
| Installed service | Running, 2,345,549 entries, 130 MB. **Binaries are from 16:03, before the last two commits** (see 1) |
| `cargo audit` | Not installed, not run |
| ShellExecute planting test (`wt.exe` / `powershell.exe` copied into the target folder) | Safe: Windows ran the real ones, not the planted copies |

## Findings

### High

1. **The installed copy doesn't have the pipe fix.** `C:\Program Files\QuickFind\*.exe` date from 16:03. `7f906c7` (updater) and `5da772d` (pipe fix + QOL shortcuts) came after. The installed service still uses the old DACL `(A;;GRGW;;;AU)`. `GW` includes `FILE_CREATE_PIPE_INSTANCE`, so any signed-in user can add their own server instance to `\\.\pipe\QuickFind` while the service runs. The client's owner check doesn't catch this, because every instance shares the SYSTEM-owned descriptor. A rogue instance could then send fake results to `qf` and the window.
   **Fix:** `cargo build --release`, then `quickfind-service --install` in an admin terminal (UAC).

2. **The release workflow would fail on the first tag.** `.github/workflows/release.yml` pins `softprops/action-gh-release@3bb12739c298aeb8a4eeaf626c5b8d85af677262`. That commit doesn't exist. The real `v2` tag is `3bb12739c298aeb8a4eeaf626c5b8d85266b0e65`; the last 13 characters were mixed up with the checkout pin. The build and sign steps would run, then `publish` would fail and no release would appear.
   **Fix:** use the real SHA.

3. **`cargo test` fails when run unelevated, so `tools/release.ps1` can't finish.** The new `PIPE_SDDL` (correctly) gives Authenticated Users no `FILE_CREATE_PIPE_INSTANCE`. The test server runs as you, not as SYSTEM or elevated admin, so after the first client connects it can't create the next instance. The second `connect` then waits until it panics with "pipe stayed busy" (`pipe.rs:328`). CI passes because GitHub's runners are admin. `release.ps1` runs `cargo test` and stops with "Tests failed, so nothing was released".
   **Fix:** let `Server::start` take the SDDL and have the test add create-instance rights for the owner (`OW`) or the current user. Keep production as it is.

### Medium

4. **Two commits are local only.** `main` is 2 ahead of `origin/main` (`7f906c7`, `5da772d`). The updater, installer and security fixes exist only on this PC (and in the Google Drive copy).

5. **The release setup isn't finished, and the README already points at it.** There's no `assets/update-key.pub`, no `UPDATE_SIGNING_KEY` secret and no GitHub release. But the README's "Install" section says to download `QuickFind-*-setup.exe` from the latest release, so that link is a dead end for now. Builds made without the key have `can_install() == false`, so they can never update themselves. Any copy installed before the key exists has to be reinstalled by hand.

6. **Small window between checking and running the update.** `updater::download` checks the signature on the bytes in memory, writes them to `%TEMP%\QuickFind-update\…exe`, and `run_installer` later starts that path elevated. A program already running as the same user could swap the file in between, and its exe would run under the UAC prompt you approve for the update. Low in practice: the attacker already has your account, and an unsigned installer shows "Unknown publisher" either way.
   **Fix:** open the file without write sharing and keep the handle until `ShellExecuteW` returns, or check the signature again on the saved file.

7. **A failed service start isn't retried.** If `crate::start()` fails (for example, someone else took the pipe name in the 5 s restart gap after a crash), `service_main` reports `SERVICE_STOPPED` with `NO_ERROR`. Windows' restart-on-failure actions only fire for crashes, or for non-zero exit codes when `FailureActionsOnNonCrashFailures` is on. So the service just stays stopped. The client's owner check makes this a denial of service, not a data leak.
   **Fix:** report `ERROR_SERVICE_SPECIFIC_ERROR` on a start failure, and set `SERVICE_CONFIG_FAILURE_ACTIONS_FLAG` at install.

### Low

8. **Formatting has drifted from `rustfmt.toml`.** 14 hunks across `conn.rs`, `frecency.rs`, `query.rs`, `win.rs`, `service/main.rs`, `shell.rs`, `ui.rs` and `updater.rs` (most are in the last commit). CI doesn't check formatting. Run `cargo fmt --all` (it uses the repo's `rustfmt.toml`) and add `cargo fmt --all --check` to CI.
9. **Updating with other users' windows open.** The installer's `--quit` and its mutex check only reach the current session. On a shared PC, another user's running `quickfind.exe` keeps its file locked, and a `/VERYSILENT` update may fail or need a reboot. Doesn't matter on a one-person PC.
10. **Very deep paths are cut off.** `Index::path_into` stops after 256 levels (a guard against parent loops). A path deeper than that would be shown without its top folders. Practically never happens.
11. **Big replies use a lot of memory, by design.** Any local user can ask for 1M rows. That holds up to ~175 MB per reply, with at most 2 such replies at once (`BIG_SLOTS`), on top of ~130 MB. This was agreed earlier; it's listed here so it's on record.
12. **Repo clutter.** 30 process notes (`NOTES-*`, `REVIEW-*`, `REPLY-*` and so on) sit in the root of a public repo, and `_archive/csharp-v1` is tracked. Consider moving them into a `notes/` folder.
13. **The installer isn't code-signed** (SmartScreen warns). Known, and the release notes explain it.

## Checked and fine

- **Pipe server:** remote clients rejected, Medium integrity label, `FIRST_PIPE_INSTANCE`, 32 clients max, 60 s idle limit for each read and each whole reply, panics caught per connection, the wake-up connection uses `SECURITY_ANONYMOUS`.
- **Client:** `SECURITY_IDENTIFICATION`, refuses a pipe not owned by SYSTEM or Administrators, never asks for `GENERIC_WRITE`.
- **Protocol:** every read is bounds-checked, frames are capped at 4 MiB, queries at 4 KiB, regexes at 1 MiB, rows at 1M, bad versions answered cleanly.
- **Snapshot:** stored in a folder with a protected SYSTEM/Administrators ACL, link and owner checks, checksum, and every id and offset range-checked on load. `service.ini` is ignored unless an admin owns it.
- **Watcher:** a panic marks the index failed and the process exits, so Windows restarts it. A failed index is never saved. Rereads build off-lock.
- **Updater:** HTTPS only, fixed host, size caps, ECDSA P-256 check through CNG, only offers versions newer than the current one, and the signing key only reaches the publish job.
- **Window:** cloud placeholders are never downloaded by the preview, selection resets on new results, at most 10 opened at once, menus forward to Explorer's handlers.
- **Install/uninstall:** quoted service path, restart-on-failure actions, the PATH edit removes only its own entry, uninstall clears the saved index.

## Still not tried by hand (from `STATUS-2026-12-08.md`)

- Drag-out from the results list.
- Pressing Ctrl+Alt+F to open the window.
- Once items 1-3 are fixed: a full release and a real in-app update.

## Fixed later the same evening (not committed yet)

- **2:** the `action-gh-release` pin is now the real `v2` commit.
- **3:** `Server::start_with` takes the security descriptor. The test adds full control for the owner (`OW`), and production's `PIPE_SDDL` is unchanged. The test passes unelevated.
- **7:** a failed start now reports `ERROR_SERVICE_SPECIFIC_ERROR`, and `--install` turns on `FailureActionsOnNonCrashFailures`, so Windows retries. This takes effect after the next `--install`.
- **8:** ran `cargo fmt --all`. CI now runs `cargo fmt --all --check` (with the `rustfmt` component installed).
- **Checks:** fmt clean, `clippy -D warnings` clean, 89/89 tests pass unelevated, release build done.
- **Still open:** 1 (reinstall), 4 (push), 5 (signing key and release), 6, and 9-13.

## Suggested order

1 (reinstall) → 2 and 3 (small fixes) → 8 (fmt) → commit and push (4) → make the signing key and secret (5) → `tools/release.ps1 1.0.0` → 6 and 7.
