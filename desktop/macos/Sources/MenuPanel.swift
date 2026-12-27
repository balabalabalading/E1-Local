import SwiftUI

struct MenuPanel: View {
    let model: Companion

    var body: some View {
        VStack(spacing: 10) {
            HStack {
                DeviceSummary(model: model)
                Spacer()
                if ["refresh", "link"].contains(model.action) {
                    ProgressView().controlSize(.small).accessibilityLabel("正在刷新")
                } else {
                    Button("刷新") { model.refresh() }
                        .disabled(model.working || !model.paired)
                        .help("重新连接并刷新清单")
                }
            }
            if let state = model.state {
                if model.paired {
                    connection
                    inputs
                    recordings
                } else {
                    PanelCard(title: "首次使用需要用 USB 数据线配对") {
                        HelpText(state.pairing.state == "missing"
                                 ? "确认设备后即可无线使用，支持蓝牙直连与同一 Wi-Fi 自动切换。"
                                 : state.pairing.message)
                        Button("开始连接引导") { model.showGuide(at: .connect) }
                            .buttonStyle(.borderedProminent)
                    }
                }
            } else if model.message == nil {
                ProgressView().controlSize(.small).frame(height: 54)
            }
            Feedback(model: model)
            Divider()
            HStack(spacing: 0) {
                Button("同步文件夹") { model.reveal() }.disabled(model.state == nil)
                Spacer()
                Button("使用指南", action: model.openGuide)
                Spacer()
                Button("设置") { model.openSettings(.device) }.keyboardShortcut(",")
                Spacer()
                Button("退出") { NSApp.terminate(nil) }.keyboardShortcut("q")
            }
            .buttonStyle(.borderless)
        }
        .controlSize(.small)
        .padding(12)
        .frame(width: HostLayout.menuWidth).fixedSize(horizontal: true, vertical: true)
    }

    private var connection: some View {
        let status = ChannelStatus(model: model)
        return PanelCard {
            HStack(spacing: 10) {
                Text("连接偏好").font(Theme.heading)
                RoutePicker(model: model).labelsHidden().pickerStyle(.segmented)
            }
            HStack(spacing: 8) {
                channel("当前文件通道", status.file, model.connected ? .green : .secondary)
                channel("当前语音通道", status.voice, model.live ? Theme.blue : .secondary)
            }
            if model.connected && (model.battery != nil || model.storageDetail != nil) {
                HStack(spacing: 8) {
                    if let level = model.battery {
                        Label("电量 \(level)%", systemImage: "battery.\(((level + 12) / 25) * 25)percent")
                            .foregroundStyle(level <= 15 ? Color.orange : Color.secondary)
                    }
                    Spacer(minLength: 0)
                    if let space = model.storageDetail {
                        Label("剩余 \(space)", systemImage: "internaldrive")
                            .foregroundStyle(.secondary)
                    }
                }
                .font(Theme.caption)
            }
            if let warning = model.clockWarning {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange).accessibilityHidden(true)
                    Text(warning).fixedSize(horizontal: false, vertical: true)
                }
                .font(Theme.caption)
            }
            if !model.connected, let reason = model.failure {
                HelpText(reason)
                Button("检查设备…") { model.openSettings(.device) }.buttonStyle(.link)
            }
        }
    }

    private func channel(_ title: String, _ status: String, _ color: Color) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(Theme.caption).foregroundStyle(.secondary)
            StatusLine(text: status, color: color)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(7)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 7))
    }

    private var inputs: some View {
        PanelCard {
            VStack(alignment: .leading, spacing: 3) {
                Text("语音输入").font(Theme.heading)
                Text("开启后待命，说话时才传音").font(Theme.caption).foregroundStyle(.secondary)
            }
            inputRow(title: VoiceInputCopy.guideKeys, detail: model.keysDetail,
                     enabled: model.keysEnabled, page: .keys, change: model.setKeys)
            Text("开启后接管除锁屏键外的 E1 按键。").font(Theme.caption).foregroundStyle(.secondary)
            if model.state?.keys.accessibilityGranted == false {
                Button("去设置允许辅助功能") { model.openSettings(.keys) }.buttonStyle(.link)
            } else if model.keysWaiting && !model.mapping && !model.live {
                Button(model.keySetupRequired.map { "打开\($0.title)设置…" } ?? "重新接管按键", action: model.retryButtons)
                    .buttonStyle(.link).disabled(model.working)
            }
            Divider()
            inputRow(title: VoiceInputCopy.shortcut, detail: model.followDetail,
                     enabled: model.followEnabled, page: .voice, change: model.setFollow)
            Text(VoiceInputCopy.shortcutDetail).font(Theme.caption).foregroundStyle(.secondary)
            HelpText(VoiceInputCopy.microphoneScope)
            if model.state?.microphone.selectedOutputAvailable != true {
                Button("去选择虚拟声卡通道") { model.openSettings(.voice) }.buttonStyle(.link)
            }
        }
    }

    private func inputRow(title: String, detail: String, enabled: Bool,
                          page: Pane, change: @escaping @MainActor @Sendable (Bool) -> Void) -> some View {
        HStack(spacing: 8) {
            Button { model.openSettings(page) } label: {
                VStack(alignment: .leading, spacing: 3) {
                    Label(title, systemImage: page.icon).font(Theme.heading)
                    Text(detail).font(Theme.caption)
                        .foregroundStyle(page == .keys && model.keysWaiting ? Color.orange : Color.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .buttonStyle(.plain).help("设置\(title)")
            Spacer(minLength: 0)
            Toggle(title, isOn: Binding(get: { enabled }, set: change))
                .labelsHidden().toggleStyle(.switch)
                .disabled(model.suspended || model.state?.usb.active == true)
                .accessibilityValue(enabled ? "已打开，\(detail)" : "已关闭")
        }
    }

    private var recordings: some View {
        PanelCard(title: "录音库") {
            Text(model.lastUpdate == nil ? "连接后查看录音" :
                 "\(model.available.count) 条可用 · \(model.saved.count) 条已同步 · \(model.pending.count) 条待同步")
                .font(Theme.caption).foregroundStyle(.secondary)
            if model.lastUpdate != nil && !model.connected {
                Text("上次读取的清单").font(Theme.caption).foregroundStyle(.secondary)
            }
            HStack {
                Button(model.pending.isEmpty ? "同步" : "同步 \(min(model.pending.count, SyncBook.pendingLimit)) 条") {
                    model.sync(model.pending)
                }
                .buttonStyle(.borderedProminent)
                .disabled(model.pending.isEmpty || !model.connected || model.working)
                Button("打开", action: model.openLibrary).keyboardShortcut("l").accessibilityLabel("打开录音库")
            }
            if model.transferring { TransferProgress(model: model) }
            else if model.state?.archive.canRetry == true {
                Button("继续同步", action: model.retry).disabled(model.working)
            }
            if model.canRetryDrop && !model.delivering {
                Button("部分录音未投递，查看并重试…") { model.openSettings(.transfer) }
                    .buttonStyle(.link)
            }
        }
    }
}
