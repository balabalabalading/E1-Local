import Foundation

enum Route: String, CaseIterable, Codable, Identifiable {
    case auto, wifi, bluetooth
    var id: Self { self }
    var title: String {
        switch self {
        case .auto: "自动"
        case .wifi: "Wi-Fi"
        case .bluetooth: "蓝牙直连"
        }
    }
    var icon: String { self == .bluetooth ? "antenna.radiowaves.left.and.right" : "wifi" }
}

struct Recording: Codable, Identifiable, Hashable, Sendable {
    let id: UInt64
    let filename, created: String
    let durationSeconds, sizeBytes: UInt64
    let completed, local, selectable: Bool
    var available: Bool { completed && local && selectable && sizeBytes > 0 }
    var displayName: String { (filename as NSString).deletingPathExtension }
    var fileSize: String { sizeBytes == 0 ? "—" : ByteCountFormatter.string(fromByteCount: Int64(clamping: sizeBytes), countStyle: .file) }
    var stamp: String { "\(id)|\(created)|\(durationSeconds)|\(sizeBytes)" }
    var duration: String {
        let s = durationSeconds
        return s >= 3600 ? String(format: "%llu:%02llu:%02llu", s/3600, s/60%60, s%60)
            : String(format: "%02llu:%02llu", s/60, s%60)
    }
    var date: String {
        guard created.count >= 10 else { return created }
        return created.prefix(10).replacingOccurrences(of: ":", with: "-") + created.dropFirst(10)
    }
}

struct Listing: Decodable, Sendable {
    let items: [Recording]
    let battery: Int?
    let trashSupported: Bool?
    var availableBytes: UInt64? = nil
    var clockUndo: UInt64? = nil
}
struct Connection: Decodable, Sendable {
    let state, message: String
    let recordings: Listing?
    var clockMessage: String? = nil
    var clockOutOfRange: Bool? = nil
}
struct Pairing: Decodable, Sendable {
    let state, message: String
    let setupID: String?
    enum CodingKeys: String, CodingKey { case state, message, setupID = "setup_id" }
}
struct FinishedFile: Decodable, Sendable {
    let id: UInt64
    let path: String
    let sha256: String
    let imported: Bool
    var url: URL { URL(fileURLWithPath: path) }
}
struct Archive: Decodable, Sendable {
    let runId: UInt64
    let active, preview, canRetry: Bool
    let completedCount, totalCount, attempt: Int
    let directory, message, currentFilename, state: String
    let copied, total: UInt64
    let files: [FinishedFile]
    var fraction: Double {
        guard totalCount > 0 else { return 0 }
        let file = total > 0 ? min(1, Double(copied) / Double(total)) : 0
        return min(1, (Double(completedCount) + file) / Double(totalCount))
    }
}
struct Output: Decodable, Identifiable, Sendable {
    let id, name: String
    let supported: Bool
    let format: String?
}
struct Audio: Decodable, Sendable {
    let inputFrames, droppedFrames, underrunFrames, streamErrors, queuedFrames: UInt64
    let overloads: UInt64?
    let peak, rms: Double
}
enum InputOwner: String, Decodable, Sendable { case manual, keys, consumer }
struct MicDemand: Encodable, Sendable {
    let action = "micDemand"
    let active: Bool
#if DEBUG
    let voiceDemandToken: UInt64?
#endif
}
struct Microphone: Decodable, Sendable {
    let owner: InputOwner?
    let phase, message, remoteStop: String
    let active, error, selectedOutputAvailable, prepared: Bool
    let preparedMs: UInt64?
    let prepareRetryMs: UInt64?
    let audio: Audio?
    let outputs: [Output]
    let selectedOutputId: String?
    var devices: [Output] { outputs.filter(\.supported) }
    var selected: Output? { devices.first { $0.id == selectedOutputId } }
}
struct Shortcut: Codable, Hashable, Sendable {
    let key: UInt16
    let modifiers: [UInt16]
}
struct SetVoiceShortcuts: Encodable, Sendable {
    let action = "setVoiceShortcuts"
    let toggle, hold, stop: Shortcut
    let volumeUp, volumeDown: Shortcut?
}
struct KeySettings: Codable, Hashable, Sendable {
    var bindings: [String: String]
    var trigger: UInt16
    var tapTrigger: UInt16?
    var shortcuts: [String: Shortcut]
}
struct Keys: Decodable, Sendable {
    let settings: KeySettings
    let active, accessibilityGranted: Bool
    let listening, blockedByCapture: Bool?
    let lastKey: Int?
    let message: String
}
struct DevicePlan: Decodable, Sendable {
    let directoryPattern, hook, recovery, helperSha256: String
    let managedFiles: [String]
}

enum ADBState: String, CaseIterable, Decodable, Sendable {
    case unchecked, checking, connected, offline, unavailable
    case notDetected = "not-detected", authorizationRequired = "authorization-required"
    case wrongDevice = "wrong-device", multipleDevices = "multiple-devices"

    var canAuthorize: Bool { self == .authorizationRequired || self == .connected }
    var title: String {
        switch self {
        case .unchecked: "检测 USB 调试（ADB）"
        case .checking: "正在检测 USB 调试"
        case .connected: "ADB 已连通"
        case .authorizationRequired: "ADB 已开启，等待授权"
        case .notDetected: "未检测到 ADB 接口"
        case .wrongDevice: "未识别到 E1"
        case .multipleDevices: "请只连接一台 E1"
        case .offline: "检测到接口，连接未就绪"
        case .unavailable: "暂时无法检测"
        }
    }
}

struct USB: Decodable, Sendable {
    let plan: DevicePlan
    let mode, state, phase, servicePhase, message: String
    let adbStatus: ADBState
    let adbMessage: String
    let active, recoveryRequired, recoveryOnly, transactionStarted: Bool
    let confirmationId: String?
    let allowedActions: [String]
}
struct Snapshot: Decodable, Sendable {
    let pairing: Pairing
    let connection: Connection?
    let preference: Route
    let bluetoothReady, busy: Bool
    let link, fileLink, micLink: Route?
    let archive: Archive
    let microphone: Microphone
    let keys: Keys
    let usb: USB
}

struct NativeFailure: LocalizedError, Decodable, Sendable {
    let error: String
    let requiresTrashRefresh: Bool?
    var errorDescription: String? { error }
    init(error: String, requiresTrashRefresh: Bool? = nil) {
        self.error = error
        self.requiresTrashRefresh = requiresTrashRefresh
    }
}
struct ClockRequest: Encodable, Sendable {
    let setupID: String
    var undo: UInt64? = nil
}
struct Command: Encodable, Sendable {
    let action: String
    var clock: ClockRequest?
    var preference: Route?
    var ids: [UInt64]?
    var id: UInt64?
    var path: String?
    var operation, confirmation: String?
    var confirmed: Bool?
    init(_ action: String, preference: Route? = nil, ids: [UInt64]? = nil, id: UInt64? = nil, path: String? = nil, operation: String? = nil, confirmation: String? = nil) {
        self.action = action
        self.preference = preference
        self.ids = ids
        self.id = id
        self.path = path
        self.operation = operation
        self.confirmation = confirmation
        if operation != nil && confirmation != nil { confirmed = true }
    }
}
struct LocalBackup: Encodable, Sendable {
    let directory, filename: String
    let device, directoryInode, fileInode: UInt64
    let volumeID: String?

    var url: URL {
        URL(fileURLWithPath: directory, isDirectory: true).appendingPathComponent(filename, isDirectory: false)
    }

    enum CodingKeys: String, CodingKey {
        case directory, filename, device, directoryInode, fileInode
        case volumeID = "volumeId"
    }
}

struct TrashRecording: Encodable, Sendable {
    let action = "trashRecording"
    let setup: String
    let expected: Recording
    let digest: String
    let backup: LocalBackup
    let confirmed: Bool
}

struct ChooseOutput: Encodable, Sendable {
    let action = "micSelect"
    let id: String
}

enum Native {
    static func call(_ command: some Encodable & Sendable) async throws -> Snapshot {
        try await Task.detached(priority: .userInitiated) {
            try invoke(command)
        }.value
    }

    // Finder and other file coordinators wait for this read to complete. The
    // runtime still verifies the current path and disk independently.
    static func trashRecording(_ command: TrashRecording) async throws -> Snapshot {
        try await Task.detached(priority: .userInitiated) {
            let url = command.backup.url
            let coordinator = NSFileCoordinator(filePresenter: nil)
            var coordinationError: NSError?
            var result: Result<Snapshot, Error>?
            coordinator.coordinate(readingItemAt: url, options: .withoutChanges, error: &coordinationError) { coordinated in
                guard coordinated.standardizedFileURL.path == url.standardizedFileURL.path else { return }
                result = Result { try invoke(command) }
            }
            if let result { return try result.get() }
            throw NativeFailure(error: "录音副本或保存位置已变化，未向 E1 发出移除请求。",
                                requiresTrashRefresh: false)
        }.value
    }

    private static func invoke(_ command: some Encodable & Sendable) throws -> Snapshot {
        let data = try JSONEncoder().encode(command)
        let response = String(decoding: data, as: UTF8.self).withCString { e1_call($0) }
        guard let response else { throw NativeFailure(error: "设备服务未响应。") }
        defer { e1_free(response) }
        let bytes = Data(bytes: response, count: strlen(response))
        let decoder = JSONDecoder()
        if let failure = try? decoder.decode(NativeFailure.self, from: bytes) { throw failure }
        return try decoder.decode(Snapshot.self, from: bytes)
    }
}

// Protect time-sensitive delivery while audio is live, without keeping
// the display awake or granting the idle companion a permanent assertion.
@MainActor final class AudioActivity {
    private var token: NSObjectProtocol?
    func setActive(_ active: Bool) {
        if active && token == nil {
            token = ProcessInfo.processInfo.beginActivity(
                options: [.userInitiated, .latencyCritical],
                reason: "实时转发 E1 麦克风输入"
            )
        } else if !active, let token {
            ProcessInfo.processInfo.endActivity(token)
            self.token = nil
        }
    }
}
