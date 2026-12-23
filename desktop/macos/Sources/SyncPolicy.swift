import Foundation
import CryptoKit

// A different E1 or destination must never inherit an unattended transfer.
struct Destination: Codable, Hashable, Sendable {
    let pair, directory: String
    var folder: URL { URL(fileURLWithPath: directory, isDirectory: true) }
    fileprivate var volumeID: String? { try? folder.resourceValues(forKeys: [.volumeUUIDStringKey]).volumeUUIDString }

    fileprivate func mountedFolder() -> stat? {
        var info = stat()
        let path = folder.standardizedFileURL.path
        guard path == directory, lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR else { return nil }
        if path == "/Volumes" || path.hasPrefix("/Volumes/") {
            // A directory left beneath /Volumes is not the recording drive.
            var root = stat()
            guard stat("/Volumes", &root) == 0, info.st_dev != root.st_dev else { return nil }
        }
        return info
    }

    fileprivate func file(named name: String) -> URL? {
        guard !name.isEmpty, name != ".", name != "..", !name.contains("/"), !name.utf8.contains(0) else { return nil }
        return folder.appendingPathComponent(name, isDirectory: false)
    }

    func contains(_ url: URL, size: UInt64? = nil) -> Bool {
        guard url.deletingLastPathComponent().standardizedFileURL.path == folder.standardizedFileURL.path,
              let attrs = try? FileManager.default.attributesOfItem(atPath: url.path),
              attrs[.type] as? FileAttributeType == .typeRegular else { return false }
        return size == nil || (attrs[.size] as? NSNumber)?.uint64Value == size
    }
}

// Opt-in copies only. Pin both folders, stream into a private temporary file and
// publish the complete, verified file without replacing an existing destination.
struct RecordingDrop: Codable, Equatable, Sendable {
    private struct Folder: Codable, Equatable, Sendable {
        let location: Destination
        let inode: ino_t
        let volume: String

        init(_ location: Destination) throws {
            guard let info = location.mountedFolder(), let volume = location.volumeID,
                  try location.folder.resourceValues(forKeys: [.volumeIsLocalKey]).volumeIsLocal == true
            else { throw Failure.folder }
            self.location = location
            self.inode = info.st_ino
            self.volume = volume
        }

        func descriptor() throws -> Int32 {
            let fd = open(location.directory, O_RDONLY | O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC)
            guard fd >= 0 else { throw Failure.folder }
            var actual = stat()
            guard fstat(fd, &actual) == 0, actual.st_ino == inode, location.volumeID == volume,
                  let current = location.mountedFolder(), current.st_dev == actual.st_dev,
                  current.st_ino == inode else {
                close(fd)
                throw Failure.folder
            }
            return fd
        }
    }

    enum Failure: LocalizedError {
        case folder, source, conflict, copy
        var errorDescription: String? {
            switch self {
            case .folder: "请选择与同步目录不同的本机文件夹，并确认两个目录仍在原位置。"
            case .source: "同步副本已变化，未投递。"
            case .conflict: "目标已有不同内容的同名文件，未覆盖。"
            case .copy: "写入投递目录失败，请检查权限和剩余空间。"
            }
        }
    }

    private let input, output: Folder
    var source: Destination { input.location }
    var directory: String { output.location.directory }

    init(source: Destination, folder: URL) throws {
        input = try Folder(source)
        output = try Folder(Destination(pair: source.pair, directory: folder.standardizedFileURL.path))
        guard input.volume != output.volume || input.inode != output.inode else { throw Failure.folder }
    }

    struct Incomplete: LocalizedError {
        let pending: [FinishedFile]
        let reason: String
        var errorDescription: String? { reason }
    }

    func deliver(_ files: [FinishedFile], from location: Destination) throws -> Int {
        guard location == source else { throw Failure.folder }
        let from = try input.descriptor()
        defer { close(from) }
        let to = try output.descriptor()
        defer { close(to) }
        var count = 0
        var seen = Set<String>()
        var pending: [FinishedFile] = []
        var reason = ""
        for file in files where file.imported && seen.insert(file.path).inserted {
            try Task.checkCancellation()
            do {
                if try copy(file, from: from, to: to) { count += 1 }
            } catch {
                pending.append(file)
                if reason.isEmpty { reason = error.localizedDescription }
            }
        }
        if !pending.isEmpty { throw Incomplete(pending: pending, reason: reason) }
        return count
    }

    private func copy(_ file: FinishedFile, from: Int32, to: Int32) throws -> Bool {
        let name = file.url.lastPathComponent
        guard source.file(named: name)?.path == file.path else { throw Failure.source }
        let temp = ".e1-drop-\(UUID().uuidString).tmp"
        let fd = openat(to, temp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Failure.copy }
        defer { unlinkat(to, temp, 0) }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try stream(from: from, name: name, expected: file.sha256, to: handle)
        try handle.synchronize()
        try handle.close()
        try Task.checkCancellation()
        close(try output.descriptor())
        if renameatx_np(to, temp, to, name, UInt32(RENAME_EXCL)) == 0 { return true }
        guard errno == EEXIST else { throw Failure.copy }
        do { try stream(from: to, name: name, expected: file.sha256, to: nil) }
        catch { throw Failure.conflict }
        return false
    }

    private func stream(from dir: Int32, name: String, expected: String, to output: FileHandle?) throws {
        let fd = openat(dir, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw Failure.source }
        let input = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? input.close() }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_size > 0 else { throw Failure.source }
        var hash = SHA256()
        var remaining = info.st_size
        while remaining > 0 {
            try Task.checkCancellation()
            guard let data = try input.read(upToCount: Int(min(remaining, 256 * 1024))), !data.isEmpty else {
                throw Failure.source
            }
            hash.update(data: data)
            try output?.write(contentsOf: data)
            remaining -= Int64(data.count)
        }
        guard (try input.read(upToCount: 1))?.isEmpty != false,
              hash.finalize().map({ String(format: "%02x", $0) }).joined() == expected
        else { throw Failure.source }
    }
}

struct LocalTrashRequest: Sendable, Equatable {
    let location: Destination
    let item: Recording
    let file: FinishedFile
    private let device: dev_t
    private let directoryInode: ino_t
    private let fileInode: ino_t
    private let volumeID: String?

    fileprivate init?(location: Destination, item: Recording, file: FinishedFile) {
        guard let directory = location.mountedFolder(),
              file.path == location.file(named: file.url.lastPathComponent)?.path,
              file.sha256.utf8.count == 64, file.sha256.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { return nil }
        var stat = stat()
        guard lstat(file.path, &stat) == 0,
              stat.st_mode & S_IFMT == S_IFREG, stat.st_dev == directory.st_dev,
              UInt64(exactly: stat.st_size) == item.sizeBytes else { return nil }
        self.location = location
        self.item = item
        self.file = file
        device = directory.st_dev
        directoryInode = directory.st_ino
        fileInode = stat.st_ino
        volumeID = location.volumeID
    }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.location == rhs.location && lhs.item == rhs.item &&
        lhs.file.path == rhs.file.path && lhs.file.sha256 == rhs.file.sha256 &&
        lhs.device == rhs.device && lhs.directoryInode == rhs.directoryInode && lhs.fileInode == rhs.fileInode &&
        lhs.volumeID == rhs.volumeID
    }

    var backup: LocalBackup {
        LocalBackup(directory: location.directory, filename: file.url.lastPathComponent,
                    device: UInt64(bitPattern: Int64(device)), directoryInode: directoryInode,
                    fileInode: fileInode, volumeID: volumeID)
    }

    fileprivate func matches(_ candidate: URL) -> Bool {
        var info = stat()
        return lstat(candidate.path, &info) == 0 && info.st_dev == device && info.st_ino == fileInode
    }

    private func checkPath() throws {
        guard let folder = location.mountedFolder(), folder.st_dev == device, folder.st_ino == directoryInode,
              volumeID == nil || volumeID == location.volumeID, matches(file.url) else { throw Failure.changed }
    }

    func verify() throws {
        try checkPath()
        let descriptor = open(file.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
        guard descriptor >= 0 else { throw Failure.changed }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { try? handle.close() }
        var before = stat()
        guard fstat(descriptor, &before) == 0, before.st_dev == device, before.st_ino == fileInode,
              before.st_mode & S_IFMT == S_IFREG, UInt64(exactly: before.st_size) == item.sizeBytes else {
            throw Failure.changed
        }
        var hash = SHA256()
        var remaining = item.sizeBytes
        while remaining > 0 {
            try Task.checkCancellation()
            guard let data = try handle.read(upToCount: Int(min(remaining, 256 * 1024))), !data.isEmpty else {
                throw Failure.changed
            }
            hash.update(data: data)
            remaining -= UInt64(data.count)
        }
        var after = stat()
        guard fstat(descriptor, &after) == 0, before.st_size == after.st_size,
              before.st_mtimespec.tv_sec == after.st_mtimespec.tv_sec,
              before.st_mtimespec.tv_nsec == after.st_mtimespec.tv_nsec,
              before.st_ctimespec.tv_sec == after.st_ctimespec.tv_sec,
              before.st_ctimespec.tv_nsec == after.st_ctimespec.tv_nsec,
              hash.finalize().map({ String(format: "%02x", $0) }).joined() == file.sha256
        else { throw Failure.changed }
        try checkPath()
    }

    func moveToTrash() throws {
        // Coordinate with Finder and other document presenters while
        // rechecking the original, then move it using the system Trash API.
        let coordinator = NSFileCoordinator(filePresenter: nil)
        var coordinationError: NSError?
        var result: Result<Void, Error>?
        coordinator.coordinate(writingItemAt: file.url, options: .forDeleting, error: &coordinationError) { url in
            result = Result {
                guard url.standardizedFileURL.path == file.url.standardizedFileURL.path else { throw Failure.changed }
                try moveToTrash(using: { try FileManager.default.trashItem(at: $0, resultingItemURL: nil) })
            }
        }
        if let coordinationError { throw coordinationError }
        guard let result else { throw Failure.changed }
        try result.get()
    }

    func moveToTrash(using move: (URL) throws -> Void) throws {
        try verify()
        try Task.checkCancellation()
        try move(file.url)
    }

    private enum Failure: LocalizedError {
        case changed
        var errorDescription: String? { "录音副本或保存位置有变动，无法通过校验。请重新检查文件。" }
    }
}

struct SyncBook: Codable, Sendable {
    static let pendingLimit = 1000
    private struct Copy: Codable {
        let filename, digest: String
        var recording: Recording?
        var volumeID: String?

        func item(for stamp: String) -> Recording? {
            if let recording, recording.stamp == stamp { return recording }
            // Previous indexes stored the ID, time, duration and size in the
            // key. Restore the row from the key if E1 no longer lists it.
            let fields = stamp.split(separator: "|", omittingEmptySubsequences: false)
            guard fields.count == 4, let id = UInt64(fields[0]), let duration = UInt64(fields[2]),
                  let size = UInt64(fields[3]), size > 0 else { return nil }
            return Recording(id: id, filename: filename, created: String(fields[1]),
                             durationSeconds: duration, sizeBytes: size, completed: true, local: true, selectable: true)
        }
    }
    private var copies: [Destination: [String: Copy]] = [:]
    var recordingDrop: RecordingDrop?
    var clockSetupID: String?
    private(set) var automatic: Destination?
    private var seen: Set<String> = []
    private var trashed: [Destination: Set<String>]?

    mutating func enable(_ items: [Recording], at destination: Destination) {
        automatic = destination
        seen = Set(items.filter(\.available).map(\.stamp))
    }

    mutating func skipCancelled(_ versions: Set<String>, at location: Destination) {
        guard automatic == location else { return }
        seen.formUnion(versions)
    }

    // With no selection, "sync" is limited to the currently visible rows.
    // Explicit selection can re-verify an existing local copy.
    static func transferIDs(rows: [Recording], selected: Set<UInt64>, pending: Set<UInt64>) -> [UInt64] {
        rows.compactMap { row in
            guard row.available, selected.isEmpty ? pending.contains(row.id) : selected.contains(row.id) else { return nil }
            return row.id
        }
    }

    mutating func disable() {
        automatic = nil
        seen.removeAll()
    }

    func local(_ item: Recording, at location: Destination) -> URL? {
        guard let copy = copies[location]?[item.stamp], let url = location.file(named: copy.filename),
              copy.volumeID == nil || copy.volumeID == location.volumeID,
              location.contains(url, size: item.sizeBytes) else { return nil }
        return url
    }

    func saved(_ item: Recording, at location: Destination) -> FinishedFile? {
        guard let copy = copies[location]?[item.stamp], let url = local(item, at: location) else { return nil }
        return FinishedFile(id: item.id, path: url.path, sha256: copy.digest, imported: false)
    }

    func pending(_ items: [Recording], at location: Destination, automatic background: Bool) -> [UInt64] {
        guard !background || automatic == location else { return [] }
        return items.compactMap { r in
            guard r.available, !background || (!seen.contains(r.stamp) && !wasTrashed(r, at: location)),
                  local(r, at: location) == nil else { return nil }
            return r.id
        }
    }

    func archived(at location: Destination) -> [Recording] {
        guard location.mountedFolder() != nil, let entries = copies[location] else { return [] }
        let currentVolume = location.volumeID
        return entries.compactMap { stamp, copy in
            guard copy.volumeID == nil || copy.volumeID == currentVolume,
                  let item = copy.item(for: stamp), local(item, at: location) != nil else { return nil }
            return item
        }.sorted { lhs, rhs in
            lhs.id == rhs.id ? lhs.stamp > rhs.stamp : lhs.id > rhs.id
        }
    }

    @discardableResult
    mutating func rememberArchived(_ items: [Recording], at location: Destination) -> Bool {
        guard location.mountedFolder() != nil, var entries = copies[location] else { return false }
        let volume = location.volumeID
        var changed = false
        for item in items where item.available {
            guard var copy = entries[item.stamp], local(item, at: location) != nil,
                  copy.volumeID == nil || copy.volumeID == volume else { continue }
            if copy.recording != item || copy.volumeID != volume {
                copy.recording = item
                copy.volumeID = volume
                entries[item.stamp] = copy
                changed = true
            }
        }
        if changed { copies[location] = entries }
        return changed
    }

    func trashRequest(_ item: Recording, at location: Destination, requireExclusive: Bool = true) -> LocalTrashRequest? {
        guard let copy = copies[location]?[item.stamp],
              copy.volumeID == nil || copy.volumeID == location.volumeID,
              let file = saved(item, at: location),
              let request = LocalTrashRequest(location: location, item: item, file: file) else { return nil }
        if !requireExclusive { return request }
        // Byte-identical imports can refer to the same file. Removing one
        // row must never remove the backup of another recording.
        for (scope, entries) in copies {
            for (stamp, entry) in entries where scope != location || stamp != item.stamp {
                if let candidate = scope.file(named: entry.filename), request.matches(candidate) { return nil }
            }
        }
        return request
    }

    func wasTrashed(_ item: Recording, at location: Destination) -> Bool {
        trashed?[location]?.contains(item.stamp) == true
    }

    mutating func rememberTrashed(_ request: LocalTrashRequest) {
        var entries = trashed ?? [:]
        entries[request.location, default: []].insert(request.item.stamp)
        trashed = entries
    }

    // The Rust transfer validates both newly imported and pre-existing files.
    // Never forward a preview, a pre-existing copy or a partially written file.
    mutating func accept(_ files: [FinishedFile], preview: Bool, source: [Recording], at location: Destination) -> [URL] {
        guard !preview, location.mountedFolder() != nil else { return [] }
        var result: [URL] = []
        var paths = Set<String>()
        let recordings = Dictionary(source.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let volumeID = location.volumeID
        for file in files {
            guard let item = recordings[file.id], item.available, file.sha256.count == 64,
                  location.contains(file.url, size: item.sizeBytes) else { continue }
            copies[location, default: [:]][item.stamp] = Copy(filename: file.url.lastPathComponent, digest: file.sha256,
                                                             recording: item, volumeID: volumeID)
            trashed?[location]?.remove(item.stamp)
            if automatic == location { seen.insert(item.stamp) }
            if file.imported && paths.insert(file.path).inserted { result.append(file.url) }
        }
        return result
    }

    // Recheck before handing a path to another application. Use bounded memory
    // even for multi-hour recordings and reject links in the final component.
    static func verified(_ files: [FinishedFile], at location: Destination) -> [URL] {
        files.compactMap { file in
            guard location.contains(file.url) else { return nil }
            let fd = open(file.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)
            guard fd >= 0 else { return nil }
            let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
            defer { try? handle.close() }
            do {
                var sha = SHA256()
                while let data = try handle.read(upToCount: 256 * 1024), !data.isEmpty {
                    sha.update(data: data)
                }
                let digest = sha.finalize().map { String(format: "%02x", $0) }.joined()
                return digest == file.sha256 ? file.url : nil
            } catch { return nil }
        }
    }

    static var defaultPath: URL {
        URL.applicationSupportDirectory.appending(path: "SogouE1/companion-index.json")
    }

    static func load(from path: URL = defaultPath) throws -> Self {
        if !FileManager.default.fileExists(atPath: path.path) { return Self() }
        return try JSONDecoder().decode(Self.self, from: Data(contentsOf: path))
    }

    func save(to path: URL = defaultPath) throws {
        let folder = path.deletingLastPathComponent()
        let temp = folder.appendingPathComponent(".index-" + UUID().uuidString)
        let manager = FileManager.default
        try manager.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let bytes = try JSONEncoder().encode(self)
        guard manager.createFile(atPath: temp.path, contents: bytes, attributes: [.posixPermissions: 0o600]) else {
            throw CocoaError(.fileWriteUnknown)
        }
        guard rename(temp.path, path.path) == 0 else {
            try? manager.removeItem(at: temp)
            throw CocoaError(.fileWriteUnknown)
        }
    }
}
