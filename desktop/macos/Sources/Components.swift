import SwiftUI

enum Theme {
    static let blue = Color(nsColor: .controlAccentColor)
    static let surface = Color.primary.opacity(0.048)
    static let caption = Font.system(size: 11)
    static let heading = Font.system(size: 13, weight: .semibold)
}

struct RecorderMark: View {
    var live: Bool

    var body: some View {
        Canvas { context, size in
            context.withCGContext { cg in
                E1Icon.drawPanel(in: cg, size: min(size.width, size.height), live: live)
            }
        }
        .frame(width: 34, height: 34)
        .accessibilityHidden(true)
    }
}

struct IconButton: View {
    let name, hint: String
    let perform: () -> Void
    @State private var hovered = false

    init(_ name: String, _ hint: String, action: @escaping () -> Void) {
        self.name = name
        self.hint = hint
        perform = action
    }

    var body: some View {
        Button(action: perform) {
            Image(systemName: name)
                .font(.system(size: 13, weight: .medium))
                .frame(width: 26, height: 25)
                .background(hovered ? Color.primary.opacity(0.09) : .clear, in: RoundedRectangle(cornerRadius: 6))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(.secondary)
        .onHover { hovered = $0 }
        .help(hint).accessibilityLabel(hint)
    }
}

enum HostLayout {
    static let menuWidth: CGFloat = 360
    static let settings = CGSize(width: 740, height: 580)
    static let guide = CGSize(width: 680, height: 560)
    static let library = CGSize(width: 860, height: 560)
}

enum VoiceInputCopy {
    static let shortcut = "语音输入快捷键"
    static let guideMicrophone = "使用 E1 麦克风"
    static let shortcutDetail = "在语音输入软件中选择同一虚拟声卡，即可使用 E1 收音"
    static let microphoneScope = "任何使用所选虚拟声卡作为麦克风的软件都可以触发 E1 收音，比如微信输入法或腾讯会议。"
    static let guideKeys = "使用 E1 实体按键"
}

struct PanelCard<Content: View>: View {
    var title: String? = nil
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let title { Text(title).font(Theme.heading).accessibilityAddTraits(.isHeader) }
            content
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(nsColor: .controlBackgroundColor), in: RoundedRectangle(cornerRadius: 11))
        .overlay { RoundedRectangle(cornerRadius: 11).strokeBorder(Color.primary.opacity(0.09)) }
    }
}

struct StatusLine: View {
    let text: String
    let color: Color

    var body: some View {
        HStack(spacing: 5) {
            Circle().fill(color).frame(width: 6, height: 6).accessibilityHidden(true)
            Text(text).font(Theme.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

struct DeviceSummary: View {
    let model: Companion

    var body: some View {
        HStack(spacing: 10) {
            RecorderMark(live: model.live)
            VStack(alignment: .leading, spacing: 4) {
                Text("搜狗录音笔 E1").font(.system(size: 14, weight: .semibold))
                StatusLine(text: model.deviceStatus,
                           color: model.live ? Theme.blue : model.keysWaiting ? .orange : model.connected ? .green : .secondary)
            }
        }
    }
}

struct ChannelStatus {
    let file: String
    let voice: String

    @MainActor init(model: Companion) {
        if model.connected, let route = model.state?.fileLink {
            file = "\(route.title) · 已连接"
        } else {
            file = model.fileRoute
        }

        if model.state?.microphone.phase == "stopping" {
            voice = "正在结束"
        } else if model.live {
            voice = model.state?.micLink.map { "\($0.title) · 传音中" } ?? "正在连接"
        } else if model.state?.microphone.prepared == true {
            voice = model.state?.micLink.map { "\($0.title) · 待命" } ?? "待命"
        } else if model.followEnabled && model.watchAvailable && model.connected && !model.suspended {
            voice = "待命"
        } else {
            voice = "尚未传音"
        }
    }
}

extension Companion {
    var deviceStatus: String {
        if connected && phase == fileRoute { return "已连接 · \(fileRoute)" }
        if connected && phase == "输入待命" { return "已连接 · 输入待命" }
        return phase
    }
}

struct Feedback: View {
    let model: Companion
    var body: some View {
        if let text = model.message ?? model.result {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: model.message == nil ? "checkmark.circle" : "exclamationmark.triangle")
                    .foregroundStyle(model.message == nil ? Color.green : .orange)
                Text(text).font(.callout).fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button {
                    if model.message != nil { model.message = nil } else { model.result = nil }
                } label: { Image(systemName: "xmark").font(.caption) }
                    .accessibilityLabel("关闭提示").buttonStyle(.plain).foregroundStyle(.secondary)
            }
        }
    }
}

struct TransferProgress: View {
    let model: Companion
    var body: some View {
        if let job = model.state?.archive, job.active {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(job.currentFilename.isEmpty ? job.message : job.currentFilename)
                        .font(.callout.weight(.medium)).lineLimit(1).truncationMode(.middle)
                    ProgressView(value: job.fraction).progressViewStyle(.linear)
                    HStack(spacing: 4) {
                        Text(job.preview ? "下载试听文件" : "已完成 \(job.completedCount) 条，共 \(job.totalCount) 条")
                        Spacer()
                        if job.attempt > 1 { Text("第 \(job.attempt) 次尝试") }
                        Text(job.fraction, format: .percent.precision(.fractionLength(0)))
                    }.font(Theme.caption.monospacedDigit()).foregroundStyle(.secondary)
                }
                IconButton("xmark.circle", "取消传输", action: model.cancel)
                    .disabled(job.state == "cancelling")
            }
        }
    }
}

struct RoutePicker: View {
    let model: Companion
    var body: some View {
        Picker("连接偏好", selection: Binding(get: { model.route }, set: model.changeRoute)) {
            ForEach(Route.allCases) { link in
                Text(link.title).tag(link).disabled(link == .bluetooth && model.state?.bluetoothReady != true)
            }
        }
        .disabled(model.working || model.mapping)
        .help(model.mapping ? "切换连接方式前请关闭 E1 实体按键" : "选择连接偏好")
    }
}

struct HelpText: View {
    let text: String
    init(_ text: String) { self.text = text }
    var body: some View {
        Text(text).font(.callout).foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true).frame(maxWidth: .infinity, alignment: .leading)
    }
}

func elapsed(_ value: TimeInterval) -> String {
    let seconds = max(0, Int(value))
    return seconds >= 3600
        ? String(format: "%d:%02d:%02d", seconds / 3600, seconds / 60 % 60, seconds % 60)
        : String(format: "%02d:%02d", seconds / 60, seconds % 60)
}
