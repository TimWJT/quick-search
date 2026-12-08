using System.Diagnostics;
using System.Security;
using System.Security.Principal;
using System.Text;

namespace QuickFind;

/// <summary>
/// The "QuickFind" scheduled task: starts Quick Find as admin when Tim signs in, with no UAC prompt.
/// Normal launches (Start menu, shortcut) also go through it, so the prompt only shows once, at setup.
/// </summary>
internal static class Startup
{
    public const string TaskName = "QuickFind";

    public static bool TaskExists() => Run("schtasks", $"/query /tn {TaskName}") == 0;

    public static bool RunTask() => Run("schtasks", $"/run /tn {TaskName}") == 0;

    /// <summary>Creates or updates the task. Needs admin.</summary>
    public static void Install(string exePath)
    {
        using var id = WindowsIdentity.GetCurrent();
        var exe = SecurityElement.Escape(exePath);
        var user = SecurityElement.Escape(id.Name);
        // Who may do what to the task. Tim's normal-rights account may read and start it (that's what
        // lets launches skip the UAC prompt) but never change it: a task that runs as admin and can be
        // edited without admin rights would let any program gain admin rights.
        var sddl = $"D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;{id.User!.Value})";
        var xml = $"""
            <?xml version="1.0" encoding="UTF-16"?>
            <Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
              <RegistrationInfo><Description>Quick Find: instant file search. Starts at sign-in with admin rights so it can read the drives.</Description><SecurityDescriptor>{sddl}</SecurityDescriptor></RegistrationInfo>
              <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
              <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
              <Settings>
                <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
                <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
                <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
                <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
                <Priority>5</Priority>
                <AllowHardTerminate>true</AllowHardTerminate>
                <StartWhenAvailable>false</StartWhenAvailable>
                <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
              </Settings>
              <Actions Context="Author"><Exec><Command>{exe}</Command><Arguments>--background</Arguments></Exec></Actions>
            </Task>
            """;
        var file = Path.Combine(Path.GetTempPath(), "QuickFind-task.xml");
        File.WriteAllText(file, xml, Encoding.Unicode);
        try
        {
            if (Run("schtasks", $"/create /tn {TaskName} /xml \"{file}\" /f") != 0)
                throw new InvalidOperationException("Couldn't create the QuickFind scheduled task.");
        }
        finally { File.Delete(file); }
    }

    public static void Remove() => Run("schtasks", $"/delete /tn {TaskName} /f");

    static int Run(string exe, string args)
    {
        using var p = Process.Start(new ProcessStartInfo(exe, args)
        {
            CreateNoWindow = true,
            UseShellExecute = false,
            RedirectStandardOutput = true,
            RedirectStandardError = true
        })!;
        p.StandardOutput.ReadToEnd();
        p.StandardError.ReadToEnd();
        p.WaitForExit();
        return p.ExitCode;
    }
}
