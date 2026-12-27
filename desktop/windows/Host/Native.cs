using System;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text.Json;

namespace E1Local;

internal enum Command { SuspendInputs, ResumeInputs, Shutdown }
internal readonly record struct Status(bool Busy, bool InputsBlocked, bool Closing);

internal sealed class Native
{
    // The Rust library can retain a notification for the lifetime of this
    // process. The static delegate and DLL must live at least that long.
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate IntPtr Call([MarshalAs(UnmanagedType.LPUTF8Str)] string request);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate void Free(IntPtr response);
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate void Changed();
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    private delegate void Observe(Changed callback);

    private readonly Call call;
    private readonly Free free;
    private readonly Observe observe;
    private static readonly Changed changed = Notify;
    private static volatile Action? listener;

    public Native()
    {
        // Never search PATH or the current directory for the product DLL.
        var module = NativeLibrary.Load(Path.Combine(AppContext.BaseDirectory, "e1_runtime.dll"));
        T Resolve<T>(string name) where T : Delegate =>
            Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(module, name));
        call = Resolve<Call>("e1_call");
        free = Resolve<Free>("e1_free");
        observe = Resolve<Observe>("e1_observe_input");
        ReadStatus();
    }

    private static void Notify()
    {
        try { listener?.Invoke(); }
        catch (Exception) { /* Never unwind a managed exception through Rust. */ }
    }

    public void Watch(Action? callback)
    {
        listener = callback;
        if (callback != null) observe(changed);
    }

    private string Invoke(string command) => Exchange(JsonSerializer.Serialize(new { action = command }));

    public Snapshot Execute(object command) => Wire.Decode(Exchange(Wire.Encode(command)));

    private string Exchange(string request)
    {
        var ptr = call(request);
        if (ptr == IntPtr.Zero) throw new InvalidDataException();
        try { return Marshal.PtrToStringUTF8(ptr) ?? throw new InvalidDataException(); }
        finally { free(ptr); }
    }

    internal static Status ValidateStatus(string response)
    {
        using var doc = JsonDocument.Parse(response);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object ||
            !root.TryGetProperty("abi", out var abi) || abi.ValueKind != JsonValueKind.Number ||
            !abi.TryGetInt32(out int version) || version != 1 ||
            !root.TryGetProperty("capabilities", out var features) || features.ValueKind != JsonValueKind.Array ||
            !features.EnumerateArray().Any(item => item.ValueKind == JsonValueKind.String && item.GetString() == "diagnose") ||
            !features.EnumerateArray().Any(item => item.ValueKind == JsonValueKind.String && item.GetString() == "desktop"))
            throw new InvalidDataException();
        bool Flag(string key) => root.TryGetProperty(key, out var flag)
            && flag.ValueKind is JsonValueKind.True or JsonValueKind.False
            ? flag.GetBoolean() : throw new InvalidDataException();
        return new Status(Flag("busy"), Flag("inputsBlocked"), Flag("closing"));
    }

    public Status ReadStatus() => ValidateStatus(Invoke("status"));
    public Diagnostics Diagnose() => Diagnostics.Decode(Invoke("diagnose"));
    public void Send(Command command) => ValidateStatus(Invoke(command switch
    {
        Command.SuspendInputs => "suspendInputs",
        Command.ResumeInputs => "resumeInputs",
        Command.Shutdown => "shutdown",
        _ => throw new ArgumentOutOfRangeException(nameof(command))
    }));
}
