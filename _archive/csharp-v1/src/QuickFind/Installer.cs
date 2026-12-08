using System.Diagnostics;

namespace QuickFind;

/// <summary>The installed copy in Program Files, plus its Start menu shortcut.</summary>
internal static class Installer
{
    public static string Folder { get; } =
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "QuickFind");
    public static string ExePath => Path.Combine(Folder, "QuickFind.exe");

    static string ShortcutPath => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.Programs), "Quick Find.lnk");

    static bool RunningInstalled =>
        string.Equals(Path.GetDirectoryName(Environment.ProcessPath), Folder, StringComparison.OrdinalIgnoreCase);

    /// <summary>Closes the running copy and waits for it to exit, so its files can be replaced.</summary>
    public static void StopRunning()
    {
        Pipe.Send("QUIT", 1000);
        foreach (var p in Process.GetProcessesByName("QuickFind"))
        {
            using (p)
            {
                if (p.Id == Environment.ProcessId) continue;
                try
                {
                    // Only the installed copy: the launcher that started this setup is also called QuickFind.
                    if (!string.Equals(p.MainModule?.FileName, ExePath, StringComparison.OrdinalIgnoreCase)) continue;
                    if (!p.WaitForExit(5000)) p.Kill();
                    p.WaitForExit(2000);
                }
                catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception) { }
            }
        }
    }

    /// <summary>Copies every file the app needs (not just the exe) into Program Files.</summary>
    public static void CopyFiles()
    {
        if (RunningInstalled) return;
        Directory.CreateDirectory(Folder);
        var from = AppContext.BaseDirectory;
        foreach (var file in Directory.EnumerateFiles(from))
        {
            var ext = Path.GetExtension(file).ToLowerInvariant();
            if (ext is not (".exe" or ".dll" or ".json" or ".pdb")) continue;
            File.Copy(file, Path.Combine(Folder, Path.GetFileName(file)), overwrite: true);
        }
        if (!File.Exists(ExePath)) throw new FileNotFoundException("QuickFind.exe wasn't copied", ExePath);
    }

    public static void CreateShortcut()
    {
        var type = Type.GetTypeFromProgID("WScript.Shell")!;
        dynamic shell = Activator.CreateInstance(type)!;
        dynamic link = shell.CreateShortcut(ShortcutPath);
        link.TargetPath = ExePath;
        link.WorkingDirectory = Folder;
        link.Description = "Find files and folders by name instantly";
        link.Save();
    }

    /// <summary>Removes the shortcut, then the Program Files folder once this process has exited.</summary>
    public static void Remove()
    {
        try { File.Delete(ShortcutPath); } catch (IOException) { }
        if (!Directory.Exists(Folder)) return;
        Process.Start(new ProcessStartInfo("cmd.exe", $"/c ping 127.0.0.1 -n 3 >nul & rmdir /s /q \"{Folder}\"")
        {
            CreateNoWindow = true,
            UseShellExecute = false,
            WindowStyle = ProcessWindowStyle.Hidden
        });
    }
}
