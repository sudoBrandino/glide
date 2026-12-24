import Foundation

// The privacy screen (docs/PROTOCOL.md §12.4) without the system's part: when this Mac's own screens are
// black, and that only the viewer who asked for it gets the unlocked desktop back. Everybody else, and every
// other end, finds the Mac locked. The same as windows/src/host/privacy.rs; glide-host/PrivacyHost.swift
// draws it.
//
// It belongs to the host, not to a session: it outlives one for a moment, so that a short interruption
// doesn't show the desktop. A second process locks the Mac if this one dies.

/// Something that happened at the computer.
public enum PrivacyEvent: Equatable, Sendable {
    /// Somebody used the way out.
    case takenBack
    /// The screens aren't all black any more.
    case broken(String)
}

/// What the system does for the privacy screen.
public protocol PrivacyCurtain: AnyObject {
    /// Makes every screen black, or none and says why.
    func cover() -> String?
    func uncover()
    /// Asked ten times a second while it covers.
    func event() -> PrivacyEvent?
    /// Starts locking the computer. Says why it can't.
    func lock() -> String?
    var isLocked: Bool { get }
}

public struct PrivacyMachine {
    /// How long the screens stay black without a session, waiting for the same viewer.
    public static let grace: TimeInterval = 10
    /// The way out always works: if the computer isn't locked by then, the desktop is shown.
    public static let lockLimit: TimeInterval = 5
    public static let tick: TimeInterval = 0.1

    /// Tells the viewer (`PrivacyState`).
    public typealias Tell = (_ on: Bool, _ reason: UInt8) -> Void

    private enum State {
        case off
        /// `alone`: since when no session has been there.
        case on(viewer: Data, alone: TimeInterval?)
        /// Black until the computer is locked. `reason` is for the viewer.
        case locking(until: TimeInterval, reason: UInt8)
    }

    private let curtain: PrivacyCurtain
    private let log: (String) -> Void
    /// Starts the second process. The answer ends it without locking.
    private let startGuard: () -> (() -> Void)?
    private var state = State.off
    /// The session that runs now, if its viewer knows the privacy screen.
    private var session: (id: Int, tell: Tell)?
    private var endGuard: (() -> Void)?

    public init(curtain: PrivacyCurtain, startGuard: @escaping () -> (() -> Void)?, log: @escaping (String) -> Void) {
        self.curtain = curtain; self.startGuard = startGuard; self.log = log
    }

    public var isOff: Bool {
        if case .off = state { return true }
        return false
    }

    public mutating func turnOn(viewer: Data) {
        switch state {
        case .on: tell(true, PrivacyReason.asked)
        case .locking: break  // its end is told
        case .off:
            guard !curtain.isLocked else { tell(false, PrivacyReason.locked); return }
            // Before the desktop is hidden: from then on, dying must lock it.
            endGuard = startGuard()
            if let why = curtain.cover() {
                log("privacy screen: not possible: \(why)")
                releaseGuard()
                tell(false, PrivacyReason.failed)
            } else {
                log("privacy screen: this Mac's screens are black")
                state = .on(viewer: viewer, alone: nil)
                tell(true, PrivacyReason.asked)
            }
        }
    }

    /// The viewer who asked for it wants the desktop back on the screens.
    public mutating func turnOff() {
        switch state {
        case .on: show(PrivacyReason.asked)
        case .off: tell(false, PrivacyReason.asked)
        case .locking: break
        }
    }

    /// Turned off in this Mac's settings.
    public mutating func forbid(now: TimeInterval) { lock(PrivacyReason.notAllowed, now) }

    /// A session of `viewer` offers it.
    public mutating func began(viewer: Data, session id: Int, now: TimeInterval, tell: @escaping Tell) {
        session = (id, tell)
        guard case let .on(v, _) = state else { return }
        if v == viewer {
            state = .on(viewer: v, alone: nil)
            tell(true, PrivacyReason.asked)
        } else {
            lock(PrivacyReason.locked, now)
        }
    }

    /// The end of an older session changes nothing for the one there is now.
    public mutating func ended(session id: Int, now: TimeInterval) {
        guard session?.id == id else { return }
        session = nil
        if case let .on(v, nil) = state { state = .on(viewer: v, alone: now) }
    }

    /// A session is about to start, with any viewer. `able`: it can switch the privacy screen off. False: it
    /// has to wait until this is over.
    public mutating func claim(viewer: Data, able: Bool, now: TimeInterval) -> Bool {
        switch state {
        case .off: return true
        case .locking: return false
        case let .on(v, _):
            if able && v == viewer { return true }
            log("privacy screen: another viewer connects; locking")
            lock(PrivacyReason.locked, now)
            return false
        }
    }

    /// Glide quits, or the Mac goes to sleep: lock, without waiting for the viewer.
    public mutating func finish(now: TimeInterval) { lock(PrivacyReason.locked, now) }

    public mutating func tick(now: TimeInterval) {
        switch state {
        case .off: break
        case let .on(_, alone):
            // Locked by the viewer, a timeout or a policy: the lock protects the desktop now, and whoever
            // signs in at the computer must not end up in front of a black screen.
            if curtain.isLocked { return show(PrivacyReason.locked) }
            switch curtain.event() {
            case .takenBack:
                log("privacy screen: somebody at this Mac takes it back; locking")
                lock(PrivacyReason.endedLocally, now)
            case let .broken(why):
                log("privacy screen: \(why); locking")
                lock(PrivacyReason.failed, now)
            case nil:
                guard let alone, now - alone >= Self.grace else { return }
                log("privacy screen: the viewer is gone; locking")
                lock(PrivacyReason.locked, now)
            }
        case let .locking(until, reason):
            if curtain.isLocked {
                show(reason)
            } else if now >= until {
                log("privacy screen: this Mac isn't locked; showing the desktop anyway")
                show(PrivacyReason.notLocked)
            }
        }
    }

    /// Locks, and shows the screens when that is done.
    private mutating func lock(_ reason: UInt8, _ now: TimeInterval) {
        guard case .on = state else { return }
        if let why = curtain.lock() { log("privacy screen: this Mac couldn't be locked: \(why)") }
        state = .locking(until: now + Self.lockLimit, reason: reason)
    }

    private mutating func show(_ reason: UInt8) {
        curtain.uncover()
        releaseGuard()
        state = .off
        log("privacy screen: ended (reason \(reason))")
        tell(false, reason)
    }

    private mutating func releaseGuard() {
        endGuard?()
        endGuard = nil
    }

    private func tell(_ on: Bool, _ reason: UInt8) { session?.tell(on, reason) }
}

/// What happens to the Mac's own keyboard and mouse while its screens are black.
public struct LocalInputFilter: Sendable {
    public enum Kind: Equatable, Sendable {
        case keyDown(code: Int64), keyRepeat, keyUp(code: Int64), buttonDown(Int64), buttonUp(Int64)
        /// The modifier keys that are down now, as in an event's flags.
        case modifiers(UInt64)
        case other
    }
    public enum Verdict: Equatable, Sendable { case pass, drop, takenBack }

    static let escape: Int64 = 53
    /// Shift, Control, Option, Command, Fn.
    static let modifierBits: UInt64 = 0x009E_0000
    /// Seconds between the two clicks.
    let doubleClick: TimeInterval
    private var lastClick: TimeInterval?
    /// Dropped presses: their release is dropped, too. What was held since before must come up for the
    /// programs that saw it go down.
    private var keys: Set<Int64> = [], buttons: Set<Int64> = []
    private var held: UInt64

    /// `held`: the flags of the modifier keys that are down now.
    public init(doubleClick: TimeInterval, held: UInt64 = 0) {
        self.doubleClick = doubleClick
        self.held = held & Self.modifierBits
    }

    /// `sender`: the process that made the event; 0 = a keyboard or mouse. Only those are ignored, so the
    /// viewer's input and that of the Mac's own programs still work, and never count as the way out.
    public mutating func see(_ kind: Kind, sender: Int64, at now: TimeInterval) -> Verdict {
        guard sender == 0 else { return .pass }
        switch kind {
        case .keyDown(code: Self.escape): return .takenBack
        case let .keyDown(code):
            keys.insert(code)
            return .drop
        case let .keyUp(code): return keys.remove(code) == nil ? .pass : .drop
        case let .buttonDown(b):
            buttons.insert(b)
            guard b == 0 else { return .drop }
            defer { lastClick = now }
            if let l = lastClick, now - l <= doubleClick { return .takenBack }
            return .drop
        case let .buttonUp(b): return buttons.remove(b) == nil ? .pass : .drop
        case let .modifiers(flags):
            let down = flags & Self.modifierBits
            guard down != held, down & ~held == 0 else { return .drop }
            held = down
            return .pass
        case .keyRepeat, .other: return .drop
        }
    }
}

/// The second process: it waits for the end of the first one, and locks the Mac unless it was told that
/// everything is over.
public enum PrivacyGuard {
    public static let argument = "--privacy-guard"
    static let over = UInt8(ascii: ".")

    public static func release(_ to: FileHandle) {
        #if canImport(Darwin)
        _ = fcntl(to.fileDescriptor, F_SETNOSIGPIPE, 1)  // it may be gone already
        #endif
        try? to.write(contentsOf: Data([over]))
        try? to.close()
    }

    /// Returns whether everything was over.
    public static func wait(_ from: FileHandle) -> Bool { (try? from.read(upToCount: 1)) == Data([over]) }
}

/// `pmset -g`: whether macOS wakes for the network ("womp 1"). nil: it doesn't say.
public enum WakeSetting {
    public static func parse(_ pmset: String) -> Bool? {
        for line in pmset.split(whereSeparator: \.isNewline) {
            let w = line.split(whereSeparator: \.isWhitespace)
            if w.count >= 2, w[0] == "womp" { return w[1] != "0" }
        }
        return nil
    }
}
