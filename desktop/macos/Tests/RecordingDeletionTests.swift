import Foundation
import CryptoKit
import os

extension HostTests {
    static func checkRecordingDeletion() async throws {
        let suiteName = "e1-delete-tests-" + UUID().uuidString
        let defaults = UserDefaults(suiteName: suiteName)!
        let root = URL.temporaryDirectory.appendingPathComponent(suiteName, isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer {
            defaults.removePersistentDomain(forName: suiteName)
            try? FileManager.default.removeItem(at: root)
        }
        try await checkLocalDeletion(in: root, defaults: defaults)
        try await checkOfflineDeletion(in: root, defaults: defaults)
        try await checkDeletionFailures(in: root, defaults: defaults)
        try checkDeletionContextChanges(in: root, defaults: defaults)
        print("Mac-only Trash, recording preservation, and confirmation checks passed")
    }

    private static func checkLocalDeletion(in root: URL, defaults: UserDefaults) async throws {
        let test = try DeletionFixture(root: root, name: "local", defaults: defaults)
        let model = test.model
        let item = test.item
        test.allowLocalMove()
        let request = try requiredTrashRequest(for: test)
        precondition(model.state?.connection?.recordings?.trashSupported == true)
        precondition(Library.localTrashRequest(for: [item], in: model) == request)
        precondition(model.recordings == [item] && test.hasCopy && test.moves.count == 0)
        // Advertised firmware capabilities never change the Mac-only action.
        model.consume(test.snapshot(deviceSupportsTrash: false))
        precondition(Library.localTrashRequest(for: [item], in: model) == request)

        model.trashLocalCopy(confirming: request)
        precondition(model.localTrashRequest(for: item) == nil, "Only one Trash operation may run at a time")
        await model.deletionTask?.value
        precondition(test.moves.count == 1 && test.existsInTrash && !test.hasCopy)
        precondition(model.recordings == [item] && model.wasTrashed(item) && model.pending.isEmpty)
        precondition(Library.localTrashRequest(for: [item], in: model) == nil)

        let relaunched = Companion(defaults: defaults, index: test.index, watcher: DeletionInput())
        relaunched.consume(test.snapshot())
        precondition(relaunched.wasTrashed(item) && relaunched.pending.isEmpty)
        precondition(relaunched.saved[item.id] == nil && relaunched.localTrashRequest(for: item) == nil)
    }

    private static func checkOfflineDeletion(in root: URL, defaults: UserDefaults) async throws {
        let test = try DeletionFixture(root: root, name: "offline", defaults: defaults)
        test.model.consume(test.snapshot(list: []))
        test.model.consume(test.snapshot(online: false))
        precondition(test.model.libraryRecordings == [test.item] && test.model.saved[test.item.id] != nil)
        let request = try requiredTrashRequest(for: test)
        test.allowLocalMove()
        test.model.trashLocalCopy(confirming: request)
        await test.model.deletionTask?.value
        precondition(test.moves.count == 1 && test.existsInTrash && test.model.libraryRecordings.isEmpty)
    }

    private static func checkDeletionFailures(in root: URL, defaults: UserDefaults) async throws {
        let corrupt = try DeletionFixture(root: root, name: "bad-hash", defaults: defaults)
        let request = try requiredTrashRequest(for: corrupt)
        let handle = try FileHandle(forWritingTo: corrupt.file)
        try handle.write(contentsOf: Data("other".utf8))
        try handle.close()
        precondition(corrupt.model.localTrashRequest(for: corrupt.item) == request)
        corrupt.model.trashLocalCopy(confirming: request)
        await corrupt.model.deletionTask?.value
        precondition(corrupt.model.message != nil && corrupt.moves.count == 0 && corrupt.hasCopy)
        precondition(corrupt.model.recordings == [corrupt.item] && !corrupt.model.wasTrashed(corrupt.item))

        let noTrash = try DeletionFixture(root: root, name: "volume-trash-unavailable", defaults: defaults)
        let moves = noTrash.moves
        noTrash.model.trashLocal = { _ in
            moves.record()
            throw CocoaError(.fileWriteNoPermission)
        }
        noTrash.model.trashLocalCopy(confirming: try requiredTrashRequest(for: noTrash))
        await noTrash.model.deletionTask?.value
        precondition(moves.count == 1 && noTrash.hasCopy && !noTrash.existsInTrash)
        precondition(noTrash.model.message != nil && noTrash.model.result == nil)
        let saved = try SyncBook.load(from: noTrash.index)
        precondition(!saved.wasTrashed(noTrash.item, at: noTrash.location))
        precondition(noTrash.model.localTrashRequest(for: noTrash.item) != nil)
    }

    private static func checkDeletionContextChanges(in root: URL, defaults: UserDefaults) throws {
        let replaced = try DeletionFixture(root: root, name: "changed-before-confirmation", defaults: defaults)
        let request = try requiredTrashRequest(for: replaced)
        let previous = replaced.file.deletingLastPathComponent().appendingPathComponent("previous.mp3")
        try FileManager.default.moveItem(at: replaced.file, to: previous)
        try Data("hello".utf8).write(to: replaced.file)
        replaced.model.trashLocalCopy(confirming: request)
        precondition(replaced.model.deletionTask == nil && replaced.model.message != nil)
        precondition(replaced.moves.count == 0 && replaced.hasCopy)
        try FileManager.default.removeItem(at: replaced.file)
        precondition(replaced.model.localTrashRequest(for: replaced.item) == nil)

        let switched = try DeletionFixture(root: root, name: "changed-directory", defaults: defaults)
        let oldConfirmation = try requiredTrashRequest(for: switched)
        let otherDirectory = root.appendingPathComponent("different-archive", isDirectory: true)
        try FileManager.default.createDirectory(at: otherDirectory, withIntermediateDirectories: false)
        switched.model.consume(switched.snapshot(directory: otherDirectory.path))
        switched.model.trashLocalCopy(confirming: oldConfirmation)
        precondition(switched.model.deletionTask == nil && switched.model.message != nil)
        precondition(switched.moves.count == 0 && switched.hasCopy)
        precondition(switched.model.location?.directory == otherDirectory.path && switched.model.recordings == [switched.item])
    }

    private static func requiredTrashRequest(for test: DeletionFixture) throws -> LocalTrashRequest {
        guard let request = test.model.localTrashRequest(for: test.item) else {
            throw CocoaError(.fileNoSuchFile)
        }
        return request
    }
}

@MainActor private final class DeletionInput: InputSensor {
    func start(output: String, changed: @escaping (Bool?) -> Void) { changed(false) }
    func stop() {}
}

private final class LocalTrashMoves: Sendable {
    private let value = OSAllocatedUnfairLock(initialState: 0)
    var count: Int { value.withLock { $0 } }
    func record() { value.withLock { $0 += 1 } }
}

@MainActor private struct DeletionFixture {
    let model: Companion
    let item = Recording(id: 117, filename: "sample.mp3", created: "2026:10:27 14:00", durationSeconds: 5,
                         sizeBytes: 5, completed: true, local: true, selectable: true)
    let file, trash, index: URL
    let moves = LocalTrashMoves()
    let location: Destination

    init(root: URL, name: String, defaults: UserDefaults) throws {
        let directory = root.appendingPathComponent(name, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        location = Destination(pair: "paired-test-unit", directory: directory.path)
        index = directory.appendingPathComponent("index.json")
        file = directory.appendingPathComponent(item.filename)
        trash = directory.appendingPathComponent("simulated-trash")
        let sound = Data("hello".utf8)
        try sound.write(to: file)
        let digest = SHA256.hash(data: sound).map { String(format: "%02x", $0) }.joined()
        let copy = FinishedFile(id: item.id, path: file.path, sha256: digest, imported: false)
        var book = SyncBook()
        _ = book.accept([copy], preview: false, source: [item], at: location)
        try book.save(to: index)
        model = Companion(defaults: defaults, index: index, watcher: DeletionInput())
        model.trashLocal = { _ in preconditionFailure("Unplanned local deletion in deletion test") }
        model.consume(snapshot())
        precondition(model.saved[item.id] != nil)
    }

    var hasCopy: Bool { FileManager.default.fileExists(atPath: file.path) }
    var existsInTrash: Bool { FileManager.default.fileExists(atPath: trash.path) }

    func allowLocalMove() {
        let observed = moves
        let destination = trash
        model.trashLocal = { request in
            observed.record()
            try request.moveToTrash { try FileManager.default.moveItem(at: $0, to: destination) }
        }
    }

    func snapshot(list: [Recording]? = nil, online: Bool = true, deviceSupportsTrash: Bool = true,
                  directory: String? = nil) -> Snapshot {
        Snapshot(
            pairing: Pairing(state: "ready", message: "", setupID: location.pair),
            connection: online
                ? Connection(state: "connected", message: "",
                             recordings: Listing(items: list ?? [item], battery: nil, trashSupported: deviceSupportsTrash))
                : Connection(state: "unavailable", message: "Fixture offline", recordings: nil),
            preference: .wifi, bluetoothReady: false, busy: false, link: .wifi, fileLink: .wifi, micLink: nil,
            archive: Archive(runId: 0, active: false, preview: false, canRetry: false,
                             completedCount: 0, totalCount: 0, attempt: 0,
                             directory: directory ?? location.directory, message: "", currentFilename: "", state: "idle",
                             copied: 0, total: 0, files: []),
            microphone: Microphone(owner: nil, phase: "idle", message: "", remoteStop: "", active: false, error: false,
                                   selectedOutputAvailable: false, prepared: false, preparedMs: nil, prepareRetryMs: nil,
                                   audio: nil, outputs: [], selectedOutputId: nil),
            keys: Keys(settings: KeySettings(bindings: [:], trigger: 63, tapTrigger: nil, shortcuts: [:]),
                       active: false, accessibilityGranted: false, listening: false,
                       blockedByCapture: false, lastKey: nil, message: ""),
            usb: USB(plan: DevicePlan(directoryPattern: "", hook: "", recovery: "",
                                      helperSha256: "", managedFiles: []),
                     mode: "unverified", state: "idle", phase: "idle", servicePhase: "unknown",
                     message: "", adbStatus: .unchecked, adbMessage: "", active: false, recoveryRequired: false,
                     recoveryOnly: false, transactionStarted: false, confirmationId: nil, allowedActions: [])
        )
    }
}
