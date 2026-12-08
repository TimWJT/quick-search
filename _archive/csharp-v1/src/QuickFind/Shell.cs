using System.Diagnostics;
using System.Runtime.InteropServices;

namespace QuickFind;

/// <summary>
/// Opens files as the normal (not admin) user. Quick Find runs elevated so it can read the drives,
/// but a file opened straight from it would open as admin too. So it asks the desktop (Explorer)
/// to run it instead, the method Raymond Chen describes in "How can I launch an unelevated process
/// from my elevated process".
/// </summary>
internal static class Shell
{
    public static void Open(string path) => Execute(path, "", Path.GetDirectoryName(path) ?? "");

    public static void Reveal(string path) => Execute("explorer.exe", $"/select,\"{path}\"", "");

    static void Execute(string file, string args, string dir)
    {
        try
        {
            if (!Native.IsElevated()) { Fallback(file, args, dir); return; }
            dynamic shell = DesktopShell();
            shell.ShellExecute(file, args, dir, "", 1);
        }
        catch (Exception e)
        {
            Log.Write($"Desktop ShellExecute failed for {file}: {e.Message}");
            Fallback(file, args, dir);
        }
    }

    static void Fallback(string file, string args, string dir)
    {
        if (file.Equals("explorer.exe", StringComparison.OrdinalIgnoreCase))
            Process.Start(new ProcessStartInfo("explorer.exe", args) { UseShellExecute = true });
        else if (Native.IsElevated())
            // Never start the file directly from here: it would run as admin. explorer.exe hands the
            // request to the running (unelevated) Explorer instead.
            Process.Start(new ProcessStartInfo("explorer.exe", $"\"{file}\"") { UseShellExecute = false });
        else
            Process.Start(new ProcessStartInfo(file, args) { UseShellExecute = true, WorkingDirectory = dir });
    }

    static object DesktopShell()
    {
        var shellWindows = (IShellWindows)Activator.CreateInstance(Type.GetTypeFromCLSID(CLSID_ShellWindows)!)!;
        object loc = 0 /* CSIDL_DESKTOP */; object empty = null!;
        var disp = shellWindows.FindWindowSW(ref loc, ref empty, 8 /* SWC_DESKTOP */, out _, 1 /* SWFO_NEEDDISPATCH */);
        var sp = (IServiceProvider)disp;
        var sid = SID_STopLevelBrowser; var iid = typeof(IShellBrowser).GUID;
        var browser = (IShellBrowser)sp.QueryService(ref sid, ref iid);
        browser.QueryActiveShellView(out var view);
        var iidDispatch = IID_IDispatch;
        var background = view.GetItemObject(0 /* SVGIO_BACKGROUND */, ref iidDispatch);
        dynamic folderView = background;
        return folderView.Application;   // IShellDispatch2
    }

    static readonly Guid CLSID_ShellWindows = new("9BA05972-F6A8-11CF-A442-00A0C90A8F39");
    static readonly Guid SID_STopLevelBrowser = new("4C96BE40-915C-11CF-99D3-00AA004AE837");
    static readonly Guid IID_IDispatch = new("00020400-0000-0000-C000-000000000046");

    // Only FindWindowSW is called; the methods before it are declared to keep the vtable slots right.
    [ComImport, Guid("85CB6900-4D95-11CF-960C-0080C7F4EE85"), InterfaceType(ComInterfaceType.InterfaceIsDual)]
    interface IShellWindows
    {
        int Count { get; }
        [return: MarshalAs(UnmanagedType.IDispatch)] object Item([MarshalAs(UnmanagedType.Struct)] object index);
        [return: MarshalAs(UnmanagedType.IUnknown)] object _NewEnum();
        void Register([MarshalAs(UnmanagedType.IDispatch)] object pid, int hwnd, int swClass, out int cookie);
        void RegisterPending(int threadId, ref object loc, ref object locRoot, int swClass, out int cookie);
        void Revoke(int cookie);
        void OnNavigate(int cookie, ref object loc);
        void OnActivated(int cookie, [MarshalAs(UnmanagedType.VariantBool)] bool active);
        [return: MarshalAs(UnmanagedType.IDispatch)]
        object FindWindowSW(ref object pvarloc, ref object pvarlocRoot, int swClass, out int pHWND, int swfwOptions);
    }

    [ComImport, Guid("6D5140C1-7436-11CE-8034-00AA006009FA"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IServiceProvider
    {
        [return: MarshalAs(UnmanagedType.IUnknown)]
        object QueryService(ref Guid guidService, ref Guid riid);
    }

    [ComImport, Guid("000214E2-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellBrowser
    {
        void GetWindow(out nint hwnd);
        void ContextSensitiveHelp(bool enter);
        void InsertMenusSB(nint a, nint b);
        void SetMenuSB(nint a, nint b, nint c);
        void RemoveMenusSB(nint a);
        void SetStatusTextSB(nint a);
        void EnableModelessSB(bool a);
        void TranslateAcceleratorSB(nint a, short b);
        void BrowseObject(nint pidl, uint flags);
        void GetViewStateStream(uint mode, out nint stream);
        void GetControlWindow(uint id, out nint hwnd);
        void SendControlMsg(uint id, uint msg, nint w, nint l, out nint ret);
        void QueryActiveShellView(out IShellView view);
        void OnViewWindowActive(IShellView view);
        void SetToolbarItems(nint buttons, uint count, uint flags);
    }

    [ComImport, Guid("000214E3-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellView
    {
        void GetWindow(out nint hwnd);
        void ContextSensitiveHelp(bool enter);
        void TranslateAccelerator(nint msg);
        void EnableModeless(bool enable);
        void UIActivate(uint state);
        void Refresh();
        void CreateViewWindow(nint prev, nint fs, nint browser, nint rect, out nint hwnd);
        void DestroyViewWindow();
        void GetCurrentInfo(nint fs);
        void AddPropertySheetPages(uint reserved, nint fn, nint lparam);
        void SaveViewState();
        void SelectItem(nint pidl, uint flags);
        [return: MarshalAs(UnmanagedType.IUnknown)]
        object GetItemObject(uint item, ref Guid riid);
    }
}
