import Foundation

// Only this test process loses its transport. The controller, platform
// settings, paired device and the user's other connections are untouched.
private func unavailableBluetooth(_ fd: Int32, _ name: UnsafePointer<CChar>?) {
    _ = Darwin.close(fd)
    FileHandle.standardOutput.write(Data("simulated_bluetooth_disconnect=true\n".utf8))
}

// Optional hardware acceptance tool. Never inject keys, change pairing or
// default audio devices, or save live audio. File sync requires an explicit ID.
@main @MainActor enum Hardware {
    private static var stop = false

    static func main() {
        BluetoothPipe.runHelperIfNeeded()
        let interrupt = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        signal(SIGINT, SIG_IGN)
        interrupt.setEventHandler { stop = true }
        interrupt.activate()
        Task {
            var code: Int32 = 0
            do { try await check(Array(CommandLine.arguments.dropFirst())) }
            catch { log("FAILED \(error.localizedDescription)"); code = 1 }
            var s = try? await Native.call(Command("shutdown"))
            while s?.busy == true { s = try? await poll(100) }
            BluetoothPipe.closeAll()
            interrupt.cancel()
            exit(code)
        }
        CFRunLoopRun()
    }

    static func log(_ text: String) {
        FileHandle.standardOutput.write(Data((text + "\n").utf8))
    }

    private static func poll(_ milliseconds: Int) async throws -> Snapshot {
        try await Task.sleep(for: .milliseconds(milliseconds))
        return try await Native.call(Command("status"))
    }

    static func check(_ args: [String]) async throws {
        let usage = NativeFailure(error: "hardware wifi|bluetooth|auto [--live seconds count | --live-no-bluetooth seconds count (auto only) | --sync ID | --resume ID | --drop (Bluetooth only)]")
        let offline = args.count == 4 && args[1] == "--live-no-bluetooth"
        guard let first = args.first, let route = Route(rawValue: first),
              args.count == 1 || (args.count == 4 && args[1] == "--live")
                || (offline && route == .auto)
                || (args.count == 2 && route == .bluetooth && args[1] == "--drop")
                || (args.count == 3 && ["--sync","--resume"].contains(args[1])) else { throw usage }
        if offline { e1_register_bluetooth(unavailableBluetooth) }
        else { BluetoothPipe.register() }
        _ = try await Native.call(Command("link", preference: route))
        var s = try await Native.call(Command("refresh"))
        guard let list = s.connection?.recordings, let link = s.link, link == route || route == .auto else {
            throw NativeFailure(error: s.connection?.message ?? "No verified route")
        }
        log("route=\(link.rawValue) files=\(list.items.count) available=\(list.items.filter(\.available).count)")
        if offline && (!s.bluetoothReady || link != .wifi) {
            throw NativeFailure(error: "Test requires a known Bluetooth peer and a reachable Wi-Fi library")
        }
        if args.count == 3 {
            guard let number = UInt64(args[2]), let setup = s.pairing.setupID,
                  let item = list.items.first(where: { $0.id == number && $0.available }) else { throw usage }
            let destination = Destination(pair: setup, directory: s.archive.directory)
            let target = args[1] == "--resume"
            var interrupted = false
            s = try await Native.call(Command("sync", ids: [number]))
            while s.archive.active || s.busy {
                if stop || (target && !interrupted && s.archive.copied > 32_768 && s.archive.copied < s.archive.total) {
                    if !interrupted { log("interrupt_at=\(s.archive.copied)"); interrupted = true }
                    _ = try await Native.call(Command("cancel"))
                }
                s = try await poll(25)
            }
            if interrupted && !stop && s.archive.canRetry {
                log("interrupted=\(s.archive.state) files=\(s.archive.files.count)")
                s = try await Native.call(Command("retry"))
                while s.archive.active || s.busy {
                    if stop { _ = try await Native.call(Command("cancel")) }
                    s = try await poll(40)
                }
            }
            guard s.archive.state == "complete", let file = s.archive.files.first,
                  file.id == number, SyncBook.verified([file], at: destination) == [file.url] else {
                throw NativeFailure(error: s.archive.message)
            }
            var book = try SyncBook.load()
            _ = book.accept([file], preview: false, source: [item], at: destination)
            // macOS can address the same application data under /var and
            // /private/var. Compare only after regular-file and SHA checks.
            guard let copy = book.local(item, at: destination),
                  copy.standardizedFileURL.path == file.url.standardizedFileURL.path else {
                throw NativeFailure(error: "Index mismatch")
            }
            try book.save()
            log("id=\(number) bytes=\(item.sizeBytes) imported=\(file.imported) verified=true sha=\(file.sha256.prefix(16))")
            if target && !interrupted { throw NativeFailure(error: "Transfer finished before it was interrupted") }
            return
        }
        guard args.count > 1 else { return }
        let interrupt = args[1] == "--drop"
        guard let seconds = interrupt ? 1.0 : Double(args[2]), (0.25...3600).contains(seconds),
              let count = interrupt ? 1 : Int(args[3]), (1...200).contains(count),
              seconds * Double(count) <= 3600 else { throw usage }
        s = try await Native.call(Command("micDevices"))
        guard let target = s.microphone.selected, target.name.lowercased().contains("blackhole") else {
            throw NativeFailure(error: "Select BlackHole first")
        }
        log("Output \(target.name) \(target.format ?? "") · no recording · interrupt to stop")
        let activity = AudioActivity()
        activity.setActive(true)
        defer { activity.setActive(false) }
        var passed = 0
        for i in 1...count where !stop {
            let prep = Date()
            s = try await Native.call(Command("micPrepare"))
            while !stop && !s.microphone.prepared && -prep.timeIntervalSinceNow < 6 { s = try await poll(50) }
            if stop { break }
            let warm = s.microphone.prepared
            let started = Date()
            s = try await Native.call(Command("micStart"))
            var ready = 0
            var tick = 0
            var maxPeak = 0.0
            while !stop && s.microphone.active && -started.timeIntervalSinceNow < seconds + 12 {
                s = try await poll(ready == 0 ? 10 : (seconds > 60 ? 200 : 30))
                guard let a = s.microphone.audio, a.inputFrames > 0 else { continue }
                if ready == 0 {
                    ready = Int(-started.timeIntervalSinceNow * 1000)
                    log("i=\(i) warm=\(warm) first_ms=\(ready) mic_link=\(s.link?.rawValue ?? "unknown")")
                }
                maxPeak = max(maxPeak, a.peak)
                let elapsed = Double(a.inputFrames) / 16000
                if elapsed >= seconds { break }
                if Int(elapsed) / 15 > tick {
                    tick = Int(elapsed) / 15
                    log("elapsed=\(Int(elapsed)) lag_ms=\(Int((-started.timeIntervalSinceNow - elapsed) * 1000)) queued=\(a.queuedFrames) dropped=\(a.droppedFrames) underrun=\(a.underrunFrames) errors=\(a.streamErrors)")
                }
            }
            let measured = s.microphone.audio
            let routeOK = !offline || s.link == .wifi
            if s.microphone.error { log(s.microphone.message) }
            let ending = Date()
            if interrupt && !stop {
                guard s.microphone.active, (measured?.inputFrames ?? 0) >= 16000 else {
                    throw NativeFailure(error: "No active Bluetooth stream")
                }
                // Close only this test process's channels, never the Mac or E1 radio.
                BluetoothPipe.closeAll()
                while (s.busy || s.microphone.active) && -ending.timeIntervalSinceNow < 12 {
                    s = try await poll(40)
                }
                guard !s.busy, !s.microphone.active, s.microphone.phase == "failed",
                      s.microphone.error, s.microphone.remoteStop == "acknowledged" else {
                    throw NativeFailure(error: "Unconfirmed drop cleanup: \(s.microphone.message)")
                }
                let cleanup = Int(-ending.timeIntervalSinceNow * 1000)
                s = try await poll(1500)
                guard !s.busy, !s.microphone.active else { throw NativeFailure(error: "Capture resumed after drop") }
                log("drop=true cleanup_ms=\(cleanup) remote_stop=\(s.microphone.remoteStop) resumed=false")
                return
            }
            s = try await Native.call(Command("micStop"))
            while s.busy || s.microphone.active { s = try await poll(40) }
            let ok = routeOK && !s.microphone.error && s.microphone.remoteStop == "acknowledged"
                && (measured?.inputFrames ?? 0) >= UInt64(seconds * 16000)
                && measured?.droppedFrames == 0 && measured?.streamErrors == 0
            if ok { passed += 1 }
            log("i=\(i) ok=\(ok) frames=\(measured?.inputFrames ?? 0) dropped=\(measured?.droppedFrames ?? 0) errors=\(measured?.streamErrors ?? 0) underrun=\(measured?.underrunFrames ?? 0) nonzero=\(maxPeak > 0) stop=\(s.microphone.remoteStop) stop_ms=\(Int(-ending.timeIntervalSinceNow * 1000))")
            if !ok { log(s.microphone.message) }
            try await Task.sleep(for: .milliseconds(250))
        }
        log("passed=\(passed) total=\(count)")
        if passed != count { throw NativeFailure(error: "Incomplete capture or shutdown") }
    }
}
