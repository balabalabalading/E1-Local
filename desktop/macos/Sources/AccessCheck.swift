import Foundation
@preconcurrency import ApplicationServices

// Only an explicit request may open the system accessibility prompt. The
// normal menu bar launch and manual microphone mode do not need this grant.
enum AccessCheck: String {
    case check = "--check-permissions"
    case request = "--request-permissions"

    init?(arguments: [String]) {
        guard arguments.count == 1 else { return nil }
        self.init(rawValue: arguments[0])
    }

    @MainActor static func requestAccessibility() {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        _ = AXIsProcessTrustedWithOptions([key: true] as CFDictionary)
    }

    @MainActor func run() {
        if self == .request { Self.requestAccessibility() }
        Task {
            var code: Int32 = 0
            do {
                var snapshot = try await Native.call(Command("status"))
                print("paired", snapshot.pairing.state == "ready", "accessibility", snapshot.keys.accessibilityGranted)
                if self == .request && snapshot.pairing.state == "ready" {
                    // Use the same signed executable and authenticated read as
                    // the app. Never start keys, audio, import or delivery here.
                    _ = try await Native.call(Command("link", preference: .wifi))
                    snapshot = try await Native.call(Command("refresh"))
                    let reachable = snapshot.connection?.recordings != nil
                    print("wifi", reachable ? "connected" : "unavailable")
                    if !reachable { code = 2 }
                }
            } catch {
                print("E1 status unavailable")
                code = 1
            }
            exit(code)
        }
        CFRunLoopRun()
    }
}
