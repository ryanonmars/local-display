using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;

// Native device management. No WDK, PowerShell module or external installer.
internal static class VddDevice {
    const string Hardware = @"Root\MttVDD";
    static readonly Guid Display = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");
    static readonly string InfDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "INF");

    [StructLayout(LayoutKind.Sequential)]
    struct Device {
        public int size;
        public Guid display;
        public uint devInst;
        public IntPtr reserved;
    }
    [DllImport("setupapi.dll", SetLastError=true)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid display, IntPtr owner);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfo(IntPtr set, string name, ref Guid display, string description, IntPtr owner, int flags, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiOpenDeviceInfo(IntPtr set, string id, IntPtr owner, int flags, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryProperty(IntPtr set, ref Device device, int key, byte[] data, int bytes);
    [DllImport("setupapi.dll", SetLastError=true)]
    static extern bool SetupDiCallClassInstaller(int operation, IntPtr set, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiGetDeviceInstanceId(IntPtr set, ref Device device, StringBuilder id, int length, IntPtr required);
    [DllImport("setupapi.dll")]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevices(IntPtr owner, string hardware, string inf, int flags, out bool reboot);
    [DllImport("newdev.dll", SetLastError=true)]
    static extern bool DiUninstallDevice(IntPtr owner, IntPtr set, ref Device device, int flags, out bool reboot);
    [StructLayout(LayoutKind.Sequential)]
    struct PropertyKey {
        public Guid format;
        public int key;
    }
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern IntPtr SetupDiGetClassDevs(IntPtr cls, string enumerator, IntPtr parent, int flags);
    [DllImport("setupapi.dll", SetLastError=true)]
    static extern bool SetupDiEnumDeviceInfo(IntPtr set, int index, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiGetDeviceRegistryProperty(IntPtr set, ref Device device, int key, out int type, [Out] byte[] bytes, int size, out int used);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiGetDeviceProperty(IntPtr set, ref Device device, ref PropertyKey key, out int type, [Out] byte[] bytes, int size, out int used, int flags);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupUninstallOEMInf(string name, int flags, IntPtr reserved);
    [DllImport("cfgmgr32.dll")]
    static extern int CM_Get_DevNode_Status(out uint status, out uint problem, uint node, int flags);

    static void Fail(string op, int code) {
        string detail = op + " failed (" + code + ", 0x" + code.ToString("X8") + ") " + new Win32Exception(code).Message;
        Setup.Log(detail);
        throw new Win32Exception(code, detail);
    }
    static void Check(bool ok, string op) {
        if (!ok) Fail(op, Marshal.GetLastWin32Error());
    }

    static bool HasHardware(IntPtr set, ref Device data, bool rootOnly) {
        byte[] buffer = new byte[4096];
        int type, size;
        while (!SetupDiGetDeviceRegistryProperty(set, ref data, 1, out type, buffer, buffer.Length, out size)) {
            int error = Marshal.GetLastWin32Error();
            if (error == 13) return false; // SPDRP_HARDWAREID is optional.
            if (error != 122 || size <= buffer.Length || size > 1024 * 1024) Fail("Read hardware IDs", error);
            buffer = new byte[size];
        }
        if (type != 7 || size % 2 != 0) throw new InvalidDataException("Invalid hardware ID list.");
        foreach (string id in Encoding.Unicode.GetString(buffer, 0, size).Split('\0')) {
            if (Hardware.Equals(id, StringComparison.OrdinalIgnoreCase) ||
                (!rootOnly && "MttVDD".Equals(id, StringComparison.OrdinalIgnoreCase))) return true;
        }
        return false;
    }

    static string Instance(IntPtr set, ref Device data) {
        StringBuilder id = new StringBuilder(256);
        Check(SetupDiGetDeviceInstanceId(set, ref data, id, id.Capacity, IntPtr.Zero), "Read device instance ID");
        return id.ToString();
    }

    public static string[] Devices() {
        Setup.Log("Checking installed and disconnected VirtualDrivers devices.");
        // DIGCF_ALLCLASSES without DIGCF_PRESENT also finds incomplete installs.
        IntPtr set = SetupDiGetClassDevs(IntPtr.Zero, null, IntPtr.Zero, 4);
        Check(set != new IntPtr(-1), "Enumerate PnP devices");
        try {
            var devices = new List<string>();
            Device data = new Device { size = Marshal.SizeOf(typeof(Device)) };
            for (int index = 0; ; index++) {
                if (!SetupDiEnumDeviceInfo(set, index, ref data)) {
                    int error = Marshal.GetLastWin32Error();
                    if (error == 259) break;
                    Fail("Enumerate PnP device", error);
                }
                if (HasHardware(set, ref data, false)) devices.Add(Instance(set, ref data));
            }
            Setup.Log("Matching devices [" + string.Join(", ", devices) + "]");
            return devices.ToArray();
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }

    static bool IsOem(string name) {
        return Regex.IsMatch(name, @"\Aoem[0-9]+\.inf\z", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);
    }

    public static string[] Packages() {
        Setup.Log("Checking published VirtualDrivers packages.");
        var found = new List<string>();
        foreach (string path in Directory.EnumerateFiles(InfDir, "oem*.inf")) {
            string name = Path.GetFileName(path);
            if (!IsOem(name)) continue;
            // Windows publishes copies as oemNN.inf. The INF can be UTF-16 or ANSI.
            string content = File.ReadAllText(path);
            if (content.IndexOf("MttVDD", StringComparison.OrdinalIgnoreCase) < 0) continue;
            if (Setup.Hash(path) != Setup.InfHash)
                throw new InvalidOperationException("Found a different VirtualDrivers package (" + name + "). Refusing to change it.");
            found.Add(name);
        }
        Setup.Log("Matching driver packages [" + string.Join(", ", found) + "]");
        return found.ToArray();
    }

    static IntPtr OpenList() {
        Guid display = Display;
        IntPtr set = SetupDiCreateDeviceInfoList(ref display, IntPtr.Zero);
        Check(set != new IntPtr(-1), "Create display device list");
        return set;
    }

    static Device OpenOwned(IntPtr set, string id) {
        if (!Regex.IsMatch(id, @"\AROOT\\DISPLAY\\[0-9]{4}\z", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant))
            throw new InvalidDataException("Unexpected display instance ID.");
        Device data = new Device { size = Marshal.SizeOf(typeof(Device)) };
        Check(SetupDiOpenDeviceInfo(set, id, IntPtr.Zero, 0, ref data), "Open adapter " + id);
        if (data.display != Display || !HasHardware(set, ref data, true) ||
            !Instance(set, ref data).Equals(id, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Recorded adapter identity changed. Stopping.");
        return data;
    }

    public static string Register(string recordPath) {
        Setup.Log("Registering the dedicated root display adapter.");
        if (Devices().Length != 0) throw new InvalidOperationException("A VirtualDrivers device already exists.");
        IntPtr set = OpenList();
        try {
            Guid display = Display;
            Device data = new Device { size = Marshal.SizeOf(typeof(Device)) };
            Check(SetupDiCreateDeviceInfo(set, "Display", ref display, "Local Display VDD", IntPtr.Zero, 1, ref data), "Create display device");
            byte[] ids = Encoding.Unicode.GetBytes(Hardware + "\0\0");
            Check(SetupDiSetDeviceRegistryProperty(set, ref data, 1, ids, ids.Length), "Set adapter hardware ID");
            string id = Instance(set, ref data);
            Setup.Log("Recording " + id + " before registering it with Plug and Play.");
            File.WriteAllText(recordPath, id, Encoding.ASCII);
            if (!SetupDiCallClassInstaller(0x19, set, ref data)) {
                int error = Marshal.GetLastWin32Error();
                Fail("Register display device (DIF_REGISTERDEVICE)", error);
            }
            return id;
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }

    public static bool Bind(string infPath, string record) {
        Setup.Log("Installing the verified INF with UpdateDriverForPlugAndPlayDevices.");
        if (Setup.Hash(infPath) != Setup.InfHash) throw new InvalidDataException("Driver INF changed.");
        string[] found = Devices();
        for (int attempt = 0; found.Length == 0 && attempt < 10; attempt++) {
            Thread.Sleep(300);
            found = Devices();
        }
        if (found.Length != 1 || !String.Equals(found[0], record, StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("Expected only the recorded VirtualDrivers device " + record + ".");
        bool restart;
        Check(UpdateDriverForPlugAndPlayDevices(IntPtr.Zero, Hardware, Path.GetFullPath(infPath), 0, out restart),
              "Install driver (UpdateDriverForPlugAndPlayDevices)");
        Setup.Log("Driver installation succeeded. Restart requested = " + restart);
        return restart;
    }

    public static bool Started(string id, string oemName) {
        Setup.Log("Checking device start and selected driver for " + id);
        IntPtr set = OpenList();
        try {
            var key = new PropertyKey { format = new Guid("a8b865dd-2e3d-4094-ad97-e593a70c75d6"), key = 5 };
            byte[] buffer = new byte[1024];
            string previous = null;
            for (int attempt = 0; attempt < 20; attempt++) {
                if (attempt > 0) Thread.Sleep(500);
                Device data = OpenOwned(set, id);
                uint status, problem;
                int result = CM_Get_DevNode_Status(out status, out problem, data.devInst, 0);
                int type, size;
                string selected = "";
                if (SetupDiGetDeviceProperty(set, ref data, ref key, out type, buffer, buffer.Length, out size, 0)) {
                    if (type != 18 || size % 2 != 0) throw new InvalidDataException("Invalid driver INF property.");
                    selected = Encoding.Unicode.GetString(buffer, 0, size).TrimEnd('\0');
                } else {
                    int error = Marshal.GetLastWin32Error();
                    if (error != 1168) Fail("Read DEVPKEY_Device_DriverInfPath", error);
                }
                string detail = "CM result 0x" + result.ToString("X") + ", status 0x" + status.ToString("X") +
                    ", problem " + problem + ", selected INF [" + selected + "], expected [" + oemName + "]";
                if (previous != detail) Setup.Log(detail);
                previous = detail;
                if (result == 0 && (status & 0x408) == 8 && selected.Equals(oemName, StringComparison.OrdinalIgnoreCase))
                    return true;
            }
            return false;
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }

    public static bool Remove(string id) {
        Setup.Log("Removing only the recorded adapter " + id);
        IntPtr set = OpenList();
        try {
            Device data = OpenOwned(set, id);
            bool restart;
            Check(DiUninstallDevice(IntPtr.Zero, set, ref data, 0, out restart), "Remove display adapter (DiUninstallDevice)");
            return restart;
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }

    public static bool DeletePackage(string oemName) {
        Setup.Log("Removing the verified driver package " + oemName);
        if (!IsOem(oemName) || Setup.Hash(Path.Combine(InfDir, oemName)) != Setup.InfHash)
            throw new InvalidOperationException("Driver package identity changed. Stopping.");
        // No force flag. SetupAPI refuses deletion when a device still uses it.
        Check(SetupUninstallOEMInf(oemName, 0, IntPtr.Zero), "Uninstall driver package " + oemName);
        return false;
    }
}
