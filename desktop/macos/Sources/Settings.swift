import SwiftUI
import CoreAudio

enum SystemPage: String {
    case audio = "x-apple.systempreferences:com.apple.Sound-Settings.extension"
    case access = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
    case network = "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"
    case bluetooth = "x-apple.systempreferences:com.apple.preference.security?Privacy_Bluetooth"
    case blackHole = "https://github.com/ExistentialAudio/BlackHole#installation-instructions"

    @MainActor func open() {
        if let url = URL(string: rawValue) { NSWorkspace.shared.open(url) }
    }
}

struct Preferences: View {
    let model: Companion

    var body: some View {
        HStack(spacing: 0) {
            sidebar
            Divider()
            VStack(spacing: 0) {
                HStack(alignment: .top, spacing: 12) {
                    VStack(alignment: .leading, spacing: 5) {
                        Text(model.pane.title).font(.title2.bold()).accessibilityAddTraits(.isHeader)
                        HelpText(model.pane.summary)
                    }
                    switch model.pane {
                    case .device:
                        Button("刷新连接") { model.refresh() }.disabled(!model.paired || model.working)
                    case .transfer:
                        Button("打开录音库…", action: model.openLibrary)
                    default: EmptyView()
                    }
                }
                .padding(.horizontal, 20).padding(.vertical, 13)
                Divider()
                ScrollView {
                    if model.pane == .about {
                        AboutSettings(model: model).padding(20)
                    } else if let state = model.state {
                        VStack(alignment: .leading, spacing: 12) {
                            switch model.pane {
                            case .device: DeviceSettings(model: model, state: state)
                            case .voice: VoiceSettings(model: model, mic: state.microphone)
                            case .keys: KeySettingsView(model: model, keys: state.keys)
                            case .transfer: TransferSettings(model: model, archive: state.archive)
                            case .about: EmptyView()
                            }
                        }.padding(20)
                    } else {
                        ProgressView("正在读取设备状态…").padding(24)
                    }
                }
                .id(model.pane)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                if model.message != nil || model.result != nil {
                    Divider()
                    Feedback(model: model).padding(.horizontal, 18).padding(.vertical, 11)
                }
            }
        }
        .frame(minWidth: 700, idealWidth: HostLayout.settings.width,
               minHeight: 450, idealHeight: HostLayout.settings.height)
        .background(Theme.surface.opacity(0.55))
        .background(Color(nsColor: .windowBackgroundColor))
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 10) {
            PanelCard { DeviceSummary(model: model) }
            VStack(spacing: 3) {
                ForEach(Pane.allCases) { page in
                    let selected = page == model.pane
                    let needsAttention = page.needsAttention(model)
                    Button { model.pane = page } label: {
                        HStack(spacing: 8) {
                            Image(systemName: page.icon).frame(width: 16).accessibilityHidden(true)
                            Text(page.title)
                            Spacer(minLength: 0)
                            if needsAttention {
                                Circle().fill(selected ? .white : .orange)
                                    .frame(width: 6, height: 6).accessibilityHidden(true)
                            }
                        }
                        .font(.callout.weight(selected ? .semibold : .medium))
                        .padding(.horizontal, 8).padding(.vertical, 8)
                        .foregroundStyle(selected ? Color.white : Color.primary)
                        .background(selected ? Theme.blue : .clear, in: RoundedRectangle(cornerRadius: 7))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityValue(needsAttention ? "需要检查" : "")
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            Spacer()
            Divider()
            Button("打开使用指南…", action: model.openGuide).buttonStyle(.link).padding(4)
        }
        .padding(10)
        .frame(width: 196)
        .frame(maxHeight: .infinity)
        .background(Theme.surface)
    }
}

extension Pane {
    var summary: String {
        switch self {
        case .device: "管理无线连接偏好、查看实际通道，通过 USB 配对或维护设备服务。"
        case .voice: "通过虚拟声卡，将 E1 用作语音输入软件的麦克风。"
        case .keys: "由 Mac 接管 E1 按键，按你的设置发送快捷键。"
        case .transfer: "管理保存目录、自动同步和 Mac 副本。"
        case .about: "版本信息、独立声明与开源许可。"
        }
    }

    @MainActor func needsAttention(_ model: Companion) -> Bool {
        guard let state = model.state else { return false }
        switch self {
        case .device: return !model.paired || model.failure != nil
        case .voice: return !state.microphone.selectedOutputAvailable || state.microphone.selected == nil
        case .keys: return !state.keys.accessibilityGranted
        case .transfer, .about: return false
        }
    }
}

struct DeviceOperation: Identifiable {
    let id, ticket: String
    var title: String {
        switch id {
        case "install": "设置 E1"
        case "update-agent": "更新设备服务"
        case "recover-agent": "恢复中断的更新"
        case "upgrade-tls": "升级到加密连接"
        case "resume": "恢复或启用服务"
        case "disable": "停用服务"
        case "rollback-legacy": "恢复旧版明文服务"
        case "cleanup-tls": "卸载加密服务"
        case "uninstall": "卸载旧版服务"
        default: "未知操作"
        }
    }
    var caution: Bool { ["disable", "uninstall", "cleanup-tls", "rollback-legacy"].contains(id) }
    var detail: String {
        switch id {
        case "install": "将本项目的加密服务、配对材料和启动入口写入 E1。设备每次启动后都可在本地连接，可在这里停用或卸载。"
        case "update-agent": "更新期间连接会短暂中断，配对信息会保留。"
        case "recover-agent": "根据已校验的备份和更新记录恢复到一致版本，随后检查服务。"
        case "upgrade-tls": "先保存旧版快照，再将服务和启动入口升级为 TLS 加密版本。"
        case "resume": "继续之前的设置，或重新启用已经安装的服务。"
        case "disable": "停止设备服务并关闭自动运行。再次使用无线功能前需要用 USB 恢复。"
        case "rollback-legacy": "恢复已校验的旧版服务和启动入口，清理本项目的加密服务。之后 Wi-Fi 数据不再加密，蓝牙直连不可用。"
        case "cleanup-tls", "uninstall": "清理本项目可确认归属的服务、对应启动入口和恢复材料。无线连接会停止，USB 调试授权保留。"
        default: "请重新检查设备。"
        }
    }
}

struct DeviceSettings: View {
    let model: Companion
    let state: Snapshot
    @State private var proposed: DeviceOperation?
    @State private var confirmClock = false
    @State private var clockPair: String?
    private var usb: USB { state.usb }

    var body: some View {
        PanelCard(title: "无线连接偏好与实际通道") {
            RoutePicker(model: model).pickerStyle(.segmented)
            HelpText(state.bluetoothReady
                     ? "自动模式下，文件同步优先使用 Wi-Fi，实时语音可使用蓝牙直连。"
                     : "使用支持蓝牙的设备服务后，通过 USB 检查或用 Wi-Fi 连接一次，即可记住直连地址。")
            Divider()
            let channels = ChannelStatus(model: model)
            channel("当前文件通道", detail: "读取录音清单与同步音频文件。", status: channels.file,
                    color: model.connected ? .green : .secondary)
            channel("当前语音通道", detail: "将 E1 采集的声音传到 Mac。", status: channels.voice,
                    color: model.live ? Theme.blue : .secondary)
            if let error = model.failure { HelpText(error) }
        }
        PanelCard(title: "设备时间") {
            Toggle("连接时按 Mac 时间自动校准 E1", isOn: Binding(get: { model.autoClock }, set: { enabled in
                if enabled {
                    clockPair = model.location?.pair
                    confirmClock = true
                } else { model.setAutoClock(false) }
            }))
            .toggleStyle(.switch).disabled(!model.paired || model.working)
            .alert("允许调整这台 E1 的系统时间？", isPresented: $confirmClock) {
                Button("取消", role: .cancel) {}
                Button("开启并检查") {
                    if let clockPair, model.location?.pair == clockPair { model.setAutoClock(true) }
                }
            } message: {
                Text("现在及以后刷新清单时会检查时间。仅在设备空闲且时差为 5 秒至 24 小时时调整。设备服务未重启时，30 分钟内可撤销上次校时。")
            }
            HelpText("仅对当前配对生效。录音期间不调整，不改动已有录音或时区。")
            if let detail = model.clockMessage { HelpText(detail) }
            if model.connected, model.clockUndo != nil {
                Button("撤销上次校时并关闭自动校时", action: model.undoClock).disabled(model.working)
            }
        }
        PanelCard(title: "系统权限") {
            HelpText("连接失败时，请检查 E1 Local 的本地网络和蓝牙权限。")
            HStack {
                Button("本地网络权限…") { SystemPage.network.open() }
                Button("蓝牙权限…") { SystemPage.bluetooth.open() }
            }
        }
        PanelCard(title: "USB 检查与高级维护") {
            HStack(alignment: .top) {
                HelpText("保持 E1 开机并用数据线直连 Mac。检查可更新 Mac 上保存的 Wi-Fi 地址。")
                if usb.active { ProgressView().controlSize(.small) }
                Button("检查 USB", action: model.checkUSB)
                    .disabled(!model.canProbeUSB).buttonStyle(.borderedProminent)
            }
            HelpText(model.mapping ? "请先关闭 E1 实体按键，再检查 USB。" : "首次检查可能需要在 E1 上允许 USB 调试。")
            if usb.adbStatus != .unchecked {
                LabeledContent("最近一次检测", value: usb.adbStatus.title)
                if !usb.adbStatus.canAuthorize && !usb.active { HelpText(usb.adbMessage) }
            }
            if usb.state != "idle" { HelpText(usb.message) }
            if let ticket = usb.confirmationId, usb.state == "ready", usb.adbStatus == .connected {
                Divider()
                Text("设备服务维护").font(Theme.heading)
                ForEach(usb.allowedActions, id: \.self) { id in
                    let change = DeviceOperation(id: id, ticket: ticket)
                    Button(change.title + "…") { proposed = change }
                        .foregroundStyle(change.caution ? Color.red : Color.primary)
                        .disabled(model.working)
                }
                DisclosureGroup("目录、启动入口、SHA-256 与恢复说明") {
                    VStack(alignment: .leading, spacing: 7) {
                        LabeledContent("目录", value: usb.plan.directoryPattern)
                        LabeledContent("启动入口", value: usb.plan.hook)
                        ForEach(usb.plan.managedFiles, id: \.self) { Text($0) }
                        Text("SHA-256  \(usb.plan.helperSha256)").font(.system(.caption, design: .monospaced))
                        HelpText(usb.plan.recovery)
                    }
                    .font(.caption).textSelection(.enabled).padding(.top, 6)
                }
            }
            if model.working && !usb.active { HelpText("请先结束麦克风、按键控制或同步任务。") }
            Button("查看首次连接指南…") { model.showGuide(at: .connect) }.buttonStyle(.link)
        }
        .sheet(item: $proposed) { change in
            USBConfirmation(operation: change) {
                model.applyUSB(change.id, ticket: change.ticket)
            }
        }
    }

    private func channel(_ title: String, detail: String, status: String, color: Color) -> some View {
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(Theme.heading)
                Text(detail).font(Theme.caption).foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
            StatusLine(text: status, color: color)
        }
    }
}

struct USBConfirmation: View {
    let operation: DeviceOperation
    let perform: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var confirmed = false
    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(operation.title).font(.title2.bold())
            Text(operation.detail).fixedSize(horizontal: false, vertical: true)
            HelpText("操作期间不要拔线或关机。")
            Toggle("我已核对本次操作和设备", isOn: $confirmed)
            HStack {
                Spacer()
                Button("取消") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(operation.title) { dismiss(); perform() }
                    .buttonStyle(.borderedProminent).tint(operation.caution ? .red : Theme.blue)
                    .disabled(!confirmed)
            }
        }.padding(24).frame(width: 408)
    }
}

struct VoiceSettings: View {
    let model: Companion
    let mic: Microphone
    @State private var input = ""

    var body: some View {
        PanelCard {
            HStack(alignment: .top, spacing: 7) {
                audioStep("1. 搜狗录音笔 E1", "实时收音并无线传输", icon: "mic")
                arrow
                audioStep("2. 虚拟声卡通道", "例如 BlackHole 2ch，不外放", icon: "waveform.path")
                arrow
                audioStep("3. 语音输入软件", "将同一虚拟声卡选为麦克风", icon: "text.bubble")
            }
        }
        PanelCard(title: "虚拟声卡通道") {
            HStack {
                Picker("输出通道", selection: Binding(get: { mic.selected?.id ?? "" }, set: { id in
                    if !id.isEmpty { model.selectOutput(id) }
                })) {
                    Text(mic.devices.isEmpty ? "没有可用通道" : "选择通道").tag("")
                    ForEach(mic.devices) { Text($0.name).tag($0.id) }
                }.disabled(model.working || model.mapping || model.followEnabled)
                Button("刷新声卡") {
                    model.issue(Command("micDevices"))
                    Task { await readInput() }
                }.disabled(model.working || model.mapping)
            }
            if model.mapping || model.followEnabled { HelpText("切换通道前，请先关闭两种输入方式。") }
            if let device = mic.selected {
                LabeledContent("音频格式", value: device.format ?? "自动")
                HelpText("请在语音输入软件中选择「\(device.name)」作为麦克风。")
            } else {
                HelpText("安装 BlackHole 2ch 等受支持的虚拟声卡后，刷新并选择通道。")
            }
            Divider()
            Text("系统默认输入检查").font(Theme.heading)
            LabeledContent("当前系统默认输入", value: input.isEmpty ? "未读取到设备" : input)
            if let device = mic.selected, device.name == input {
                HelpText("系统默认输入已匹配。使用系统默认麦克风的软件也会使用该通道。")
            } else {
                HelpText("如果语音输入软件使用系统默认麦克风，请在系统声音设置中选择同一通道。")
            }
            HStack {
                Button("声音设置…") { SystemPage.audio.open() }
                Button("安装 BlackHole…") { SystemPage.blackHole.open() }
            }
        }
        .task { await readInput() }
        PanelCard {
            Toggle(VoiceInputCopy.shortcut, isOn: Binding(get: { model.followEnabled }, set: model.setFollow))
                .toggleStyle(.switch)
                .disabled(!model.followEnabled && !mic.selectedOutputAvailable)
            HelpText("开启后，当软件开始使用所选虚拟声卡收音时，E1 开始收音。软件停止使用后，E1 随之停止。")
            HelpText(VoiceInputCopy.microphoneScope)
            if model.followEnabled { LabeledContent("状态", value: model.followDetail) }
            if let a = mic.audio, a.droppedFrames > 0 || a.streamErrors > 0 {
                HelpText("上次传输丢帧 \(a.droppedFrames)，设备错误 \(a.streamErrors)。")
            }
            Divider()
            HelpText("如需通过 E1 实体按键触发语音输入，请将按键映射为对应软件的快捷键。")
            Button("查看实体按键…") { model.pane = .keys }.buttonStyle(.link)
        }
    }

    private var arrow: some View {
        Image(systemName: "arrow.right").foregroundStyle(.tertiary).padding(.top, 4).accessibilityHidden(true)
    }

    private func audioStep(_ title: String, _ detail: String, icon: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Image(systemName: icon).foregroundStyle(Theme.blue).accessibilityHidden(true)
            Text(title).font(Theme.heading)
            Text(detail).font(Theme.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func readInput() async {
        input = await Task.detached(priority: .utility) { () -> String in
            var device = AudioDeviceID(kAudioObjectUnknown)
            var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultInputDevice,
                                                     mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
            var size = UInt32(MemoryLayout.size(ofValue: device))
            guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &device) == noErr else { return "" }
            address.mSelector = kAudioObjectPropertyName
            var name: Unmanaged<CFString>?
            size = UInt32(MemoryLayout.size(ofValue: name))
            guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &name) == noErr,
                  let name else { return "" }
            return name.takeRetainedValue() as String
        }.value
    }
}

struct TransferSettings: View {
    let model: Companion
    let archive: Archive

    var body: some View {
        PanelCard(title: "保存到 Mac") {
            Text("保存目录").font(Theme.heading)
            HStack {
                Image(systemName: "folder.fill").foregroundStyle(Theme.blue).accessibilityHidden(true)
                Text(archive.directory).lineLimit(2).truncationMode(.middle).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button("在访达中显示") { model.reveal() }
                Button("更改…", action: model.chooseFolder).disabled(model.working)
            }
            Divider()
            Toggle("自动同步新录音", isOn: Binding(get: { model.autoSync }, set: model.automatic))
                .toggleStyle(.switch).disabled(!model.autoSync && (!model.connected || model.working))
            HelpText("开启后每分钟检查一次，只同步此后完成的录音；已有录音请在录音库手动选择。更换目录后需重新开启。")
        }
        PanelCard(title: "同步后投递") {
            if let drop = model.dropFolder {
                Text(drop.directory).lineLimit(2).truncationMode(.middle).textSelection(.enabled)
                HStack {
                    Button("更改投递目录…", action: model.chooseDrop).disabled(model.working)
                    Button("停止投递", action: model.disableDrop).disabled(model.delivering)
                    if model.canRetryDrop {
                        Button("重试投递", action: model.retryDrop).disabled(model.working)
                    }
                }
            } else {
                Button("选择投递目录…", action: model.chooseDrop).disabled(model.working || !model.paired)
            }
            HelpText("仅将新同步且校验通过的录音复制到另一个本机目录，不覆盖同名文件。更换设备或同步目录后需重新设置。")
            if let text = model.dropMessage { HelpText(text) }
        }
        PanelCard(title: "Mac 副本") {
            HelpText("在录音库删除时，只将 Mac 副本移到废纸篓。E1 原件仍会保留，需要时可手动重新同步。")
        }
    }
}

struct AboutSettings: View {
    let model: Companion
    private var version: String {
        let info = Bundle.main.infoDictionary
        let release = info?["E1ReleaseVersion"] as? String ?? "本地构建"
        guard let build = info?["CFBundleVersion"] as? String else { return release }
        return "\(release)（构建 \(build)）"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            PanelCard {
                HStack(spacing: 12) {
                    RecorderMark(live: false)
                    VStack(alignment: .leading, spacing: 4) {
                        Text("E1 Local").font(.title3.bold())
                        Text(version).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("使用指南…", action: model.openGuide)
                }
                HelpText("E1 Local 是独立开源项目，与搜狗、腾讯没有隶属关系。")
            }
            PanelCard(title: "项目与支持") {
                LabeledContent("作者", value: "huuuuuuho")
                LabeledContent("开源许可证", value: "MIT")
                HStack {
                    Link("GitHub 项目主页", destination: URL(string: "https://github.com/balabalabalading/E1-Local")!)
                    Link("联系开发者", destination: URL(string: "mailto:huz00036@gmail.com")!)
                    Spacer()
                    Button("许可与第三方声明") {
                        let names = ["LICENSE", "THIRD-PARTY-NOTICES"]
                        let urls = names.compactMap { Bundle.main.url(forResource: $0, withExtension: "txt") }
                        if !urls.isEmpty { NSWorkspace.shared.activateFileViewerSelecting(urls) }
                    }
                }
            }
            Text("© 2026 huuuuuuho").font(.caption).foregroundStyle(.secondary)
        }
    }
}
