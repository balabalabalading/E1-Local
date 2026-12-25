import SwiftUI
import AVFoundation
import CryptoKit

@main @MainActor enum HostTests {
    private static let suite = "e1-host-tests-" + UUID().uuidString
    private static let preferences = UserDefaults(suiteName: suite)!
    private static func host() -> Companion {
        Companion(defaults: preferences, index: URL.temporaryDirectory.appendingPathComponent(suite),
                  watcher: FixtureInput())
    }

    @MainActor private final class FixtureInput: InputSensor {
        func start(output: String, changed: @escaping (Bool?) -> Void) { changed(false) }
        func stop() {}
    }

    static func fixture(live: Bool, paired: Bool = true, trusted: Bool = true, listening: Bool = false, blocked: Bool = false, list: Bool = true, warm: Bool = false, channel: Bool = true, lastKey: Int? = nil,
                        settings: KeySettings = .weType, plannedUSB: Bool = false, stopping: Bool = false,
                        retryMs: Int = 0, setupID: String = "sample") throws -> Snapshot {
        // Start with the ABI's real response, replace every user-facing field
        // that could contain private details with deterministic examples.
        let raw = #"{"action":"status"}"#.withCString { e1_call($0) }!
        defer { e1_free(raw) }
        var dict = try JSONSerialization.jsonObject(with: Data(bytes: raw, count: strlen(raw))) as! [String: Any]
        dict["pairing"] = paired ? ["state":"ready", "message":"设备就绪", "setup_id":setupID] : ["state":"missing", "message":"尚未配对"]
        dict["busy"] = live || listening
        dict["bluetoothReady"] = paired
        dict["preference"] = "auto"
        dict.removeValue(forKey: "connection")
        dict.removeValue(forKey: "micLink")
        dict["link"] = "bluetooth"
        dict["fileLink"] = "bluetooth"
        if live || warm { dict["micLink"] = "wifi" }
        let entries = [
            Recording(id: 3, filename: "周末徒步路线.mp3", created: "2026:12:01 16:45:13", durationSeconds: 75,
                      sizeBytes: 424500, completed: true, local: true, selectable: true),
            Recording(id: 2, filename: "读书摘记与下一步计划.mp3", created: "2026:11:28 15:10:47", durationSeconds: 3665,
                      sizeBytes: 30000000, completed: true, local: true, selectable: true),
            Recording(id: 1, filename: "早晨的声音.mp3", created: "2026:11:26 08:07:01", durationSeconds: 12,
                      sizeBytes: 0, completed: true, local: false, selectable: false)
        ]
        if paired && list {
            dict["connection"] = ["state":"connected", "message":"已验证",
                                  "recordings":["items":try JSONSerialization.jsonObject(with: JSONEncoder().encode(entries)),
                                                "battery":83, "availableBytes":12_500_000_000]]
        }
        var mic = dict["microphone"] as! [String: Any]
        mic["outputs"] = [["name":"BlackHole 2ch", "id":"test-only", "format":"48000 Hz · 2 声道 · f32", "supported":true]]
        mic["selectedOutputId"] = "test-only"
        mic["selectedOutputAvailable"] = channel
        if !channel { mic["outputs"] = []; mic.removeValue(forKey: "selectedOutputId") }
        mic["active"] = live
        mic["error"] = false
        mic["message"] = ""
        mic["remoteStop"] = ""
        mic["phase"] = stopping ? "stopping" : live ? "running" : "idle"
        mic["prepared"] = (listening || warm) && !live
        mic["preparedMs"] = 0
        mic["prepareRetryMs"] = retryMs
        mic.removeValue(forKey: "owner")
        mic.removeValue(forKey: "audio")
        if live {
            mic["owner"] = "consumer"
            mic["audio"] = ["inputFrames":155000, "droppedFrames":0, "underrunFrames":0, "streamErrors":0,
                            "queuedFrames":4000, "peak":0.09, "rms":0.06]
        }
        dict["microphone"] = mic
        dict["keys"] = ["settings":try JSONSerialization.jsonObject(with: JSONEncoder().encode(settings)),
                        "active":listening, "lastKey":lastKey as Any, "listening":listening, "blockedByCapture":blocked, "accessibilityGranted":trusted, "message":"按键控制未开启"]
        var usb: [String: Any] = [
            "mode": "unverified", "state": "idle", "phase": "idle", "servicePhase": "unknown", "message": "",
            "adbStatus": "unchecked", "adbMessage": "用数据线连接已解锁的 E1，然后检测 USB 调试。",
            "active": false, "recoveryRequired": false, "recoveryOnly": false, "transactionStarted": false,
            "allowedActions": [String](),
            "plan": ["directoryPattern": "", "hook": "", "recovery": "", "helperSha256": "", "managedFiles": [String]()]
        ]
        if plannedUSB {
            usb["state"] = "ready"
            usb["adbStatus"] = "connected"
            usb["adbMessage"] = "已连接到示例 E1。"
            usb["message"] = "已核对设备服务，可以选择维护操作。"
            usb["confirmationId"] = "test-ticket"
            usb["allowedActions"] = ["update-agent", "disable", "cleanup-tls"]
            usb["plan"] = ["directoryPattern": "/data/local/tmp/e1-local-agent/", "hook": "start.sh",
                           "recovery": "恢复已核对的示例服务。", "helperSha256": String(repeating: "0", count: 64),
                           "managedFiles": ["agent"]]
        }
        dict["usb"] = usb
        dict["archive"] = ["runId": 0, "active": false, "preview": false, "canRetry": false,
                           "completedCount": 0, "totalCount": 0, "attempt": 0,
                           "directory": "/Music/E1", "message": "", "currentFilename": "", "state": "idle",
                           "copied": 0, "total": 0, "files": []] as [String: Any]
        return try JSONDecoder().decode(Snapshot.self, from: JSONSerialization.data(withJSONObject: dict))
    }

    private static func checkRecordingDrop() async throws {
        let manager = FileManager.default
        let root = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let out = root.appendingPathComponent("drop", isDirectory: true)
        try manager.createDirectory(at: out, withIntermediateDirectories: true)
        defer { try? manager.removeItem(at: root) }
        let index = root.appendingPathComponent("index")
        let scope = Destination(pair: "sample", directory: root.path)
        var book = SyncBook()
        book.recordingDrop = try RecordingDrop(source: scope, folder: out)
        book.clockSetupID = scope.pair
        try book.save(to: index)
        let source = root.appendingPathComponent("example.mp3")
        let target = out.appendingPathComponent("example.mp3")
        let bytes = Data(repeating: 0x51, count: 424500)
        try bytes.write(to: source)
        let digest = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        let base = try fixture(live: false)
        let file = FinishedFile(id: 3, path: source.path, sha256: digest, imported: true)
        func sample(run: UInt64, preview: Bool, pair: String = "sample", online: Bool = true) -> Snapshot {
            let archive = Archive(runId: run, active: false, preview: preview, canRetry: false,
                                  completedCount: 1, totalCount: 1, attempt: 1, directory: root.path,
                                  message: "", currentFilename: "", state: "complete", copied: 0, total: 0, files: [file])
            let original = base.connection!.recordings!
            let list = pair == scope.pair ? original : Listing(items: original.items, battery: nil, trashSupported: nil)
            return Snapshot(pairing: Pairing(state: "ready", message: "", setupID: pair),
                            connection: Connection(state: online ? "connected" : "disconnected",
                                                   message: "", recordings: online ? list : nil),
                            preference: base.preference, bluetoothReady: base.bluetoothReady, busy: false,
                            link: base.link, fileLink: base.fileLink, micLink: nil, archive: archive,
                            microphone: base.microphone, keys: base.keys, usb: base.usb)
        }
        var calls = [String]()
        let refreshed = sample(run: 2, preview: false)
        let model = Companion(defaults: preferences, index: index, watcher: FixtureInput()) { command in
            calls.append((command as! Command).action)
            return refreshed
        }
        model.consume(sample(run: 1, preview: true))
        precondition(model.clockRequest?.setupID == scope.pair && model.dropFolder != nil)
        precondition(model.connected && model.refreshCommand().clock?.setupID == scope.pair,
                     "Reauthentication after a silent disconnect must recheck clock consent")
        precondition(model.deliveryTask == nil && !manager.fileExists(atPath: target.path))
        try Data([0x20]).write(to: target)
        model.consume(sample(run: 2, preview: false))
        await model.deliveryTask?.value
        precondition(model.canRetryDrop && model.saved[3] != nil && model.result != nil)
        try manager.removeItem(at: target)
        model.retryDrop()
        // The copy completion cannot run on the main actor until we yield.
        // Model a disconnected foreground request while delivery owns the gate.
        model.consume(sample(run: 2, preview: false, online: false))
        precondition(model.delivering && !model.connected && !model.autoSync && !model.keysEnabled)
        model.foreground()
        model.foreground()
        precondition(calls.isEmpty && model.action.isEmpty)
        await model.deliveryTask?.value
        let deadline = ContinuousClock.now + .seconds(3)
        while !model.action.isEmpty && ContinuousClock.now < deadline { await Task.yield() }
        guard calls == ["refresh"], model.connected, model.battery != nil else {
            print("Foreground refresh lost or repeated after delivery", calls)
            exit(54)
        }
        let received = try Data(contentsOf: target)
        precondition(received == bytes && !model.canRetryDrop)
        model.consume(sample(run: 2, preview: false, pair: "other"))
        precondition(model.battery == nil && model.storageDetail == nil)
        precondition(model.clockRequest == nil && model.dropFolder == nil)
        precondition(model.refreshCommand().clock == nil)
        let request = try JSONSerialization.jsonObject(with: JSONEncoder().encode(Command("refresh"))) as! [String: Any]
        precondition(request["clock"] == nil)
        print("Recording drop scope, preview isolation, retry and legacy telemetry passed")
    }

    // Observe delivery rather than sampling main-actor state after a sleep.
    private static func checkInputRequestEvents() async {
        let requests = InputRequests()
        let (stream, events) = AsyncStream<Bool>.makeStream()
        var changes: [Bool] = []
        func send(_ active: Bool, occupied: Bool = false) {
            requests.receive(active, occupied: occupied) { edge in
                changes.append(edge)
                events.yield(edge)
            }
        }
        send(false)
        send(true)
        precondition(changes == [true])
        requests.receive(false, occupied: false) { _ in
            preconditionFailure("Reopening must cancel a pending close")
        }
        send(true)
        send(false)
        precondition(changes == [true])
        // Bound a missing callback without imposing a debounce latency target.
        let watchdog = Task {
            try await Task.sleep(for: .seconds(5))
            events.finish()
        }
        defer {
            watchdog.cancel()
            events.finish()
        }
        for await edge in stream {
            if !edge { break }
        }
        precondition(changes == [true, false])
        send(true, occupied: true)
        send(false)
        precondition(!requests.reset())
        send(false)
        send(true)
        send(false)
        precondition(requests.reset())
        send(true)
        precondition(changes == [true, false, true])
    }

    private static func checkLocalInputTiming() async throws {
        // An input client can close and immediately reopen the input during startup.
        // The close is cancelable, the first open has no debounce at all.
        let interruptions = InputRequests()
        var changes: [Bool] = []
        func send(_ value: Bool, _ occupied: Bool = false) {
            interruptions.receive(value, occupied: occupied) { changes.append($0) }
        }
        send(false)
        send(true)
        precondition(changes == [true])
        send(false)
        try await Task.sleep(for: .milliseconds(40))
        send(true)
        try await Task.sleep(for: .milliseconds(220))
        precondition(changes == [true])
        send(false)
        try await Task.sleep(for: .milliseconds(280))
        precondition(changes == [true, false])
        send(true, true)
        send(false)
        precondition(!interruptions.reset())
        send(false)
        send(true)
        send(false)
        precondition(interruptions.reset())
        try await Task.sleep(for: .milliseconds(230))
        precondition(changes == [true, false, true])
        send(true) // The first observation after wake is only a baseline.
        precondition(changes == [true, false, true])
        print("Local input timing passed")
    }

    private static func checkWakeRefresh() async throws {
        let name = "e1-recovery-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: name)!
        defer { defaults.removePersistentDomain(forName: name) }
        let idle = try fixture(live: false, list: false)
        let cooldown = try fixture(live: false, list: false, retryMs: 15000)
        let listening = try fixture(live: false, listening: true, list: false)
        let connected = try fixture(live: false, listening: true)
        let replacement = try fixture(live: false, list: false, setupID: "replacement")
        var calls = [String]()
        let model = Companion(defaults: defaults, index: URL.temporaryDirectory.appendingPathComponent(name),
                              watcher: FixtureInput()) { request in
            let action = (request as! Command).action
            calls.append(action)
            if action == "keysOn" {
                return calls.filter({ $0 == "resumeInputs" }).count > 1 ? replacement : listening
            }
            if action == "refresh" { return calls.contains("keysOn") ? connected : idle }
            return idle
        }
        func settle() async {
            let deadline = ContinuousClock.now + .seconds(5)
            while !model.action.isEmpty && ContinuousClock.now < deadline { await Task.yield() }
            precondition(model.action.isEmpty)
        }
        model.boot()
        await settle()
        model.consume(cooldown)
        precondition((10...15).contains(model.standbyPollDelay))
        model.setFollow(true)
        await Task.yield()
        precondition(!calls.contains("micPrepare"))
        model.setFollow(false)
        await settle()
        model.consume(idle)
        precondition(model.standbyPollDelay == 4)
        model.setKeys(true)
        await settle()
        precondition(model.mapping)
        model.sleep()
        await model.inputTransition?.value
        calls.removeAll()
        model.wake()
        await model.inputTransition?.value
        await settle()
        guard calls == ["resumeInputs", "keysOn", "refresh"], model.connected && model.mapping else {
            print("Wake dropped the file refresh while restoring keys:", calls)
            exit(53)
        }
        model.sleep()
        await model.inputTransition?.value
        let offset = calls.count
        model.wake()
        await model.inputTransition?.value
        await settle()
        guard Array(calls.dropFirst(offset)) == ["resumeInputs", "keysOn"],
              model.state?.pairing.setupID == "replacement", !model.connected else {
            print("A pending refresh crossed pairing change", Array(calls.dropFirst(offset)))
            exit(55)
        }
        model.sleep()
        await model.inputTransition?.value
    }

    static func main() async throws {
        checkStatusIcons()
        testVoiceShortcuts()
        try await checkRecordingDeletion()
        try checkLibraryTrashSelection()
        precondition(AccessCheck(arguments: []) == nil)
        precondition(AccessCheck(arguments: ["-psn_0_1"]) == nil)
        precondition(AccessCheck(arguments: ["--check-permissions"]) == .check)
        precondition(AccessCheck(arguments: ["--request-permissions"]) == .request)
        precondition(AccessCheck(arguments: ["--request-permissions", "--extra"]) == nil)
        // Persist choices, never a live session or an input from another device.
        let legacy = Data(#"{"setupID":"sample","keys":true,"output":"coreaudio:BlackHole2ch_UID"}"#.utf8)
        let upgraded = try JSONDecoder().decode(ResidentInput.self, from: legacy)
        precondition(upgraded.keys && upgraded.output == nil)
        let options = ResidentInput(setupID: "sample", keys: true, output: "coreaudio:BlackHole2ch_UID")
        let restored = try JSONDecoder().decode(ResidentInput.self,from:JSONEncoder().encode(options))
        precondition(restored.forPair("sample") == options)
        precondition(!restored.forPair("other").keys && restored.forPair("other").output == nil)
        try await checkRecordingDrop()
        await checkInputRequestEvents()
        print("Input request events passed")
#if !E1_CI
        try await checkLocalInputTiming()
#endif
        var demand = InputEdges()
        precondition(demand.observe(true, occupied: false) == nil) // already open on launch
        precondition(demand.observe(false, occupied: false) == nil)
        precondition(demand.observe(true, occupied: true) == nil) // Input triggered by a physical key
        precondition(demand.observe(true, occupied: false) == nil)
        precondition(demand.observe(false, occupied: false) == nil)
        for _ in 0..<100 {
            precondition(demand.observe(true, occupied: false) == true)
            precondition(demand.observe(true, occupied: false) == nil)
            precondition(demand.observe(false, occupied: true) == false)
        }
        precondition(demand.observe(true, occupied: false) == true)
        precondition(demand.reset() && !demand.reset())
        precondition(demand.observe(true, occupied: false) == nil)
        // Process IDs are opaque. Only active input on the chosen device counts.
        var activeInputs: [UInt32: [UInt32]] = [1: [7], 2: [4], 3: [4, 8]]
        func reading(_ running: Set<UInt32>, target: UInt32 = 4) -> Bool {
            InputWatcher.hasReader(processes: [1, 2, 3], target: target,
                                   running: { running.contains($0) }, inputs: { activeInputs[$0] ?? [] })
        }
        precondition(!reading([]) && !reading([1]) && !reading([2], target: 0))
        precondition(reading([2]) && reading([3]))
        var readers = InputEdges()
        precondition(readers.observe(reading([]), occupied: false) == nil)
        precondition(readers.observe(reading([2]), occupied: false) == true)
        precondition(readers.observe(reading([2, 3]), occupied: false) == nil)
        precondition(readers.observe(reading([3]), occupied: false) == nil)
        activeInputs[3] = [8]
        precondition(readers.observe(reading([3]), occupied: false) == false)
        defer { preferences.removePersistentDomain(forName: suite) }
        preferences.set(true, forKey: "opened") // upgrades have only seen a popover
        let guide = GuideProgress(defaults: preferences)
        precondition(guide.shouldPresent)
        let unpaired = host()
        unpaired.consume(try fixture(live: false, paired: false))
        var pane: Pane?
        var libraries = 0
        unpaired.openSettings = { pane = $0 }
        unpaired.openLibrary = { libraries += 1 }
        GuideDestination.recordings.open(in: unpaired)
        precondition(pane == .device && libraries == 0)
        let model = host()
        let idle = try fixture(live: false)
        model.consume(idle)
        precondition(model.paired && model.connected && !model.live && !model.mapping)
        precondition(model.pending == [3,2] && model.available.count == 2 && model.battery == 83)
        precondition(model.availableBytes == 12_500_000_000 && model.storageDetail != nil)
        precondition(!model.autoClock && model.clockRequest == nil && model.dropFolder == nil)
        precondition(model.phase == "蓝牙直连")
        model.openSettings = { pane = $0 }
        model.openLibrary = { libraries += 1 }
        GuideDestination.recordings.open(in: model)
        precondition(libraries == 1)
        for page in Pane.allCases {
            pane = nil
            GuideDestination.settings(page).open(in: model)
            precondition(pane == page)
        }
        precondition(!model.live && !model.keysEnabled && !model.followEnabled && !model.autoSync && model.action.isEmpty)
        guide.markPresented()
        precondition(!GuideProgress(defaults: preferences).shouldPresent)
        precondition(GuidePage.allCases == [.connect, .files, .voice])
        precondition(GuidePage.start(paired: false) == .connect)
        precondition(GuidePage.start(paired: true) == .files)
        var opened: GuidePage?
        model.openGuide = { opened = model.requestedPage ?? .start(paired: model.paired) }
        model.showGuide(at: .connect)
        precondition(opened == .connect, "Device settings must open the USB guide after pairing")
        model.showGuide(at: .voice)
        precondition(opened == .voice)
        model.requestedPage = nil
        precondition(Pane.allCases == [.device, .voice, .keys, .transfer, .about])
        precondition(Pane.allCases.map(\.title) == ["连接与设备", "语音输入", "实体按键", "文件与同步", "关于 E1 Local"])
        precondition(GuidePage.allCases.map(\.number) == [1, 2, 3])
        precondition(GuidePage.allCases.map(\.stepTitle) == ["连接 E1", "同步录音", "语音输入"])
        precondition(!unpaired.canTryVoice && !model.canTryVoice)
        precondition(!ADBState.notDetected.canAuthorize && ADBState.authorizationRequired.canAuthorize)
        precondition(ADBState.connected.canAuthorize && !ADBState.offline.canAuthorize)
        precondition(!ADBState.wrongDevice.canAuthorize && !ADBState.multipleDevices.canAuthorize)
        precondition(!ADBState.notDetected.title.contains("已关闭"))
        precondition(GuidePage.adbSteps.map(\.count) == [8,3,2])
        precondition(GuidePage.adbSteps.map(\.label) == ["MAC 地址","SN 号","MAC 地址"])
        precondition(unpaired.guideAction == .connect)
        precondition(model.guideAction == .enable)
        preferences.set(1, forKey: "gettingStartedVersion")
        precondition(guide.shouldPresent)
        guide.markPresented()
        precondition(!guide.shouldPresent)
        precondition(GuidePage.voice.subtitle.contains("虚拟声卡") && !GuidePage.voice.subtitle.contains("仅适配微信输入法"))
        print("First launch, upgrade, guide destinations and passive defaults passed")
        precondition(idle.keys.settings == .weType && idle.keys.settings.needsAccess)
        let preset = KeySettings.weType
        let buttonOnly = host()
        buttonOnly.consume(try fixture(live: false, channel: false))
        buttonOnly.setKeys(true)
        guard buttonOnly.keysEnabled && buttonOnly.keySetupRequired == nil && !buttonOnly.live && !buttonOnly.followEnabled else {
            print("Shortcut-only input still depends on a virtual microphone")
            exit(48)
        }
        buttonOnly.consume(try fixture(live: false, listening: true, channel: false, lastKey: 4))
        guard buttonOnly.canTryVoice && buttonOnly.trialHint.contains("仅使用 E1 实体按键") else {
            print("Guide must identify shortcut-only mode even without a channel")
            exit(49)
        }
        precondition(buttonOnly.receivedKeyDetail == "录音与暂停键")
        buttonOnly.consume(try fixture(live: false, listening: true, channel: false, lastKey: 2))
        precondition(buttonOnly.receivedKeyDetail == "MARK 键")
        let stopCode = VoiceShortcutAction.stop.rawValue
        buttonOnly.consume(try fixture(live: false, listening: true, channel: false, lastKey: Int(stopCode)))
        precondition(buttonOnly.receivedKeyDetail == "STOP 键")
        buttonOnly.consume(try fixture(live: false, listening: true, channel: false, lastKey: 5))
        precondition(buttonOnly.receivedKeyDetail == "音量加键（未映射）")
        var side = KeySettings.weType
        side.shortcuts["6"] = Shortcut(key: 111, modifiers: [])
        side.bindings["6"] = "shortcut"
        buttonOnly.consume(try fixture(live: false, listening: true, channel: false, lastKey: 6, settings: side))
        precondition(buttonOnly.receivedKeyDetail == "音量减键")
        buttonOnly.consume(try fixture(live: false, channel: false))
        precondition(buttonOnly.receivedKeyDetail == nil && !buttonOnly.canTryVoice)
        buttonOnly.setKeys(false)
        precondition(preset.bindings.filter { $0.value == "shortcut" }.keys.sorted() == ["2", "4", stopCode].sorted())
        let mappings = VoiceShortcutMappings.defaults
        let payload = try JSONEncoder().encode(SetVoiceShortcuts(mappings: mappings))
        let mappingRequest = try JSONSerialization.jsonObject(with: payload) as! [String: Any]
        precondition(mappingRequest["action"] as? String == "setVoiceShortcuts")
        precondition((mappingRequest["toggle"] as? [String:Any])?["key"] as? Int == 9)
        precondition((mappingRequest["hold"] as? [String:Any])?["key"] as? Int == 63)
        precondition((mappingRequest["stop"] as? [String:Any])?["key"] as? Int == 36)
        precondition(preset.shortcuts == ["2": Shortcut(key: 63, modifiers: []), "4": Shortcut(key: 9, modifiers: [62, 55]),
                                         stopCode: Shortcut(key: 36, modifiers: [])])
        let abi = try await Native.call(Command("status"))
        precondition(abi.keys.settings.bindings == preset.bindings && abi.keys.settings.shortcuts.keys == preset.shortcuts.keys
                      && abi.keys.settings.needsAccess && !abi.keys.settings.needsAudio && abi.usb.adbStatus == .unchecked)
        precondition(elapsed(3601) == "1:00:01")
        model.consume(try fixture(live: true))
        precondition(model.live && model.working)
        precondition(model.fileRoute == "蓝牙直连" && model.inputRoute == "Wi-Fi")
        model.consume(try fixture(live: false, paired: false))
        precondition(!model.connected && !model.paired && model.recordings.isEmpty && model.battery == nil)
        precondition(model.availableBytes == nil && model.storageDetail == nil)
        try checkPresentationStates()
        // A Data slice can retain the entire stream behind an empty range.
        // Exercise sustained voice packets, partial writes and backpressure.
        var buffer = Data()
        let packet = Data(repeating: 9, count: 524)
        for i in 0..<6000 {
            buffer.append(packet)
            if i.isMultiple(of: 20) { BluetoothPipe.consumed(100, from: &buffer) }
            BluetoothPipe.consumed(buffer.count, from: &buffer)
            guard buffer.isEmpty && buffer.startIndex == 0 else {
                print("Retained radio prefix after drain: \(buffer.startIndex)")
                exit(63)
            }
        }
        buffer = Data([1,2,3])
        for _ in 0..<1000 {
            buffer.append(packet)
            BluetoothPipe.consumed(524, from: &buffer)
            precondition(buffer.count == 3 && buffer.startIndex <= 65_536)
            precondition(buffer.elementsEqual([9,9,9]))
        }
        // Only one long-lived RFCOMM channel per process. Library and stop
        // requests must never evict an armed mic or the physical-key lease.
        precondition(BluetoothPipe.route(start: 21, direct: [], relays: [26]) == .local(21))
        precondition(BluetoothPipe.route(start: 22, direct: [21], relays: [26]) == .relay(22))
        precondition(BluetoothPipe.route(start: 25, direct: [22], relays: [25, 26]) == .relay(21))
        precondition(BluetoothPipe.route(start: 24, direct: [], relays: [23, 24, 26]) == .local(25))
        precondition(BluetoothPipe.route(start: 22, direct: [22], relays: [21, 23, 24, 25, 26]) == nil)
        // A lost RFCOMM write callback suspends the only reader that could
        // otherwise see EOF. An acknowledged write must cancel its deadline.
        let keyWrite = KeyWriteDeadline()
        var closed = 0
        keyWrite.arm(after: .milliseconds(20)) { closed += 1 }
        keyWrite.cancel()
        keyWrite.arm(after: .milliseconds(20)) { closed += 1 }
        keyWrite.arm(after: .milliseconds(20)) { closed += 1 }
        try await Task.sleep(for: .milliseconds(160))
        precondition(closed == 1)
        let now = Date(timeIntervalSinceReferenceDate: 200)
        var retry = KeyRecovery()
        precondition(retry.due <= now)
        for _ in 0..<10 { retry.attempt(at: now) }
        precondition(retry.due == now.addingTimeInterval(30))
        let speaking = try fixture(live: true)
        let noList = try fixture(live: false, list: false)
        retry.observe(previous: noList, next: noList, now: now)
        precondition(retry.due == now.addingTimeInterval(30))
        retry.observe(previous: speaking, next: noList, now: now)
        precondition(retry.due <= now) // skip stale sleep backoff after input
        retry.attempt(at: now)
        precondition(retry.due == now.addingTimeInterval(1))
        retry.observe(previous: noList, next: idle, now: now)
        precondition(retry.due <= now)
        let held = try fixture(live: false, listening: true)
        retry.observe(previous: held, next: idle, now: now)
        precondition(retry.due > now && retry.due <= now.addingTimeInterval(0.5))
        let warmed = try fixture(live: false, list: false, warm: true)
        for _ in 0..<10 { retry.attempt(at: now) }
        retry.observe(previous: noList, next: warmed, now: now)
        precondition(retry.due <= now)
        // A new preparation after a rejected KEYS request must not cause
        // a connection storm while the same device is still unavailable.
        retry.attempt(at: now)
        retry.observe(previous: noList, next: warmed, now: now)
        precondition(retry.due > now)
        let occupied = try fixture(live: false, blocked: true)
        for _ in 0..<10 { retry.attempt(at: now) }
        retry.observe(previous: nil, next: occupied, now: now)
        precondition(retry.due <= now.addingTimeInterval(5) && retry.due > now)
        let standby = host()
        standby.consume(idle)
        standby.setKeys(true)
        standby.setFollow(true)
        precondition(standby.keysEnabled && standby.followEnabled && !standby.live)
        let relaunched = host()
        relaunched.consume(idle)
        precondition(relaunched.keysEnabled && relaunched.followEnabled && !relaunched.live)
        for _ in 0..<3 {
            relaunched.consume(try fixture(live: true, listening: true))
            precondition(relaunched.live && relaunched.mapping && relaunched.working)
            precondition(relaunched.canTryVoice && relaunched.guideAction == .ready)
            relaunched.consume(try fixture(live: false, listening: true))
            precondition(!relaunched.live && relaunched.mapping && !relaunched.working && relaunched.phase == "输入待命")
            precondition(relaunched.voiceSetupHint.contains("BlackHole 2ch") && relaunched.trialHint.contains("语音输入软件"))
            precondition(relaunched.guideAction == .shortcuts, "A button connection alone cannot prove the microphone works")
            relaunched.consume(idle) // losing the key channel is not a preference change
            precondition(relaunched.keysEnabled && relaunched.followEnabled && !relaunched.mapping)
            precondition(!relaunched.canTryVoice) // preference alone never asserts readiness
            guard relaunched.phase == "按键未接管", relaunched.keysDetail.contains("原机录音") else {
                print("Lost E1 side buttons are hidden by \(relaunched.phase) · \(relaunched.keysDetail)")
                exit(44)
            }
            // The microphone can be usable while the physical channel is still missing.
            relaunched.consume(try fixture(live: true))
            precondition(relaunched.live && !relaunched.mapping && relaunched.keysDetail.contains("原机录音"))
            precondition(relaunched.guideAction == .ready)
            relaunched.consume(idle)
        }
        var recoveryPane: Pane?
        relaunched.openSettings = { recoveryPane = $0 }
        relaunched.consume(try fixture(live: false, trusted: false))
        relaunched.retryButtons()
        guard recoveryPane == .keys && !relaunched.live && relaunched.keysEnabled else {
            print("An upgrade that loses accessibility must route retry to key settings")
            exit(45)
        }
        relaunched.consume(occupied)
        precondition(relaunched.keysDetail.contains("先停止原机录音"))
        relaunched.setFollow(false)
        precondition(relaunched.keysEnabled && !relaunched.followEnabled)
        relaunched.setKeys(false)
        precondition(!relaunched.keysEnabled)
        let power = host()
        power.consume(idle)
        power.sleep()
        power.wake()
        // A wake notification can arrive while the asynchronous stop is still queued.
        guard power.phase == "已暂停" && power.working else {
            print("Input became available before the suspend operation completed")
            exit(43)
        }
        power.sleep()
        await power.inputTransition?.value
        precondition(power.suspended && !power.live)
        power.wake()
        await power.inputTransition?.value
        precondition(!power.suspended && !power.live && !power.mapping && power.action.isEmpty)
        try await checkWakeRefresh()
        print("Swift model, C ABI, connection, audio and handoff passed")
        if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--render" {
            try render(in: URL(fileURLWithPath: CommandLine.arguments[2]))
            try await checkMovie()
        }
    }

    private static func checkStatusIcons() {
        func raster(_ icon: E1StatusIcon) -> NSBitmapImageRep {
            let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 18, pixelsHigh: 18,
                                          bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                          isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
            NSGraphicsContext.saveGraphicsState()
            defer { NSGraphicsContext.restoreGraphicsState() }
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
            let bounds = NSRect(x: 0, y: 0, width: 18, height: 18)
            bitmap.size = bounds.size
            NSGraphicsContext.current?.cgContext.clear(bounds)
            icon.makeImage().draw(in: bounds)
            return bitmap
        }

        for state: E1StatusIcon.State in [.idle, .live, .syncing, .attention] {
            let light = E1StatusIcon(state: state, dark: false)
            let dark = E1StatusIcon(state: state, dark: true)
            let template = state == .idle || state == .syncing
            precondition((light == dark) == template)
            for icon in [light, dark] {
                let image = icon.makeImage()
                precondition(image.size == NSSize(width: 18, height: 18) && image.isTemplate == template)
            }
        }
        for dark in [false, true] {
            let idle = raster(E1StatusIcon(state: .idle, dark: dark))
            let live = raster(E1StatusIcon(state: .live, dark: dark))
            // Compare coverage at 1×, ignoring RGB so tint cannot distinguish the states.
            precondition(idle.colorAt(x: 15, y: 4)!.alphaComponent < 0.1 &&
                         live.colorAt(x: 15, y: 4)!.alphaComponent > 0.6,
                         "Live must have a second wave peak even without color")
        }
        print("Status icon dimensions, templates, appearance cache keys, and live silhouette passed")
    }

    private static func checkLibraryTrashSelection() throws {
        let model = host()
        model.consume(try fixture(live: false))
        let rows = model.libraryRecordings
        precondition(rows.count == 3 && model.saved.isEmpty)
        precondition(Library.localTrashRequest(for: [], in: model) == nil)
        precondition(Library.localTrashRequest(for: [rows[0]], in: model) == nil)
        precondition(Library.localTrashRequest(for: rows, in: model) == nil)
    }

    private static func checkPresentationStates() throws {
        let model = host()
        precondition(!Pane.allCases.contains { $0.needsAttention(model) })
        model.consume(try fixture(live: false, paired: false))
        precondition(Pane.device.needsAttention(model))
        precondition(ChannelStatus(model: model).file == "未连接")
        precondition(ChannelStatus(model: model).voice == "尚未传音")
        model.consume(try fixture(live: false, trusted: false, channel: false))
        precondition(!Pane.device.needsAttention(model))
        precondition(Pane.voice.needsAttention(model) && Pane.keys.needsAttention(model))
        precondition(!Pane.transfer.needsAttention(model) && !Pane.about.needsAttention(model))
        model.consume(try fixture(live: false, warm: true))
        precondition(!Pane.allCases.contains { $0.needsAttention(model) })
        precondition(model.route == .auto && ChannelStatus(model: model).file == "蓝牙直连 · 已连接")
        precondition(ChannelStatus(model: model).voice == "Wi-Fi · 待命")
        model.consume(try fixture(live: true))
        precondition(ChannelStatus(model: model).voice == "Wi-Fi · 传音中")
        model.consume(try fixture(live: true, stopping: true))
        let stoppingStatus = ChannelStatus(model: model).voice
        precondition(model.deviceStatus == "正在结束")
        model.consume(try fixture(live: false))
        precondition(ChannelStatus(model: model).voice == "尚未传音")
        precondition(model.deviceStatus == "已连接 · 蓝牙直连")
        precondition(!model.keysEnabled && !model.followEnabled && !model.live)
        let fileStatus = ChannelStatus(model: model).file
        let refreshing = Library.statusText(action: "refresh", connection: fileStatus,
                                            connected: model.connected, updated: model.lastUpdate)
        let reconnecting = Library.statusText(action: "link", connection: "连接中",
                                              connected: false, updated: model.lastUpdate)
        precondition(stoppingStatus == "正在结束" && refreshing == "连接中" && reconnecting == "连接中",
                     "Expected finishing and connection feedback, got \(stoppingStatus), \(refreshing), \(reconnecting)")
        let refreshed = Library.statusText(action: "", connection: fileStatus,
                                           connected: model.connected, updated: model.lastUpdate)
        precondition(refreshed.hasPrefix("蓝牙直连 · 已连接 · 更新于 "))
        print("Settings attention, guide steps, channel finishing and library refresh presentation passed")
    }

    // Render the actual sheet. Rendering its parent does not instantiate the
    // player. Opening the old overlay crashed before the first video frame.
    private static func checkMovie() async throws {
        func playerLayer(in view: NSView) -> AVPlayerLayer? {
            (view.layer as? AVPlayerLayer) ?? view.subviews.lazy.compactMap { playerLayer(in: $0) }.first
        }
        let host = NSHostingView(rootView: USBGuideMovie())
        host.frame = NSRect(origin: .zero, size: host.fittingSize)
        let surface = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        surface.isReleasedWhenClosed = false
        surface.contentView = host
        host.layoutSubtreeIfNeeded()
        let deadline = Date().addingTimeInterval(8)
        while Date() < deadline {
            if let current = playerLayer(in: host)?.player?.currentTime().seconds, current >= 0.15 { break }
            try await Task.sleep(for: .milliseconds(60))
        }
        guard let layer = playerLayer(in: host), let player = layer.player,
              let asset = player.currentItem?.asset as? AVURLAsset else { fatalError("No guide video") }
        precondition(asset.url.isFileURL && asset.url.lastPathComponent == "usb-guide.mp4")
        precondition(player.isMuted && player.currentTime().seconds >= 0.15,
                     "Guide player time \(player.currentTime().seconds), status \(player.status.rawValue), muted \(player.isMuted)")
        precondition(layer.bounds.width > 200 && layer.bounds.height > 380)
        surface.contentView = nil
        surface.close()
        print("Guide sheet opened and muted local video advanced")
    }

    // Offscreen, synthetic UI snapshots; no desktop capture or hardware calls.
    private static func render(in folder: URL) throws {
        _ = NSApplication.shared
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        func output<V: View>(_ view: V, _ name: String, size: NSSize? = nil, dark: Bool = false, trialModel: Companion? = nil) throws {
            let host = NSHostingView(rootView: view.environment(\.colorScheme, dark ? .dark : .light))
            host.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
            host.frame = NSRect(origin: .zero, size: size ?? host.fittingSize)
            let surface = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
            surface.isReleasedWhenClosed = false
            surface.contentView = host
            host.layoutSubtreeIfNeeded()
            RunLoop.current.run(until: Date().addingTimeInterval(0.16))
            host.layoutSubtreeIfNeeded()
            if name == "library" {
                func table(_ view: NSView) -> NSTableView? {
                    (view as? NSTableView) ?? view.subviews.lazy.compactMap { table($0) }.first
                }
                let rows = table(host)?.numberOfRows
                print("table rows", rows ?? -1)
                precondition(rows == 3)
            }
            let bounds = host.bounds
            precondition(bounds.width > 0 && bounds.height > 0 && bounds.height < 1200)
            if ["menu", "voice", "onboarding", "menu-reconnect", "menu-clock"].contains(name) {
                precondition(bounds.width == HostLayout.menuWidth)
            }
            if name.hasPrefix("guide-") { precondition(bounds.size == HostLayout.guide) }
            if name.hasPrefix("settings-") { precondition(bounds.size == HostLayout.settings) }
            if name == "library" { precondition(bounds.size == HostLayout.library) }
            let rep = host.bitmapImageRepForCachingDisplay(in: bounds)!
            host.cacheDisplay(in: bounds, to: rep)
            try rep.representation(using: .png, properties: [:])!.write(to: folder.appendingPathComponent(name + ".png"))
            print(name, Int(bounds.width), Int(bounds.height))
            if let trialModel {
                func editor(in view: NSView) -> NSTextView? {
                    (view as? NSTextView) ?? view.subviews.lazy.compactMap { editor(in: $0) }.first
                }
                let box = editor(in: host)!
                precondition(box.isEditable && surface.makeFirstResponder(box))
                // Final IME commits can arrive after the device stopped and
                // before its next standby authentication or list refresh.
                trialModel.consume(try fixture(live: false, listening: false, list: false))
                RunLoop.current.run(until: Date().addingTimeInterval(0.14))
                precondition(!trialModel.canTryVoice)
                precondition(box.isEditable && surface.firstResponder === box, "Lost pending IME commit on standby gap")
                let insertion = NSRange(location: NSNotFound, length: 0)
                box.setMarkedText("shi", selectedRange: NSRange(location: 3, length: 0), replacementRange: insertion)
                precondition(box.hasMarkedText())
                box.insertText("试一试中文。", replacementRange: insertion)
                box.insertNewline(nil)
                box.insertText("再说一句。", replacementRange: insertion)
                RunLoop.current.run(until: Date().addingTimeInterval(0.12))
                precondition(!box.hasMarkedText() && box.string == "试一试中文。\n再说一句。")
                trialModel.consume(try fixture(live: false, listening: true))
                trialModel.requestedPage = .files
                RunLoop.current.run(until: Date().addingTimeInterval(0.3))
                precondition(editor(in: host) == nil)
                trialModel.requestedPage = .voice
                RunLoop.current.run(until: Date().addingTimeInterval(0.3))
                precondition(editor(in: host)?.string == "")
                print("Native marked text, multiline input and page exit clearing passed")
            }
            surface.close()
        }
        for (name, paired, live) in [("menu",true,false),("voice",true,true),("onboarding",false,false)] {
            let m = host()
            m.consume(try fixture(live: live, paired: paired, listening: live))
            if live { m.setKeys(true); m.setFollow(true) }
            try output(MenuPanel(model: m).background(Color(nsColor: .windowBackgroundColor)), name, dark: live)
        }
        preferences.removeObject(forKey: "residentInput")
        let clockIndex = URL.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: clockIndex) }
        var clockBook = SyncBook()
        clockBook.clockSetupID = "sample"
        try clockBook.save(to: clockIndex)
        let clock = Companion(defaults: preferences, index: clockIndex, watcher: FixtureInput())
        let base = try fixture(live: false)
        let warning = try JSONDecoder().decode(Connection.self, from: Data(#"""
        {"state":"connected","message":"","recordings":{"items":[],"battery":83,"availableBytes":12500000000},
         "clockMessage":"E1 时间偏快，与 Mac 相差超过 24 小时。\n已跳过自动校时，录音前请核对时间。","clockOutOfRange":true}
        """#.utf8))
        func warned(_ pair: String) -> Snapshot {
            Snapshot(pairing: Pairing(state: "ready", message: "", setupID: pair), connection: warning,
                     preference: base.preference, bluetoothReady: true, busy: false,
                     link: base.link, fileLink: base.fileLink, micLink: nil, archive: base.archive,
                     microphone: base.microphone, keys: base.keys, usb: base.usb)
        }
        let sample = warned("sample")
        clock.consume(sample)
        precondition(clock.autoClock && clock.clockWarning == warning.clockMessage)
        clock.consume(base)
        precondition(clock.clockWarning == nil)
        clock.consume(sample)
        clock.consume(try fixture(live: false, paired: false))
        precondition(!clock.connected && clock.clockWarning == nil)
        clock.consume(warned("other"))
        guard !clock.autoClock, clock.clockWarning == nil, clock.clockMessage == nil else {
            print("Clock warning carried across devices")
            exit(57)
        }
        clock.consume(sample)
        precondition(clock.clockWarning != nil)
        let withWarning = NSHostingView(rootView: MenuPanel(model: clock)).fittingSize
        try output(MenuPanel(model: clock).background(Color(nsColor: .windowBackgroundColor)), "menu-clock")
        clock.setAutoClock(false)
        clock.consume(sample)
        precondition(clock.clockWarning == nil && clock.clockMessage == nil)
        let withoutWarning = NSHostingView(rootView: MenuPanel(model: clock)).fittingSize
        guard withWarning.height > withoutWarning.height else {
            print("Clock range warning missing from the connected menu", withWarning, withoutWarning)
            exit(56)
        }
        let model = host()
        model.consume(try fixture(live: false))
        for page in GuidePage.allCases {
            for dark in [false, true] {
                let sample = host()
                sample.consume(try fixture(live: false, paired: page != .connect, listening: page == .voice))
                if page == .voice { sample.setKeys(true) }
                let guide = GettingStarted(model: sample, page: page, finish: {})
                try output(guide, "guide-\(page.rawValue)-\(dark ? "dark" : "light")", dark: dark, trialModel: page == .voice && !dark ? sample : nil)
            }
        }
        let lost = host()
        lost.consume(try fixture(live: false))
        lost.setKeys(true)
        lost.setFollow(true)
        try output(MenuPanel(model: lost).background(Color(nsColor: .windowBackgroundColor)), "menu-reconnect")
        preferences.removeObject(forKey: "residentInput")
        try output(Library(model: model).background(Color(nsColor: .windowBackgroundColor)),
                   "library", size: HostLayout.library)
        let unpaired = host()
        unpaired.consume(try fixture(live: false, paired: false))
        try output(Library(model: unpaired).background(Color(nsColor: .windowBackgroundColor)),
                   "library-unpaired", size: HostLayout.library, dark: true)

        var customized = KeySettings.weType
        customized.shortcuts["2"] = Shortcut(key: 54, modifiers: [])
        model.consume(try fixture(live: false, settings: customized, plannedUSB: true))
        for pane in Pane.allCases {
            model.pane = pane
            try output(Preferences(model: model), "settings-" + pane.rawValue, size: HostLayout.settings)
        }
        model.pane = .keys
        model.consume(try fixture(live: false, trusted: false, channel: false))
        try output(Preferences(model: model), "settings-access", size: HostLayout.settings, dark: true)
        for dark in [false, true] {
            let strip = HStack(spacing: 18) {
                ForEach([E1StatusIcon.State.idle, .live, .syncing, .attention], id: \.self) { state in
                    let icon = E1StatusIcon(state: state, dark: dark)
                    Image(nsImage: icon.makeImage()).foregroundStyle(.primary)
                }
            }.padding(12).background(Color(nsColor: .windowBackgroundColor))
            try output(strip, "status-icons-\(dark ? "dark" : "light")", dark: dark)
        }
        try output(USBConfirmation(operation: DeviceOperation(id: "update-agent", ticket: "test-ticket")) {
            preconditionFailure("Rendering a USB confirmation must not perform it")
        }, "usb-confirmation")
    }
}
