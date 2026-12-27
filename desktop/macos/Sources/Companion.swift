import AppKit
import Observation

@MainActor private enum InputEvents {
    static weak var recipient: Companion?
}
private func notifyInputChange() {
    Task { @MainActor in InputEvents.recipient?.inputChanged() }
}

#if DEBUG
private enum VoiceInputLog: UInt8 {
    case occupancyOpened = 0, occupancyClosed = 1
    case demandClosed = 3, stale = 4, inactive = 5

    func record() {
        e1_voice_input_log(rawValue)
    }
}
#endif

enum Pane: String, CaseIterable, Identifiable {
    case device, voice, keys, transfer, about
    var id: Self { self }
    var title: String {
        switch self {
        case .device: "连接与设备"
        case .voice: "语音输入"
        case .keys: "实体按键"
        case .transfer: "文件与同步"
        case .about: "关于 E1 Local"
        }
    }
    var icon: String {
        switch self {
        case .device: "cable.connector"
        case .voice: "mic"
        case .keys: "keyboard"
        case .transfer: "folder"
        case .about: "info.circle"
        }
    }
}

@MainActor @Observable
final class Companion {
    private(set) var state: Snapshot?
    private(set) var recordings: [Recording] = []
    private(set) var saved: [UInt64: FinishedFile] = [:]
    private(set) var lastUpdate: Date?
    private(set) var battery: Int?
    private(set) var availableBytes: UInt64?
    private(set) var clockMessage: String?
    private var clockOutOfRange = false
    private(set) var clockUndo: UInt64?
    private(set) var dropMessage: String?
    private(set) var delivering = false
    @ObservationIgnored private var refreshAfterDelivery = false
    private var undelivered: [FinishedFile] = []
    @ObservationIgnored private(set) var deliveryTask: Task<Void, Never>?
    private(set) var connected = false
    private(set) var failure: String?
    private(set) var action = ""
    private(set) var libraryRecordings: [Recording] = []
    private(set) var deleting = false
    var guideVisible = false
    @ObservationIgnored private(set) var deletionTask: Task<Void, Never>?
    @ObservationIgnored var trashLocal: @Sendable (LocalTrashRequest) throws -> Void = { try $0.moveToTrash() }
    private(set) var checkingAudio = false
    var pane = Pane.device
    var message: String?
    var result: String?
    var libraryVisible = false
    var popoverVisible = false
    var settingsVisible = false
    let player = Audition()

    @ObservationIgnored var openGuide: () -> Void = {}
    var requestedPage: GuidePage?
    @ObservationIgnored var openLibrary: () -> Void = {}
    @ObservationIgnored var openSettings: (Pane) -> Void = { _ in }
    @ObservationIgnored var updateIcon: () -> Void = {}
    @ObservationIgnored private var timer: Task<Void, Never>?
    @ObservationIgnored private var preview: Task<Void, Never>?
    @ObservationIgnored private var revision = 0
    private(set) var suspended = false
    @ObservationIgnored private var pendingStart: Task<Void, Never>?
    @ObservationIgnored private(set) var inputTransition: Task<Void, Never>?
    @ObservationIgnored private var inputRevision = 0
    @ObservationIgnored private var exiting = false
    @ObservationIgnored private var nextCheck = Date.distantPast
    @ObservationIgnored private var lastRun: UInt64 = 0
    @ObservationIgnored private var autoBatch: Set<String> = []
    @ObservationIgnored private var indexReadable = true
    @ObservationIgnored private var lastPreparation = Date.distantPast
    @ObservationIgnored private var retryPreparationAfter: TimeInterval = 0
    @ObservationIgnored private var refreshAfterKeys = false
    @ObservationIgnored private var needsUSBCheck = false
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let index: URL

    @ObservationIgnored private let invoke: @MainActor (any Encodable & Sendable) async throws -> Snapshot

    init(defaults: UserDefaults = .standard, index: URL = SyncBook.defaultPath, watcher: any InputSensor = InputWatcher(),
         invoke: @escaping @MainActor (any Encodable & Sendable) async throws -> Snapshot = { try await Native.call($0) }) {
        self.invoke = invoke
        self.watcher = watcher
        self.defaults = defaults
        self.index = index
    }
    private var book = SyncBook()
    private(set) var resident = ResidentInput(setupID: "")
    private(set) var watchAvailable = false
    @ObservationIgnored private let watcher: any InputSensor
    @ObservationIgnored private var watchedOutput: String?
#if DEBUG
    @ObservationIgnored private var loggedOccupancy: Bool?
#endif
    @ObservationIgnored private let requests = InputRequests()
    @ObservationIgnored private var demandTask: Task<Void, Never>?
    @ObservationIgnored private var demandVersion = 0
    @ObservationIgnored private var inputDirty = false
    @ObservationIgnored private var inputsReady = false
    @ObservationIgnored private var keyRecovery = KeyRecovery()
    @ObservationIgnored private var releasingKeys = false

    var location: Destination? {
        guard let state, let pair = state.pairing.setupID else { return nil }
        return Destination(pair: pair, directory: state.archive.directory)
    }
    var autoSync: Bool { location != nil && book.automatic == location }
    var autoClock: Bool { location != nil && book.clockSetupID == location?.pair }
    var clockWarning: String? {
        connected && autoClock && clockOutOfRange ? clockMessage : nil
    }
    var clockRequest: ClockRequest? {
        guard autoClock, let location else { return nil }
        return ClockRequest(setupID: location.pair)
    }
    var storageDetail: String? {
        guard connected, let bytes = availableBytes else { return nil }
        return bytes == 0 ? "0 B" : ByteCountFormatter.string(fromByteCount: Int64(clamping: bytes), countStyle: .file)
    }
    var dropFolder: RecordingDrop? {
        guard let drop = book.recordingDrop, drop.source == location else { return nil }
        return drop
    }
    var canRetryDrop: Bool { !undelivered.isEmpty && dropFolder != nil }
    var working: Bool {
        guard let state else { return true }
        return !action.isEmpty || suspended || exiting || deleting || delivering || state.usb.active || transferring || live
            || (state.busy && !mapping)
    }
    var mapping: Bool { state?.keys.active == true }
    var live: Bool { state?.microphone.active == true }
    var transferring: Bool { state?.archive.active == true }
    var paired: Bool { state?.pairing.state == "ready" }
    var route: Route { state?.preference ?? .auto }
    var available: [Recording] { recordings.filter(\.available) }
    var pending: [UInt64] {
        recordings.compactMap { $0.available && saved[$0.id] == nil && !wasTrashed($0) ? $0.id : nil }
    }
    var fileRoute: String {
        connected ? state?.fileLink?.title ?? "已连接" : "未连接"
    }
    var inputRoute: String {
        if let active = state?.micLink { return active.title }
        if live { return "正在连接" }
        return "尚未传音"
    }
    var phase: String {
        if exiting { return "正在退出" }
        if suspended { return "已暂停" }
        if live {
            switch state?.microphone.phase {
            case "stopping": return "正在结束"
            case "running": return "麦克风使用中"
            default: return "正在启动"
            }
        }
        if state?.usb.active == true { return "正在检查设备" }
        if deleting { return "正在核对录音" }
        if delivering { return "正在投递录音" }
        if transferring { return state?.archive.preview == true ? "准备试听" : "同步中" }
        if keysWaiting { return mapping ? "按键连接中" : "按键未接管" }
        if state?.keys.listening == true || (followEnabled && watchAvailable && connected) { return "输入待命" }
        if action == "refresh" || action == "link" || state == nil { return "连接中" }
        if !paired { return "待配对" }
        if connected { return fileRoute }
        return "未连接"
    }

    func boot() {
        InputEvents.recipient = self
        e1_observe_input(notifyInputChange)
        do { book = try SyncBook.load(from: index) }
        catch {
            indexReadable = false
            message = "同步记录无法读取。原文件已保留，自动同步已暂停。"
        }
        // Legacy delivery rules are intentionally inert, including on upgrades.
        let route = Route(rawValue: defaults.string(forKey: "route") ?? "") ?? .auto
        issue(Command("link", preference: route)) { [weak self] _ in
            self?.issue(Command("micDevices")) { [weak self] _ in
                self?.inputsReady = true
                self?.updateWatcher()
                self?.refresh(automatic: true)
            }
        }
    }

    // The only writer of UI state is the main actor. An older poll must not
    // overwrite a user-initiated operation that completed while it was in flight.
    func issue(_ request: Command, then completion: (@MainActor (Snapshot) -> Void)? = nil) {
        start(request, name: request.action, then: completion)
    }

    private func start<T: Encodable & Sendable>(_ request: T, name: String,
                                                then completion: (@MainActor (Snapshot) -> Void)?) {
        guard action.isEmpty, !suspended, !exiting, !deleting else { return }
        timer?.cancel()
        revision += 1
        let version = revision
        action = name
        updateIcon()
        let startsInput = name == "micStart" || name == "keysOn"
        let task = Task {
            defer { schedule() }
            guard !exiting, version == revision else { return }
            if startsInput && suspended { action = ""; return }
            do {
                let next = try await invoke(request)
                guard !exiting, version == revision else { return }
                if startsInput && suspended { action = ""; return }
                action = ""
                consume(next)
                completion?(next)
            } catch {
                guard version == revision else { return }
                action = ""
                if startsInput && suspended { return }
                message = error.localizedDescription
                updateIcon()
                if name == "micDevices" && !connected { inputsReady = true; refresh() }
                if name == "keysOff" { releasingKeys = false }
            }
        }
        if startsInput { pendingStart = task }
    }

    func consume(_ next: Snapshot) {
        let before = state
        state = next
        retryPreparationAfter = ProcessInfo.processInfo.systemUptime + Double(next.microphone.prepareRetryMs ?? 0) / 1000
        if before?.pairing.setupID != next.pairing.setupID || before?.archive.directory != next.archive.directory {
            deliveryTask?.cancel()
            refreshAfterDelivery = false
            undelivered = []
            dropMessage = nil
            if before?.pairing.setupID != next.pairing.setupID {
                clearConnection()
                stopPreview()
                let pair = next.pairing.setupID ?? ""
                let stored = defaults.data(forKey: "residentInput")
                    .flatMap { try? JSONDecoder().decode(ResidentInput.self, from: $0) }
                resident = stored?.forPair(pair) ?? ResidentInput(setupID: pair)
                keyRecovery = KeyRecovery()
            }
            refreshAfterKeys = false
            rebuild()
        }
        if let connection = next.connection {
            refreshAfterKeys = false
            connected = connection.state == "connected" && connection.recordings != nil
            // A pending list can finish after sleep or unpairing.
            if suspended || !paired { connected = false }
            failure = connected ? nil : connection.message
            nextCheck = Date().addingTimeInterval(connected ? 60 : 90)
            if connected, let list = connection.recordings {
                // A second, explicitly requested sync can have committed files.
                if indexReadable, let stored = try? SyncBook.load(from: index) { book = stored }
                recordings = list.items.sorted { $0.id > $1.id }
                if let location, indexReadable {
                    var nextBook = book
                    if nextBook.rememberArchived(recordings, at: location) { persist(nextBook) }
                }
                battery = list.battery.flatMap { (0...100).contains($0) ? $0 : nil }
                availableBytes = list.availableBytes.flatMap { $0 <= (1 << 50) ? $0 : nil }
                clockUndo = list.clockUndo
                clockOutOfRange = connection.clockOutOfRange == true
                // An undo also reports its result after automatic correction is off.
                clockMessage = clockOutOfRange && !autoClock ? nil : connection.clockMessage
                lastUpdate = Date()
                rebuild()
            } else { clearTelemetry() }
        }
        if !next.keys.active { releasingKeys = false }
        if keysEnabled { keyRecovery.observe(previous: before, next: next, now: Date()) }
        if (before?.microphone.active == true && !next.microphone.active) ||
            (next.microphone.phase == "stopping" && before?.microphone.phase != "stopping") {
            lastPreparation = .distantPast
        }
        if before?.microphone.active == true && !next.microphone.active && next.microphone.error {
            message = next.microphone.message
        }
        if before?.usb.active == true && before?.usb.state == "running" && !next.usb.active {
            if next.usb.state == "complete" || next.usb.state == "ready" {
                needsUSBCheck = next.pairing.state == "ready" && next.usb.servicePhase != "disabled"
            } else if !suspended { message = next.usb.message }
        }
        if next.archive.runId > lastRun && !next.archive.active {
            lastRun = next.archive.runId
            finish(next.archive)
        }
        updateIcon()
    }

    private func clearConnection() {
        connected = false
        lastUpdate = nil
        failure = nil
        recordings = []
        libraryRecordings = []
        clearTelemetry()
        saved = [:]
    }

    private func clearTelemetry() {
        battery = nil
        availableBytes = nil
        clockMessage = nil
        clockOutOfRange = false
        clockUndo = nil
    }

    private func rebuild() {
        var next: [UInt64: FinishedFile] = [:]
        libraryRecordings = recordings
        if let location {
            var listed = Set(recordings.map(\.id))
            for copy in book.archived(at: location) where listed.insert(copy.id).inserted {
                libraryRecordings.append(copy)
            }
            for recording in libraryRecordings { next[recording.id] = book.saved(recording, at: location) }
        }
        saved = next
    }

    func refreshCommand(clock: ClockRequest? = nil) -> Command {
        var command = Command("refresh")
        // LIST reauthenticates even when no failed poll exposed a disconnect.
        command.clock = clock ?? clockRequest
        return command
    }

    func refresh(automatic: Bool = false, clock: ClockRequest? = nil) {
        guard paired, !working else { return }
        refreshAfterDelivery = false
        issue(refreshCommand(clock: clock)) { [weak self] state in
            guard let self, let location = self.location, state.connection?.recordings != nil else { return }
            if automatic && self.autoSync {
                let ids = self.book.pending(self.recordings, at: location, automatic: true)
                if !ids.isEmpty { self.sync(ids, isAutomatic: true) }
            }
        }
    }

    func changeRoute(_ route: Route) {
        guard !working, !mapping, self.route != route else { return }
        issue(Command("link", preference: route)) { [weak self] _ in
            self?.defaults.set(route.rawValue, forKey: "route")
            self?.connected = false
            self?.clearTelemetry()
            self?.failure = nil
            self?.refresh()
        }
    }

    func selectOutput(_ id: String) {
        start(ChooseOutput(id: id), name: "micSelect", then: nil)
    }

    // A button only emits its assigned shortcut. Audio follows a client's
    // request for the selected virtual channel, with separate user consent.
    var keysEnabled: Bool { resident.keys }
    var followEnabled: Bool { resident.output != nil }
    var keysWaiting: Bool { keysEnabled && !suspended && state?.keys.listening != true }
    var keysDetail: String {
        if !keysEnabled { return "将 E1 实体按键映射为键盘快捷键" }
        if suspended { return "已暂停" }
        if state?.keys.settings.needsAccess == true && state?.keys.accessibilityGranted == false {
            return "需要辅助功能权限"
        }
        if state?.keys.listening == true { return "待命 · E1 按键由 Mac 接管" }
        if state?.keys.settings.hasAction == false { return "按键服务未就绪" }
        if state?.keys.blockedByCapture == true { return "请先停止原机录音，随后自动重连" }
        if state?.keys.settings.needsAudio == true && state?.microphone.selectedOutputAvailable == false {
            return "请检查虚拟输入通道"
        }
        return mapping ? "正在接管，请稍候再按键" : "唤醒 E1 后自动重连，按键可能触发原机录音"
    }
    var receivedKeyDetail: String? {
        guard keysEnabled, state?.keys.listening == true, let code = state?.keys.lastKey else { return nil }
        guard let button = VoiceShortcutAction(rawValue: String(code)) else { return "其他 E1 按键（未映射）" }
        return state?.keys.settings.shortcuts[button.rawValue] == nil ? button.button + "（未映射）" : button.button
    }

    func setVoiceShortcuts(_ mappings: VoiceShortcutMappings) {
        guard action.isEmpty, !deleting, !suspended, !exiting, state?.usb.active != true else {
            message = "当前操作尚未结束，快捷键未保存。"
            return
        }
        let request = SetVoiceShortcuts(mappings: mappings)
        message = nil
        result = nil
        start(request, name: request.action) { [weak self] _ in
            self?.result = "快捷键已保存。"
        }
    }

    var followDetail: String {
        if !followEnabled { return keysEnabled ? "仅使用实体按键，未使用 E1 麦克风" : "未使用 E1 麦克风" }
        if live && state?.microphone.owner == .consumer { return "E1 正在收音" }
        if suspended { return "已暂停" }
        if !watchAvailable { return "请检查虚拟输入通道" }
        return "待命 · 等待软件使用麦克风"
    }
    private func saveResident() {
        if let data = try? JSONEncoder().encode(resident) {
            defaults.set(data, forKey: "residentInput")
        }
    }

    func setKeys(_ enabled: Bool) {
        guard enabled != keysEnabled, state != nil else { return }
        if enabled && !paired { openSettings(.device); return }
        if enabled {
            if let page = keySetupRequired {
                openSettings(page)
                return
            }
            stopPreview()
        }
        resident.keys = enabled
        saveResident()
        keyRecovery = KeyRecovery()
        message = nil
        result = nil
        schedule()
    }

    func setFollow(_ enabled: Bool) {
        guard enabled != followEnabled else { return }
        if enabled && !paired { openSettings(.device); return }
        if enabled {
            guard let mic = state?.microphone, mic.selectedOutputAvailable, let id = mic.selected?.id else {
                openSettings(.voice)
                return
            }
            stopPreview()
            resident.output = id
        } else {
            resident.output = nil
        }
        saveResident()
        updateWatcher()
        if !enabled && inputsReady && !keysPrepareAudio && action.isEmpty { issue(Command("micIdle")) }
        else { schedule() }
    }

    func stopSpeaking() {
        guard live else { return }
        Task {
            _ = try? await invoke(Command("micStop"))
            inputChanged()
        }
    }

    private func updateWatcher() {
        let wanted = inputsReady && !suspended && !exiting && state?.microphone.selectedOutputId == resident.output
            ? resident.output : nil
        guard watchedOutput != wanted else { return }
        watcher.stop()
        watchedOutput = wanted
#if DEBUG
        loggedOccupancy = nil
#endif
        watchAvailable = false
        if requests.reset() { requestDemand(false) }
        guard let wanted else { return }
        watcher.start(output: wanted) { [weak self] active in
            guard let self, watchedOutput == wanted, !suspended, !exiting else { return }
            if watchAvailable != (active != nil) { watchAvailable = active != nil }
#if DEBUG
            if let active, let previous = loggedOccupancy, previous != active {
                (active ? VoiceInputLog.occupancyOpened : .occupancyClosed).record()
            }
            loggedOccupancy = active
#endif
            guard let active else {
                if requests.reset() { requestDemand(false) }
                return
            }
            // Speech can also be occupied by a manual test or the legacy host.
            let occupied = live && state?.microphone.owner != .consumer
            requests.receive(active, occupied: occupied) { [weak self] edge in self?.requestDemand(edge) }
        }
    }

    private func requestDemand(_ active: Bool) {
#if DEBUG
        let token = active ? e1_voice_demand_open() : 0
        if !active { VoiceInputLog.demandClosed.record() }
#endif
        demandVersion &+= 1
        let generation = demandVersion
        let prior = demandTask
        demandTask = Task {
#if DEBUG
            defer { if token != 0 { e1_voice_demand_discard(token) } }
#endif
            await prior?.value
            guard !exiting, !suspended else {
#if DEBUG
                VoiceInputLog.inactive.record()
#endif
                return
            }
            if active {
                guard generation == demandVersion, followEnabled, watchedOutput != nil else {
#if DEBUG
                    VoiceInputLog.stale.record()
#endif
                    return
                }
                stopPreview()
            }
            do {
                // The runtime keeps one live request across its own stop ACK.
                // A subsequent close cancels it without polling the whole app.
#if DEBUG
                let demand = MicDemand(active: active, voiceDemandToken: token == 0 ? nil : token)
#else
                let demand = MicDemand(active: active)
#endif
                _ = try await invoke(demand)
                if !suspended && !exiting && generation == demandVersion { inputChanged() }
            } catch {
                if generation == demandVersion && !suspended && !exiting { message = error.localizedDescription }
            }
        }
    }

    /// Notifications drive updates even when the popover is hidden. Coalesce
    /// events without dropping a later transition during an ordinary command.
    func inputChanged() {
        guard !suspended, !exiting else { return }
        inputDirty = true
        if action.isEmpty { schedule() }
    }

    var keySetupRequired: Pane? {
        guard let state else { return .device }
        let keys = state.keys
        if !keys.settings.hasAction || (keys.settings.needsAccess && !keys.accessibilityGranted) {
            return .keys
        }
        if keys.settings.needsAudio && !state.microphone.selectedOutputAvailable { return .voice }
        return nil
    }

    func retryButtons() {
        guard keysWaiting, !mapping, !live else { return }
        if let page = keySetupRequired {
            openSettings(page)
            return
        }
        keyRecovery = KeyRecovery()
        schedule()
    }

    private func reconcileKeys() -> Bool {
        guard inputsReady, let state, !suspended, !exiting, !deleting, action.isEmpty else { return false }
        if !keysEnabled {
            if mapping && !releasingKeys {
                releasingKeys = true
                issue(Command("keysOff"))
                return true
            }
            return false
        }
        guard !mapping, !live, !state.usb.active, paired, Date() >= keyRecovery.due,
              keySetupRequired == nil else { return false }
        // A failed connection must not reset the stored preference or spin.
        keyRecovery.attempt(at: Date())
        issue(Command("keysOn"))
        return true
    }

    var canProbeUSB: Bool { !working && !mapping }
    func probeUSB() {
        guard canProbeUSB else { return }
        message = nil
        issue(Command("usbProbe"))
    }

    func checkUSB() {
        guard !working, !mapping else { return }
        message = nil
        issue(Command("usbCheck"))
    }

    func applyUSB(_ operation: String, ticket: String) {
        guard !working, !mapping, state?.usb.confirmationId == ticket, state?.usb.allowedActions.contains(operation) == true else {
            message = "确认已过期，请重新检查 USB。"
            return
        }
        clearConnection()
        issue(Command("usbApply", operation: operation, confirmation: ticket))
    }

    @discardableResult private func persist(_ value: SyncBook) -> Bool {
        guard indexReadable else { message = "本地索引无法读取，未更新同步记录。"; return false }
        do {
            try value.save(to: index)
            book = value
            return true
        } catch {
            message = "无法保存同步记录。已传输的录音仍在同步目录中。"
            return false
        }
    }

    func automatic(_ enabled: Bool) {
        guard !deleting else { return }
        var next = book
        if enabled {
            guard !working, connected, let location else { return }
            next.enable(recordings, at: location)
        } else { next.disable() }
        persist(next)
        nextCheck = Date().addingTimeInterval(60)
        schedule()
    }

    func setAutoClock(_ enabled: Bool) {
        guard !working, let location else { return }
        var next = book
        next.clockSetupID = enabled ? location.pair : nil
        guard persist(next) else { return }
        clockMessage = nil
        clockOutOfRange = false
        if enabled { refresh(clock: clockRequest) }
    }

    func undoClock() {
        guard !working, connected, let location, let clockUndo else { return }
        setAutoClock(false)
        guard !autoClock else { return }
        refresh(clock: ClockRequest(setupID: location.pair, undo: clockUndo))
    }

    func chooseDrop() {
        guard !working, let source = location else { return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.message = "新同步的录音将额外复制到所选文件夹。请确认其中的应用可以读取录音。"
        panel.prompt = "启用投递"
        guard panel.runModal() == .OK, let folder = panel.url, !working, location == source else { return }
        do {
            var next = book
            next.recordingDrop = try RecordingDrop(source: source, folder: folder)
            if persist(next) {
                dropMessage = undelivered.isEmpty ? nil : "点「重试投递」可将本次会话尚未送出的录音投递到新目录。"
            }
        } catch { dropMessage = error.localizedDescription }
    }

    func disableDrop() {
        guard !delivering else { return }
        var next = book
        next.recordingDrop = nil
        if persist(next) { undelivered = []; dropMessage = nil }
    }

    func retryDrop() {
        guard !working else { return }
        deliver(undelivered)
    }

    private func deliver(_ files: [FinishedFile]) {
        guard let drop = dropFolder, let location, !files.isEmpty, !delivering else { return }
        delivering = true
        dropMessage = "正在投递新录音…"
        let copy = Task.detached(priority: .utility) { try drop.deliver(files, from: location) }
        deliveryTask = Task { [self] in
            defer {
                delivering = false
                updateIcon()
                schedule()
            }
            let outcome = await withTaskCancellationHandler { await copy.result } onCancel: { copy.cancel() }
            guard dropFolder == drop, !exiting else { return }
            let attempted = Set(files.map(\.path))
            undelivered.removeAll { attempted.contains($0.path) }
            switch outcome {
            case .success:
                dropMessage = undelivered.isEmpty ? "新录音已投递，同名且内容相同的文件已跳过。"
                    : "新录音已投递，之前仍有 \(undelivered.count) 条待重试。"
            case .failure(let error):
                undelivered += (error as? RecordingDrop.Incomplete)?.pending ?? files
                dropMessage = "同步副本已保留，\(undelivered.count) 条未投递。" + error.localizedDescription
            }
        }
    }

    func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.prompt = "选择文件夹"
        panel.directoryURL = location?.folder
        guard panel.runModal() == .OK, let url = panel.url, !working else { return }
        let changed = url.path != state?.archive.directory
        issue(Command("folder", path: url.path)) { [weak self] _ in
            if changed { self?.automatic(false); self?.disableDrop() }
        }
    }

    func reveal(_ files: [FinishedFile] = []) {
        if !files.isEmpty {
            NSWorkspace.shared.activateFileViewerSelecting(files.map(\.url))
        } else if let path = state?.archive.directory {
            let url = URL(fileURLWithPath: path, isDirectory: true)
            do {
                if !url.standardizedFileURL.path.hasPrefix("/Volumes/") {
                    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
                }
                if !NSWorkspace.shared.open(url) { throw CocoaError(.fileReadUnknown) }
            } catch { message = "无法打开同步文件夹，请在文件同步设置中重新选择。" }
        }
    }

    func sync(_ ids: [UInt64], isAutomatic: Bool = false) {
        guard !working, !ids.isEmpty, location != nil, connected else { return }
        message = nil
        result = nil
        let batch = Array(ids.prefix(SyncBook.pendingLimit))
        let selected = Set(batch)
        autoBatch = isAutomatic ? Set(recordings.filter { selected.contains($0.id) }.map(\.stamp)) : []
        nextCheck = Date().addingTimeInterval(60)
        issue(Command("sync", ids: batch))
    }

    func retry() {
        guard !working else { return }
        message = nil
        result = nil
        autoBatch = []
        issue(Command("retry"))
    }

    func cancel() {
        if transferring { issue(Command("cancel")) }
    }

    private func finish(_ batch: Archive) {
        guard batch.state != "idle", let location else { return }
        let skipped = batch.state == "cancelled" ? autoBatch : []
        autoBatch = []
        if batch.preview {
            if let file = batch.files.first, libraryVisible && batch.state == "complete" {
                play(file, at: Destination(pair: location.pair, directory: file.url.deletingLastPathComponent().path))
            } else if batch.state == "failed" { message = batch.message }
            return
        }
        var next = book
        let urls = next.accept(batch.files, preview: false, source: recordings, at: location)
        next.skipCancelled(skipped, at: location)
        if !batch.files.isEmpty || !skipped.isEmpty {
            let savedIndex = persist(next)
            rebuild()
            if savedIndex, batch.state != "cancelled", !urls.isEmpty, let drop = dropFolder, drop.source == location {
                let accepted = Set(urls)
                deliver(batch.files.filter { $0.imported && accepted.contains($0.url) })
            }
        }
        if batch.state == "failed" { message = batch.message }
        else if batch.state == "cancelled" {
            result = skipped.isEmpty ? "已取消，保留已完成和可续传的文件" : "已跳过本批，可手动继续。后续新录音仍会自动同步。"
        }
        else { result = "已校验 \(batch.files.count) 条，新增 \(urls.count) 条" }
    }

    func wasTrashed(_ item: Recording) -> Bool {
        guard let location else { return false }
        return book.wasTrashed(item, at: location)
    }

    private func deletionRequest(for item: Recording) -> LocalTrashRequest? {
        guard indexReadable, let location, libraryRecordings.contains(item), item.available else { return nil }
        return book.trashRequest(item, at: location)
    }

    func localTrashRequest(for item: Recording) -> LocalTrashRequest? {
        guard !working, !checkingAudio else { return nil }
        return deletionRequest(for: item)
    }

    func trashLocalCopy(confirming request: LocalTrashRequest) {
        guard localTrashRequest(for: request.item) == request else {
            message = "录音、设备或保存位置已变化，请刷新后再试。"
            return
        }
        stopPreview()
        message = nil
        result = nil
        deleting = true
        timer?.cancel()
        revision += 1
        deletionTask = Task { [self] in
            defer {
                deleting = false
                deletionTask = nil
                rebuild()
                updateIcon()
                schedule()
            }
            do {
                try await Task.detached(priority: .userInitiated) { try request.verify() }.value
                guard !exiting, !suspended, !live, deletionRequest(for: request.item) == request else {
                    message = "状态已变化，已取消本次删除。"
                    return
                }
                // Commit before moving the file so an interruption never triggers an automatic restore.
                let prior = book
                var marked = book
                marked.rememberTrashed(request)
                guard persist(marked) else {
                    message = "无法保存同步记录，Mac 副本未移动。"
                    return
                }
                do {
                    let move = trashLocal
                    try await Task.detached(priority: .userInitiated) { try move(request) }.value
                } catch {
                    persist(prior)
                    throw error
                }
                result = "Mac 副本已移到废纸篓，不会自动重新下载。"
            } catch {
                message = "未能将副本移到废纸篓，请检查副本是否完整、磁盘是否可用。"
            }
        }
    }

    func listen(_ item: Recording) {
        guard !working, let location else { return }
        stopPreview()
        if let file = saved[item.id] { play(file, at: location) }
        else if item.available && connected {
            autoBatch = []
            issue(Command("preview", id: item.id))
        }
    }

    private func play(_ file: FinishedFile, at folder: Destination) {
        stopPreview()
        checkingAudio = true
        preview = Task {
            do { try await player.start(file, in: folder) }
            catch { if !Task.isCancelled { message = error.localizedDescription } }
            if !Task.isCancelled { checkingAudio = false }
        }
    }

    func stopPreview() {
        preview?.cancel()
        checkingAudio = false
        player.close()
    }

    private var needsForegroundRefresh: Bool {
        paired && (!connected || (lastUpdate?.timeIntervalSinceNow ?? -100) < -45)
    }

    func foreground() {
        // Let input restoration proceed, but keep only one pending request
        // tied to this delivery. A pair or destination change cancels it.
        if delivering {
            if !suspended && !exiting && needsForegroundRefresh { refreshAfterDelivery = true }
            schedule()
            return
        }
        schedule()
        // Restoring the key lease starts a command synchronously. Keep the
        // requested list refresh until that command returns, even on failure.
        if action == "keysOn" && paired && !connected { refreshAfterKeys = true }
        guard !working else { return }
        if needsForegroundRefresh {
            refresh(automatic: autoSync)
        } else if popoverVisible && connected { warm() }
    }

    func hideMenu() {
        popoverVisible = false
        schedule()
    }

    private var keysPrepareAudio: Bool {
        mapping && state?.keys.settings.needsAudio == true
    }

    private func warm() {
        guard inputsReady, followEnabled, watchAvailable, !keysPrepareAudio, !transferring, paired,
              ProcessInfo.processInfo.systemUptime >= retryPreparationAfter,
              let mic = state?.microphone, mic.selectedOutputAvailable,
              !working || (mic.owner == .consumer && mic.phase == "stopping" && !mic.error),
              (mic.preparedMs ?? 0) <= 2000, lastPreparation.timeIntervalSinceNow < -3 else { return }
        lastPreparation = Date()
        Task {
            guard followEnabled && !keysPrepareAudio && !suspended && !exiting else { return }
            _ = try? await invoke(Command("micPrepare"))
        }
    }

    // The runtime notifies us when preparation finishes. In the meantime
    // do not issue status/prepare requests that it cannot act on.
    var standbyPollDelay: TimeInterval {
        let remaining = retryPreparationAfter - ProcessInfo.processInfo.systemUptime
        if remaining > 0 { return max(0.25, remaining) }
        let seconds = Double(state?.microphone.preparedMs ?? 0) / 1000
        return seconds > 2 ? max(0.25, seconds - 1.9) : 4
    }

    private func schedule() {
        timer?.cancel()
        guard !suspended, !exiting, !deleting, action.isEmpty, let state else { return }
        updateWatcher()
        if refreshAfterKeys && !working {
            refreshAfterKeys = false
            if paired && !connected {
                refresh(automatic: autoSync)
                return
            }
        }
        if reconcileKeys() { return }
        if refreshAfterDelivery && !working {
            refreshAfterDelivery = false
            if needsForegroundRefresh { refresh(automatic: autoSync); return }
        }
        if !inputDirty { warm() }
        let delay: Double
        if inputDirty { delay = 0.012 }
        else if state.archive.active || state.usb.active { delay = popoverVisible || libraryVisible || settingsVisible || guideVisible ? 0.25 : 0.8 }
        else if needsUSBCheck { delay = 0.15 }
        else if releasingKeys { delay = 0.18 }
        else if live { delay = 3 }
        else if keysEnabled && !mapping {
            delay = keyRecovery.due > Date() ? max(0.2, keyRecovery.due.timeIntervalSinceNow) : 3
        }
        else if settingsVisible || libraryVisible || popoverVisible || guideVisible { delay = 2 }
        else if followEnabled && !keysPrepareAudio {
            // The runtime signals successful authentication. Wake in time
            // to replace that single-use reservation, not once per frame.
            delay = autoSync ? min(standbyPollDelay, max(1, nextCheck.timeIntervalSinceNow)) : standbyPollDelay
        }
        else if mapping { delay = 15 }
        else if autoSync { delay = max(1, nextCheck.timeIntervalSinceNow) }
        else { return }
        let version = revision
        timer = Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard !Task.isCancelled, let self, version == self.revision else { return }
            await self.tick(version)
        }
    }

    private func tick(_ version: Int) async {
        guard !exiting, !suspended, action.isEmpty else { return }
        if !working && !inputDirty {
            if needsUSBCheck {
                needsUSBCheck = false
                if paired { refresh(); return }
            }
            if autoSync && Date() >= nextCheck && paired {
                nextCheck = Date().addingTimeInterval(60)
                refresh(automatic: true)
                return
            }
        }
        inputDirty = false
        do {
            let next = try await invoke(Command("status"))
            guard version == revision, !Task.isCancelled else { return }
            consume(next)
        } catch { if version == revision { message = error.localizedDescription } }
        if version == revision { schedule() }
    }

    func sleep() {
        suspended = true
        refreshAfterKeys = false
        lastPreparation = .distantPast
        demandVersion &+= 1
        updateWatcher()
        timer?.cancel()
        stopPreview()
        connected = false
        refreshAfterDelivery = false
        clearTelemetry()
        updateIcon()
        // The gate closes before stopping. Wait for any already-dispatched
        // input request before a later wake may open the gate again.
        inputRevision += 1
        let previous = inputTransition
        let pending = pendingStart
        let demand = demandTask
        inputTransition = Task {
            await previous?.value
            _ = try? await invoke(Command("suspendInputs"))
            await pending?.value
            await demand?.value
        }
    }

    func wake() {
        guard suspended, !exiting else { return }
        inputRevision += 1
        let version = inputRevision
        let previous = inputTransition
        inputTransition = Task {
            await previous?.value
            guard !exiting, version == inputRevision else { return }
            do {
                let next = try await invoke(Command("resumeInputs"))
                guard !exiting, version == inputRevision else { return }
                suspended = false
                consume(next)
                keyRecovery = KeyRecovery()
                if inputsReady && (popoverVisible || settingsVisible || libraryVisible || guideVisible || autoSync || keysEnabled || followEnabled) { foreground() }
                else { schedule() }
            } catch {
                if version == inputRevision { message = error.localizedDescription }
            }
        }
    }

    func shutdown() async {
        exiting = true
        demandVersion &+= 1
        updateWatcher()
        revision += 1
        timer?.cancel()
        stopPreview()
        updateIcon()
        // The gate rejects new work while USB commits, key releases and audio
        // drains finish. Do not terminate a service update halfway through.
        deliveryTask?.cancel()
        await deliveryTask?.value
        await deletionTask?.value
        var latest = try? await invoke(Command("shutdown"))
        while latest?.busy == true || latest?.microphone.active == true || latest?.usb.active == true {
            try? await Task.sleep(for: .milliseconds(120))
            latest = try? await invoke(Command("status"))
        }
        if let latest { state = latest }
#if DEBUG
        await demandTask?.value
        e1_voice_log_flush()
#endif
    }
}

extension KeySettings {
    var needsAccess: Bool { bindings.values.contains { ["shortcut","pushToTalk","tapVoice"].contains($0) } }
    var needsAudio: Bool { bindings.values.contains { ["tapVoice","microphone","pushToTalk"].contains($0) } }
    var hasAction: Bool { needsAudio || bindings.values.contains("shortcut") }
    static let weType: Self = {
        let stop = VoiceShortcutAction.stop.rawValue
        let defaults = VoiceShortcutMappings.defaults
        var bindings = ["2":"shortcut", "3":"none", "4":"shortcut", "5":"none", "6":"none"]
        bindings[stop] = "shortcut"
        return Self(bindings: bindings, trigger: 63, tapTrigger: nil,
                    shortcuts: ["2": defaults.hold, "4": defaults.toggle, stop: defaults.stop])
    }()
}
