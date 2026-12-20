using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.IO.Compression;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Threading;
using System.Xml;
using Microsoft.Win32;

[assembly: DefaultDllImportSearchPaths(DllImportSearchPath.System32)]

internal static class Setup
{
    public const string Archive = "VirtualDisplayDriver-x64.Driver.Only.zip";
    const string Release = "9238068C6288E05445381E7BFB111D71E1A554D44F5F9293D5156D181C83C066";
    public const string InfHash = "2CB2BBF71A3174BC37E5E12BE245EB8B767B6B3AAC0AB2B36DA55CCC61F943B9";
    const string Key = @"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
    const string Xml = "vdd_settings.xml";
    static readonly Dictionary<string, string> Files = new Dictionary<string, string> {
        {"MttVDD.inf", InfHash},
        {"MttVDD.dll", "B0E39E6EA01171F1DCA7B047D09100400F40883CE6A4FE1B37EB80AC095D7828"},
        {"MttVDD.cat", "EE3501E3120210E16CF198B57CAC55B23F4AD41A58F597199D99C47D6A5F5AC8"},
        {Xml, "F2D9D56CB62AB7F406B47B0C351AEBE8B22486E7567953D591F69D439E03A535"}
    };
    static readonly string Root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Local Display VDD");
    static string At(string name) { return Path.Combine(Root, name); }
    static string step;
    public static void Log(string message) { Installer.Log(message); }
    static void Step(string name) { step = name; Log("[" + name + "]"); }

    public static string Hash(string path)
    {
        using (var file = File.OpenRead(path))
        using (var sha = SHA256.Create())
            return BitConverter.ToString(sha.ComputeHash(file)).Replace("-", "");
    }

    static void Check(string file, string expected)
    {
        string actual = Hash(file);
        if (actual != expected) throw new InvalidDataException("SHA-256 mismatch for " + Path.GetFileName(file) +
            ". Expected " + expected + ", found " + actual + ". Extract a fresh copy of the kit.");
    }

    // The release pins identify the exact SignPath-signed files. Also require
    // Windows Authenticode trust for each, before creating any device.
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct FileInfoW { public uint size; public IntPtr path, handle, subject; }
    [StructLayout(LayoutKind.Sequential)]
    struct Trust {
        public uint size;
        public IntPtr policy, client;
        public uint ui, revocation, choice;
        public IntPtr file;
        public uint action;
        public IntPtr state, url;
        public uint flags, context;
        public IntPtr settings;
    }
    [DllImport("wintrust.dll", ExactSpelling = true)]
    static extern int WinVerifyTrust(IntPtr hwnd, ref Guid action, ref Trust data);

    static void VerifySignature(string path)
    {
        string name = Path.GetFileName(path);
        Step("Signature verification / " + name);
        var action = new Guid("00AAC56B-CD44-11D0-8CC2-00C04FC295EE");
        var file = new FileInfoW { size = (uint)Marshal.SizeOf(typeof(FileInfoW)), path = Marshal.StringToCoTaskMemUni(path) };
        var data = new Trust { size = (uint)Marshal.SizeOf(typeof(Trust)), ui = 2, revocation = 1,
            choice = 1, flags = 0x80, file = Marshal.AllocHGlobal((int)file.size) };
        try {
            Marshal.StructureToPtr(file, data.file, false);
            int result = WinVerifyTrust(new IntPtr(-1), ref action, ref data);
            if (result != 0) throw new InvalidDataException("Windows Authenticode rejected " + name +
                " (0x" + result.ToString("X8") + "). " + new Win32Exception(result).Message);
            Log("PASS  Windows trusts the pinned SignPath Foundation " + name + ".");
        } finally {
            Marshal.FreeHGlobal(data.file);
            Marshal.FreeCoTaskMem(file.path);
        }
    }

    internal static void Extract(string source, string folder)
    {
        string copy = Path.Combine(folder, Archive);
        File.Copy(source, copy);
        Check(copy, Release);
        using (var zip = ZipFile.OpenRead(copy)) {
            foreach (var item in Files) {
                string path = Path.Combine(folder, item.Key);
                zip.GetEntry(item.Key).ExtractToFile(path);
                Check(path, item.Value);
            }
        }
    }

    internal static void Configure(string path, int count)
    {
        var doc = new XmlDocument { XmlResolver = null };
        doc.Load(path);
        doc.SelectSingleNode("/vdd_settings/monitors/count").InnerText = count.ToString();
        doc.SelectSingleNode("/vdd_settings/logging/SendLogsThroughPipe").InnerText = "false";
        doc.SelectSingleNode("/vdd_settings/global").InnerXml = "<g_refresh_rate>30</g_refresh_rate>";
        var resolutions = doc.SelectSingleNode("/vdd_settings/resolutions");
        resolutions.RemoveAll();
        foreach (var size in new[]{"1920x1080","1280x720","2560x1440","3840x2160","1600x1200","2048x1536","2732x2048"}) {
            var pair = size.Split('x');
            var mode = doc.CreateElement("resolution");
            mode.InnerXml = "<width>" + pair[0] + "</width><height>" + pair[1] + "</height><refresh_rate>60</refresh_rate>";
            resolutions.AppendChild(mode);
        }
        doc.Save(path);
    }

    internal static bool KnownRelease(string marker)
    {
        return String.Equals(marker.Trim(), Release, StringComparison.OrdinalIgnoreCase);
    }

    static void CheckFolder()
    {
        foreach (string path in new[]{Root}.Concat(Directory.EnumerateFileSystemEntries(Root))) {
            if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
                throw new IOException("Refusing linked installation path " + path);
        }
        if (!File.Exists(At("kit.txt")) || !KnownRelease(File.ReadAllText(At("kit.txt"))))
            throw new IOException("Unrecognized installation in " + Root + ". No changes made.");
    }

    // Do not adopt a pre-existing installation just because the same
    // package was used. An exact, administrator-protected record is required.
    internal static void CheckOwnership(bool owned, string record, string[] devices, string[] packages, bool hasKey)
    {
        if (!owned && (hasKey || devices.Length != 0 || packages.Length != 0))
            throw new IOException("Found an existing VirtualDrivers installation outside this kit. Leaving it untouched.");
        if (record != null && !System.Text.RegularExpressions.Regex.IsMatch(record, @"\AROOT\\DISPLAY\\[0-9]{4}\z",
            System.Text.RegularExpressions.RegexOptions.IgnoreCase))
            throw new IOException("Invalid adapter instance record.");
        if (devices.Length > 1 || packages.Length > 1 ||
            (devices.Length == 1 && !String.Equals(devices[0], record, StringComparison.OrdinalIgnoreCase)) ||
            (packages.Length != 0 && record == null))
            throw new IOException("The adapter or driver package does not match this kit's ownership records. No changes made.");
    }

    static int Remove(string[] devices, string[] packages, bool hasKey)
    {
        Step("Removal / retire display pool");
        if (File.Exists(At("pool.txt"))) File.Move(At("pool.txt"), At("retired.txt"));
        if (devices.Length > 0) {
            Step("Removal / adapter " + devices[0]);
            if (VddDevice.Remove(devices[0])) return 3010;
        }
        if (packages.Length > 0) {
            Step("Removal / driver " + packages[0]);
            if (VddDevice.DeletePackage(packages[0])) return 3010;
        }
        Step("Removal / kit configuration");
        if (hasKey) Registry.LocalMachine.DeleteSubKey(Key);
        foreach (var name in Files.Keys.Concat(new[]{Archive, "instance.txt", "retired.txt", "pool.tmp", "kit.txt"}))
            File.Delete(At(name));
        if (!Directory.EnumerateFileSystemEntries(Root).Any()) Directory.Delete(Root);
        Log("PASS  Kit driver removed.");
        return 0;
    }

    static int Change(bool remove)
    {
        Step("Preflight / close running displays");
        if (Process.GetProcessesByName("Local Display").Length != 0 || Process.GetProcessesByName("display-desktop").Length != 0)
            throw new IOException("Close Local Display before running setup.");
        Step("Inventory / previous installation");
        bool owned = Directory.Exists(Root);
        if (owned) CheckFolder();
        string record = owned && File.Exists(At("instance.txt")) ? File.ReadAllText(At("instance.txt")).Trim() : null;
        bool hasKey, emptyKey;
        using (var key = Registry.LocalMachine.OpenSubKey(Key)) {
            hasKey = key != null;
            // An interruption between creating our key and writing VDDPATH
            // leaves it empty. Resume only inside the verified kit folder.
            emptyKey = owned && hasKey && key.ValueCount == 0 && key.SubKeyCount == 0;
            if (emptyKey)
                hasKey = false;
            if (hasKey && (!owned || key.ValueCount != 1 || key.SubKeyCount != 0 ||
                !String.Equals(key.GetValue("VDDPATH") as string, Root, StringComparison.OrdinalIgnoreCase)))
                throw new IOException("Existing or incomplete VirtualDrivers registry configuration. Cannot prove ownership.");
        }
        Step("Inventory / driver store");
        var packages = VddDevice.Packages();
        Step("Inventory / adapter instances");
        var devices = VddDevice.Devices();
        Log("Kit folder=" + owned + ", registry=" + hasKey + ", recorded adapter=" + (record ?? "none") +
            ", devices=" + String.Join(",", devices) + ", packages=" + String.Join(",", packages));
        CheckOwnership(owned, record, devices, packages, hasKey);
        if (remove) {
            if (owned) return Remove(devices, packages, hasKey || emptyKey);
            Log("No kit installation found. Nothing to remove.");
            return 0;
        }
        if (owned && File.Exists(At("retired.txt")))
            throw new IOException("Removal is incomplete. Choose R to finish before installing again.");
        if (Directory.Exists(@"C:\VirtualDisplayDriver"))
            throw new IOException("Existing C:\\VirtualDisplayDriver configuration detected. Leaving it untouched.");

        bool published = owned && File.Exists(At("pool.txt"));
        int count = 4;
        if (published) {
            var lines = File.ReadAllLines(At("pool.txt"));
            if (lines.Length != 2 || !String.Equals(lines[0], record, StringComparison.OrdinalIgnoreCase) ||
                !Int32.TryParse(lines[1], out count) || count < 1 || count > 16)
                throw new IOException("Inconsistent pool record. Choose R to remove this kit before reinstalling.");
        }
        if (owned) Log(published ? "Previous setup detected. Checking whether the driver can be reused." :
            "Partial installation detected. Resuming only verified kit operations.");

        Step("Integrity / verify ZIP, INF, catalog, DLL and settings");
        string stage = Root + ".stage-" + Guid.NewGuid().ToString("N");
        Directory.CreateDirectory(stage);
        try {
            Extract(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, Archive), stage);
            Log("PASS  Archive and all four files match the pinned upstream SHA-256 digests.");
            VerifySignature(Path.Combine(stage, "MttVDD.cat"));
            VerifySignature(Path.Combine(stage, "MttVDD.dll"));
            Step("Configuration / prepare protected driver files");
            Configure(Path.Combine(stage, Xml), count);
            if (!owned) {
                File.WriteAllText(Path.Combine(stage, "kit.txt"), Release, Encoding.ASCII);
                Directory.Move(stage, Root);
            } else {
                foreach (var name in Files.Keys.Concat(new[]{Archive})) {
                    if (!File.Exists(At(name))) File.Copy(Path.Combine(stage, name), At(name));
                    if (name != Xml) Check(At(name), name == Archive ? Release : Files[name]);
                    else if (!published && devices.Length == 0)
                        File.Copy(Path.Combine(stage, name), At(name), true);
                }
            }
        } finally {
            if (Directory.Exists(stage)) {
                foreach (var name in Files.Keys.Concat(new[]{Archive,"kit.txt"})) File.Delete(Path.Combine(stage,name));
                Directory.Delete(stage);
            }
        }
        if (!hasKey) {
            Step("Configuration / register VDDPATH");
            using (var key = Registry.LocalMachine.CreateSubKey(Key)) key.SetValue("VDDPATH", Root);
        }
        if (devices.Length == 0) {
            if (published) {
                Step("Configuration / retire stale display record");
                File.Delete(At("pool.txt"));
                published = false;
            }
            Step("Driver installation / register dedicated adapter");
            record = VddDevice.Register(At("instance.txt"));
            Log("Registered " + record);
        } else Log("Reusing the recorded adapter " + record + ".");
        Step("Driver installation / check existing binding");
        if (devices.Length == 0 || packages.Length == 0 || !VddDevice.Started(record, packages[0])) {
            Step("Driver installation / Windows Plug and Play binding");
            if (VddDevice.Bind(At("MttVDD.inf"), record)) {
                Log("Windows requested a restart. Restart manually and choose I again.");
                return 3010;
            }
        } else Log("Existing driver is running. Skipping registration and binding.");
        Step("Driver installation / verify selected package and adapter status");
        packages = VddDevice.Packages();
        if (packages.Length != 1 || !VddDevice.Started(record, packages[0]))
            throw new IOException("Windows did not start the registered adapter with the verified driver. Retry I after a restart or choose R to remove the kit.");
        Log("PASS  Driver installed and running on " + record + " with " + packages[0] + ".");
        Step("Configuration / publish display pool");
        if (!published) {
            File.WriteAllLines(At("pool.tmp"), new[]{record, count.ToString()}, Encoding.ASCII);
            File.Move(At("pool.tmp"), At("pool.txt"));
        }
        return 0;
    }

    public static int Run(bool remove)
    {
        using (var gate = new Mutex(false, @"Global\LocalDisplay.DriverSetup.26-12-3")) {
            bool locked = false;
            try {
                Step("Setup / acquire installation lock");
                try { locked = gate.WaitOne(0); } catch (AbandonedMutexException) { locked = true; }
                if (!locked) throw new IOException("Another setup is running. Wait for it to finish.");
                return Change(remove);
            } catch {
                Log("FAILED  " + step);
                if (!remove && step.StartsWith("Driver installation", StringComparison.Ordinal))
                    Log("Setup kept the kit records for retry. Choose I to retry or R to remove this kit.");
                throw;
            } finally { if (locked) gate.ReleaseMutex(); }
        }
    }
}
