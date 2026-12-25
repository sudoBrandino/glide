import Foundation

/// An open microphone. `close` returns when it is closed.
public protocol MicrophoneDevice: AnyObject {
    func close()
}

/// This Mac's microphone for programs on the computer being controlled (docs/PROTOCOL.md §14), in one
/// connection. It is off until somebody here turns it on, and the device is open only while a program over
/// there records. It goes off by itself when this Mac is locked, when another user is at its screen, and when
/// the host doesn't answer. (When this Mac goes to sleep, the connection ends.)
/// The same as windows/src/viewer/microphone.rs, plus the protected screens, which only the Mac shows. Used on the main thread;
/// Sources/glide-host/Viewer/MicrophoneInput.swift has the device.
public final class ViewerMicrophone: @unchecked Sendable {
    /// Bits per second: a voice has all it needs.
    static let bits = 48_000

    public struct Hooks {
        /// Whether macOS lets Glide listen (it asks the first time). Answers on the main thread: nil, or why not.
        public var allowed: (@escaping (String?) -> Void) -> Void
        /// Opens the microphone, on a queue of its own. `hear` takes mono at 48 kHz and when the first sample was
        /// recorded; `failed` why it stopped. Throws a `Problem`.
        public var open: (_ hear: @escaping (UInt64, [Float]) -> Void, _ failed: @escaping (String) -> Void) throws -> MicrophoneDevice
        /// To the host.
        public var send: (ClientMessage) -> Void
        /// False while the connection is stuck: what is heard then isn't sent later.
        public var canSend: () -> Bool
        /// Whether this Mac is locked, or somebody else is at its screen. nil: macOS doesn't say, which counts as locked.
        public var locked: () -> Bool?
        /// While the microphone is on, macOS mustn't slow this app down, also with its window out of sight: it has to
        /// see that this Mac is locked. Called with true, later with false.
        public var awake: (Bool) -> Void
        /// `isOn` or `sign` may have changed, on the main thread; and what to say about it.
        public var changed: (String?) -> Void

        public init(allowed: @escaping (@escaping (String?) -> Void) -> Void,
                    open: @escaping (@escaping (UInt64, [Float]) -> Void, @escaping (String) -> Void) throws -> MicrophoneDevice,
                    send: @escaping (ClientMessage) -> Void, canSend: @escaping () -> Bool, locked: @escaping () -> Bool?, awake: @escaping (Bool) -> Void, changed: @escaping (String?) -> Void) {
            self.allowed = allowed; self.open = open; self.send = send; self.canSend = canSend; self.locked = locked; self.awake = awake; self.changed = changed
        }
    }

    public struct Problem: Error {
        public let text: String
        public init(_ text: String) { self.text = text }
    }

    enum Phase {
        case off
        /// The host hasn't answered yet.
        case asked
        case on, recording
    }

    private let hooks: Hooks
    private let log: (String) -> Void
    /// "the PC".
    private let other: () -> String
    private var offered = false
    private(set) var phase = Phase.off
    /// macOS is asking the person whether Glide may listen.
    private var asking = false
    private var ended = false
    /// See `setBlocked`.
    private var blocked = false
    /// It was turned off here, and the host hasn't said so yet.
    private var offUnanswered = false
    /// What the host was told last: on.
    private var askedOn = false
    /// How long the host may take to answer, and how often to look whether this Mac is locked.
    private let answer: TimeInterval, every: TimeInterval
    /// Somebody here turned it on, for the so-manieth time, then.
    private var clicks = 0, clicked = DispatchTime.now()
    /// What the host may change.
    private var changes = Allowance()
    /// Which recording runs; 0: none. Nothing of one is sent after its end.
    private let recording: Recording

    let queue = DispatchQueue(label: "glide.viewer.microphone", qos: .userInteractive)
    // Only on `queue`:
    private var device: MicrophoneDevice?
    private var opus: OpusOut?
    private var seq: UInt32 = 0

    public init(other: @escaping () -> String, hooks: Hooks, answer: TimeInterval = 10, every: TimeInterval = 0.5, fresh: TimeInterval = 1.5, clock: @escaping () -> ContinuousClock.Instant = { .now }, log: @escaping (String) -> Void = { _ in }) {
        self.other = other
        (self.answer, self.every) = (answer, every)
        recording = Recording(fresh: fresh, clock: clock)
        self.hooks = hooks
        self.log = log
    }

    /// nil: this host takes none.
    public var isOn: Bool? { offered || phase != .off ? phase != .off : nil }

    /// While it is on, for the sign: whether a program listens. From the click on: the host decides when it hears
    /// something, and nobody else would see that it can.
    public var sign: Bool? { phase == .off ? nil : phase == .recording && !blocked }

    /// From the host.
    public func received(_ m: SoundMessage) {
        guard !ended else { return }
        switch m {
        case let .caps(c):
            let offers = c.contains(.microphone)
            guard offers != offered, changes.take(hostTimeMicros()) else { return }
            offered = offers
            // Never on without its switch.
            if !offered, phase != .off { enter(.off, cant) } else { hooks.changed(nil) }
        // The host can't turn it on, and may not know yet that it is off.
        case .micState(.off(why: 0)) where phase == .off: offUnanswered = false
        case .micState(.off) where phase == .off: break
        case .micState where phase == .off:
            // An "on" from here arrived after it was turned off there. Nobody here wants it now.
            guard askedOn || !offUnanswered, changes.take(hostTimeMicros()) else { return }
            offUnanswered = true
            tell(false)
        case .micState(.on): host(.on)
        case .micState(.recording): host(.recording)
        // The answer to "off", and it is on again since: the next answer is about that.
        case .micState(.off(why: 0)) where offUnanswered:
            offUnanswered = false
            host(.asked)
        case let .micState(.off(why)): enter(.off, why == 2 ? "Your microphone was turned off on \(other())." : why == 0 ? Self.isOff + "." : cant)
        case .codec, .micConfig, .micFrame: break
        }
    }

    private static let isOff = "Your microphone is off"

    private func host(_ new: Phase) {
        guard new != phase else { return }
        guard changes.take(hostTimeMicros()) else {
            return turnOff("\(theOther) keeps starting and stopping your microphone. It is off now.")
        }
        // Before the device opens, not only from time to time.
        if new == .recording, !mayStay() { return }
        enter(new, phase == .asked && new == .on ? "Your microphone is on. Programs on \(other()) can use it now." : nil)
    }

    /// Off, and the host is told.
    private func turnOff(_ news: String) {
        guard !ended, phase != .off else { return }
        offUnanswered = true
        enter(.off, news)
        tell(false)
    }

    private func tell(_ on: Bool) {
        askedOn = on
        hooks.send(.sound(.micConfig(on ? AudioConfig(codec: .opus, sampleRate: Opus.rate, channels: 1, frameSamples: UInt16(Opus.frame)) : .off)))
    }

    /// Turns it off when nobody may be here any more, and when the host doesn't answer.
    private func mayStay() -> Bool {
        let because: String, asked = recording.clock()
        switch hooks.locked() {
        case true?: because = "this Mac was locked"
        case nil: because = "Glide can’t tell whether this Mac is locked"
        case false? where phase == .asked && DispatchTime.now() >= clicked + answer: because = "\(other()) doesn’t answer"
        case false?:
            recording.isClear(asked)
            return true
        }
        turnOff("\(Self.isOff), because \(because).")
        return false
    }

    private func look(_ click: Int) {
        DispatchQueue.main.asyncAfter(deadline: .now() + every) { [weak self] in
            guard let self, self.clicks == click, self.phase != .off, self.mayStay() else { return }
            self.look(click)
        }
    }

    private var theOther: String { other().prefix(1).uppercased() + other().dropFirst() }
    private var cant: String { "\(theOther) can’t take a microphone now." }

    /// Somebody here turns it on or off.
    public func toggle() {
        guard let on = isOn, !ended else { return }
        if on { return turnOff(Self.isOff + ".") }
        guard !asking else { return }
        guard !blocked else { return hooks.changed("You can turn your microphone on when the desktop of \(other()) is back.") }
        asking = true
        hooks.allowed { [weak self] problem in
            guard let self else { return }
            self.asking = false
            guard !self.ended, self.offered, self.phase == .off else { return }
            if let problem { return self.hooks.changed(problem) }
            self.clicks += 1
            self.clicked = .now()
            self.enter(.asked)
            self.tell(true)
            self.look(self.clicks)
        }
    }

    /// The PC shows a protected screen, or nobody knows what it shows (§10.5): until that is over nothing is heard here, and
    /// nobody turns it on. What was on goes on after it.
    public func setBlocked(_ on: Bool) {
        guard blocked != on, !ended else { return }
        blocked = on
        guard phase == .recording, on || mayStay() else { return }
        enter(.recording)
    }

    /// The connection is over.
    public func end() {
        ended = true
        offered = false
        enter(.off)
    }

    private func enter(_ new: Phase, _ news: String? = nil) {
        if new != phase { log("microphone: \(new)") }
        if (new == .off) != (phase == .off) { hooks.awake(new != .off) }
        phase = new
        let now = recording.set(new == .recording && !blocked)
        queue.async { self.listen(now) }
        hooks.changed(news)
    }

    // MARK: On `queue`

    private func listen(_ number: UInt64) {
        // (Another order may follow already.)
        let on = number != 0 && recording.isNow(number)
        guard on != (device != nil) else { return }
        guard on else {
            device?.close()
            (device, opus) = (nil, nil)
            return
        }
        do {
            guard let o = OpusOut(channels: 1, bitsPerSecond: Self.bits, voice: true) else { throw Problem("This Mac can’t encode sound.") }
            opus = o
            device = try hooks.open({ [weak self] us, samples in
                self?.queue.async { self?.heard(number, us, samples) }
            }, { [weak self] why in self?.failed(why) })
        } catch {
            opus = nil
            failed((error as? Problem)?.text ?? "This Mac’s microphone doesn’t work.")
        }
    }

    private func failed(_ why: String) {
        DispatchQueue.main.async { self.turnOff(why) }
    }

    private func heard(_ number: UInt64, _ us: UInt64, _ samples: [Float]) {
        guard recording.maySend(number), device != nil, let opus else { return }
        var packets: [OpusOut.Packet] = []
        opus.push(us, samples, to: &packets)
        for p in packets {
            if recording.maySend(number), hooks.canSend() { hooks.send(.sound(.micFrame(seq: seq, captureTimeUs: p.captureUs, data: p.data))) }
            seq &+= 1
        }
    }
}

/// Numbers the recordings, and knows whether they may still be sent, for every thread.
private final class Recording: @unchecked Sendable {
    private let lock = NSLock()
    private var last: UInt64 = 0, now: UInt64 = 0
    /// How long "it isn't locked" counts, and when that was so last. Nothing is sent on an older answer, however late
    /// the next one is: it comes from the main thread, which can be busy.
    private let fresh: Duration
    private var clearAt: ContinuousClock.Instant?

    /// Goes on while this Mac sleeps. Tests have their own.
    let clock: () -> ContinuousClock.Instant

    init(fresh: TimeInterval, clock: @escaping () -> ContinuousClock.Instant) {
        self.fresh = .seconds(fresh)
        self.clock = clock
    }

    func isClear(_ at: ContinuousClock.Instant) { lock.withLock { clearAt = at } }

    func maySend(_ number: UInt64) -> Bool {
        lock.withLock { now == number && clearAt.map { clock() - $0 < fresh } ?? false }
    }

    /// The number of the one that runs from now on, or 0.
    func set(_ on: Bool) -> UInt64 {
        lock.withLock {
            if on, now == 0 { last += 1 }
            now = on ? last : 0
            return now
        }
    }

    func isNow(_ number: UInt64) -> Bool { lock.withLock { now == number } }
}
