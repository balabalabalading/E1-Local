import CoreAudio
import Foundation
import AppKit

// Persist permissions to listen for a new request, never an active session.
// A different recorder or output must be enabled deliberately.
struct ResidentInput: Codable, Equatable {
    // The legacy "output" preference only authorized one client. Require a
    // fresh opt-in before following every reader of the selected channel.
    private enum CodingKeys: String, CodingKey {
        case setupID, keys
        case output = "channelOutput"
    }

    let setupID: String
    var keys = false
    var output: String?
    func forPair(_ pair: String) -> Self {
        pair == setupID ? self : Self(setupID: pair)
    }
}

struct InputEdges {
    private var previous: Bool?
    private var ownsRequest = false
    var hasRequest: Bool { ownsRequest }

    // First observation is a baseline. An already-open stream (including
    // wake, relaunch or a trigger emitted by E1) cannot start a new capture.
    mutating func observe(_ active: Bool, occupied: Bool) -> Bool? {
        defer { previous = active }
        guard let previous, active != previous else { return nil }
        if active {
            guard !occupied else { return nil }
            ownsRequest = true
            return true
        }
        guard ownsRequest else { return nil }
        ownsRequest = false
        return false
    }

    mutating func reset() -> Bool {
        defer { self = Self() }
        return ownsRequest
    }
}

// A short break while the input client reconfigures should not tear down
// and re-authenticate the recorder. Only the falling edge may be held.
// Disable, sleep, exit and route loss call reset() without this grace period.
@MainActor
final class InputRequests {
    private var edges = InputEdges()
    private var pendingClose: Task<Void, Never>?

    func receive(_ active: Bool, occupied: Bool, send: @escaping (Bool) -> Void) {
        if active {
            pendingClose?.cancel()
            pendingClose = nil
            if let open = edges.observe(true, occupied: occupied) { send(open) }
        } else if edges.hasRequest {
            guard pendingClose == nil else { return }
            pendingClose = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(160))
                guard !Task.isCancelled, let self else { return }
                pendingClose = nil
                if let close = edges.observe(false, occupied: false) { send(close) }
            }
        } else {
            _ = edges.observe(false, occupied: false)
        }
    }

    func reset() -> Bool {
        pendingClose?.cancel()
        pendingClose = nil
        return edges.reset()
    }
}

@MainActor
protocol InputSensor: AnyObject {
    func start(output: String, changed: @escaping (Bool?) -> Void)
    func stop()
}

// Observe input activity on the selected virtual device. We never open a
// microphone, tap a process, or monitor keystrokes to learn this state.
@MainActor
final class InputWatcher: InputSensor {
    private let system = AudioObjectID(kAudioObjectSystemObject)
    private var callback: ((Bool?) -> Void)?
    private var uid = ""
    private var subscriptions: [Property: AudioObjectPropertyListenerBlock] = [:]
    private var generation = 0
    private var refreshQueued = false
    private var retry: Task<Void, Never>?

    private struct Property: Hashable {
        let id: AudioObjectID
        let selector: AudioObjectPropertySelector
        var scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal
        var address: AudioObjectPropertyAddress {
            AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain)
        }
    }

    nonisolated static func hasReader(processes: [AudioObjectID], target: AudioObjectID,
                          running: (AudioObjectID) -> Bool, inputs: (AudioObjectID) -> [AudioObjectID]) -> Bool {
        target != kAudioObjectUnknown && processes.contains { running($0) && inputs($0).contains(target) }
    }

    private static func runningInput(_ process: AudioObjectID) -> Property {
        Property(id: process, selector: kAudioProcessPropertyIsRunningInput)
    }

    private static func inputDevices(_ process: AudioObjectID) -> Property {
        Property(id: process, selector: kAudioProcessPropertyDevices, scope: kAudioObjectPropertyScopeInput)
    }

    private static func isActive(_ processes: [AudioObjectID], target: AudioObjectID) -> Bool {
        hasReader(processes: processes, target: target,
                  running: { objects(runningInput($0))?.first == 1 },
                  inputs: { objects(inputDevices($0)) ?? [] })
    }

    private static func objects(_ p: Property) -> [AudioObjectID]? {
        var address = p.address
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(p.id, &address, 0, nil, &size) == noErr,
              size < 1 << 20, size % 4 == 0 else { return nil }
        if size == 0 { return [] }
        var ids = [AudioObjectID](repeating: 0, count: Int(size)/4)
        let status = ids.withUnsafeMutableBytes { raw in
            AudioObjectGetPropertyData(p.id, &address, 0, nil, &size, raw.baseAddress!)
        }
        guard status == noErr else { return nil }
        return Array(ids.prefix(Int(size)/4))
    }

    private static func string(_ p: Property) -> String? {
        var addr = p.address
        var result: Unmanaged<CFString>?
        var size = UInt32(MemoryLayout.size(ofValue: result))
        guard AudioObjectGetPropertyData(p.id, &addr, 0, nil, &size, &result) == noErr,
              let result else { return nil }
        return result.takeRetainedValue() as String
    }

    func start(output: String, changed: @escaping (Bool?) -> Void) {
        stop()
        guard output.hasPrefix("coreaudio:"), !output.dropFirst("coreaudio:".count).isEmpty else { changed(nil); return }
        uid = String(output.dropFirst("coreaudio:".count))
        callback = changed
        refresh()
    }

    func stop() {
        generation &+= 1
        callback = nil
        refreshQueued = false
        retry?.cancel()
        retry = nil
        reconcile([])
    }

    private func scheduleRefresh(_ version: Int) {
        guard version == generation, callback != nil, !refreshQueued else { return }
        refreshQueued = true
        DispatchQueue.main.async { [weak self] in
            guard let self, self.generation == version else { return }
            self.refreshQueued = false
            self.refresh()
        }
    }

    private func reconcile(_ wanted: Set<Property>) {
        for p in Array(subscriptions.keys) where !wanted.contains(p) {
            var address = p.address
            if let previous = subscriptions.removeValue(forKey: p) {
                AudioObjectRemovePropertyListenerBlock(p.id, &address, .main, previous)
            }
        }
        let version = generation
        for p in wanted where subscriptions[p] == nil {
            var address = p.address
            let listener: AudioObjectPropertyListenerBlock = { [weak self] _, _ in
                Task { @MainActor [weak self] in self?.scheduleRefresh(version) }
            }
            if AudioObjectAddPropertyListenerBlock(p.id, &address, .main, listener) == noErr {
                subscriptions[p] = listener
            }
        }
    }

    func refresh() {
        guard let callback else { return }
        retry?.cancel()
        let processList = Property(id: system, selector: kAudioHardwarePropertyProcessObjectList)
        let deviceList = Property(id: system, selector: kAudioHardwarePropertyDevices)
        var wanted: Set<Property> = [processList, deviceList]
        // Subscribe before inspecting. A process can acquire its audio object
        // and start IO in the same turn of the main run loop.
        reconcile(wanted.union(subscriptions.keys))
        guard let processes = Self.objects(processList),
              let target = Self.objects(deviceList)?.first(where: {
                  Self.string(Property(id:$0, selector:kAudioDevicePropertyDeviceUID)) == uid
              }) else {
            reconcile(wanted)
            callback(nil)
            return
        }
        let route = Property(id: target, selector: kAudioDevicePropertyDeviceIsRunningSomewhere)
        wanted.insert(route)
        // Device activity alone includes our own output. Follow input streams only.
        for process in processes {
            wanted.insert(Self.runningInput(process))
            wanted.insert(Self.inputDevices(process))
        }
        reconcile(wanted)
        let active = Self.isActive(processes, target: target)
        callback(active)
        // A device change notification may precede publication of the input
        // stream list. Re-read once, without a permanent polling loop.
        retry = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(65))
            guard !Task.isCancelled, let self, let callback = self.callback else { return }
            let current = Self.isActive(processes, target: target)
            if current != active { callback(current) }
        }
    }
}
