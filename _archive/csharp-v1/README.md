# Quick Find v1 (C#), archived

The first Quick Find: a .NET 8 WPF app with its own USN indexer, run as an elevated scheduled task.
Replaced by the Rust v2 in `crates/` (see `CONSENSUS-v2-2026-12-07.md`). Kept as a reference only;
nothing in v2 builds from here.

- `src/QuickFind/`: the app (indexer, pipe, window, tray, installer)
- `tests/QuickFind.Tests/`: its tests
- `publish/QuickFind.exe`: the last build
- `QuickFind.sln`: open this to build it again (`dotnet build`)

v1 was installed on Tim's PC as the `QuickFind` scheduled task running
`C:\Program Files\QuickFind\QuickFind.exe`; that install was removed on 2026-12-07 once v2 was running.
