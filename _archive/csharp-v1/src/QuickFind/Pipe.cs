using System.IO.Pipes;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;

namespace QuickFind;

/// <summary>
/// A named pipe the running (elevated) Quick Find listens on. Normal-rights launches use it to say
/// "show the window", and the command line uses it to search: QuickFind.exe --query "notes ext:md".
/// Only Tim's own account can connect.
/// </summary>
internal static class Pipe
{
    static string Name
    {
        get
        {
            using var id = WindowsIdentity.GetCurrent();
            return "QuickFind-" + id.User!.Value;
        }
    }

    public static void Serve(Func<string, IEnumerable<string>> handle, CancellationToken stop)
    {
        using var id = WindowsIdentity.GetCurrent();
        var security = new PipeSecurity();
        security.AddAccessRule(new PipeAccessRule(id.User!, PipeAccessRights.ReadWrite, AccessControlType.Allow));
        security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null),
            PipeAccessRights.FullControl, AccessControlType.Allow));
        security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null),
            PipeAccessRights.FullControl, AccessControlType.Allow));

        bool first = true;
        while (!stop.IsCancellationRequested)
        {
            NamedPipeServerStream server;
            try
            {
                server = NamedPipeServerStreamAcl.Create(Name, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
                    PipeTransmissionMode.Byte, PipeOptions.Asynchronous | (first ? PipeOptions.FirstPipeInstance : 0), 0, 0, security,
                    System.IO.HandleInheritability.None, first ? PipeAccessRights.ChangePermissions | PipeAccessRights.TakeOwnership : 0);
                // Made by an admin process, the pipe would refuse normal-rights callers. Label it medium (once:
                // the label belongs to the pipe, which every instance shares).
                if (first) Native.SetMediumIntegrity(server.SafePipeHandle);
            }
            catch (Exception e)
            {
                // Keep trying: without the pipe, normal launches can't reach this copy.
                Log.Write($"Pipe create failed (first={first}): {e.GetType().Name}: {e.Message}");
                if (stop.WaitHandle.WaitOne(1000)) return;
                continue;
            }
            first = false;
            try { server.WaitForConnectionAsync(stop).GetAwaiter().GetResult(); }
            catch (OperationCanceledException) { server.Dispose(); return; }
            catch (Exception e)
            {
                // A caller that connects and leaves straight away ends up here. Just listen again.
                Log.Write($"Pipe wait failed: {e.GetType().Name}: {e.Message}");
                server.Dispose();
                continue;
            }

            _ = Task.Run(() =>
            {
                using (server)
                {
                    try
                    {
                        var reader = new StreamReader(server, Encoding.UTF8);
                        var writer = new StreamWriter(server, new UTF8Encoding(false)) { AutoFlush = false };
                        var line = reader.ReadLine() ?? "";
                        foreach (var reply in handle(line)) writer.WriteLine(reply);
                        writer.Flush();
                        server.WaitForPipeDrain();
                    }
                    catch (IOException) { }
                    catch (Exception e) { Log.Write($"Pipe command failed: {e}"); }
                }
            });
        }
    }

    /// <summary>Sends one command to the running Quick Find. Null when it isn't running.</summary>
    public static List<string>? Send(string command, int timeoutMs = 300)
    {
        try
        {
            using var client = new NamedPipeClientStream(".", Name, PipeDirection.InOut);
            client.Connect(timeoutMs);
            var writer = new StreamWriter(client, new UTF8Encoding(false)) { AutoFlush = true };
            var reader = new StreamReader(client, Encoding.UTF8);
            writer.WriteLine(command);
            var lines = new List<string>();
            while (reader.ReadLine() is { } l) lines.Add(l);
            return lines;
        }
        catch (Exception e) when (e is TimeoutException or IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }
}
