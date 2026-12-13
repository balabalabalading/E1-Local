import Foundation
import IOBluetooth

private func openBluetoothChannel(_ fd: Int32, _ name: UnsafePointer<CChar>?) {
    guard let name else { Darwin.close(fd); return }
    let address = String(cString: name)
    DispatchQueue.main.async { BluetoothPipe.connect(fd, address) }
}

private func openKeyChannel(_ fd: Int32, _ name: UnsafePointer<CChar>?) {
    guard let name else { Darwin.close(fd); return }
    let address = String(cString: name)
    DispatchQueue.main.async { BluetoothPipe.startKeys(fd, address) }
}

// When the recorder sleeps in the middle of an asynchronous write, a
// missing Bluetooth callback can leave the reader suspended. In that state
// it cannot see the Rust socket close and the dedicated child keeps slot 26
// forever. Only expire an outstanding key write, never an idle connection.
@MainActor
final class KeyWriteDeadline {
    private var timeout: Task<Void, Never>?
    func arm(after duration: Duration = .seconds(5), expire: @escaping @MainActor () -> Void) {
        cancel()
        timeout = Task {
            do { try await Task.sleep(for: duration) } catch { return }
            if !Task.isCancelled { expire() }
        }
    }
    func cancel() {
        timeout?.cancel()
        timeout = nil
    }
}

// IOBluetooth notifies the run loop that opened the channel. Keep delegates
// and socket sources on that same queue. Rust does all TLS and blocking I/O.
@MainActor
final class BluetoothPipe: NSObject, @preconcurrency IOBluetoothRFCOMMChannelDelegate {
    private static var pipes: [UInt8: BluetoothPipe] = [:]
    private static var nextChannel: UInt8 = 21
    private static var nextOpen = DispatchTime.now()
    private let canRetry: Bool
    private let fd: Int32
    private let number: UInt8
    private let device: IOBluetoothDevice
    private var channel: IOBluetoothRFCOMMChannel?
    private var reader: DispatchSourceRead?
    private var writer: DispatchSourceWrite?
    private var outbound = [UInt8](repeating: 0, count: 4096)
    private var inbound = Data()
    private var awaitingWrite = false
    private let keyWrite = KeyWriteDeadline()
    private var opened = false
    private var remoteEnded = false
    private var closed = false

    // On macOS, closing a sibling RFCOMM channel in the same process can
    // interrupt existing callbacks. Keep one primary channel here. Only the
    // key lease and overlapping operations need a child of this executable.
    // Relays carry ciphertext through the inherited socket. They never read
    // credentials, settings, keys or PCM, and exit on EOF or parent death.
    private static let helperFlag = "--e1-radio-channel"
    private static let addressVariable = "E1_CHANNEL_PEER"
    private static let channelVariable = "E1_CHANNEL_NUMBER"
    private static var relayID: UInt8?
    private static var relays: [UInt8: Process] = [:]
    static var relayPIDs: [pid_t] {
        relays.values.filter(\.isRunning).map(\.processIdentifier)
    }

    enum Allocation: Equatable {
        case local(UInt8)
        case relay(UInt8)
    }

    // Reserve 26 for KEYS. Each channel is unique across local and child
    // processes. Never evict an active channel or reuse a waiting relay.
    static func route(start: UInt8, direct: Set<UInt8>, relays: Set<UInt8>) -> Allocation? {
        var id = start
        for _ in 21...25 {
            if !direct.contains(id) && !relays.contains(id) {
                return direct.isEmpty ? .local(id) : .relay(id)
            }
            id = id == 25 ? 21 : id + 1
        }
        return nil
    }

    fileprivate static func startKeys(_ fd: Int32, _ address: String) {
        relay(fd, address, 26)
    }

    private static func relay(_ fd: Int32, _ address: String, _ id: UInt8) {
        defer { Darwin.close(fd) }
        guard relayID == nil, relays[id]?.isRunning != true, let executable = Bundle.main.executableURL else { return }
        let child = Process()
        child.executableURL = executable
        child.arguments = [helperFlag]
        var environment = ProcessInfo.processInfo.environment
        environment[addressVariable] = address
        environment[channelVariable] = String(id)
        child.environment = environment
        child.standardInput = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
        child.terminationHandler = { task in
            Task { @MainActor in if relays[id] === task { relays[id] = nil } }
        }
        do { try child.run(); relays[id] = child }
        catch { return } // EOF reports an unavailable channel to the controller.
    }

    static func runHelperIfNeeded() {
        guard Array(CommandLine.arguments.dropFirst()) == [helperFlag] else { return }
        let parent = getppid()
        var peer = sockaddr()
        var length = socklen_t(MemoryLayout<sockaddr>.size)
        guard parent > 1, path(of: parent) != nil, path(of: parent) == path(of: getpid()),
              getpeername(STDIN_FILENO, &peer, &length) == 0, peer.sa_family == AF_UNIX,
              let number = ProcessInfo.processInfo.environment[channelVariable],
              let id = UInt8(number), (21...26).contains(id),
              let address = ProcessInfo.processInfo.environment[addressVariable],
              address.utf8.count == 17, let device = IOBluetoothDevice(addressString: address) else { exit(2) }
        // A parent exit must release the recorder even if a framework callback
        // is blocked on the main run loop.
        let parentExit = DispatchSource.makeProcessSource(identifier: parent, eventMask: .exit, queue: .global())
        parentExit.setEventHandler { _exit(0) }
        parentExit.activate()
        if getppid() != parent { exit(0) }
        relayID = id
        start(STDIN_FILENO, device, id, canRetry: true)
        withExtendedLifetime(parentExit) { CFRunLoopRun() }
        exit(0)
    }

    private static func path(of pid: pid_t) -> String? {
        var path = [UInt8](repeating: 0, count: 4096)
        let n = proc_pidpath(pid, &path, UInt32(path.count))
        guard n > 0 else { return nil }
        return String(decoding: path.prefix(Int(n)), as: UTF8.self)
    }

    static func register() {
        e1_register_bluetooth(openBluetoothChannel)
        e1_register_bluetooth_keys(openKeyChannel)
    }

    fileprivate static func connect(_ fd: Int32, _ address: String) {
        guard let allocation = route(start: nextChannel, direct: Set(pipes.keys), relays: Set(relays.keys))
        else { Darwin.close(fd); return }
        switch allocation {
        case .relay(let id):
            nextChannel = id == 25 ? 21 : id + 1
            relay(fd, address, id)
        case .local(let id):
            guard let device = IOBluetoothDevice(addressString: address) else { Darwin.close(fd); return }
            nextChannel = id == 25 ? 21 : id + 1
            start(fd, device, id, canRetry: true)
        }
    }

    private static func start(_ fd: Int32, _ device: IOBluetoothDevice, _ id: UInt8, canRetry: Bool) {
        let pipe = BluetoothPipe(fd, id, device, canRetry)
        pipes[id] = pipe
        DispatchQueue.main.asyncAfter(deadline: nextOpen) { [weak pipe] in pipe?.open() }
    }

    private init(_ fd: Int32, _ number: UInt8, _ device: IOBluetoothDevice, _ canRetry: Bool) {
        self.canRetry = canRetry
        self.fd = fd
        self.number = number
        self.device = device
    }

    private func open() {
        guard !closed else { return }
        var on: Int32 = 1
        guard fcntl(fd, F_SETFL, O_NONBLOCK) == 0,
              setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout.size(ofValue: on))) == 0 else { finish(); return }
        guard device.openRFCOMMChannelAsync(&channel, withChannelID: number, delegate: self) == 0
        else { openingFailed(); return }
        DispatchQueue.main.asyncAfter(deadline: .now() + (canRetry ? 2.05 : 2.35)) { [weak self] in
            if let self, !self.opened { self.openingFailed() }
        }
    }

    // Only transfer an untouched socket. After the first TLS byte is sent,
    // failing the operation is safer than repeating a command on another DLC.
    private func openingFailed() {
        guard !closed, !opened else { return }
        guard canRetry else { finish(); return }
        finish(transferring: true)
        if let id = Self.relayID {
            Self.start(fd, device, id, canRetry: false)
        } else if case .local(let id) = Self.route(start: Self.nextChannel, direct: [], relays: Set(Self.relays.keys)) {
            Self.nextChannel = id == 25 ? 21 : id + 1
            Self.start(fd, device, id, canRetry: false)
        } else { Darwin.close(fd) }
    }

    func rfcommChannelOpenComplete(_ ch: IOBluetoothRFCOMMChannel!, status: IOReturn) {
        guard !closed, !opened else { return }
        guard status == 0, let ch, ch.getMTU() > 0 else { openingFailed(); return }
        channel = ch
        opened = true
        resumeReading()
    }

    private func resumeReading() {
        guard !closed, !remoteEnded, reader == nil else { return }
        let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: .main)
        source.setEventHandler { [weak self] in self?.readCommand() }
        reader = source
        source.activate()
    }

    private func readCommand() {
        guard !closed, !remoteEnded, !awaitingWrite, let channel else { return }
        let limit = min(outbound.count, Int(channel.getMTU()))
        let count = outbound.withUnsafeMutableBytes { Darwin.read(fd, $0.baseAddress, limit) }
        if count < 0 && (errno == EAGAIN || errno == EINTR) { return }
        guard count > 0 else { finish(); return }
        // Control packets are small. Keep a single write outstanding without
        // blocking the menu's main run loop while waiting for radio credits.
        reader?.suspend()
        awaitingWrite = true
        if number == 26 { keyWrite.arm { [weak self] in self?.finish() } }
        let result = outbound.withUnsafeMutableBytes {
            channel.writeAsync($0.baseAddress, length: UInt16(count), refcon: nil)
        }
        if result != 0 { finish() }
    }

    func rfcommChannelWriteComplete(_ ch: IOBluetoothRFCOMMChannel!, refcon: UnsafeMutableRawPointer!, status: IOReturn) {
        guard !closed, awaitingWrite else { return }
        awaitingWrite = false
        keyWrite.cancel()
        reader?.resume()
        if status != 0 { finish() }
    }

    func rfcommChannelData(_ ch: IOBluetoothRFCOMMChannel!, data: UnsafeMutableRawPointer!, length: Int) {
        guard !closed, !remoteEnded, let data, length > 0 else { return }
        guard length <= 2_097_152 - inbound.count else { finish(); return }
        inbound.append(data.assumingMemoryBound(to: UInt8.self), count: length)
        flush()
    }

    static func consumed(_ count: Int, from buffer: inout Data) {
        // removeFirst alone advances a slice; an empty slice can still
        // retain every byte ever received during a long connection.
        if count == buffer.count {
            if buffer.startIndex == 0 && count <= 65_536 {
                buffer.removeAll(keepingCapacity: true)
            } else {
                buffer = Data()
            }
        } else {
            buffer.removeFirst(count)
            if buffer.startIndex > 65_536 {
                buffer = buffer.subdata(in: buffer.indices)
            }
        }
    }

    private func flush() {
        guard !closed else { return }
        while !inbound.isEmpty {
            let count = inbound.withUnsafeBytes { Darwin.write(fd, $0.baseAddress, $0.count) }
            if count < 0 && errno == EINTR { continue }
            if count < 0 && errno == EAGAIN {
                if writer == nil {
                    let source = DispatchSource.makeWriteSource(fileDescriptor: fd, queue: .main)
                    source.setEventHandler { [weak self] in self?.flush() }
                    writer = source
                    source.activate()
                }
                return
            }
            guard count > 0 else { finish(); return }
            Self.consumed(count, from: &inbound)
        }
        writer?.cancel()
        writer = nil
        if remoteEnded { finish() }
    }

    func rfcommChannelClosed(_ ch: IOBluetoothRFCOMMChannel!) {
        guard !closed else { return }
        remoteEnded = true
        guard opened else { openingFailed(); return }
        flush()
    }

    private func finish(transferring: Bool = false) {
        guard !closed else { return }
        closed = true
        keyWrite.cancel()
        if awaitingWrite { reader?.resume() }
        reader?.cancel()
        writer?.cancel()
        channel?.setDelegate(nil)
        if !remoteEnded { channel?.close() }
        channel = nil
        Self.pipes.removeValue(forKey: number)
        // The last channel closing may also tear down the RFCOMM session.
        // Give the stack time to settle before re-opening a different DLC.
        if Self.pipes.isEmpty {
            Self.nextOpen = .now() + .milliseconds(Self.relays[26]?.isRunning == true ? 25 : 165)
        }
        if !transferring {
            let socket = fd
            DispatchQueue.main.async {
                Darwin.close(socket)
                if Self.relayID != nil { exit(0) }
            }
        }
    }

    static func closeAll() {
        for pipe in Array(pipes.values) { pipe.finish() }
        for child in relays.values where child.isRunning { child.terminate() }
    }
}
