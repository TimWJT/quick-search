namespace QuickFind;

/// <summary>A file system change read from a drive's change journal.</summary>
internal readonly record struct Change(bool Delete, ulong Frn, ulong ParentFrn, string Name, bool IsDir);

/// <summary>A file or folder found when a drive is first read.</summary>
internal readonly record struct RawEntry(ulong Frn, ulong ParentFrn, string Name, bool IsDir);

/// <summary>
/// Every file and folder name on the indexed drives, in flat arrays (name, parent, flags) so a few
/// million entries stay small. Entries are never moved: a deleted one is only flagged.
/// <para>Searches walk <see cref="order"/>, which is sorted by name, so results come out sorted with no
/// extra work. Entries added or renamed since the last sort sit in <see cref="pending"/> and are merged in.</para>
/// </summary>
internal sealed class FileIndex
{
    const byte FlagDir = 1, FlagDeleted = 2, FlagPending = 4, FlagRoot = 8;
    const int ChunkSize = 1 << 15;
    internal const int RebuildAfter = 20_000;

    static readonly StringComparer NameOrder = StringComparer.OrdinalIgnoreCase;

    readonly ReaderWriterLockSlim gate = new();
    string[] names = new string[4096];
    int[] parents = new int[4096];
    byte[] flags = new byte[4096];
    byte[] volumes = new byte[4096];
    string?[] dirPaths = new string?[4096];
    int count;
    int live;

    int[] order = [];
    readonly List<int> pending = new();
    readonly List<Dictionary<ulong, int>> frnMaps = new();
    readonly List<int> roots = new();
    int rebuilding;

    /// <summary>Raised (on a background thread) after changes are applied.</summary>
    public event Action? Changed;

    public int Count { get { gate.EnterReadLock(); try { return live; } finally { gate.ExitReadLock(); } } }
    public int PendingCount { get { gate.EnterReadLock(); try { return pending.Count; } finally { gate.ExitReadLock(); } } }

    /// <summary>Adds a drive and returns its number. <paramref name="root"/> is like "C:".</summary>
    public int AddVolume(string root)
    {
        gate.EnterWriteLock();
        try
        {
            int vol = frnMaps.Count;
            frnMaps.Add(new Dictionary<ulong, int>());
            roots.Add(Append(root, -1, (byte)vol, FlagDir | FlagRoot));
            return vol;
        }
        finally { gate.ExitWriteLock(); }
    }

    /// <summary>Replaces everything on a drive with a fresh read of it, then re-sorts.</summary>
    public void LoadVolume(int vol, IReadOnlyList<RawEntry> entries)
    {
        gate.EnterWriteLock();
        try
        {
            ClearVolumeLocked(vol);
            var map = frnMaps[vol];
            map.EnsureCapacity(entries.Count);
            int first = count;
            EnsureCapacity(count + entries.Count);
            foreach (var e in entries)
            {
                int i = Append(e.Name, -1, (byte)vol, e.IsDir ? FlagDir : (byte)0);
                map[e.Frn] = i;
            }
            int root = roots[vol];
            for (int k = 0; k < entries.Count; k++)
                parents[first + k] = map.TryGetValue(entries[k].ParentFrn, out var p) ? p : root;
            live += entries.Count;
            Array.Clear(dirPaths);
        }
        finally { gate.ExitWriteLock(); }
        RebuildOrder();
    }

    void ClearVolumeLocked(int vol)
    {
        var map = frnMaps[vol];
        foreach (var i in map.Values)
            if ((flags[i] & FlagDeleted) == 0) { flags[i] |= FlagDeleted; live--; }
        map.Clear();
    }

    /// <summary>Applies changes from a drive's journal. Returns true when anything visible changed.</summary>
    public bool Apply(int vol, IReadOnlyList<Change> changes)
    {
        if (changes.Count == 0) return false;
        bool any = false;
        gate.EnterWriteLock();
        try
        {
            var map = frnMaps[vol];
            foreach (var c in changes)
            {
                if (c.Delete)
                {
                    if (!map.Remove(c.Frn, out var gone)) continue;
                    flags[gone] |= FlagDeleted;
                    live--;
                    any = true;
                    continue;
                }

                int parent = map.TryGetValue(c.ParentFrn, out var p) ? p : roots[vol];
                if (map.TryGetValue(c.Frn, out var i))
                {
                    if (parents[i] == parent && names[i] == c.Name) continue;
                    if ((flags[i] & FlagDir) != 0) Array.Clear(dirPaths);
                    bool renamed = !string.Equals(names[i], c.Name, StringComparison.OrdinalIgnoreCase);
                    names[i] = c.Name;
                    parents[i] = parent;
                    if (renamed && (flags[i] & FlagPending) == 0) { flags[i] |= FlagPending; pending.Add(i); }
                }
                else
                {
                    i = Append(c.Name, parent, (byte)vol, (byte)((c.IsDir ? FlagDir : 0) | FlagPending));
                    map[c.Frn] = i;
                    pending.Add(i);
                    live++;
                }
                any = true;
            }
        }
        finally { gate.ExitWriteLock(); }

        if (PendingCount > RebuildAfter && Interlocked.Exchange(ref rebuilding, 1) == 0)
            Task.Run(() => { try { RebuildOrder(); } finally { rebuilding = 0; } });
        if (any) Changed?.Invoke();
        return any;
    }

    /// <summary>Sorts every live entry by name. Searches keep running during the sort; changes wait.</summary>
    public void RebuildOrder()
    {
        gate.EnterUpgradeableReadLock();
        try
        {
            var idx = new int[live];
            var keys = new string[live];
            int n = 0;
            for (int i = 0; i < count && n < idx.Length; i++)
            {
                if ((flags[i] & (FlagDeleted | FlagRoot)) != 0) continue;
                idx[n] = i;
                keys[n] = names[i];
                n++;
            }
            if (n != idx.Length) { Array.Resize(ref idx, n); Array.Resize(ref keys, n); }
            Array.Sort(keys, idx, NameOrder);

            gate.EnterWriteLock();
            try
            {
                order = idx;
                foreach (var i in pending) flags[i] &= unchecked((byte)~FlagPending);
                pending.Clear();
            }
            finally { gate.ExitWriteLock(); }
        }
        finally { gate.ExitUpgradeableReadLock(); }
    }

    // ---- Searching ----

    public int[] Search(Query q, CancellationToken ct = default)
    {
        gate.EnterReadLock();
        try
        {
            var snapshot = order;
            int chunks = (snapshot.Length + ChunkSize - 1) / ChunkSize;
            var found = new List<int>[chunks, 3];
            Parallel.For(0, chunks, new ParallelOptions { CancellationToken = ct }, c =>
            {
                var b0 = new List<int>(); var b1 = new List<int>(); var b2 = new List<int>();
                int end = Math.Min(snapshot.Length, (c + 1) * ChunkSize);
                for (int k = c * ChunkSize; k < end; k++)
                {
                    int i = snapshot[k];
                    if ((flags[i] & (FlagDeleted | FlagPending)) != 0) continue;
                    int rank = Match(i, q);
                    if (rank == 0) b0.Add(i); else if (rank == 1) b1.Add(i); else if (rank == 2) b2.Add(i);
                }
                found[c, 0] = b0; found[c, 1] = b1; found[c, 2] = b2;
            });
            ct.ThrowIfCancellationRequested();

            var extra = new List<int>[3] { new(), new(), new() };
            foreach (var i in pending)
            {
                if ((flags[i] & FlagDeleted) != 0) continue;
                int rank = Match(i, q);
                if (rank >= 0) extra[rank].Add(i);
            }

            int total = 0;
            for (int c = 0; c < chunks; c++) for (int r = 0; r < 3; r++) total += found[c, r].Count;
            foreach (var e in extra) total += e.Count;

            var result = new int[total];
            int at = 0;
            for (int r = 0; r < 3; r++)
            {
                int start = at;
                for (int c = 0; c < chunks; c++) { found[c, r].CopyTo(result, at); at += found[c, r].Count; }
                if (extra[r].Count > 0) at = MergeIn(result, start, at, extra[r]);
            }
            return result;
        }
        finally { gate.ExitReadLock(); }
    }

    /// <summary>Merges a few unsorted entries into the sorted run result[start..end).</summary>
    int MergeIn(int[] result, int start, int end, List<int> extra)
    {
        extra.Sort((a, b) => NameOrder.Compare(names[a], names[b]));
        int n = end - start;
        var run = result.AsSpan(start, n).ToArray();
        int x = 0, y = 0, at = start;
        while (x < run.Length && y < extra.Count)
            result[at++] = NameOrder.Compare(names[extra[y]], names[run[x]]) < 0 ? extra[y++] : run[x++];
        while (x < run.Length) result[at++] = run[x++];
        while (y < extra.Count) result[at++] = extra[y++];
        return at;
    }

    /// <summary>-1 when entry i doesn't match; otherwise 0 (exact name), 1 (name starts with) or 2.</summary>
    int Match(int i, Query q)
    {
        bool dir = (flags[i] & FlagDir) != 0;
        if (q.Kind == KindFilter.FilesOnly && dir) return -1;
        if (q.Kind == KindFilter.FoldersOnly && !dir) return -1;
        var name = names[i];
        if (q.Extensions is not null || q.ExcludedExtensions is not null)
        {
            int dot = dir ? -1 : name.LastIndexOf('.');
            var ext = dot < 0 ? ReadOnlySpan<char>.Empty : name.AsSpan(dot + 1);
            if (q.Extensions is { } want && (dot < 0 || !HasExt(want, ext))) return -1;
            if (q.ExcludedExtensions is { } skip && dot >= 0 && HasExt(skip, ext)) return -1;
        }
        foreach (var t in q.Terms)
        {
            bool hit;
            try
            {
                if (!t.PathMode) hit = t.Pattern?.IsMatch(name) ?? name.Contains(t.Text, StringComparison.OrdinalIgnoreCase);
                else if (t.Pattern is not null) hit = t.Pattern.IsMatch(PathOf(i));
                else hit = PathContains(i, name, t.Text);
            }
            catch (System.Text.RegularExpressions.RegexMatchTimeoutException) { hit = false; }
            if (hit == t.Negate) return -1;
        }
        if (q.RankText is not { } rank) return 2;
        if (name.Equals(rank, StringComparison.OrdinalIgnoreCase)) return 0;
        // "notes" also counts as exact for "notes.md".
        if (name.StartsWith(rank, StringComparison.OrdinalIgnoreCase))
            return name.Length > rank.Length && name[rank.Length] == '.' && name.IndexOf('.', rank.Length + 1) < 0 ? 0 : 1;
        return 2;
    }

    static bool HasExt(HashSet<string> set, ReadOnlySpan<char> ext)
    {
        foreach (var e in set)
            if (ext.Equals(e, StringComparison.OrdinalIgnoreCase)) return true;
        return false;
    }

    /// <summary>
    /// Whether "folder\name" contains <paramref name="term"/>, without building the path string.
    /// Names hold no backslash, so a match that crosses into the name must split at the term's last backslash.
    /// </summary>
    bool PathContains(int i, string name, string term)
    {
        if (name.Contains(term, StringComparison.OrdinalIgnoreCase)) return true;
        if (parents[i] < 0) return false;
        var folder = DirPath(parents[i]);
        if (folder.Contains(term, StringComparison.OrdinalIgnoreCase)) return true;
        int k = term.LastIndexOf('\\');
        if (k < 0) return false;
        return folder.AsSpan().TrimEnd('\\').EndsWith(term.AsSpan(0, k), StringComparison.OrdinalIgnoreCase)
            && name.AsSpan().StartsWith(term.AsSpan(k + 1), StringComparison.OrdinalIgnoreCase);
    }

    // ---- Reading entries (callers hold no lock) ----

    public string NameOf(int i) { gate.EnterReadLock(); try { return names[i]; } finally { gate.ExitReadLock(); } }
    public bool IsDir(int i) { gate.EnterReadLock(); try { return (flags[i] & FlagDir) != 0; } finally { gate.ExitReadLock(); } }
    public bool IsDeleted(int i) { gate.EnterReadLock(); try { return (flags[i] & FlagDeleted) != 0; } finally { gate.ExitReadLock(); } }

    /// <summary>The folder an entry is in, like C:\Users\Tim.</summary>
    public string FolderOf(int i)
    {
        gate.EnterReadLock();
        try { return parents[i] < 0 ? "" : DirPath(parents[i]); }
        finally { gate.ExitReadLock(); }
    }

    public string FullPath(int i)
    {
        gate.EnterReadLock();
        try { return PathOf(i); }
        finally { gate.ExitReadLock(); }
    }

    string PathOf(int i)
    {
        if (parents[i] < 0) return names[i] + "\\";
        var folder = DirPath(parents[i]);
        return folder.EndsWith('\\') ? folder + names[i] : folder + "\\" + names[i];
    }

    /// <summary>Full path of a folder, cached. Safe to fill from several search threads at once.</summary>
    string DirPath(int d, int depth = 0)
    {
        var cached = dirPaths[d];
        if (cached is not null) return cached;
        // NTFS can't make a parent loop, but a missed journal record could. Don't let that crash the app.
        if (depth > 1000) return "?\\";
        var path = parents[d] < 0 ? names[d] + "\\"
            : (DirPath(parents[d], depth + 1) is var up && up.EndsWith('\\') ? up + names[d] : up + "\\" + names[d]);
        dirPaths[d] = path;
        return path;
    }

    // ---- Storage ----

    int Append(string name, int parent, byte vol, byte flag)
    {
        EnsureCapacity(count + 1);
        names[count] = name;
        parents[count] = parent;
        volumes[count] = vol;
        flags[count] = flag;
        return count++;
    }

    void EnsureCapacity(int needed)
    {
        if (needed <= names.Length) return;
        int size = Math.Max(needed, names.Length * 2);
        Array.Resize(ref names, size);
        Array.Resize(ref parents, size);
        Array.Resize(ref flags, size);
        Array.Resize(ref volumes, size);
        Array.Resize(ref dirPaths, size);
    }
}
