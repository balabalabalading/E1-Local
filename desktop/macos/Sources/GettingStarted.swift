import SwiftUI
import AVFoundation

struct GuideProgress {
    let defaults: UserDefaults
    private let key = "gettingStartedVersion"
    var shouldPresent: Bool { defaults.integer(forKey: key) < 2 }
    func markPresented() {
        if shouldPresent { defaults.set(2, forKey: key) }
    }
}

enum GuidePage: String, CaseIterable {
    case connect, files, voice
    static let adbSteps = [(label: "MAC 地址", count: 8), (label: "SN 号", count: 3), (label: "MAC 地址", count: 2)]
    static let lockNotice = "E1 锁屏后按键可能失效。请先唤醒 E1，等 Mac 重新接管 E1 按键后再操作。"
    static func start(paired: Bool) -> Self { paired ? .files : .connect }
    var number: Int {
        switch self {
        case .connect: 1
        case .files: 2
        case .voice: 3
        }
    }
    var stepTitle: String {
        switch self {
        case .connect: "连接 E1"
        case .files: "同步录音"
        case .voice: "语音输入"
        }
    }
    var title: String {
        switch self {
        case .connect: "第一次连接 E1"
        case .files: "把录音同步到 Mac"
        case .voice: "用 E1 进行语音输入"
        }
    }
    var subtitle: String {
        switch self {
        case .connect: "首次配对需要 USB 数据线。设置完成后，可以通过蓝牙或 Wi-Fi 连接。"
        case .files: "在 Mac 或外接磁盘上保存副本，同步会保留 E1 原件。只需要录音文件时，完成这一步即可关闭指南。"
        case .voice: "支持通过虚拟声卡收音的语音输入软件。可使用电脑键盘或 E1 实体按键触发语音输入。"
        }
    }
}

enum GuideDestination {
    case settings(Pane), recordings
    @MainActor func open(in model: Companion) {
        switch self {
        case .recordings:
            if model.paired { model.openLibrary() } else { model.openSettings(.device) }
        case .settings(let page): model.openSettings(page)
        }
    }
}

enum GuideAction { case connect, channel, enable, waiting, shortcuts, ready }

extension Companion {
    func showGuide(at page: GuidePage) {
        requestedPage = page
        openGuide()
    }
    // An enabled preference alone cannot prove either route is usable.
    var guideAction: GuideAction {
        guard paired else { return .connect }
        guard !suspended, !deleting, state?.usb.active != true else { return .waiting }
        let keys = keysEnabled && state?.keys.listening == true && state?.keys.accessibilityGranted == true
        if keys && !followEnabled { return .shortcuts }
        guard let mic = state?.microphone, mic.selectedOutputAvailable, mic.selected != nil else { return .channel }
        if followEnabled && (watchAvailable || (mic.active && mic.owner == .consumer)) &&
            (connected || mic.prepared || mic.active) { return .ready }
        if keys { return .shortcuts }
        if keysEnabled || followEnabled { return .waiting }
        return .enable
    }
    var canTryVoice: Bool { guideAction == .ready || guideAction == .shortcuts }
    var voiceSetupHint: String {
        guard let channel = state?.microphone.selected?.name else {
            return "先安装 BlackHole 2ch，再在「语音设置」中选择该通道。"
        }
        return "在语音输入软件中选择「\(channel)」作为麦克风。"
    }
    var trialHint: String {
        switch guideAction {
        case .connect: return "请先连接 E1 并完成配对。"
        case .channel: return "请先安装并选择 BlackHole 2ch。"
        case .enable: return "先开启「\(VoiceInputCopy.guideMicrophone)」，再使用语音输入软件的快捷键试说。"
        case .shortcuts: return followEnabled ? "请检查语音输入软件是否选择了与 E1 Local 相同的虚拟声卡。" : "当前仅使用 E1 实体按键，收音设备由语音输入软件决定。"
        case .waiting:
            if suspended { return "Mac 已暂停输入，唤醒后再试。" }
            if keysEnabled && state?.keys.accessibilityGranted == false { return "请在「实体按键」中允许辅助功能。" }
            if !connected && !mapping { return "还未连上 E1，请唤醒设备后重新连接。" }
            return keysEnabled ? keysDetail : followDetail
        case .ready:
            if live { return "正在传音 · " + inputRoute }
            if keysEnabled && state?.keys.listening == true { return "E1 按键已接管，请按下已配置的语音输入按键试说。" }
            return "E1 已待命，请使用语音输入软件的快捷键试说。"
        }
    }
}

struct GettingStarted: View {
    let model: Companion
    let finish: () -> Void
    @State private var page: GuidePage
    @State private var initialSelection: Bool
    @State private var showVideo = false
    @State private var didProbe = false
    @State private var trial = ""
    @State private var trialActivated = false
    @FocusState private var editing: Bool

    init(model: Companion, page: GuidePage? = nil, finish: @escaping () -> Void) {
        self.model = model
        self.finish = finish
        _page = State(initialValue: page ?? model.requestedPage ?? .start(paired: model.paired))
        _initialSelection = State(initialValue: page == nil && model.requestedPage == nil && model.state == nil)
    }

    var body: some View {
        VStack(spacing: 0) {
            stepper
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    HStack(alignment: .top, spacing: 13) {
                        RecorderMark(live: model.live)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(page.title).font(.title2.bold()).accessibilityAddTraits(.isHeader)
                            HelpText(page.subtitle)
                        }
                    }.padding(.bottom, 4)
                    switch page {
                    case .connect: connection
                    case .files: files
                    case .voice: voice
                    }
                }.padding(.horizontal, 24).padding(.vertical, 16)
            }
            .id(page)
            .frame(maxHeight: .infinity)
            Divider()
            navigation
        }
        .frame(width: HostLayout.guide.width, height: HostLayout.guide.height)
        .background(Theme.surface.opacity(0.55))
        .background(Color(nsColor: .windowBackgroundColor))
        .sheet(isPresented: $showVideo) { USBGuideMovie() }
        .onChange(of: model.state != nil, initial: true) { _, loaded in
            if loaded && initialSelection { go(.start(paired: model.paired)) }
        }
        .onChange(of: model.requestedPage, initial: true) { _, requested in
            if let requested { go(requested); model.requestedPage = nil }
        }
        .onChange(of: page == .connect && model.guideVisible && !model.paired && model.canProbeUSB, initial: true) { _, ready in
            // No public key, shell or installation on first launch. Probe only
            // once when the runtime has finished its other startup commands.
            if ready && !didProbe && model.state?.usb.adbStatus == .unchecked {
                didProbe = true
                model.probeUSB()
            }
        }
        .onChange(of: page == .voice && model.canTryVoice, initial: true) { _, ready in
            // A stop can precede the IME’s final commit. Keep the editor
            // available during the next standby handshake until leaving this page.
            if ready && !trialActivated {
                trialActivated = true
                editing = true
            }
        }
        .onDisappear { trial = "" }
    }

    private func go(_ target: GuidePage) {
        initialSelection = false
        if target != .voice { trial = ""; trialActivated = false; editing = false }
        page = target
    }

    private var stepper: some View {
        HStack(spacing: 6) {
            ForEach(GuidePage.allCases, id: \.self) { item in
                let current = item == page
                Button { go(item) } label: {
                    HStack(spacing: 6) {
                        Text("\(item.number)")
                            .font(.caption.weight(.semibold).monospacedDigit())
                            .frame(width: 18, height: 18)
                            .foregroundStyle(current ? Color.white : Color.secondary)
                            .background(current ? Theme.blue : Theme.surface, in: Circle())
                        Text(item.stepTitle).font(.callout.weight(.medium))
                    }
                    .padding(.horizontal, 10).padding(.vertical, 5)
                    .foregroundStyle(current ? Theme.blue : Color.secondary)
                    .background(current ? Theme.blue.opacity(0.12) : Color.clear, in: Capsule())
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("\(item.number) \(item.stepTitle)")
                .accessibilityAddTraits(current ? .isSelected : [])
            }
            Spacer(minLength: 0)
        }.padding(.horizontal, 20).padding(.vertical, 10).background(.bar)
    }

    private var navigation: some View {
        HStack(spacing: 10) {
            Button("关闭指南", action: finish).buttonStyle(.plain).foregroundStyle(.secondary)
            Spacer()
            if page != .connect { Button("上一步") { go(page == .voice ? .files : .connect) } }
            if page == .voice {
                // Return must remain available to the input method and editor.
                Button("完成", action: finish).buttonStyle(.borderedProminent)
            } else {
                let next: GuidePage = page == .connect ? .files : .voice
                Button("下一步：\(next.stepTitle)") { go(next) }
                    .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
            }
        }.padding(.horizontal, 24).frame(height: 52).background(.bar)
    }

    @ViewBuilder private var connection: some View {
        let usb = model.state?.usb
        let adb = usb?.adbStatus ?? .unchecked
        PanelCard {
            row(1, "解锁 E1 并开启 USB 调试",
                "用数据线连接 Mac，在「通用设置 → 关于本机」依次点击下列项目，再到「开发者模式 → 基本设置」打开 adb。") {
                Button("观看演示") { showVideo = true }
            }
            HStack(spacing: 8) {
                ForEach(Array(GuidePage.adbSteps.enumerated()), id: \.offset) { index, item in
                    if index > 0 { Image(systemName: "arrow.right").foregroundStyle(.secondary).accessibilityHidden(true) }
                    Text("\(item.label) × \(item.count)").font(.callout.weight(.medium))
                        .padding(.horizontal, 8).padding(.vertical, 4)
                        .background(Theme.blue.opacity(0.09), in: RoundedRectangle(cornerRadius: 6))
                }
            }.padding(.leading, 34)
        }
        PanelCard {
            row(2, "检测 USB 与 ADB 状态",
                model.mapping ? "重新检测前，请先关闭 E1 实体按键。" :
                usb?.adbMessage ?? "正在读取设备状态。") {
                if usb?.active == true { ProgressView().controlSize(.small) }
                else { Button(adb == .unchecked ? "检测 ADB" : "重新检测") { model.probeUSB() }.disabled(!model.canProbeUSB) }
            }
            StatusLine(text: adb.title, color: adb == .connected ? .green : .secondary).padding(.leading, 34)
        }
        PanelCard {
            row(3, model.paired ? "这台 Mac 已完成配对" : "允许本机并核对安装计划",
                model.paired ? "Wi-Fi 地址变化时，可用 USB 更新地址。" :
                "按提示在 E1 上允许本机，再检查设备服务安装计划。") {
                if model.paired || (usb?.state == "ready" && adb == .connected) {
                    Button("设备设置") { model.openSettings(.device) }
                } else {
                    Button("检查安装计划") {
                        model.checkUSB()
                        model.openSettings(.device)
                    }.disabled(!model.canProbeUSB || !adb.canAuthorize)
                }
            }
        }
        notice("info.circle", "未检测到设备时，请检查数据线、解锁状态和 adb 开关，再重新检测。")
    }

    @ViewBuilder private var files: some View {
        PanelCard {
            row(1, "选择保存位置", model.state?.archive.directory ?? "可以选择 Mac 上的目录或外接磁盘。") {
                Button("选择位置…", action: model.chooseFolder).disabled(model.working)
            }
        }
        PanelCard {
            row(2, "取回已有录音", "在录音库选中录音，点击「同步所选」。蓝牙可以直连，批量同步建议使用同一 Wi-Fi。") {
                Button(model.paired ? "打开录音库" : "先连接 E1") {
                    if model.paired { GuideDestination.recordings.open(in: model) } else { go(.connect) }
                }
            }
        }
        PanelCard {
            row(3, "自动同步新录音",
                model.connected ? "开启后空闲时每分钟检查一次，只同步此后完成的录音。已有录音仍需手动选择。" : "读取到 E1 的录音清单后，可以开启自动同步。") {
                Toggle("自动同步新录音", isOn: Binding(get: { model.autoSync }, set: model.automatic))
                    .labelsHidden().toggleStyle(.switch).disabled(!model.autoSync && (!model.connected || model.working))
            }
        }
    }

    @ViewBuilder private var voice: some View {
        PanelCard {
            row(1, VoiceInputCopy.guideMicrophone, model.voiceSetupHint + "\n" + VoiceInputCopy.microphoneScope) {
                inputAction(page: .voice)
            }
        }
        PanelCard {
            row(2, VoiceInputCopy.guideKeys,
                "开启后，Mac 将接管除锁屏键外的 E1 按键。你可以为录音与暂停键、STOP 键和 MARK 键分别设置快捷键。") {
                inputAction(page: .keys)
            }
        }
        PanelCard {
            HStack(spacing: 9) {
                Text("03 · 试一试").font(Theme.heading)
                Text(model.trialHint).font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                if !trial.isEmpty {
                    Button("清空") { trial = ""; editing = true }.buttonStyle(.link)
                }
                if model.paired && !model.connected && !model.live {
                    Button("重新连接") { model.refresh() }.disabled(model.working).controlSize(.small)
                }
            }
            ZStack(alignment: .topLeading) {
                TextEditor(text: $trial)
                    .font(.body).scrollContentBackground(.hidden).focused($editing)
                    .disabled(!trialActivated && !model.canTryVoice)
                    .accessibilityLabel("语音输入测试框")
                    .padding(.horizontal, 6).padding(.vertical, 9)
                if trial.isEmpty {
                    Text("在此测试语音输入，离开此页后文字将清空。")
                        .font(.body).foregroundStyle(.tertiary).padding(.leading, 12).padding(.top, 9)
                        .allowsHitTesting(false).accessibilityHidden(true)
                }
            }.frame(height: 86)
                .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(editing ? Theme.blue : Color.secondary.opacity(0.22),
                                                                       lineWidth: editing ? 2 : 1))
        }
        notice("lock", GuidePage.lockNotice)
    }

    private func inputAction(page: Pane) -> some View {
        let keys = page == .keys
        let enabled = keys ? model.keysEnabled : model.followEnabled
        let setup = keys ? model.keySetupRequired : (model.state?.microphone.selectedOutputAvailable == true ? nil : Pane.voice)
        return VStack(alignment: .trailing, spacing: 4) {
            Toggle(keys ? VoiceInputCopy.guideKeys : VoiceInputCopy.guideMicrophone,
                   isOn: Binding(get: { enabled }, set: { value in
                       if keys { model.setKeys(value) } else { model.setFollow(value) }
                       if model.canTryVoice { editing = true }
                   }))
                .labelsHidden().toggleStyle(.switch)
                .disabled(!model.paired || model.suspended || model.state?.usb.active == true || model.deleting || (setup != nil && !enabled))
            if !model.paired {
                Button("连接 E1") { go(.connect) }.buttonStyle(.link)
            } else {
                Button(setup == .keys && !enabled ? "允许辅助功能" : keys ? "实体按键" : "语音设置") {
                    model.openSettings(setup ?? page)
                }.buttonStyle(.link)
            }
        }.font(.caption)
    }

    private func row<Content: View>(_ number: Int, _ title: String, _ detail: String,
                                    @ViewBuilder action: () -> Content) -> some View {
        HStack(alignment: .top, spacing: 10) {
            Text(String(format: "%02d", number)).font(.caption.monospacedDigit().weight(.semibold))
                .foregroundStyle(Theme.blue).frame(width: 24, height: 22)
                .background(Theme.blue.opacity(0.1), in: RoundedRectangle(cornerRadius: 5))
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(Theme.heading)
                HelpText(detail)
            }
            action()
        }
    }

    private func notice(_ icon: String, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 7) {
            Image(systemName: icon).accessibilityHidden(true)
            Text(text).lineSpacing(2).fixedSize(horizontal: false, vertical: true)
        }.font(.callout).foregroundStyle(.secondary)
    }
}

// The SwiftUI VideoPlayer overlay can abort while creating its superclass
// metadata on macOS. Host the AVFoundation layer directly in AppKit.
private struct GuidePlayback: NSViewRepresentable {
    let player: AVPlayer

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        let video = AVPlayerLayer(player: player)
        video.videoGravity = .resizeAspect
        view.layer = video
        view.wantsLayer = true
        view.setAccessibilityElement(true)
        view.setAccessibilityLabel("E1 开启 USB 调试演示")
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {
        guard let layer = view.layer as? AVPlayerLayer, layer.player !== player else { return }
        layer.player = player
    }

    static func dismantleNSView(_ view: NSView, coordinator: ()) {
        (view.layer as? AVPlayerLayer)?.player = nil
    }
}

struct USBGuideMovie: View {
    @Environment(\.dismiss) private var dismiss
    @State private var player: AVPlayer?
    @State private var paused = false
    @State private var ended = false
    var body: some View {
        HStack(alignment: .top, spacing: 22) {
            Group {
                if let player { GuidePlayback(player: player) }
                else { Text("请按右侧步骤设置。").foregroundStyle(.secondary) }
            }.frame(width: 234, height: 416).clipShape(RoundedRectangle(cornerRadius: 10))
            VStack(alignment: .leading, spacing: 18) {
                Text("在 E1 上开启 USB 调试").font(.title3.bold())
                Text("打开「通用设置 → 关于本机」，按顺序连续点击。").fixedSize(horizontal: false, vertical: true)
                ForEach(Array(GuidePage.adbSteps.enumerated()), id: \.offset) { i, step in
                    HStack {
                        Text("\(i + 1)").foregroundStyle(Theme.blue).monospacedDigit()
                            .frame(width: 23, height: 23).background(Theme.blue.opacity(0.1), in: Circle())
                        Text(step.label)
                        Spacer()
                        Text("\(step.count) 下").bold()
                    }
                }
                Text("进入「开发者模式 → 基本设置」，打开「adb」。").fixedSize(horizontal: false, vertical: true)
                HelpText("只授权你信任的 Mac。")
                Spacer()
                HStack {
                    if let player {
                        Button(paused ? "继续" : "暂停") {
                            if paused { player.play() } else { player.pause() }
                            paused.toggle()
                        }.disabled(ended)
                        Button("重播") {
                            paused = false
                            ended = false
                            player.seek(to: .zero)
                            player.play()
                        }
                    }
                    Spacer()
                    Button("知道了") { dismiss() }.keyboardShortcut(.defaultAction)
                }
            }.frame(width: 230, height: 416)
        }.padding(22)
        .onAppear {
            guard let url = Bundle.main.url(forResource: "usb-guide", withExtension: "mp4") else { return }
            let video = AVPlayer(url: url)
            video.isMuted = true
            player = video
            video.play()
        }
        .onReceive(NotificationCenter.default.publisher(for: AVPlayerItem.didPlayToEndTimeNotification)) { note in
            guard let item = note.object as? AVPlayerItem, item === player?.currentItem else { return }
            ended = true
        }
        .onDisappear { player?.pause(); player = nil }
    }
}
