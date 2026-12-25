import Foundation
import CryptoKit

@main enum PolicyTests {
    static func main() throws {
        func item(_ id: UInt64, _ bytes: UInt64 = 5, done: Bool = true) -> Recording {
            .init(id: id, filename: "音频 \(id).mp3", created: "2026:10:27 14:00",
                  durationSeconds: 62, sizeBytes: bytes, completed: done, local: true, selectable: true)
        }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let path = root.appendingPathComponent("index")
        let scope = Destination(pair: "pair A", directory: root.path)
        let b = Destination(pair: "pair B", directory: root.path)
        let folder = Destination(pair: "pair A", directory: root.appendingPathComponent("new").path)
        var book = try SyncBook.load(from: path)
        let initial = [item(1), item(2, done: false), item(3, 0)]
        let later = [item(1), item(2), item(3, 0), item(4)]
        precondition(book.pending(later, at: scope, automatic: true).isEmpty)
        book.enable(initial, at: scope)
        precondition(book.pending(initial, at: scope, automatic: true).isEmpty)
        precondition(book.pending(later, at: scope, automatic: true) == [2, 4])
        precondition(book.pending(later, at: scope, automatic: false) == [1, 2, 4])
        precondition(book.pending(later, at: b, automatic: true).isEmpty)
        precondition(book.pending(later, at: folder, automatic: true).isEmpty)
        let good = root.appendingPathComponent("录音 2.mp3")
        let bytes = Data("hello".utf8)
        try bytes.write(to: good)
        let hash = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        func file(_ id: UInt64, _ new: Bool = true, _ url: URL? = nil) -> FinishedFile {
            FinishedFile(id: id, path: (url ?? good).path, sha256: hash, imported: new)
        }
        precondition(book.accept([file(2)], preview: true, source: later, at: scope).isEmpty)
        precondition(book.local(item(2), at: scope) == nil)
        precondition(book.accept([file(2), file(2)], preview: false, source: later, at: scope) == [file(2).url])
        precondition(book.accept([file(1, false)], preview: false, source: later, at: scope).isEmpty)
        precondition(book.local(item(1), at: scope) == good)
        precondition(book.local(item(1), at: b) == nil)
        precondition(book.local(item(1, 50), at: scope) == nil)
        precondition(book.pending(later, at: scope, automatic: true) == [4])
        try book.save(to: path)
        let mode = try FileManager.default.attributesOfItem(atPath: path.path)[.posixPermissions] as? NSNumber
        precondition(mode?.intValue == 0o600)
        book = try SyncBook.load(from: path)
        precondition(book.pending(later, at: scope, automatic: true) == [4])
        precondition(book.pending(later, at: folder, automatic: false) == [1, 2, 4])
        precondition(SyncBook.verified([file(2)], at: scope) == [good])
        let output = root.appendingPathComponent("output", isDirectory: true)
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: false)
        let drop = try RecordingDrop(source: scope, folder: output)
        let copied = output.appendingPathComponent(good.lastPathComponent)
        let first = try drop.deliver([file(2), file(2)], from: scope)
        precondition(first == 1)
        let content = try Data(contentsOf: copied)
        precondition(content == bytes)
        let repeated = try drop.deliver([file(2)], from: scope)
        precondition(repeated == 0)
        precondition((try? drop.deliver([file(2)], from: b)) == nil)
        precondition((try? RecordingDrop(source: scope, folder: root)) == nil)
        try Data("other".utf8).write(to: copied)
        precondition((try? drop.deliver([file(2)], from: scope)) == nil)
        let original = try Data(contentsOf: copied)
        precondition(original == Data("other".utf8))
        let second = root.appendingPathComponent("second.mp3")
        let secondTarget = output.appendingPathComponent("second.mp3")
        try bytes.write(to: second)
        do {
            _ = try drop.deliver([file(2), file(4, true, second)], from: scope)
            preconditionFailure("Expected partial delivery")
        } catch let error as RecordingDrop.Incomplete {
            precondition(error.pending.map(\.id) == [2])
        }
        precondition(FileManager.default.fileExists(atPath: secondTarget.path),
                     "A conflicting file must not block a later recording")
        try FileManager.default.removeItem(at: secondTarget)
        try FileManager.default.removeItem(at: copied)
        let existing = try drop.deliver([file(2, false)], from: scope)
        precondition(existing == 0 && !FileManager.default.fileExists(atPath: copied.path))
        try Data("world".utf8).write(to: good)
        precondition((try? drop.deliver([file(2)], from: scope)) == nil)
        let left = try FileManager.default.contentsOfDirectory(atPath: output.path)
        precondition(left.isEmpty)
        try FileManager.default.moveItem(at: output, to: root.appendingPathComponent("old-output"))
        try FileManager.default.createDirectory(at: output, withIntermediateDirectories: false)
        try bytes.write(to: good)
        precondition((try? drop.deliver([file(2)], from: scope)) == nil)
        try Data("world".utf8).write(to: good)
        precondition(SyncBook.verified([file(2)], at: scope).isEmpty)
        try FileManager.default.removeItem(at: good)
        precondition(book.local(item(2), at: scope) == nil)
        precondition(book.pending(later, at: scope, automatic: true) == [4])
        precondition(book.pending(later, at: scope, automatic: false) == [1,2,4])
        // A cancelled background transfer stays available manually. Other
        // new recordings continue to sync without re-enabling the preference.
        book.skipCancelled([item(4).stamp], at: folder)
        precondition(book.pending(later, at: scope, automatic: true) == [4])
        book.skipCancelled([item(4).stamp], at: scope)
        precondition(book.automatic == scope)
        precondition(book.pending(later + [item(5)], at: scope, automatic: true) == [5])
        precondition(book.pending(later, at: scope, automatic: false) == [1,2,4])
        precondition(SyncBook.transferIDs(rows: [item(4)], selected: [], pending: [2,4]) == [4])
        precondition(SyncBook.transferIDs(rows: later, selected: [], pending: [2,4]) == [2,4])
        precondition(SyncBook.transferIDs(rows: later, selected: [1,3], pending: [2,4]) == [1])
        precondition(SyncBook.transferIDs(rows: [item(3,0)], selected: [], pending: [3]) == [])
        precondition(item(3,0).fileSize == "—")
        book.disable()
        precondition(book.pending(later, at: scope, automatic: true).isEmpty)
        let outside = root.appendingPathComponent("outside")
        try bytes.write(to: outside)
        try FileManager.default.createSymbolicLink(at: good, withDestinationURL: outside)
        precondition(SyncBook.verified([file(2)], at: scope).isEmpty)
        precondition(book.local(item(2), at: scope) == nil)
        precondition(book.accept([file(2)], preview: false, source: later, at: folder).isEmpty)
        precondition(SyncBook.pendingLimit == 1000)
        precondition(item(1).duration == "01:02")
        precondition(item(1).date == "2026-10-27 14:00")
        try deletionTests(in: root)
        print("Sync policy, preview isolation, integrity, scope and persistence passed")
    }

    private static func deletionTests(in root: URL) throws {
        let directory = root.appendingPathComponent("archive", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        let scope = Destination(pair: "recorder", directory: directory.path)
        let other = Destination(pair: "other recorder", directory: directory.path)
        let item = Recording(id: 12, filename: "会谈.mp3", created: "2026:10:27 14:10",
                             durationSeconds: 39, sizeBytes: 5, completed: true, local: true, selectable: true)
        let sibling = Recording(id: 13, filename: "会谈.mp3", created: "2026:10:27 14:12",
                                durationSeconds: 39, sizeBytes: 5, completed: true, local: true, selectable: true)
        let body = Data("hello".utf8)
        let digest = SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined()
        let url = directory.appendingPathComponent("会谈的本地副本.mp3")
        try body.write(to: url)
        func copy(_ item: Recording) -> FinishedFile {
            FinishedFile(id: item.id, path: url.path, sha256: digest, imported: false)
        }
        let old = """
        {"copies":[{"pair":"recorder","directory":"\(directory.path)"},{"\(item.stamp)":{"filename":"\(url.lastPathComponent)","digest":"\(digest)"}}],"seen":[]}
        """
        var book = try JSONDecoder().decode(SyncBook.self, from: Data(old.utf8))
        precondition(book.archived(at: scope).map(\.id) == [item.id])
        precondition(book.archived(at: other).isEmpty)
        precondition(book.rememberArchived([item], at: scope))
        precondition(!book.rememberArchived([item], at: scope))
        precondition(book.archived(at: scope) == [item])
        precondition(book.trashRequest(item, at: other) == nil)
        let plan = book.trashRequest(item, at: scope)!
        try plan.verify()

        // A stale plan cannot move either a modified file or the replacement
        // copy at the same path, even when the replacement's digest matches.
        try Data("world".utf8).write(to: url)
        do { try plan.verify(); preconditionFailure("corrupt copy passed") } catch {}
        try body.write(to: url)
        let rebound = directory.appendingPathComponent("rebound")
        try body.write(to: rebound)
        let original = directory.appendingPathComponent("initial")
        try FileManager.default.moveItem(at: url, to: original)
        try FileManager.default.moveItem(at: rebound, to: url)
        do { try plan.verify(); preconditionFailure("replacement passed") } catch {}

        let replacement = book.trashRequest(item, at: scope)!
        try replacement.verify()
        _ = book.accept([copy(sibling)], preview: false, source: [sibling], at: other)
        precondition(book.trashRequest(item, at: scope) == nil)
        _ = book.accept([copy(item)], preview: true, source: [item], at: scope)
        precondition(!book.wasTrashed(item, at: scope))

        // A fresh index with one owner may mark the selection for removal.
        book = try JSONDecoder().decode(SyncBook.self, from: Data(old.utf8))
        let final = book.trashRequest(item, at: scope)!
        book.rememberTrashed(final)
        let simulatedTrash = root.appendingPathComponent("trash")
        try final.moveToTrash { file in try FileManager.default.moveItem(at: file, to: simulatedTrash) }
        precondition(!FileManager.default.fileExists(atPath: url.path))
        precondition(book.archived(at: scope).isEmpty)
        let encoded = try JSONEncoder().encode(book)
        book = try JSONDecoder().decode(SyncBook.self, from: encoded)
        precondition(book.wasTrashed(item, at: scope))
        precondition(!book.wasTrashed(item, at: other) && !book.wasTrashed(sibling, at: scope))
        book.enable([], at: scope)
        precondition(book.pending([item, sibling], at: scope, automatic: true) == [sibling.id])
        precondition(book.pending([item, sibling], at: scope, automatic: false) == [item.id, sibling.id])
        precondition(SyncBook.transferIDs(rows: [item, sibling], selected: [], pending: [sibling.id]) == [sibling.id])
        precondition(SyncBook.transferIDs(rows: [item, sibling], selected: [item.id], pending: [sibling.id]) == [item.id])
        try body.write(to: url)
        _ = book.accept([copy(item)], preview: false, source: [item], at: scope)
        precondition(!book.wasTrashed(item, at: scope))
        precondition(book.archived(at: scope) == [item])

        // A Finder move and a failed/empty device listing never remove the
        // other endpoint, set the tombstone, or forget indexed material.
        try FileManager.default.removeItem(at: url)
        precondition(book.archived(at: scope).isEmpty)
        precondition(!book.wasTrashed(item, at: scope))
        precondition(!book.rememberArchived([], at: scope))
        try body.write(to: url)
        precondition(book.archived(at: scope) == [item])
        let beforeUnmount = book.trashRequest(item, at: scope)!
        let displaced = root.appendingPathComponent("displaced")
        try FileManager.default.moveItem(at: directory, to: displaced)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        try body.write(to: url)
        do { try beforeUnmount.verify(); preconditionFailure("replacement destination passed") } catch {}
    }
}
