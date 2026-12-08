using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using Microsoft.Win32;

namespace QuickFind;

internal sealed class App : System.Windows.Application
{
    public const string HotkeyText = "Ctrl+Alt+Space";

    readonly bool showWindow;
    readonly CancellationTokenSource stop = new();
    readonly List<VolumeIndexer> indexers = new();
    public FileIndex Index { get; } = new();
    public bool HotkeyWorks { get; private set; }
    MainWindow? window;
    TrayIcon? tray;
    HwndSource? hotkeyWindow;

    public event Action? StatusChanged;

    public App(bool showWindow)
    {
        this.showWindow = showWindow;
        ShutdownMode = ShutdownMode.OnExplicitShutdown;
    }

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        Log.Write($"Started {Environment.ProcessPath} (pid {Environment.ProcessId}, admin: {Native.IsElevated()})");
        AppDomain.CurrentDomain.UnhandledException += (_, ev) => Log.Write("Crash: " + ev.ExceptionObject);
        DispatcherUnhandledException += (_, ev) => { Log.Write("UI error: " + ev.Exception); ev.Handled = true; };
        TaskScheduler.UnobservedTaskException += (_, ev) => { Log.Write("Task error: " + ev.Exception); ev.SetObserved(); };
        Theme.Apply(Resources);
        SystemEvents.UserPreferenceChanged += (_, _) => Dispatcher.BeginInvoke(() => Theme.Apply(Resources));

        window = new MainWindow(this);
        tray = new TrayIcon(this);
        RegisterHotkey();

        var drives = DriveInfo.GetDrives()
            .Where(d => d.DriveType is DriveType.Fixed or DriveType.Removable && d.IsReady && d.DriveFormat == "NTFS")
            .Select(d => d.Name.TrimEnd('\\'))
            .ToList();
        foreach (var d in drives)
        {
            var indexer = new VolumeIndexer(Index, d);
            indexers.Add(indexer);
            new Thread(() => indexer.Run(_ =>
            {
                Dispatcher.BeginInvoke(() => StatusChanged?.Invoke());
            }))
            { IsBackground = true, Name = "Index " + d, Priority = ThreadPriority.BelowNormal }.Start();
        }

        new Thread(() =>
        {
            try { Pipe.Serve(HandleCommand, stop.Token); }
            catch (Exception ex) { Log.Write("Pipe stopped: " + ex); }
        }) { IsBackground = true, Name = "Pipe" }.Start();

        if (showWindow) ShowSearch();
    }

    public bool Loading => indexers.Any(i => !i.Loaded);

    public string StatusText()
    {
        if (indexers.Count == 0) return "No NTFS drives found";
        var failed = indexers.Where(i => i.Error is not null).ToList();
        string drives = string.Join(" ", indexers.Select(i => i.Drive));
        if (Loading) return $"Reading {drives}…";
        var text = $"{Index.Count:N0} files and folders on {drives}";
        if (failed.Count > 0) text += " · couldn't read " + string.Join(" ", failed.Select(f => f.Drive));
        return text;
    }

    public void ShowSearch() => window?.ShowAndFocus();

    public void Quit()
    {
        stop.Cancel();
        tray?.Dispose();
        hotkeyWindow?.Dispose();
        Shutdown();
    }

    IEnumerable<string> HandleCommand(string line)
    {
        var parts = line.Split('\t');
        switch (parts[0])
        {
            case "PING":
                return ["OK"];
            case "SHOW":
                Dispatcher.BeginInvoke(ShowSearch);
                return ["OK"];
            case "QUIT":
                Dispatcher.BeginInvoke(Quit);
                return ["OK"];
            case "STATUS":
                return [StatusText(), .. indexers.Select(i =>
                    $"{i.Drive} {(i.Error is { } err ? "error: " + err : $"read in {i.LoadTime.TotalMilliseconds:N0} ms")}"),
                    $"memory {Process.GetCurrentProcess().PrivateMemorySize64 / (1 << 20):N0} MB"];
            case "QUERY" when parts.Length >= 3:
                int max = int.TryParse(parts[1], out var m) ? m : 100;
                var sw = Stopwatch.StartNew();
                var q = Query.Parse(parts[2]);
                if (q.Error is not null) return ["error: " + q.Error];
                var hits = Index.Search(q);
                var lines = hits.Take(max).Select(Index.FullPath).ToList();
                lines.Add($"-- {hits.Length:N0} results in {sw.ElapsedMilliseconds} ms");
                return lines;
            default:
                return ["error: unknown command"];
        }
    }

    void RegisterHotkey()
    {
        const int WM_HOTKEY = 0x0312;
        const uint MOD_ALT = 1, MOD_CONTROL = 2, MOD_NOREPEAT = 0x4000, VK_SPACE = 0x20;
        hotkeyWindow = new HwndSource(new HwndSourceParameters("QuickFindHotkey") { ParentWindow = new IntPtr(-3) });
        hotkeyWindow.AddHook((nint hwnd, int msg, nint w, nint l, ref bool handled) =>
        {
            if (msg == WM_HOTKEY) { ShowSearch(); handled = true; }
            return 0;
        });
        HotkeyWorks = Native.RegisterHotKey(hotkeyWindow.Handle, 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_SPACE);
        if (!HotkeyWorks) Log.Write($"{HotkeyText} is taken by another app");
    }
}

/// <summary>Light and dark colours, following Windows' app mode.</summary>
internal static class Theme
{
    public static bool Dark
    {
        get
        {
            using var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
            return key?.GetValue("AppsUseLightTheme") is int v && v == 0;
        }
    }

    public static void Apply(ResourceDictionary r)
    {
        bool dark = Dark;
        void Set(string key, string light, string darkColor) =>
            r[key] = new SolidColorBrush((Color)ColorConverter.ConvertFromString(dark ? darkColor : light)) is var b && b.CanFreeze ? Frozen(b) : b;
        Set("Bg", "#FFFFFF", "#1F1F1F");
        Set("Panel", "#F5F6F8", "#2A2A2A");
        Set("Field", "#FFFFFF", "#2D2D2D");
        Set("FieldBorder", "#C9CED6", "#4A4A4A");
        Set("Text", "#1A1D23", "#F0F0F0");
        Set("Sub", "#5D6673", "#A8A8A8");
        Set("Line", "#E4E7EB", "#383838");
        Set("Hover", "#F0F4FA", "#2F3338");
        Set("Selected", "#DCE8FA", "#1F3A5C");
        Set("Accent", "#2563EB", "#60A5FA");
        r["IsDark"] = dark;
    }

    static SolidColorBrush Frozen(SolidColorBrush b) { b.Freeze(); return b; }
}
