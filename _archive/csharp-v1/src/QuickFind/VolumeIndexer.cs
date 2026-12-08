using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace QuickFind;

/// <summary>
/// Reads one NTFS drive's file list straight from its change journal (the same trick Everything uses):
/// a whole drive takes a second or two instead of minutes of folder walking. Then it waits on the
/// journal and feeds every create, rename, move and delete into the <see cref="FileIndex"/>.
/// Needs admin rights to open the drive.
/// </summary>
internal sealed class VolumeIndexer
{
    readonly FileIndex index;
    readonly int vol;
    public string Drive { get; }   // "C:"
    public int Files { get; private set; }
    /// <summary>True once the first read finished or failed.</summary>
    public bool Loaded { get; private set; }
    public TimeSpan LoadTime { get; private set; }
    public string? Error { get; private set; }

    public VolumeIndexer(FileIndex index, string drive)
    {
        this.index = index;
        Drive = drive;
        vol = index.AddVolume(drive);
    }

    /// <summary>Reads the drive, then keeps watching it. Runs until the process ends.</summary>
    public void Run(Action<VolumeIndexer> loaded)
    {
        while (true)
        {
            try
            {
                using var handle = Native.OpenVolume(Drive);
                var journal = QueryJournal(handle);
                var sw = Stopwatch.StartNew();
                var entries = Enumerate(handle, journal.NextUsn);
                index.LoadVolume(vol, entries);
                Files = entries.Count;
                LoadTime = sw.Elapsed;
                Error = null;
                Loaded = true;
                Log.Write($"{Drive} {entries.Count:N0} entries in {sw.ElapsedMilliseconds} ms");
                loaded(this);
                Watch(handle, journal);   // returns only if the journal is reset
            }
            catch (Exception e)
            {
                Error = e.Message;
                Loaded = true;
                Log.Write($"{Drive} failed: {e}");
                loaded(this);
                if (!new DriveInfo(Drive).IsReady) { Log.Write($"{Drive} is gone, no longer watching it"); return; }
            }
            Thread.Sleep(TimeSpan.FromSeconds(10));
        }
    }

    // ---- Journal ----

    [StructLayout(LayoutKind.Sequential)]
    struct UsnJournalData
    {
        public ulong UsnJournalID;
        public long FirstUsn, NextUsn, LowestValidUsn, MaxUsn;
        public ulong MaximumSize, AllocationDelta;
    }

    static unsafe UsnJournalData QueryJournal(SafeFileHandle h)
    {
        UsnJournalData data;
        if (Native.DeviceIoControl(h, Native.FSCTL_QUERY_USN_JOURNAL, null, 0, &data, sizeof(UsnJournalData), out _, 0))
            return data;
        int err = Marshal.GetLastWin32Error();
        if (err != Native.ERROR_JOURNAL_NOT_ACTIVE) throw new Win32Exception(err);

        // No journal on this drive yet: create a small one (Windows normally has one on C:).
        var create = stackalloc ulong[2] { 32UL << 20, 8UL << 20 };
        if (!Native.DeviceIoControl(h, Native.FSCTL_CREATE_USN_JOURNAL, create, 16, null, 0, out _, 0))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        if (!Native.DeviceIoControl(h, Native.FSCTL_QUERY_USN_JOURNAL, null, 0, &data, sizeof(UsnJournalData), out _, 0))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        return data;
    }

    static unsafe List<RawEntry> Enumerate(SafeFileHandle h, long highUsn)
    {
        var list = new List<RawEntry>(1 << 20);
        const int size = 1 << 20;
        var buffer = new byte[size];
        // MFT_ENUM_DATA_V0: StartFileReferenceNumber, LowUsn, HighUsn
        var input = stackalloc long[3] { 0, 0, highUsn };
        fixed (byte* buf = buffer)
        {
            while (true)
            {
                if (!Native.DeviceIoControl(h, Native.FSCTL_ENUM_USN_DATA, input, 24, buf, size, out var got, 0))
                {
                    int err = Marshal.GetLastWin32Error();
                    if (err == Native.ERROR_HANDLE_EOF) break;
                    throw new Win32Exception(err);
                }
                if (got <= 8) break;
                input[0] = *(long*)buf;
                for (int at = 8; at < got;)
                {
                    var r = buf + at;
                    uint len = *(uint*)r;
                    if (len == 0) break;
                    if (*(ushort*)(r + 4) == 2) list.Add(ReadEntry(r));
                    at += (int)len;
                }
            }
        }
        return list;
    }

    static unsafe RawEntry ReadEntry(byte* r)
    {
        // USN_RECORD_V2
        ulong frn = *(ulong*)(r + 8);
        ulong parent = *(ulong*)(r + 16);
        uint attrs = *(uint*)(r + 52);
        int nameLen = *(ushort*)(r + 56);
        int nameOff = *(ushort*)(r + 58);
        var name = new string((char*)(r + nameOff), 0, nameLen / 2);
        return new RawEntry(frn, parent, name, (attrs & 0x10) != 0);
    }

    void Watch(SafeFileHandle h, UsnJournalData journal)
    {
        long next = journal.NextUsn;
        const int size = 1 << 16;
        var buffer = new byte[size];
        var changes = new List<Change>();
        var request = new byte[40];
        while (true)
        {
            changes.Clear();
            int got;
            unsafe
            {
                // READ_USN_JOURNAL_DATA_V0: StartUsn, ReasonMask, ReturnOnlyOnClose, Timeout, BytesToWaitFor, JournalID
                fixed (byte* input = request, buf = buffer)
                {
                    *(long*)input = next;
                    *(uint*)(input + 8) = Native.USN_REASON_FILE_CREATE | Native.USN_REASON_FILE_DELETE | Native.USN_REASON_RENAME_NEW_NAME;
                    *(uint*)(input + 12) = 0;
                    *(ulong*)(input + 16) = 0;
                    *(ulong*)(input + 24) = 1;    // block until something happens
                    *(ulong*)(input + 32) = journal.UsnJournalID;
                    if (!Native.DeviceIoControl(h, Native.FSCTL_READ_USN_JOURNAL, input, 40, buf, size, out var n, 0))
                    {
                        int err = Marshal.GetLastWin32Error();
                        Log.Write($"{Drive} journal read failed ({err}), reading the drive again");
                        return;
                    }
                    got = n;
                    if (got < 8) continue;
                    next = *(long*)buf;
                    for (int at = 8; at < got;)
                    {
                        var r = buf + at;
                        uint len = *(uint*)r;
                        if (len == 0) break;
                        if (*(ushort*)(r + 4) == 2)
                        {
                            uint reason = *(uint*)(r + 40);
                            var e = ReadEntry(r);
                            if ((reason & Native.USN_REASON_RENAME_OLD_NAME) != 0 && (reason & Native.USN_REASON_RENAME_NEW_NAME) == 0)
                                { at += (int)len; continue; }   // the new-name record follows
                            if ((reason & Native.USN_REASON_FILE_DELETE) != 0)
                                changes.Add(new Change(true, e.Frn, 0, "", false));
                            else if ((reason & (Native.USN_REASON_FILE_CREATE | Native.USN_REASON_RENAME_NEW_NAME)) != 0)
                                changes.Add(new Change(false, e.Frn, e.ParentFrn, e.Name, e.IsDir));
                        }
                        at += (int)len;
                    }
                }
            }
            if (changes.Count > 0) index.Apply(vol, changes);
        }
    }
}

internal static class Log
{
    static readonly object gate = new();
    internal static readonly string Folder =
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "QuickFind");

    public static void Write(string line)
    {
        try
        {
            lock (gate)
            {
                Directory.CreateDirectory(Folder);
                var file = Path.Combine(Folder, "quickfind.log");
                if (File.Exists(file) && new FileInfo(file).Length > 1_000_000) File.Delete(file);
                File.AppendAllText(file, $"{DateTime.Now:yyyy-MM-dd HH:mm:ss}  {line}{Environment.NewLine}", Encoding.UTF8);
            }
        }
        catch (Exception e)
        {
            // Never lose a line: fall back to the temp folder and say why the main log failed.
            try
            {
                File.AppendAllText(Path.Combine(Path.GetTempPath(), "QuickFind-fallback.log"),
                    $"{DateTime.Now:yyyy-MM-dd HH:mm:ss}  [pid {Environment.ProcessId}] {line}  (main log failed: {e.GetType().Name}: {e.Message}){Environment.NewLine}");
            }
            catch (Exception) { }
        }
    }
}
