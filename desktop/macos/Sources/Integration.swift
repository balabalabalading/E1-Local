import AppKit
import AVFAudio
import Observation
#if E1_DELIVERY_TESTS
import UniformTypeIdentifiers

enum DeliveryKind: String, Codable, CaseIterable {
    case none, application, shortcut
    var title: String {
        switch self {
        case .none: "仅保存"
        case .application: "用应用打开"
        case .shortcut: "运行快捷指令"
        }
    }
}

struct Delivery: Codable, Equatable, Sendable {
    var kind: DeliveryKind = .none
    var application = ""
    var shortcut = ""

    var displayName: String {
        switch kind {
        case .none: "仅保存"
        case .application: application.isEmpty ? "选择应用" : URL(fileURLWithPath: application).deletingPathExtension().lastPathComponent
        case .shortcut: shortcut.isEmpty ? "填写名称" : shortcut
        }
    }

    var arguments: [String]? {
        let name = shortcut.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, !name.hasPrefix("-"), !name.contains("\0") else { return nil }
        return ["run", name, "--input-path"]
    }

    var valid: Bool {
        switch kind {
        case .none: true
        case .application: application.hasPrefix("/") && application.hasSuffix(".app")
        case .shortcut: arguments != nil
        }
    }

    @MainActor
    static func selectApp() -> String? {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.applicationBundle]
        panel.allowsMultipleSelection = false
        panel.directoryURL = URL(fileURLWithPath: "/Applications")
        panel.message = "选择接收本地录音文件的应用"
        panel.prompt = "选择"
        guard panel.runModal() == .OK else { return nil }
        return panel.url?.path
    }

    @MainActor
    func send(_ files: [FinishedFile], at location: Destination) async throws {
        guard !files.isEmpty, kind != .none else { return }
        guard valid else { throw NativeFailure(error: "请先设置接收录音的应用或快捷指令。") }
        let urls = await Task.detached(priority: .utility) { SyncBook.verified(files, at: location) }.value
        guard urls.count == files.count else {
            throw NativeFailure(error: "本地录音缺失或内容有变动，未传给其他应用。请重新同步。")
        }
        switch kind {
        case .none: break
        case .application:
            let app = URL(fileURLWithPath: application)
            guard Bundle(url: app)?.executableURL != nil else {
                throw NativeFailure(error: "找不到已选择的应用，请重新选择。")
            }
            _ = try await NSWorkspace.shared.open(urls, withApplicationAt: app, configuration: .init())
        case .shortcut:
            guard let arguments else { return }
            try await Task.detached(priority: .utility) {
                let run = Process()
                run.executableURL = URL(fileURLWithPath: "/usr/bin/shortcuts")
                run.arguments = arguments + urls.map(\.path)
                run.standardInput = FileHandle.nullDevice
                run.standardOutput = FileHandle.nullDevice
                run.standardError = FileHandle.nullDevice
                try run.run()
                run.waitUntilExit()
                guard run.terminationStatus == 0 else {
                    throw NativeFailure(error: "快捷指令未完成，请检查名称和文件输入权限。录音已保存在本地。")
                }
            }.value
        }
    }
}

#endif

@MainActor @Observable
final class Audition {
    private var player: AVAudioPlayer?
    private var timer: Task<Void, Never>?
    private(set) var title: String?
    private(set) var playing = false
    private(set) var seconds = 0.0
    private(set) var duration = 0.0

    func start(_ file: FinishedFile, in folder: Destination) async throws {
        close()
        let valid = await Task.detached(priority: .userInitiated) {
            SyncBook.verified([file], at: folder).first
        }.value
        guard !Task.isCancelled else { return }
        guard let valid else { throw NativeFailure(error: "试听文件已变动，请重新下载。") }
        let audio = try AVAudioPlayer(contentsOf: valid)
        guard audio.prepareToPlay(), audio.play() else { throw NativeFailure(error: "无法播放录音，请检查声音输出。") }
        player = audio
        title = valid.deletingPathExtension().lastPathComponent
        duration = audio.duration
        observe()
    }

    private func observe() {
        playing = true
        timer?.cancel()
        timer = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(180))
                guard !Task.isCancelled, let self, let audio = self.player else { break }
                self.seconds = audio.currentTime
                if !audio.isPlaying {
                    self.playing = false
                    break
                }
            }
        }
    }

    func jump(_ value: TimeInterval) {
        player?.currentTime = value
        seconds = value
    }

    func toggle() {
        guard let player else { return }
        if player.isPlaying {
            player.pause()
            timer?.cancel()
            playing = false
        } else if player.play() { observe() }
    }

    func close() {
        timer?.cancel()
        player?.stop()
        player = nil
        title = nil
        playing = false
        seconds = 0
        duration = 0
    }
}
