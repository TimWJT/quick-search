using System.ComponentModel;
using System.Diagnostics;
using System.Windows;

namespace QuickFind;

static class Program
{
    /// <summary>
    /// QuickFind.exe                 open the search window (starts Quick Find if needed)
    /// QuickFind.exe --background    start in the tray only (used by the sign-in task)
    /// QuickFind.exe --query TEXT [--max N]   print matching paths from the running copy
    /// QuickFind.exe --status        print what's indexed
    /// QuickFind.exe --quit          close the running copy
    /// QuickFind.exe --setup         install or update: copy to Program Files, sign-in task, Start menu shortcut
    /// QuickFind.exe --uninstall     close it and remove all of that
    /// </summary>
    [STAThread]
    static int Main(string[] args)
    {
        if (args.Length > 0 && args[0] is "--query" or "--status") return Cli(args);
        if (args is ["--quit"]) return Pipe.Send("QUIT", 1000) is null ? 1 : 0;
        if (args is ["--uninstall"]) return Uninstall();
        if (args.Contains("--setup")) return Setup();

        bool background = args.Contains("--background");

        // Already running? Ask it to show its window.
        Native.AllowSetForegroundWindow(-1);
        if (Pipe.Send(background ? "PING" : "SHOW") is not null) return 0;

        if (!Native.IsElevated())
        {
            if (Startup.TaskExists() && Startup.RunTask()) return WaitForRunning(background ? "PING" : "SHOW");
            return FirstRun();
        }

        // Elevated already (the sign-in task, or Tim ran it as admin): just run here.
        var app = new App(showWindow: !background);
        app.Run();
        return 0;
    }

    static int WaitForRunning(string command)
    {
        var deadline = DateTime.UtcNow.AddSeconds(20);
        while (DateTime.UtcNow < deadline)
        {
            if (Pipe.Send(command) is not null) return 0;
            Thread.Sleep(150);
        }
        return 1;
    }

    static int FirstRun()
    {
        var answer = MessageBox.Show(
            "Quick Find reads your drives' file tables directly, which is what makes it instant. Windows only allows that with admin rights.\n\n" +
            "Click OK, then Yes on the next Windows prompt. You only do this once: Quick Find installs itself into Program Files and from then on starts by itself when you sign in, with no prompts.",
            "Set up Quick Find", MessageBoxButton.OKCancel, MessageBoxImage.Information);
        return answer == MessageBoxResult.OK ? RunElevated("--setup") : 1;
    }

    static int RunElevated(string arg)
    {
        try
        {
            using var p = Process.Start(new ProcessStartInfo(Environment.ProcessPath!, arg) { UseShellExecute = true, Verb = "runas" });
            p?.WaitForExit();
            return p?.ExitCode ?? 1;
        }
        catch (Win32Exception) { return 1; }   // Tim said no to the prompt
    }

    /// <summary>
    /// Installs (or updates) Quick Find: copies it into Program Files, where only admins can change it
    /// (the sign-in task runs it as admin, so it must not run from a folder anyone can write to), sets up
    /// the sign-in task and a Start menu shortcut, then starts the installed copy.
    /// </summary>
    static int Setup()
    {
        if (!Native.IsElevated()) return RunElevated("--setup");
        try
        {
            Installer.StopRunning();
            Installer.CopyFiles();
            Startup.Install(Installer.ExePath);
            Installer.CreateShortcut();
            Log.Write($"Installed to {Installer.Folder}");
        }
        catch (Exception e)
        {
            Log.Write("Setup failed: " + e);
            MessageBox.Show("Quick Find couldn't install itself:\n\n" + e.Message, "Quick Find",
                MessageBoxButton.OK, MessageBoxImage.Warning);
            return 1;
        }
        Native.AllowSetForegroundWindow(-1);
        return Startup.RunTask() ? WaitForRunning("SHOW") : 1;
    }

    static int Uninstall()
    {
        if (!Native.IsElevated()) return RunElevated("--uninstall");
        Installer.StopRunning();
        Startup.Remove();
        Installer.Remove();
        return 0;
    }

    static int Cli(string[] args)
    {
        Native.AttachConsole(-1);
        string command;
        if (args[0] == "--status") command = "STATUS";
        else
        {
            int max = 100;
            var words = new List<string>();
            for (int i = 1; i < args.Length; i++)
            {
                if (args[i] == "--max" && i + 1 < args.Length && int.TryParse(args[i + 1], out var m)) { max = m; i++; }
                else words.Add(args[i].Contains(' ') ? $"\"{args[i]}\"" : args[i]);
            }
            command = $"QUERY\t{max}\t{string.Join(' ', words)}";
        }
        var reply = Pipe.Send(command, 2000);
        if (reply is null)
        {
            Console.Error.WriteLine("Quick Find isn't running. Start it first (QuickFind.exe).");
            return 2;
        }
        foreach (var line in reply) Console.Out.WriteLine(line);
        Console.Out.Flush();
        return 0;
    }
}
