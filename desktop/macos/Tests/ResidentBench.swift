import Foundation

// Capture the live relays and include the cost of those the host has
// already reaped. One logical CPU running continuously counts as 100%.
private enum Meter {
    static func reading(_ pid: pid_t) -> rusage_info_v2? {
        var info = rusage_info_v2()
        let status = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) {
                proc_pid_rusage(pid, RUSAGE_INFO_V2, $0)
            }
        }
        return status == 0 ? info : nil
    }
    static func processSeconds(_ children: [pid_t]) -> Double? {
        guard let own = reading(getpid()) else { return nil }
        var ticks = own.ri_user_time + own.ri_system_time
                  + own.ri_child_user_time + own.ri_child_system_time
        for pid in children {
            if let child = reading(pid) { ticks += child.ri_user_time + child.ri_system_time }
        }
        var scale = mach_timebase_info_data_t()
        guard mach_timebase_info(&scale) == 0 else { return nil }
        return Double(ticks) * Double(scale.numer) / Double(scale.denom) / 1e9
    }
}

// Real E1 and BlackHole. Only the requesting app's input transitions are
// simulated. No keyboard automation, recordings, speech recognition or GUI.
@main @MainActor enum ResidentBench {
    @MainActor private final class Pulse: InputSensor {
        var send: ((Bool?) -> Void)?
        private let monitor = InputWatcher()
        var occupied = false
        func start(output: String, changed: @escaping (Bool?) -> Void) {
            send = changed
            changed(false)
            monitor.start(output: output) { [weak self] actual in
                guard let self else { return }
                if actual != false { occupied = true; send?(false) }
            }
        }
        func stop() { monitor.stop(); send = nil }
    }
    private static let pulse = Pulse()
    private static var interrupted = false
    static func main() {
        BluetoothPipe.runHelperIfNeeded()
        let interrupt = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        signal(SIGINT, SIG_IGN)
        interrupt.setEventHandler { interrupted = true; pulse.send?(false) }
        interrupt.activate()
        Task {
            let suite = "e1-bench-" + UUID().uuidString
            let prefs = UserDefaults(suiteName: suite)!
            let model = Companion(defaults: prefs, index: URL.temporaryDirectory.appendingPathComponent(suite), watcher: pulse)
            let activity = AudioActivity()
            model.updateIcon = { [weak model] in activity.setActive(model?.live == true) }
            var code: Int32 = 0
            do { try await run(Array(CommandLine.arguments.dropFirst()), model, prefs) }
            catch { log("FAILED \(error.localizedDescription)"); code = 1 }
            await model.shutdown()
            activity.setActive(false)
            BluetoothPipe.closeAll()
            prefs.removePersistentDomain(forName: suite)
            interrupt.cancel()
            exit(code)
        }
        CFRunLoopRun()
    }
    private static func log(_ text: String) {
        FileHandle.standardOutput.write(Data((text + "\n").utf8))
    }
    private static func require(_ ok: Bool, _ reason: String) throws {
        if !ok { throw NativeFailure(error: reason) }
    }
    private static func wait(_ ms: Int) async throws {
        try await Task.sleep(for: .milliseconds(ms))
        try require(!interrupted && !pulse.occupied, "Interrupted, unavailable device, or another application using the selected audio input.")
    }
    private static var now: Double { ProcessInfo.processInfo.systemUptime }
    private struct Cost {
        let host: Double
        let total: Double?
    }
    private static var cpu: Cost {
        Cost(host: Double(clock_gettime_nsec_np(CLOCK_PROCESS_CPUTIME_ID)) / 1e9,
             total: Meter.processSeconds(BluetoothPipe.relayPIDs))
    }
    private static func report(_ mode: String, _ start: Double, _ baseline: Cost) {
        let elapsed = now - start, end = cpu
        let host = (end.host - baseline.host) * 100 / elapsed
        let total: String
        if let begin = baseline.total, let current = end.total, current >= begin {
            total = String(format: "%.3f", (current - begin) * 100 / elapsed)
        } else { total = "unavailable" }
        log(String(format: "%@ seconds=%.3f host_pct=%.3f total_pct=%@", mode, elapsed, host, total))
    }
    private static func rapidRestart(_ keys: Bool) async throws {
        // Deliberately re-request input before the previous remote ACK. The
        // UI must not require another click or open two captures at once.
        func until(_ accept: (Microphone) -> Bool) async throws -> Microphone {
            let deadline = now + 10
            while now < deadline {
                try await wait(15)
                let s = try await Native.call(Command("status"))
                try require(!keys || s.keys.listening == true, s.keys.message)
                try require(!s.microphone.error, s.microphone.message)
                if accept(s.microphone) { return s.microphone }
            }
            throw NativeFailure(error: "Timed out waiting for a rapid restart")
        }
        pulse.send?(true)
        _ = try await until { $0.owner == .consumer && ($0.audio?.inputFrames ?? 0) >= 8000 }
        pulse.send?(false)
        let previous = try await until { $0.phase == "stopping" || !$0.active }
        let began = now
        pulse.send?(true)
        _ = try await until { $0.phase == "running" && $0.owner == .consumer && ($0.audio?.inputFrames ?? 0) > 0 }
        log("rapid_previous=\(previous.phase) first_ms=\(Int((now-began)*1000))")
        try await wait(500)
        pulse.send?(false)
        let last = try await until { !$0.active }
        try require(last.remoteStop == "acknowledged" && last.audio?.streamErrors == 0 &&
                    last.audio?.droppedFrames == 0, last.message)
        try await wait(100)
    }

    private static func recoverKeys(_ host: Companion) async throws {
        // Drop only the isolated test's key lease during consumer audio.
        // The host keeps both settings; no keystrokes or real button presses.
        func until(_ accept: (Snapshot) -> Bool) async throws -> Snapshot {
            let deadline = now + 15
            while now < deadline {
                try await wait(30)
                let s = try await Native.call(Command("status"))
                try require(host.keysEnabled && host.followEnabled && !s.microphone.error,
                            "Input preference changed or the consumer failed")
                if accept(s) { return s }
            }
            throw NativeFailure(error: "Timed out waiting for key recovery")
        }
        pulse.send?(true)
        let running = try await until {
            $0.keys.listening == true && $0.microphone.owner == .consumer &&
                ($0.microphone.audio?.inputFrames ?? 0) >= 4800
        }
        _ = try await Native.call(Command("keysOff"))
        let before = running.microphone.audio?.inputFrames ?? 0
        _ = try await until {
            !$0.keys.active && $0.microphone.owner == .consumer &&
                ($0.microphone.audio?.inputFrames ?? 0) >= before + 6400
        }
        pulse.send?(false)
        let idle = try await until { !$0.microphone.active }
        try require(idle.microphone.remoteStop == "acknowledged", idle.microphone.message)
        let begin = now
        _ = try await until { $0.keys.listening == true && !$0.microphone.active }
        log("lease_recovered_ms=\(Int((now-begin)*1000)) consumer_continued=true")
    }

    private static func run(_ args: [String], _ host: Companion, _ prefs: UserDefaults) async throws {
        let features = Set(args.dropFirst(5))
        guard args.count >= 5, features.isSubset(of: ["--refresh","--bounce","--warm","--rapid","--recover"]),
              let route = Route(rawValue: args[0]),
              ["shortcut", "both"].contains(args[1]), let idle = Int(args[2]), (0...3600).contains(idle),
              let duration = Double(args[3]), (0.25...3600).contains(duration),
              let count = Int(args[4]), (1...200).contains(count), duration * Double(count) <= 3600 else {
            throw NativeFailure(error: "wifi|bluetooth|auto shortcut|both standbySeconds activeSeconds count [--warm] [--refresh] [--bounce] [--rapid] [--recover]")
        }
        let keys = args[1] == "both"
        BluetoothPipe.register()
        let base = try await Native.call(Command("micDevices"))
        try require(base.microphone.selected?.name == "BlackHole 2ch" &&
                    base.microphone.selected?.format?.hasPrefix("48000 ") == true && !base.busy,
                    "This timing test requires an idle BlackHole 2ch at 48000 Hz")
        if keys {
            try require(base.keys.settings.bindings == ["2":"none","3":"none","4":"microphone","5":"none","6":"none"]
                        && base.keys.settings.shortcuts.isEmpty, "Key test requires an isolated non-keyboard profile")
        }
        prefs.set(try JSONEncoder().encode(ResidentInput(setupID: "")), forKey: "residentInput")
        prefs.set(route.rawValue, forKey: "route")
        host.boot()
        let boot = now
        while (!host.connected || !host.action.isEmpty) && now - boot < 18 { try await wait(50) }
        try require(host.connected, host.failure ?? "No recorder connected")
        if keys { host.setKeys(true) }
        host.setFollow(true)
        let ready = now
        while (pulse.send == nil || (keys && host.state?.keys.listening != true)) && now - ready < 12 {
            try await wait(30)
        }
        try require(pulse.send != nil && (!keys || host.state?.keys.listening == true), "Input not ready")
        log("ready_ms=\(Int((now-ready)*1000)) keys=\(keys) idle=\(idle) route=\(route.rawValue) live=\(host.live)")
        let rest = now, restCPU = cpu
        if idle > 0 {
            try await wait(idle * 1000)
            report("standby",rest,restCPU)
        }
        if features.contains("--recover") {
            try require(keys, "Recovery requires both input modes")
            try await recoverKeys(host)
        }
        for i in 1...count {
            if features.contains("--refresh") {
                let listing = try await Native.call(Command("refresh"))
                try require(listing.connection?.recordings != nil, "No list while armed")
            }
            var pre = try await Native.call(Command("status"))
            if features.contains("--warm") {
                let requested = now
                while !pre.microphone.prepared && now - requested < 12 {
                    try await wait(25)
                    pre = try await Native.call(Command("status"))
                }
                try require(pre.microphone.prepared, "No authenticated standby")
            }
            try require(!pre.microphone.active && (!keys || pre.keys.listening == true), "Lost listener or unexpected live audio")
            let begin = now, baseCPU = cpu
            try require(!pulse.occupied && !interrupted, "A real session needs the input")
            pulse.send?(true)
            if features.contains("--bounce") {
                try await wait(30)
                pulse.send?(false)
                try await wait(60)
                pulse.send?(true)
            }
            var first = 0, render = 0, last = 0
            var s = pre
            while now - begin < duration + 12 {
                try await wait(render == 0 ? 10 : duration >= 60 ? 2500 : 25)
                s = try await Native.call(Command("status"))
                try require(s.microphone.active && s.microphone.owner == .consumer, host.message ?? s.microphone.message)
                try require(!keys || (s.keys.listening == true && s.keys.lastKey == nil), s.keys.message)
                guard let a = s.microphone.audio, a.inputFrames > 0 else { continue }
                if first == 0 { first = Int((now-begin)*1000) }
                // An estimate of the first output callback, never a claim about
                // downstream text latency. Restrict this check to a fixed 48 kHz sink.
                if render == 0 && s.microphone.selected?.format?.hasPrefix("48000 ") == true
                    && a.inputFrames * 3 > a.queuedFrames + 32 {
                    render = Int((now-begin)*1000)
                    log("i=\(i) warm=\(pre.microphone.prepared) first_ms=\(first) render_ms=\(render) link=\(s.link?.rawValue ?? "none")")
                }
                let elapsed = Double(a.inputFrames) / 16000
                if Int(elapsed)/60 > last {
                    last = Int(elapsed)/60
                    log("tick=\(last) frames=\(a.inputFrames) underrun=\(a.underrunFrames) errors=\(a.streamErrors) overloads=\(a.overloads ?? 0) queue=\(a.queuedFrames)")
                    report("active",begin,baseCPU)
                }
                if elapsed >= duration { break }
            }
            let end = now
            pulse.send?(false)
            repeat {
                try await wait(25)
                s = try await Native.call(Command("status"))
            } while s.microphone.active && now - end < 12
            let a = s.microphone.audio
            log("i=\(i) stop=\(s.microphone.remoteStop) stop_ms=\(Int((now-end)*1000)) keys=\(s.keys.listening == true) frames=\(a?.inputFrames ?? 0) underrun=\(a?.underrunFrames ?? 0) dropped=\(a?.droppedFrames ?? 0) errors=\(a?.streamErrors ?? 0) overloads=\(a?.overloads ?? 0)")
            try require(first > 0 && render > 0 && !s.microphone.active && !s.microphone.error
                        && s.microphone.remoteStop == "acknowledged" && a?.streamErrors == 0 && a?.droppedFrames == 0
                        && (a?.inputFrames ?? 0) >= UInt64(duration*16000) && (!keys || s.keys.listening == true), s.microphone.message)
            try await wait(250)
        }
        if features.contains("--rapid") { try await rapidRestart(keys) }
        log("passed=\(count) keys=\(keys) follow=\(host.followEnabled) live=\(host.live)")
    }
}
