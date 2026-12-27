using System;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace E1Local;

internal static class Wire
{
    internal static readonly JsonSerializerOptions Options = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull
    };
    public static string Encode(object command) =>
        JsonSerializer.Serialize(new { action = "desktop", command }, Options);

    public static Snapshot Decode(string response)
    {
        using var doc = JsonDocument.Parse(response);
        if (doc.RootElement.TryGetProperty("error", out var error))
            throw new DeviceError(error.GetString() ?? "设备操作未完成。");
        var next = doc.Deserialize<Snapshot>(Options);
        if (next is not { Abi: 1, Pairing: not null, Keys: not null, Microphone: not null,
                         Usb.AllowedActions: not null, Archive.Files: not null })
            throw new InvalidDataException();
        return next;
    }
}

internal sealed class DeviceError(string message) : Exception(message);
internal sealed record Pairing(string State, string Message, string? Setup);
internal sealed record Preview(string Fingerprint, string Ticket);
internal sealed record Plan(string DirectoryPattern, string Hook, string[] ManagedFiles,
    string Recovery, string HelperSha256);
internal sealed record Usb(bool Active, string State, string Message, string Phase,
    string ServicePhase, string? ConfirmationId, string[] AllowedActions, bool RecoveryRequired, Plan? Plan);
internal sealed record KeyState(bool Active, bool Listening, string Message);
internal sealed record Mic(bool Armed, bool Active, string Message, string Phase, long PreparedMs, long PrepareRetryMs);
internal sealed record Archive(bool Active, string Message, string State, ulong RunId,
    ulong Copied, ulong Total, int CompletedCount, int TotalCount, SyncedFile[] Files)
{
    public SyncedFile[] ForDelivery(bool cancelled) =>
        cancelled || State is not ("complete" or "failed") ? [] : Files.Where(f => f.Imported).ToArray();
}
internal sealed record SyncedFile(ulong Id, string Path, bool Imported, string Sha256);
internal sealed record Snapshot(int Abi, Pairing Pairing, Usb Usb, Archive Archive, KeyState Keys,
    Mic Microphone, bool InputsBlocked, Connection? Connection, ulong? Revision, Preview? Preview);
internal sealed record Connection(string State, string Message, DeviceList? Recordings,
    string? ClockMessage, bool ClockOutOfRange);

internal sealed record Recording(ulong Id, string Filename, string Created, ulong DurationSeconds,
    bool Completed, bool Local, bool Selectable, ulong SizeBytes)
{
    public bool Available => Completed && Local && Selectable;
    public string Description => Available ? DeviceList.Size(SizeBytes) : "未就绪";
    public string Length => $"{DurationSeconds / 60}:{DurationSeconds % 60:00}";
}

internal sealed record DeviceList(int Count, int? Battery, ulong? AvailableBytes, ulong? ClockUndo, Recording[] Items)
{
    public static DeviceList Parse(string json) => JsonSerializer.Deserialize<DeviceList>(json, Wire.Options)
        ?? throw new InvalidDataException();
    public string BatteryText => Battery is >= 0 and <= 100 ? $"{Battery}%" : "未提供";
    public string SpaceText => AvailableBytes is <= (1UL << 50) ? Size(AvailableBytes.Value) : "未提供";
    public static string Size(ulong bytes)
    {
        string[] units = ["B", "KB", "MB", "GB", "TB", "PB"];
        double value = bytes;
        int i = 0;
        while (i + 1 < units.Length && value >= 1000) { ++i; value /= 1000; }
        return value.ToString("0.#", CultureInfo.InvariantCulture) + " " + units[i];
    }
}

internal sealed record Preferences
{
    public string? ClockSetup { get; init; }
    public string? ArchiveSetup { get; init; }
    public Folder? Archive { get; init; }
    public Folder? Drop { get; init; }
    public Bindings Profile { get; init; } = new();

    public object Refresh(string setup, ulong? undo = null) => new
    {
        op = "refresh", setup,
        clock = (undo.HasValue || ClockSetup == setup) && setup.Length != 0
            ? new { setupID = setup, undo } : null
    };

    private static string SettingsPath => Path.Combine(Environment.GetFolderPath(
        Environment.SpecialFolder.LocalApplicationData), "SogouE1", "windows-ui.json");

    public static Preferences Load()
    {
        try
        {
            var path = SettingsPath;
            if (!File.Exists(path)) return new();
            using var guard = Folder.HoldParent(path);
            if (!Folder.Regular(path) || new FileInfo(path).Length > 65536) return new();
            var settings = JsonSerializer.Deserialize<Preferences>(File.ReadAllBytes(path), Wire.Options);
            if (settings?.Profile is not { Valid: true }) return new();
            return settings;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or ArgumentException or JsonException)
        { return new(); }
    }

    public void Save()
    {
        var path = SettingsPath;
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        using var guard = Folder.HoldParent(path);
        if (File.Exists(path) && !Folder.Regular(path)) throw new IOException();
        var tmp = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        using (var output = new FileStream(tmp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
        {
            JsonSerializer.Serialize(output, this, Wire.Options);
            output.Flush(true);
        }
        try { File.Move(tmp, path, true); }
        finally { File.Delete(tmp); }
    }
}

// Coalesce resume, activation and operations finishing while the foreground
// is busy. A request is never replayed against another device or destination.
internal sealed class RefreshQueue
{
    private (string Pair, string? Folder)? pending;
    public void Clear() => pending = null;
    public void Request(string pair, string? folder) => pending = (pair, folder);
    public bool Take(string pair, string? folder, bool busy)
    {
        if (pending != (pair, folder)) { Clear(); return false; }
        if (busy) return false;
        Clear();
        return true;
    }
}

internal static class Standby
{
    public static long Delay(long prepared, long retry) =>
        retry > 0 ? Math.Max(250, retry) : prepared > 2000 ? Math.Max(250, prepared - 1900) : 4000;
}
