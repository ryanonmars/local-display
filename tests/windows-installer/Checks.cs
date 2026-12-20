using System;
using System.IO;
using System.Xml;

internal static class Checks
{
    static void Reject<T>(Action action) where T : Exception
    {
        try { action(); }
        catch (T) { return; }
        throw new Exception("Unsafe input accepted.");
    }

    static void Main(string[] args)
    {
        const string id = @"ROOT\DISPLAY\0001";
        string[] none = Array.Empty<string>(), device = { id }, package = { "oem9.inf" };
        Setup.CheckOwnership(false, null, none, none, false);
        Setup.CheckOwnership(true, null, none, none, true);
        Setup.CheckOwnership(true, id, none, package, true);
        Setup.CheckOwnership(true, id, device, none, true);
        Setup.CheckOwnership(true, id.ToLowerInvariant(), device, package, true);
        Reject<IOException>(() => Setup.CheckOwnership(false, null, none, none, true));
        Reject<IOException>(() => Setup.CheckOwnership(false, null, none, package, false));
        Reject<IOException>(() => Setup.CheckOwnership(false, id, device, none, false));
        Reject<IOException>(() => Setup.CheckOwnership(true, null, device, package, true));
        Reject<IOException>(() => Setup.CheckOwnership(true, @"ROOT\DISPLAY\0002", device, package, true));
        Reject<IOException>(() => Setup.CheckOwnership(true, "bad", none, none, true));
        Reject<IOException>(() => Setup.CheckOwnership(true, id, device, new[]{"oem9.inf","oem10.inf"}, true));
        Reject<IOException>(() => Setup.CheckOwnership(true, id, new[]{id,id}, package, true));

        var temp = Directory.CreateTempSubdirectory();
        try {
            string archive = args[0];
            if (!Setup.KnownRelease(Setup.Hash(archive).ToLowerInvariant()) || Setup.KnownRelease("other"))
                throw new Exception("Legacy kit marker mismatch.");
            Setup.Extract(archive, temp.FullName);
            string path = Path.Combine(temp.FullName, "vdd_settings.xml");
            Setup.Configure(path, 4);
            var doc = new XmlDocument();
            doc.Load(path);
            if (doc.SelectSingleNode("/vdd_settings/monitors/count").InnerText != "4" ||
                doc.SelectSingleNode("/vdd_settings/logging/SendLogsThroughPipe").InnerText != "false" ||
                doc.SelectNodes("/vdd_settings/resolutions/resolution[refresh_rate=60]").Count != 7)
                throw new Exception("Unexpected display configuration.");
            string bad = Path.Combine(temp.FullName, "bad.zip");
            File.WriteAllText(bad, "invalid");
            Reject<InvalidDataException>(() => Setup.Extract(bad, temp.CreateSubdirectory("bad").FullName));
            Console.WriteLine("Passed installer ownership, retry, archive integrity and configuration checks.");
        } finally { temp.Delete(true); }
    }
}
