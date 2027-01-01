import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network
import Testing
@testable import glide_host

// MARK: A whole viewer session, with its window and connection, whose decoder stands still

/// A host on this Mac that sends the recorded stream over and over, about 60 pictures a second.
private final class StreamHost: @unchecked Sendable {
    let identity = Curve25519.KeyAgreement.PrivateKey()
    private let queue = DispatchQueue(label: "test.host")
    private let frames: [Data]
    private let config: VideoConfig
    private let listener: NWListener
    private var channel: SecureChannel?
    private var timer: DispatchSourceTimer?
    private var at = 0
    /// What to do right before the next keyframe goes out. After it none follows until one is asked for.
    private var atKeyframe: (() -> Void)?
    private var again = true
    // Under `lock`:
    private let lock = NSLock()
    private var n = (connections: 0, keyframes: 0, pings: 0)
    private var keys: [Double] = []
    var connections: Int { lock.withLock { n.connections } }
    var pings: Int { lock.withLock { n.pings } }
    let pingArrived = DispatchSemaphore(value: 0)
    var keyframesAsked: Int { lock.withLock { n.keyframes } }
    /// When each key arrived.
    var keysAt: [Double] { lock.withLock { keys } }

    init(_ r: Recording) throws {
        guard case let .videoConfig(c) = r.messages[0] else { throw WireError.closed }
        config = c
        frames = r.messages[2...].map(\.encoded)
        let p = SecureChannel.tcpParameters()
        p.requiredInterfaceType = .loopback
        listener = try NWListener(using: p)
        listener.newConnectionHandler = { [unowned self] in accept($0) }
    }

    func start() async -> UInt16 {
        await withCheckedContinuation { c in
            nonisolated(unsafe) var waiting = true
            listener.stateUpdateHandler = { [listener] st in
                guard waiting, case .ready = st else { return }
                waiting = false
                c.resume(returning: listener.port?.rawValue ?? 0)
            }
            listener.start(queue: queue)
        }
    }

    /// Runs `work` right before a keyframe is sent, and sends the next one only when asked: otherwise the
    /// recording's own keyframe may come first, and there is nothing to ask for.
    func beforeKeyframe(_ work: @escaping @Sendable () -> Void) { queue.async { self.atKeyframe = work } }

    func stop() {
        queue.sync {
            timer?.cancel()
            listener.cancel()
            channel?.close()
        }
    }

    private func accept(_ conn: NWConnection) {
        lock.withLock { n.connections += 1 }
        timer?.cancel()
        let ch = SecureChannel(connection: conn, queue: queue)
        channel = ch
        ch.onMessage = { [unowned self, unowned ch] d in
            switch try? ClientMessage.decode(d) {
            case .hello:
                ch.send(HostMessage.serverHello(version: GlideHandshake.version, hostName: "Test", config: config).encoded)
                at = 0
                let t = DispatchSource.makeTimerSource(queue: queue)
                t.schedule(deadline: .now(), repeating: .milliseconds(16))
                t.setEventHandler { [unowned self] in
                    guard ch.bytesInFlight < 1 << 20 else { return }  // a host doesn't send into a full connection
                    if at == 0, let work = atKeyframe {
                        work()
                        (atKeyframe, again) = (nil, false)
                    }
                    ch.send(frames[at])
                    at += 1
                    if at == frames.count { at = again ? 0 : 1 }
                }
                t.resume()
                timer = t
            case .requestKeyframe:
                lock.withLock { n.keyframes += 1 }
                (at, again) = (0, true)
            case let .ping(t):
                lock.withLock { n.pings += 1 }
                pingArrived.signal()
                ch.send(HostMessage.pong(clientTimeUs: t, hostTimeUs: hostTimeMicros()).encoded)
            case .key(_, down: true): lock.withLock { keys.append(ProcessInfo.processInfo.systemUptime) }
            default: break
            }
        }
        conn.stateUpdateHandler = { [identity] st in
            guard case .ready = st else { return }
            ch.acceptHandshake(identity: identity, admission: { (GlideHandshake.statusOK, 0) }) { res in
                if case .success = res { ch.startReceiving() } else { ch.close() }
            }
        }
        conn.start(queue: queue)
    }
}

private final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    var value: Int { lock.withLock { n } }
    func add() { lock.withLock { n += 1 } }
}

/// The stream as a session reads it, without a window: connection, `StreamGate` and decoder.
private final class StreamReader: @unchecked Sendable {
    let net = DispatchQueue(label: "test.viewer", qos: .userInteractive)
    let gate = StreamGate(), decoder = PictureDecoder(sharp: false), shown = Counter()
    private let channel: SecureChannel
    private let lock = NSLock()
    private var quiet = 0.0
    private var over = false
    private var timer: DispatchSourceTimer?
    /// The longest time without an answer from the host, as the session counts it.
    var longestSilence: Double { lock.withLock { quiet } }
    var isOver: Bool { lock.withLock { over } }

    init(port: UInt16, key: Data) {
        let conn = NWConnection(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!, using: SecureChannel.tcpParameters())
        let ch = SecureChannel(connection: conn, queue: net)
        channel = ch
        decoder.onFrame = { [shown] _, _, _ in shown.add() }
        decoder.onError = { _ in ch.send(ClientMessage.requestKeyframe.encoded) }
        ch.onClose = { [weak self] _ in self?.lock.withLock { self?.over = true } }
        ch.onMessage = { [gate, decoder, weak ch] d in
            switch try? HostMessage.decode(d) {
            case let .serverHello(_, _, config):
                decoder.reset(config)
                if gate.acceptServerHello(), let ch { gate.startPinging(ch, udp: nil) }
            case let .videoFrame(_, _, keyframe, _, sharp, rects, data):
                guard gate.acceptsFrames else { return }
                decoder.decode(data, sharp: sharp, keyframe: keyframe, rects: keyframe ? nil : rects, FrameArrival(capturedUs: nil, receivedUs: 0))
            case .pong: gate.pongReceived()
            default: break
            }
        }
        conn.stateUpdateHandler = { [gate] st in
            guard case .ready = st else { return }
            ch.performHandshake(identity: .init(), name: "Test", pinned: key) { res in
                guard case .success = res else { return ch.close() }
                gate.openHello()
                ch.startReceiving()
                ch.send(ClientMessage.hello(version: GlideHandshake.version, caps: [.hevc420], viewW: 640, viewH: 384, mode: .fast, maxFps: 60, name: "Test").encoded)
            }
        }
        let t = DispatchSource.makeTimerSource(queue: net)
        t.schedule(deadline: .now(), repeating: SilenceClock.every)
        t.setEventHandler { [unowned self] in
            guard gate.isStreaming else { return }
            lock.withLock { quiet = max(quiet, gate.silence) }
        }
        timer = t
        conn.start(queue: net)
        t.resume()
    }

    func press() { channel.send(ClientMessage.key(usage: 0x04, down: true).encoded) }

    func close() {
        net.sync {
            timer?.cancel()
            gate.close()
            channel.close()
        }
        decoder.invalidate()
    }
}

@Suite(.serialized) struct StandstillTests {
    @MainActor private func wait(_ seconds: Double, _ what: () -> Bool) async throws -> Bool {
        let end = ProcessInfo.processInfo.systemUptime + seconds
        while ProcessInfo.processInfo.systemUptime < end {
            if what() { return true }
            try await Task.sleep(for: .milliseconds(20))
        }
        return what()
    }

    /// The decoder stands still for 7 s, from a keyframe on. Meanwhile `press` presses a key ten times a second.
    @MainActor private func standstill(_ host: StreamHost, _ decoder: PictureDecoder, _ shown: Counter, press: () -> Void) async throws {
        #expect(try await wait(20) { shown.value > 20 }, "\(shown.value) pictures")
        let asked = host.keyframesAsked, stands = Counter()
        host.beforeKeyframe {
            for d in [decoder.base, decoder.sharp].compactMap({ $0 }) { d.decodeQueue.async { Thread.sleep(forTimeInterval: 7) } }
            stands.add()
        }
        #expect(try await wait(5) { stands.value == 1 })
        let start = ProcessInfo.processInfo.systemUptime, before = host.keysAt.count
        var pressed: [Double] = []
        while ProcessInfo.processInfo.systemUptime < start + 9 {
            pressed.append(ProcessInfo.processInfo.systemUptime)
            press()
            try await Task.sleep(for: .milliseconds(100))
        }
        #expect(host.connections == 1, "the connection stays")
        #expect(try await wait(5) { host.keysAt.count >= before + pressed.count })
        let delays = zip(pressed, host.keysAt.dropFirst(before)).map { $1 - $0 }
        #expect(delays.allSatisfy { $0 < 1 }, "keys arrive meanwhile: \(delays.max() ?? 0) s")
        #expect(try await wait(5) { host.keyframesAsked > asked }, "a keyframe is asked for")
        let then = shown.value
        #expect(try await wait(5) { shown.value > then + 30 }, "the picture goes on")
        #expect(try await wait(2) { !decoder.needsKeyframe })
    }

    @MainActor @Test func theConnectionIsReadWhileTheDecoderStandsStill() async throws {
        let host = try StreamHost(Recording())
        let v = StreamReader(port: await host.start(), key: host.identity.publicKey.rawRepresentation)
        defer { v.close(); host.stop() }
        try await standstill(host, v.decoder, v.shown) { v.press() }
        #expect(!v.isOver)
        #expect(host.pings >= 10)
        #expect(v.longestSilence < ConnectionSilence.unsteady, "\(v.longestSilence) s without an answer")
    }

    /// Opens a window and takes the keyboard: only on GitHub's Macs, not where somebody works.
    @MainActor @Test(.enabled(if: ProcessInfo.processInfo.environment["CI"] != nil))
    func theSessionOutlivesADecoderThatStandsStill() async throws {
        _ = NSApplication.shared
        // A session reads host.json too. In the real folder, that would leave a file there that turns hosting on at Glide's first start.
        setenv("GLIDE_HOST_CONFIG_DIR", FileManager.default.temporaryDirectory.appendingPathComponent("glide-host-tests-\(getpid())").path, 1)
        setenv("GLIDE_VIEWER_DIR", FileManager.default.temporaryDirectory.appendingPathComponent("glide-viewer-tests-\(getpid())").path, 1)
        let host = try StreamHost(Recording())
        let target = ViewerTarget(host: "127.0.0.1", port: await host.start())
        #expect(ViewerStore.update { $0.pin(target, key: host.identity.publicKey.rawRepresentation, name: "Test", at: Date()) } == nil)
        var settings = ViewerConfig()
        settings.clipboard = false
        settings.files = false
        let s = ViewerSession(target: target, connectionID: nil, label: "Test", identity: .init(), remap: false, forcePair: false,
                              fullscreen: false, settings: settings, platform: "mac", kind: .mac)
        // GitHub's Macs call the window covered, and a session decodes nothing for one that can't be seen.
        s.countsAsSeen = true
        s.start()
        defer { s.close(); host.stop() }
        #expect(try await wait(20) { s.phase == .streaming })
        // The host must still hear from us while the main run loop is occupied.
        while host.pingArrived.wait(timeout: .now()) == .success {}
        #expect(host.pingArrived.wait(timeout: .now() + 2) == .success)
        #expect(host.pingArrived.wait(timeout: .now() + 2) == .success)
        let decoder = try #require(s.decoder), shown = Counter()
        let show = decoder.onFrame
        decoder.onFrame = { shown.add(); show?($0, $1, $2) }
        var left = false
        try await standstill(host, decoder, shown) {
            s.sendKey(usage: 0x04, down: true, capsLetter: false, happened: nil)
            s.sendKey(usage: 0x04, down: false, capsLetter: false, happened: nil)
            left = left || s.phase != .streaming
        }
        #expect(!left && s.phase == .streaming, "the session goes on")
    }
}
