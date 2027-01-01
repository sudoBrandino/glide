import CryptoKit
import Foundation
import GlideCore
@testable import GlideKit

let repository = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    .deletingLastPathComponent().deletingLastPathComponent()

protocol TestHost {
    var port: UInt16 { get }
    var folder: URL { get }
}

/// `tools/mock_host.py` on a free port, with its own key and list of paired viewers.
final class MockHost: TestHost, @unchecked Sendable {
    private(set) var port: UInt16
    let folder: URL
    private var process: Process?
    private let lock = NSLock()
    private var output = ""
    private let options: [String], bind: String

    init(_ options: [String] = [], port: UInt16? = nil, bind: String = "127.0.0.1") throws {
        self.options = options
        self.bind = bind
        folder = FileManager.default.temporaryDirectory.appendingPathComponent("glide-kit-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        self.port = port ?? UInt16.random(in: 20_000..<30_000)
        for _ in 0..<3 where port == nil {
            do {
                try run()
                return
            } catch Failure.didNotStart(let log) where log.contains("already in use") {
                self.port = UInt16.random(in: 20_000..<30_000)
                clearLog()
            }
        }
        try run()
    }

    var log: String { lock.withLock { output } }
    func clearLog() { lock.withLock { output = "" } }

    func run(_ more: [String] = []) throws {
        let p = Process(), pipe = Pipe(), assets = repository.appendingPathComponent("windows/assets").path
        p.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        p.arguments = ["python3", "-u", repository.appendingPathComponent("tools/mock_host.py").path, "--bind", bind, "--port", "\(port)", "--name", "Test host",
                       "--key-file", folder.appendingPathComponent("key").path, "--paired-file", folder.appendingPathComponent("paired.json").path,
                       "--hevc", assets + "/hevc_main_420_8.h265", "--hevc444", assets + "/hevc_rext_444_8.h265", "--h264", assets + "/h264_high_420_8.h264"] + options + more
        p.standardOutput = pipe
        p.standardError = pipe
        pipe.fileHandleForReading.readabilityHandler = { [weak self] h in
            let d = h.availableData
            guard !d.isEmpty else { h.readabilityHandler = nil; return }
            self?.lock.withLock { self?.output += String(decoding: d, as: UTF8.self) }
        }
        try p.run()
        process = p
        guard until(10, { self.log.contains("listening") || !p.isRunning }), log.contains("listening") else { throw Failure.didNotStart(log) }
    }

    func stop() {
        process?.terminate()
        process?.waitUntilExit()
        process = nil
        clearLog()
    }

    /// It stands still: connections to it are taken by the system, and nobody answers.
    /// Returns once it does: a busy computer can let it answer a little longer after the signal.
    func freeze(_ on: Bool) {
        guard let process else { return }
        kill(process.processIdentifier, on ? SIGSTOP : SIGCONT)
        guard on else { return }
        var info = siginfo_t()
        // WNOWAIT leaves the end of the process to `Process`.
        while waitid(P_PID, id_t(process.processIdentifier), &info, WSTOPPED | WEXITED | WNOWAIT) == -1, errno == EINTR {}
    }

    enum Failure: Error { case didNotStart(String) }

    deinit {
        freeze(false)
        process?.terminate()
        try? FileManager.default.removeItem(at: folder)
    }
}

/// Waits until `ok`, at most `seconds`.
@discardableResult
func until(_ seconds: TimeInterval, _ ok: () -> Bool) -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        if ok() { return true }
        Thread.sleep(forTimeInterval: 0.01)
    }
    return ok()
}

/// A session link with a decoder that only counts.
final class Client: @unchecked Sendable {
    /// Queues like the app's `VideoDecoder`.
    final class Video: LinkVideo {
        let frames: (FrameArrival) -> Void, failed: (String) -> Void
        private let queue = DispatchQueue(label: "decoder"), backlog = VideoBacklog()
        init(_ frames: @escaping (FrameArrival) -> Void, failed: @escaping (String) -> Void) { (self.frames, self.failed) = (frames, failed) }
        var needsKeyframe: Bool { backlog.needsKeyframe }
        var mayWait: Bool { get { backlog.mayWait } set { backlog.mayWait = newValue } }
        func reset(codec: Codec) { backlog.reset() }
        func decode(_ annexB: Data, keyframe: Bool, _ arrival: FrameArrival) {
            guard backlog.take(keyframe: keyframe) else { return }
            queue.async { [self] in
                frames(arrival)
                if backlog.done() { failed("too slow, pictures left out") }
            }
        }
        func invalidate() { backlog.close() }
    }
    /// Asks for Opus as soon as the host has it, if it plays that.
    final class Sound: LinkSound {
        let playsOpus: Bool, heard: (String) -> Void
        init(opus: Bool, _ heard: @escaping (String) -> Void) { (playsOpus, self.heard) = (opus, heard) }
        var offered = false
        private var asks = false, codec = AudioCodec.off
        func caps(_ c: SoundCaps) { asks = c.contains(.opus) }
        func codec(rttMs: Double) -> AudioCodec? {
            defer { asks = false }
            return asks ? .opus : nil
        }
        func config(_ c: AudioConfig) { (offered, codec) = (true, c.codec) }
        func frame(seq: UInt32, captureUs: UInt64, data: Data) { heard("\(codec) \(data.count)") }
        func setMuted(_ on: Bool) {}
        func update() {}
        func setOutputEnabled(_ on: Bool) {}
        func end() {}
    }

    let link: SessionLink
    let store: ComputerStore
    let target: ViewerTarget
    private let lock = NSLock()
    private var last = LinkState(), all: [LinkState.Phase] = [], count = 0, said: [(text: String, seconds: TimeInterval)] = [], logged: [String] = [], arrow: [SessionLink.Cursor] = [], pause = 0.0, sounds: Set<String> = [], steps: [PictureRule.Step] = [], keys: Set<Data> = [], shaken: [[UInt64]] = [], came: [[URL]] = [], moved: [ViewerFiles.State] = [], numbers: SessionStats?

    var state: LinkState { lock.withLock { last } }
    var phases: [LinkState.Phase] { lock.withLock { all } }
    var frames: Int { lock.withLock { count } }
    /// Codec and size of the sound's packets so far.
    var heard: Set<String> { lock.withLock { sounds } }
    /// What was done with pictures, and for which keys.
    var pictures: [PictureRule.Step] { lock.withLock { steps } }
    var pictureKeys: Set<Data> { lock.withLock { keys } }
    var notices: [String] { lock.withLock { said.map(\.text) } }
    /// For how long a notice stays.
    func seconds(_ notice: String) -> TimeInterval? { lock.withLock { said.last { $0.text == notice }?.seconds } }
    /// The motors of game controllers: which one, strong, weak.
    var rumbles: [[UInt64]] { lock.withLock { shaken } }
    var log: [String] { lock.withLock { logged } }
    var cursors: [SessionLink.Cursor] { lock.withLock { arrow } }
    /// The last ones.
    var stats: SessionStats? { lock.withLock { numbers } }
    /// Where received files go, and what each transfer brought.
    let downloads: URL
    var received: [[URL]] { lock.withLock { came } }
    /// Every state of the transfers, one after the other.
    var transfers: [ViewerFiles.State] { lock.withLock { moved } }

    init(_ host: TestHost, identity: Curve25519.KeyAgreement.PrivateKey = .init(), screen: CGSize = CGSize(width: 1179, height: 2556), store: ComputerStore? = nil, opus: Bool = true, isPad: Bool = false,
         at address: String = "127.0.0.1", target: ViewerTarget? = nil, announcedPort: UInt16? = nil, networks: @escaping @Sendable () -> [WakeNetwork] = { [] }, restartLimit: TimeInterval = Wake.restartLimit,
         sockets: CloudWebSocketFactory? = nil, continuousNow: @escaping @Sendable () -> ContinuousClock.Instant = { .now },
         preferences: SessionPreferences? = nil, signer: SessionSigner = .viewer, onPhase: @escaping (SessionLink, LinkState.Phase) -> Void = { _, _ in }) {
        self.store = store ?? ComputerStore(directory: host.folder.appendingPathComponent("viewer-\(UUID().uuidString)"))
        self.target = target ?? ViewerTarget(host: address, port: host.port)
        var setup = SessionLink.Setup(target: self.target, label: "Desk", identity: identity, deviceName: "Test phone", words: DeviceWords(device: "iPhone"))
        setup.isPad = isPad
        setup.signer = signer
        setup.announcedPort = announcedPort
        preferences?.apply(to: &setup, screenFps: 120)
        setup.networks = networks
        setup.continuousNow = continuousNow
        setup.restartLimit = restartLimit
        if let sockets { setup.sockets = sockets }
        downloads = host.folder.appendingPathComponent("received-\(UUID().uuidString)")
        setup.downloads = downloads
        link = SessionLink(setup, store: self.store, screen: screen)
        link.onState = { [weak self] s in
            guard let self else { return }
            let isNew = self.lock.withLock { () -> Bool in
                self.last = s
                if let f = s.files, self.moved.last != f { self.moved.append(f) }
                guard self.all.last != s.phase else { return false }
                self.all.append(s.phase)
                return true
            }
            if isNew { onPhase(self.link, s.phase) }
        }
        link.makeVideo = { [weak self] failed in
            Video({ arrival in
                guard let self else { return }
                let s = self.lock.withLock { self.count += 1; defer { self.pause = 0 }; return self.pause }
                if s > 0 { Thread.sleep(forTimeInterval: s) }
                self.link.shown(decodeUs: 1000, arrival)
            }, failed: failed)
        }
        link.makeSound = { [weak self] _ in Sound(opus: opus) { s in self?.lock.withLock { _ = self?.sounds.insert(s) } } }
        link.onNotice = { [weak self] n, s in self?.lock.withLock { self?.said.append((n, s)) } }
        link.onReceived = { [weak self] u in self?.lock.withLock { self?.came.append(u) } }
        link.log = { [weak self] l in self?.lock.withLock { self?.logged.append(l) } }
        link.onPicture = { [weak self] s, k in self?.lock.withLock { self?.steps.append(s); self?.keys.insert(k) } }
        link.onCursor = { [weak self] c in self?.lock.withLock { self?.arrow.append(c) } }
        link.onStats = { [weak self] s in self?.lock.withLock { self?.numbers = s } }
        link.onPadRumble = { [weak self] id, strong, weak in self?.lock.withLock { self?.shaken.append([id, UInt64(strong), UInt64(weak)]) } }
        link.start()
    }

    /// The next picture takes this long.
    func stall(_ seconds: Double) { lock.withLock { pause = seconds } }

    /// Confirms the code as soon as it is there.
    func pair() -> Bool {
        guard until(10, { self.state.pairing != nil }), let prompt = state.pairing else { return false }
        link.confirmPairing(true, for: prompt)
        return until(10) { self.state.phase == .streaming }
    }

    deinit { link.close() }
}
