using System;
using System.Collections.Generic;
using System.Text.Json;

namespace E1Local;

internal sealed record CheckItem(string Name, string State, string Advice);

// Only the parser can construct a report. Never serialize the device snapshot,
// exception messages, endpoint labels or arbitrary fields from the native host.
internal sealed class Diagnostics
{
    private readonly string adb;
    private readonly string wifi;
    private readonly string render;
    private readonly string capture;
    private readonly uint elapsedMs;
    private const string Untested = "untested";
    public IReadOnlyList<CheckItem> Items { get; }

    private Diagnostics(string adb, string wifi, string render, string capture, uint elapsedMs)
    {
        this.adb = adb;
        this.wifi = wifi;
        this.render = render;
        this.capture = capture;
        this.elapsedMs = elapsedMs;
        Items = [
            adb switch {
                "connected" => new("USB 调试", "通过", "已通过 E1 的 ADB 握手。"),
                "authorization-required" => new("USB 调试", "需授权", "已找到接口。诊断不会请求新的授权。"),
                "not-detected" => new("USB 调试", "未检测到", "请检查数据线和 E1 的 USB 调试开关。"),
                "wrong-device" => new("USB 调试", "未通过", "无法确认所连设备是 E1。"),
                "multiple-devices" => new("USB 调试", "未通过", "请仅保留一台 E1 后重试。"),
                "offline" => new("USB 调试", "离线", "请解锁设备并重新连接数据线。"),
                "interface-blocked" => new("USB 调试", "访问受限", "请检查访问权限或关闭占用 ADB 接口的工具。"),
                "usb-unavailable" => new("USB 调试", "接口不可用", "请检查 ADB 接口是否被占用及其 WinUSB 驱动，保留文件传输接口的驱动。"),
                "unavailable" => new("USB 调试", "无法检查", "请检查 WinUSB 驱动与接口占用情况。"),
                _ => throw new JsonException()
            },
            wifi switch {
                "connected" => new("Wi-Fi 认证", "通过", "已通过加密连接验证 E1 身份。"),
                "unpaired" => new("Wi-Fi 认证", "未测试", "这台电脑还没有 E1 的加密配对。"),
                "invalid" => new("Wi-Fi 认证", "未通过", "配对记录无法使用，请核对配对来源。"),
                "rejected" => new("Wi-Fi 认证", "未通过", "设备身份未通过认证，请核对配对。"),
                "unreachable" => new("Wi-Fi 认证", "未连接", "请检查 E1 是否开机并与电脑连接同一网络。"),
                "unavailable" => new("Wi-Fi 认证", "无法检查", "请检查配对文件和网络权限。"),
                _ => throw new JsonException()
            },
            render switch {
                "found" => new("CABLE Input", "已发现", "存在匹配的播放端点，尚未测试声音传输。"),
                "unsupported" => new("CABLE Input", "未通过", "播放端点没有受支持的音频格式。"),
                "missing" => new("CABLE Input", "未发现", "需要使用无线麦克风时，请单独安装 VB-CABLE。"),
                "unavailable" => new("CABLE Input", "无法检查", "请检查 Windows 音频服务。"),
                _ => throw new JsonException()
            },
            capture switch {
                "found" => new("CABLE Output", "已发现", "存在匹配的录制端点，尚未检查应用读取情况。"),
                "missing" => new("CABLE Output", "未发现", "请检查 Windows 声音设置中的录制设备。"),
                "unavailable" => new("CABLE Output", "无法检查", "请检查 Windows 音频服务。"),
                _ => throw new JsonException()
            },
            new("蓝牙直连", "未测试", "尚未建立蓝牙通道。"),
            new("目标软件", "未测试", "尚未检测应用读取状态。"),
            new("音频帧", "未测试", "只读诊断不会开启麦克风。"),
            new("实体按键", "未测试", "只读诊断不会发送快捷键。")
        ];
    }

    public static Diagnostics Decode(string json)
    {
        using var doc = JsonDocument.Parse(json);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object) throw new JsonException();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var field in root.EnumerateObject())
            if (!seen.Add(field.Name)) throw new JsonException();
        if (!seen.SetEquals(["abi", "adb", "wifi", "render", "capture", "elapsedMs"])
            || root.GetProperty("abi").ValueKind != JsonValueKind.Number
            || !root.GetProperty("abi").TryGetInt32(out int abi) || abi != 1
            || root.GetProperty("elapsedMs").ValueKind != JsonValueKind.Number
            || !root.GetProperty("elapsedMs").TryGetUInt32(out uint elapsed)) throw new JsonException();
        string Read(string name) => root.GetProperty(name).ValueKind == JsonValueKind.String
            ? root.GetProperty(name).GetString()! : throw new JsonException();
        return new Diagnostics(Read("adb"), Read("wifi"), Read("render"), Read("capture"), elapsed);
    }

    public string Export(Version os, Version app) => JsonSerializer.Serialize(new {
        schema = 1, windows = os.ToString(), application = app.ToString(),
        adb, wifi, render, capture, elapsedMs, bluetooth = Untested,
        reader = Untested, audioFrames = Untested, keys = Untested
    }, new JsonSerializerOptions { WriteIndented = true });
}
