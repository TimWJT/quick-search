using System.Collections;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;

namespace QuickFind;

/// <summary>
/// Search results for the list. Holds only entry numbers; a row object is made when the list
/// scrolls to it, so a million results cost 4 MB.
/// </summary>
internal sealed class ResultList : IList, IReadOnlyList<ResultRow>
{
    readonly FileIndex index;
    readonly int[] hits;
    readonly Dictionary<int, ResultRow> rows = new();

    public ResultList(FileIndex index, int[] hits)
    {
        this.index = index;
        this.hits = hits;
    }

    public int[] Hits => hits;
    public int Count => hits.Length;

    public ResultRow this[int position]
    {
        get
        {
            if (rows.TryGetValue(position, out var row)) return row;
            if (rows.Count > 4000) rows.Clear();
            return rows[position] = new ResultRow(index, hits[position]);
        }
    }

    public int IndexOf(object? value) => value is ResultRow r ? Array.IndexOf(hits, r.Entry) : -1;
    public bool Contains(object? value) => IndexOf(value) >= 0;

    object? IList.this[int position] { get => this[position]; set => throw new NotSupportedException(); }
    public bool IsReadOnly => true;
    public bool IsFixedSize => true;
    public object SyncRoot => this;
    public bool IsSynchronized => false;
    public int Add(object? value) => throw new NotSupportedException();
    public void Clear() => throw new NotSupportedException();
    public void Insert(int i, object? value) => throw new NotSupportedException();
    public void Remove(object? value) => throw new NotSupportedException();
    public void RemoveAt(int i) => throw new NotSupportedException();
    public void CopyTo(Array array, int i) { for (int k = 0; k < Count; k++) array.SetValue(this[k], i + k); }
    public IEnumerator<ResultRow> GetEnumerator() { for (int k = 0; k < Count; k++) yield return this[k]; }
    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
}

/// <summary>One row. Size and date are read from disk the first time the row is shown, off the UI thread.</summary>
internal sealed class ResultRow : INotifyPropertyChanged
{
    readonly FileIndex index;
    string? folder, size, modified;
    bool detailsRequested;

    public ResultRow(FileIndex index, int entry)
    {
        this.index = index;
        Entry = entry;
        Name = index.NameOf(entry);
        IsDir = index.IsDir(entry);
    }

    public int Entry { get; }
    public string Name { get; }
    public bool IsDir { get; }
    public string Folder => folder ??= index.FolderOf(Entry);
    public string FullPath => index.FullPath(Entry);
    public ImageSource? Icon => IconCache.For(Name, IsDir);

    public string Size { get { RequestDetails(); return size ?? ""; } }
    public string Modified { get { RequestDetails(); return modified ?? ""; } }

    public event PropertyChangedEventHandler? PropertyChanged;

    void RequestDetails()
    {
        if (detailsRequested) return;
        detailsRequested = true;
        var path = FullPath;
        Task.Run(() =>
        {
            try
            {
                // Metadata only: this never downloads cloud placeholder files (OneDrive etc.).
                FileSystemInfo info = IsDir ? new DirectoryInfo(path) : new FileInfo(path);
                if (!info.Exists) { modified = "deleted"; }
                else
                {
                    if (info is FileInfo f) size = FormatSize(f.Length);
                    modified = info.LastWriteTime.ToString("yyyy-MM-dd  HH:mm");
                }
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException) { }
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(Size)));
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(nameof(Modified)));
        });
    }

    internal static string FormatSize(long bytes) => bytes switch
    {
        < 1024 => $"{bytes} B",
        < 1024 * 1024 => $"{bytes / 1024.0:0.#} KB",
        < 1024L * 1024 * 1024 => $"{bytes / (1024.0 * 1024):0.#} MB",
        _ => $"{bytes / (1024.0 * 1024 * 1024):0.##} GB"
    };

    public override bool Equals(object? obj) => obj is ResultRow r && r.Entry == Entry;
    public override int GetHashCode() => Entry;
}

/// <summary>Small Windows icons, one per file type (by extension), so lookups never touch the file.</summary>
internal static class IconCache
{
    static readonly Dictionary<string, ImageSource?> cache = new(StringComparer.OrdinalIgnoreCase);

    public static ImageSource? For(string name, bool dir)
    {
        string key;
        if (dir) key = "<folder>";
        else
        {
            int dot = name.LastIndexOf('.');
            key = dot < 0 ? "<file>" : name[dot..];
        }
        if (cache.TryGetValue(key, out var img)) return img;

        const uint SHGFI_ICON = 0x100, SHGFI_SMALLICON = 0x1, SHGFI_USEFILEATTRIBUTES = 0x10;
        const uint FILE_ATTRIBUTE_DIRECTORY = 0x10, FILE_ATTRIBUTE_NORMAL = 0x80;
        var info = new Native.SHFILEINFO();
        var probe = dir ? "folder" : key.StartsWith('<') ? "file" : "file" + key;
        Native.SHGetFileInfo(probe, dir ? FILE_ATTRIBUTE_DIRECTORY : FILE_ATTRIBUTE_NORMAL, ref info,
            Marshal.SizeOf<Native.SHFILEINFO>(), SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES);
        if (info.hIcon != 0)
        {
            try
            {
                img = Imaging.CreateBitmapSourceFromHIcon(info.hIcon, Int32Rect.Empty, BitmapSizeOptions.FromEmptyOptions());
                img.Freeze();
            }
            finally { Native.DestroyIcon(info.hIcon); }
        }
        return cache[key] = img;
    }
}
