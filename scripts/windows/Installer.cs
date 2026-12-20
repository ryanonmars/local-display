using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Security.Principal;
using System.Text;

// Run the UI and display preparation on the interactive user's desktop.
// Only the two fixed, privileged driver operations go through ShellExecute.
internal static class Installer
{
    const int Reboot = 3010;
    const int Cancelled = 1223;
    static StreamWriter log;
    static string logPath;
    static string operation = "Initialize setup";

    public static void Log(string message)
    {
        string line = DateTime.Now.ToString("HH:mm:ss") + "  " + message;
        Console.WriteLine(line);
        if (log != null) log.WriteLine(line);
    }

    static void Step(string name)
    {
        operation = name;
        Log(name);
    }

    static void Report(Exception error)
    {
        Log("FAILED - " + operation);
        for (; error != null; error = error.InnerException)
        {
            var native = error as Win32Exception;
            string code = native == null
                ? "HRESULT 0x" + error.HResult.ToString("X8")
                : "Windows error " + native.NativeErrorCode + " (0x" + native.NativeErrorCode.ToString("X8") + ")";
            Log(code + " - " + error.Message);
        }
    }

    static bool Administrator()
    {
        using (var identity = WindowsIdentity.GetCurrent())
            return new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
    }

    static string WorkerDirectory()
    {
        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
            "Local Display Setup Logs");
    }

    static void OpenLog(string directory, Guid id)
    {
        DirectoryInfo folder = Directory.CreateDirectory(directory);
        if ((folder.Attributes & FileAttributes.ReparsePoint) != 0)
            throw new IOException("Setup log directory must not be a link: " + directory);
        string path = Path.Combine(directory, id.ToString("N") + ".log");
        log = new StreamWriter(new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.Read),
            new UTF8Encoding(false)) { AutoFlush = true };
        logPath = path;
        Log("Local Display setup  " + DateTimeOffset.Now.ToString("u"));
        Log("Log file: " + path);
    }

    static int Worker(string[] args)
    {
        Guid id;
        if (args.Length != 2 || (args[0] != "--install" && args[0] != "--remove") ||
            !Guid.TryParseExact(args[1], "N", out id) || !Administrator())
            throw new UnauthorizedAccessException("Launch setup normally and approve the Windows prompt.");

        // The unprivileged caller may choose only a nonce, never a file path.
        Step("Create protected driver log");
        OpenLog(WorkerDirectory(), id);
        Step(args[0] == "--install" ? "Install or repair driver" : "Remove driver");
        int code = Setup.Run(args[0] == "--remove");
        Log("Driver operation exit code " + code);
        return code;
    }

    static int Elevate(bool remove)
    {
        Guid id = Guid.NewGuid();
        string remoteLog = Path.Combine(WorkerDirectory(), id.ToString("N") + ".log");
        Step("Request administrator approval for driver " + (remove ? "removal" : "installation"));
        Log("Administrator log: " + remoteLog);
        var start = new ProcessStartInfo {
            FileName = Assembly.GetExecutingAssembly().Location,
            Arguments = (remove ? "--remove " : "--install ") + id.ToString("N"),
            WorkingDirectory = Environment.SystemDirectory,
            UseShellExecute = true,
            Verb = "runas"
        };
        int code;
        try
        {
            using (Process worker = Process.Start(start))
            {
                if (worker == null) throw new IOException("Windows did not start the administrator process.");
                worker.WaitForExit();
                code = worker.ExitCode;
            }
        }
        catch (Win32Exception ex) when (ex.NativeErrorCode == Cancelled)
        {
            Log("Administrator approval cancelled (Windows error 1223). No driver changes were started.");
            return Cancelled;
        }

        Step("Read administrator results");
        if (!File.Exists(remoteLog))
            throw new IOException("The administrator process exited with code " + code +
                " before its log was available. Driver status is unknown.");
        foreach (string line in File.ReadLines(remoteLog))
        {
            Console.WriteLine(line);
            log.WriteLine(line);
        }
        if (code == Reboot)
            Log("Restart Windows manually. Then choose " + (remove ? "R to finish removal." : "I to finish the installation."));
        else if (code != 0)
            Log("Driver operation failed (exit " + code + "). Display preparation was skipped.");
        return code;
    }

    static int Prepare(string app)
    {
        Step("Prepare inactive monitors in the current desktop session");
        var start = new ProcessStartInfo(app, "--prepare-vdd") {
            WorkingDirectory = Path.GetDirectoryName(app),
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8
        };
        using (Process child = Process.Start(start))
        {
            var output = child.StandardOutput.ReadToEndAsync();
            var error = child.StandardError.ReadToEndAsync();
            child.WaitForExit();
            if (output.Result.Length != 0) Log(output.Result.TrimEnd());
            if (error.Result.Length != 0) Log(error.Result.TrimEnd());
            if (child.ExitCode == 0)
                Log("Ready. Open Local Display.exe normally and choose Extend.");
            else
                Log("Preparation failed (exit " + child.ExitCode +
                    "). Keep a physical display as primary, close active sessions and retry P.");
            return child.ExitCode;
        }
    }

    static int Menu()
    {
        string app = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "Local Display.exe");
        Console.WriteLine(@"
Close Local Display, save your work and keep a physical display as primary.
Setup adds a signed VirtualDrivers adapter with four virtual monitors.
These may briefly activate. Preparation saves them as inactive.

  I   Install or retry, then prepare
  P   Retry display preparation only
  R   Remove the kit driver
  Q   Quit");
        while (true)
        {
            Console.Write("Choose I, P, R or Q: ");
            char key = char.ToUpperInvariant(Console.ReadKey().KeyChar);
            Console.WriteLine();
            if (key == 'Q') return 0;
            if (key != 'R' && key != 'I' && key != 'P') continue;
            Step("Selected " + key);
            if (key == 'R') return Elevate(true);
            if (!File.Exists(app))
                throw new FileNotFoundException("Extract the entire ZIP first. Missing " + app);
            if (key == 'I')
            {
                Step("Preflight / driver archive");
                if (!File.Exists(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, Setup.Archive)))
                    throw new FileNotFoundException("Missing " + Setup.Archive + ". Extract the full kit and keep the inner ZIP intact.");
                int code = Elevate(false);
                if (code != 0) return code;
            }
            return Prepare(app);
        }
    }

    public static int Main(string[] args)
    {
        bool interactive = args.Length == 0;
        bool pause = interactive;
        try
        {
            if (!interactive) return Worker(args);
            OpenLog(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Local Display", "Setup Logs"), Guid.NewGuid());
            if (Administrator())
                throw new InvalidOperationException("Start setup normally. Only driver changes require administrator approval.");
            Log("Windows " + Environment.OSVersion.Version + ", x64 installer v2");
            return Menu();
        }
        catch (Exception ex)
        {
            pause = interactive || log == null;
            Report(ex);
            return 1;
        }
        finally
        {
            if (log != null) log.Dispose();
            if (pause && !Console.IsInputRedirected)
            {
                if (logPath != null) Console.WriteLine("Saved log: " + logPath);
                Console.WriteLine("Press any key to close.");
                Console.ReadKey(true);
            }
        }
    }
}
