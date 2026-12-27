using System;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Threading;
using System.Text.Json;
using E1Local;

static void Require(bool ok)
{
    if (!ok) throw new InvalidOperationException("Contract assertion failed");
}

const string probe = """
    {"abi":1,"adb":"authorization-required","wifi":"unpaired","render":"missing","capture":"found","elapsedMs":1700}
    """;
var result = Diagnostics.Decode(probe);
var report = result.Export(new Version(10, 0, 26100), new Version(0, 2, 0));
using var doc = JsonDocument.Parse(report);
var root = doc.RootElement;
Require(root.GetProperty("adb").GetString() == "authorization-required");
Require(root.GetProperty("elapsedMs").GetUInt32() == 1700);
Require(root.GetProperty("capture").GetString() == "found");
Require(root.GetProperty("audioFrames").GetString() == "untested");
Require(root.GetProperty("keys").GetString() == "untested");
Require(result.Items.Count >= 8);
var blocked = Diagnostics.Decode(probe.Replace("authorization-required", "interface-blocked"));
Require(blocked.Items[0].Advice.Contains("占用"));
var usbFailure = Diagnostics.Decode(probe.Replace("authorization-required", "usb-unavailable"));
Require(usbFailure.Items[0].Advice.Contains("WinUSB") && usbFailure.Items[0].Advice.Contains("占用"));
foreach (var malformed in new[] {
    "{}",
    probe.Replace("\"abi\":1", "\"abi\":2"),
    probe.Replace("unpaired", "192.168.1.7"),
    probe.Replace("found", "private audio driver"),
    probe.Replace("missing", "C:\\\\private\\\\recording.wav"),
    probe.Replace("authorization-required", "a-secret"),
    probe.Replace("1700", "-1"),
    probe.Replace("1700", "null"),
    probe.Replace("1700", "1700,\"elapsedMs\":3"),
    probe.Replace("1700", "1700,\"token\":\"private\""),
    probe.Replace("1700", "1700,\"name\":\"secret.exe\""),
    probe.Replace("\"missing\"", "null")
})
{
    try { Diagnostics.Decode(malformed); }
    catch (JsonException) { continue; }
    throw new InvalidOperationException("Unsafe or unsupported diagnosis accepted");
}
Console.WriteLine("Redaction, schema, version and untested state checks passed.");

var legacy = DeviceList.Parse("""{"count":0,"items":[]}""");
Require(legacy.BatteryText == "未提供" && legacy.SpaceText == "未提供");
var empty = DeviceList.Parse("""{"count":0,"battery":0,"availableBytes":0,"items":[]}""");
Require(empty.BatteryText == "0%" && empty.SpaceText == "0 B");
var useful = DeviceList.Parse("""{"count":0,"battery":92,"availableBytes":5700000000,"clockUndo":37,"items":[]}""");
Require(useful.BatteryText == "92%" && useful.SpaceText == "5.7 GB" && useful.ClockUndo == 37);
var invalid = DeviceList.Parse("""{"count":0,"battery":101,"availableBytes":18446744073709551615,"items":[]}""");
Require(invalid.BatteryText == "未提供" && invalid.SpaceText == "未提供");

var prefs = new Preferences();
Require(!Wire.Encode(prefs.Refresh("A")).Contains("clock"));
prefs = prefs with { ClockSetup = "A" };
Require(Wire.Encode(prefs.Refresh("A")).Contains("\"setupID\":\"A\""));
Require(!Wire.Encode(prefs.Refresh("B")).Contains("clock"));
Require(Wire.Encode(prefs.Refresh("A",37)).Contains("\"undo\":37"));
Require(Standby.Delay(0,15_000) == 15_000 && Standby.Delay(12_000,0) == 10_100);
Require(Standby.Delay(0,0) == 4000);
var wake = new RefreshQueue();
wake.Request("A", "archive");
Require(!wake.Take("A","archive",busy:true));
Require(wake.Take("A","archive",busy:false));
Require(!wake.Take("A","archive",busy:false));
wake.Request("A", "archive");
Require(!wake.Take("B","archive",busy:false));
Require(!wake.Take("A","archive",busy:false));
wake.Request("A", "archive");
Require(!wake.Take("A","changed",busy:false));
var bindings = new Bindings();
Require(bindings.Stop.Key == 13 && bindings.VolumeUp == null && bindings.VolumeDown == null);
Require(bindings.IsDefault && bindings.Toggle.Key == 120 && bindings.Hold.Key == 121);
Require(!bindings.TryAssign(5,bindings.Stop,out _));
Require(bindings.TryAssign(5,new Chord(65,[162]),out var extra));
Require(!extra.IsDefault && !(extra with { VolumeUp=null, Toggle=new Chord(120,[162]) }).IsDefault);
Require(!extra.TryAssign(6,new Chord(65,[163]),out _));
Require(extra.TryAssign(5,null,out var cleared) && cleared.VolumeUp is null);
Require(cleared.IsDefault);
Require(!extra.TryAssign(3,null,out _));
Console.WriteLine("Device telemetry, pair-bound clock, standby, deferred refresh and five-key controls passed.");

var temp = Directory.CreateTempSubdirectory("e1-delivery-");
try {
    var source = Folder.Select(temp.CreateSubdirectory("archive").FullName);
    var target = Folder.Select(temp.CreateSubdirectory("drop").FullName);
    var path = Path.Combine(source.Directory,"test.mp3");
    var dest = Path.Combine(target.Directory,"test.mp3");
    File.WriteAllText(path,"audio fixture");
    var digest = Convert.ToHexString(SHA256.HashData(File.ReadAllBytes(path))).ToLowerInvariant();
    var file = new SyncedFile(2,path,true,digest);
    var batch = new Archive(false,"","cancelled",1,0,0,1,2,[file]);
    Require(batch.ForDelivery(false).Length == 0);
    Require((batch with { State="complete" }).ForDelivery(true).Length == 0);
    Require((batch with { State="failed" }).ForDelivery(false).Length == 1);
    DeliveryResult Drop(params SyncedFile[] files) => Delivery.Copy(source,target,files,CancellationToken.None);
    Require(Drop(file with { Imported=false }).Pending.Length == 0 && !File.Exists(dest));
    Require(Drop(file with { Sha256="wrong" }).Pending.Length == 1 && !File.Exists(dest));
    Require(Drop(file,file).Copied == 1 && File.ReadAllText(dest) == "audio fixture");
    Require(Drop(file) is { Copied:0, Pending.Length:0 });
    File.WriteAllText(dest,"other");
    Require(Drop(file).Pending.Length == 1 && File.ReadAllText(dest) == "other");
    var other = Folder.Select(temp.CreateSubdirectory("other").FullName);
    Require(Delivery.Copy(source,other,[file],CancellationToken.None).Copied == 1);
    Require(Delivery.Copy(source,source,[file],CancellationToken.None).Pending.Length == 1);
    Require(Drop(file with { Path=Path.Combine(other.Directory,"test.mp3") }).Pending.Length == 1);
    Require(Delivery.Copy(source,target with { Identity="replaced" },[file],CancellationToken.None).Pending.Length == 1);
    if (OperatingSystem.IsWindows())
    {
        string stable;
        using (var lease = source.Hold())
        {
            Require(lease.AccessPath.StartsWith(@"\\?\Volume{",StringComparison.OrdinalIgnoreCase));
            stable = Path.Combine(lease.AccessPath,Path.GetFileName(path));
            Require(File.ReadAllText(stable) == "audio fixture");
        }
        var safeDrop = Folder.Select(temp.CreateSubdirectory("guid-output").FullName);
        Require(Delivery.Copy(source,safeDrop,[file with { Path=stable }],CancellationToken.None).Copied == 1);
        Require(File.ReadAllText(Path.Combine(safeDrop.Directory,"test.mp3")) == "audio fixture");
        string original = other.Directory;
        string moved = original + "-moved";
        using (other.Hold())
        {
            try { Directory.Move(original,moved); throw new Exception("Directory lease allowed replacement"); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        Directory.Move(original,moved);
        Directory.CreateDirectory(original);
        Require(Folder.Select(original).Identity != other.Identity);
        Require(Delivery.Copy(source,other,[file],CancellationToken.None).Pending.Length == 1);
        Require(!Directory.EnumerateFileSystemEntries(original).Any());
    }
    Require(Directory.GetFiles(target.Directory).Length == 1 && File.ReadAllText(path) == "audio fixture");
    using var cancel = new CancellationTokenSource();
    cancel.Cancel();
    try { Delivery.Copy(source,target,[file],cancel.Token); throw new Exception("Ignored cancellation"); }
    catch (OperationCanceledException) { }
    Console.WriteLine("Verified local delivery, deduplication, conflict, cancellation and retry passed.");
} finally { temp.Delete(true); }
