using System;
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
