import AppKit
import CryptoKit

// The same executable also serves as a temporary document receiver. It has
// no windows, URL schemes, document associations, network code or microphones.
@main @MainActor final class DeliveryTests: NSObject, NSApplicationDelegate {
    static let identifier = "dev.e1local.companion.delivery-test"
    static let names = ["声音 A.wav", "B & C.wav"]
    static func main() {
        if Bundle.main.bundleIdentifier == identifier {
            let app = NSApplication.shared
            let receiver = DeliveryTests()
            app.delegate = receiver
            app.setActivationPolicy(.prohibited)
            DispatchQueue.main.asyncAfter(deadline: .now() + 10) { exit(2) }
            withExtendedLifetime(receiver) { app.run() }
        } else {
            Task {
                do { try await exercise(); exit(0) }
                catch { print("File handoff test failed: \(error.localizedDescription)"); exit(1) }
            }
            CFRunLoopRun()
        }
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        let root = Bundle.main.bundleURL.deletingLastPathComponent().resolvingSymlinksInPath()
        guard urls.allSatisfy({ $0.isFileURL && $0.deletingLastPathComponent().resolvingSymlinksInPath().path == root.path }),
              urls.map(\.lastPathComponent).sorted() == Self.names.sorted() else { exit(3) }
        do {
            try Data("accepted".utf8).write(to: root.appending(path: "receipt"), options: .withoutOverwriting)
        } catch { exit(4) }
        DispatchQueue.main.async { application.terminate(nil) }
    }

    static func exercise() async throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appending(path: UUID().uuidString)
        let app = root.appending(path: "Local Receiver.app")
        let executable = app.appending(path: "Contents/MacOS/Receiver")
        try fm.createDirectory(at: executable.deletingLastPathComponent(), withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: root) }
        try fm.copyItem(at: Bundle.main.executableURL!, to: executable)
        let info: [String: Any] = ["CFBundleIdentifier": identifier, "CFBundleExecutable": "Receiver",
                                  "CFBundlePackageType": "APPL", "LSBackgroundOnly": true]
        try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
            .write(to: app.appending(path: "Contents/Info.plist"))
        let sign = try Process.run(URL(fileURLWithPath: "/usr/bin/codesign"), arguments: ["-fs", "-", app.path])
        sign.waitUntilExit()
        precondition(sign.terminationStatus == 0)
        let target = Destination(pair: "synthetic", directory: root.path)
        let files: [FinishedFile] = try names.enumerated().map { i, name in
            let url = root.appending(path: name)
            let bytes = Data("test payload \(i)".utf8)
            try bytes.write(to: url)
            let digest = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
            return FinishedFile(id: UInt64(i), path: url.path, sha256: digest, imported: true)
        }
        let rule = Delivery(kind: .application, application: app.path)
        let receipt = root.appending(path: "receipt")
        let original = try Data(contentsOf: files[0].url)
        try Data("modified".utf8).write(to: files[0].url)
        do {
            try await rule.send(files, at: target)
            preconditionFailure("Changed file passed verification")
        } catch is NativeFailure { }
        precondition(!fm.fileExists(atPath: receipt.path))
        try original.write(to: files[0].url)
        try await rule.send(files, at: target)
        for _ in 0..<100 where !fm.fileExists(atPath: receipt.path) {
            try await Task.sleep(for: .milliseconds(100))
        }
        let result = try String(contentsOf: receipt, encoding: .utf8)
        precondition(result == "accepted")
        print("Launch Services received both synthetic files, modified file rejected")
    }
}
