import Foundation

// The privacy screen (docs/PROTOCOL.md §12.4) without the system's part: when this Mac's own screens are
// black, and that only the viewer who asked for it gets the unlocked desktop back. Everybody else, and every
// other end, finds the Mac locked. The same as windows/src/host/privacy.rs; glide-host/PrivacyHost.swift
// draws it.
//
// It belongs to the host, not to a session: it outlives one for a moment, so that a short interruption
// doesn't show the desktop. A second process locks the Mac if this one dies, and ends this one if it hangs
// while the screens are black. Without that process nothing is hidden.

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
    /// Only starts it: nothing here may wait for a window that hangs.
    func uncover()
    /// The black is really gone.
    var isGone: Bool { get }
    /// Asked ten times a second while it covers.
    func event() -> PrivacyEvent?
    /// Starts locking the computer, and doesn't wait for it. `again`: how often that was tried already
    /// without success; then in another way.
    func lock(again: Int)
    /// Nobody gets to the desktop without signing in. A screen saver that a click ends isn't that.
    var isLocked: Bool { get }
    /// The lock screen covers every display, or fades in there. Asked only while the computer is locked.
    var lockShows: Bool { get }
    /// A reason not to start at all (`PrivacyReason`).
    var refusal: UInt8? { get }
}

/// The second process, seen from here. Nothing in it waits.
public protocol PrivacyWatcher: AnyObject {
    var isAlive: Bool { get }
    /// The screens are black, and this process works.
    func beat()
    /// The black must be gone within `PrivacyGuard.gone`.
    func going()
    /// Everything is over: it ends without locking.
    func over()
}

/// What only the main thread may do, in the order it was asked for. It also gets done while the main thread itself
/// waits for what comes of it: when Glide quits, or the Mac goes to sleep.
public final class MainWork: @unchecked Sendable {
    public static let shared = MainWork()
    private let lock = NSLock()
    private var todo: [() -> Void] = []

    public init() {}

    public func add(_ f: @escaping () -> Void) {
        lock.withLock { todo.append(f) }
        DispatchQueue.main.async { [self] in doAll() }
    }

    /// False: `over` didn't come within `limit`. Any thread. What was added before `over` is done then, if this is
    /// the main thread.
    public func wait(for over: DispatchSemaphore, limit: TimeInterval) -> Bool {
        let end = DispatchTime.now() + limit
        guard Thread.isMainThread else { return over.wait(timeout: end) == .success }
        while true {
            let came = over.wait(timeout: min(.now() + 0.01, end)) == .success
            doAll()
            if came { return true }
            if DispatchTime.now() >= end { return false }
        }
    }

    private func next() -> (() -> Void)? { lock.withLock { todo.isEmpty ? nil : todo.removeFirst() } }
    private func doAll() { while let f = next() { f() } }
}

/// How long the black stays after the Mac is locked. macOS says "locked" before the lock screen is there: in a
/// virtual Mac the desktop was in plain sight for up to a second in between.
public struct LockScreenWait {
    /// From when `lockShows` is true until nothing of the desktop shows through: the lock screen fades in.
    static let fades: TimeInterval = 0.5
    /// If the lock screen can't be found: so long after the Mac was locked. The black isn't left on it.
    static let longest: TimeInterval = 2

    public enum Step: Equatable, Sendable {
        case notLocked, drawing
        /// The black may go: the lock screen is there, or somebody signed in meanwhile.
        case over
    }
    private var locked: TimeInterval?, shown: TimeInterval?

    public init() {}

    public mutating func look(isLocked: Bool, shows: () -> Bool, now: TimeInterval) -> Step {
        guard isLocked else { return locked == nil ? .notLocked : .over }
        let since = locked ?? now
        locked = since
        shown = shows() ? shown ?? now : nil
        return now - since >= Self.longest || shown.map { now - $0 >= Self.fades } ?? false ? .over : .drawing
    }
}

public struct PrivacyMachine {
    /// How long the screens stay black without a session, waiting for the same viewer.
    public static let grace: TimeInterval = 10
    /// The way out always works: if the computer isn't locked by then, the desktop is shown.
    public static let lockLimit: TimeInterval = 5
    /// If it isn't locked after so long, it is tried again in another way.
    static let lockAgain: TimeInterval = 1.5
    public static let tick: TimeInterval = 0.1
    /// How often the second process hears that this one still works.
    static let beat: TimeInterval = 1
    /// If the black isn't gone by then, this process ends itself: the second one, which may lock the Mac
    /// first, had its time.
    static let giveUp: TimeInterval = 12
    /// After somebody at the computer took it back, no viewer can hide it for so long.
    public static let leftAlone: TimeInterval = 600
    /// A second process that lasted no longer than this isn't started again.
    static let guardLasts: TimeInterval = 10

    /// Tells the viewer (`PrivacyState`).
    public typealias Tell = (_ on: Bool, _ reason: UInt8) -> Void
    /// The same for the host's organization, once when the screens go black and once when that is over, also
    /// if the session ended before.
    public typealias Note = (_ on: Bool, _ reason: UInt8) -> Void

    private enum State {
        case off
        /// `alone`: since when no session has been there.
        case on(viewer: Data, alone: TimeInterval?)
        /// Black until the computer is locked and shows its lock screen. `reason` is for the viewer.
        case locking(since: TimeInterval, tries: Int, reason: UInt8)
        /// Locked, or allowed to be seen. Off once the black is really gone.
        case going(since: TimeInterval, reason: UInt8)
    }

    private let curtain: PrivacyCurtain
    private let log: (String) -> Void
    private let startGuard: () -> PrivacyWatcher?
    /// Ends this process, and the black with it.
    private let die: () -> Void
    private var state = State.off
    /// Of `locking`.
    private var lockScreen = LockScreenWait()
    /// The session that runs now, if its viewer knows the privacy screen.
    private var session: (id: Int, tell: Tell, note: Note)?
    /// Of the sessions that had the screens black: the one that asked for it, and those in which its viewer
    /// came back.
    private var notes: [Note] = []
    /// When somebody at the computer last took it back.
    private var takenBack: TimeInterval?
    /// Since when it runs.
    private var watcher: (it: PrivacyWatcher, since: TimeInterval)?
    private var beaten: TimeInterval?

    public init(curtain: PrivacyCurtain, startGuard: @escaping () -> PrivacyWatcher?, die: @escaping () -> Void, log: @escaping (String) -> Void) {
        self.curtain = curtain; self.startGuard = startGuard; self.die = die; self.log = log
    }

    public var isOff: Bool {
        if case .off = state { return true }
        return false
    }

    /// Nothing is protected by the black any more: whoever waited for that may go on.
    public var isOver: Bool {
        switch state {
        case .off, .going: return true
        case .on, .locking: return false
        }
    }

    public mutating func turnOn(viewer: Data, now: TimeInterval) {
        switch state {
        case .on, .locking, .going: break  // it knows that already, or its end is told
        case .off:
            if let t = takenBack, now - t < Self.leftAlone {
                log("privacy screen: refused: somebody at this Mac took it back a short while ago")
                return tell(false, PrivacyReason.takenBack)
            }
            guard !curtain.isLocked else { return tell(false, PrivacyReason.locked) }
            if let no = curtain.refusal {
                log("privacy screen: refused (reason \(no))")
                return tell(false, no)
            }
            // Before the desktop is hidden: from then on, dying must lock it.
            guard guardAgain(now) else {
                log("privacy screen: not possible: nothing would lock this Mac if Glide crashed")
                return tell(false, PrivacyReason.noGuard)
            }
            if let why = curtain.cover() {
                log("privacy screen: not possible: \(why)")
                show(PrivacyReason.failed, now)
            } else {
                log("privacy screen: this Mac's screens are black")
                state = .on(viewer: viewer, alone: nil)
                noteBlack()
                tell(true, PrivacyReason.asked)
            }
        }
    }

    private mutating func guardAgain(_ now: TimeInterval) -> Bool {
        watcher = startGuard().map { ($0, now) }
        beaten = nil
        return watcher != nil
    }

    /// The second process is there, or is again. False: nothing would lock the Mac any more.
    private mutating func guarded(_ now: TimeInterval) -> Bool {
        guard let w = watcher else { return false }
        if w.it.isAlive {
            if beaten.map({ now - $0 >= Self.beat }) ?? true {
                beaten = now
                w.it.beat()
            }
            return true
        }
        log("privacy screen: the second process ended")
        watcher = nil
        return now - w.since > Self.guardLasts && guardAgain(now)
    }

    /// The viewer who asked for it wants the desktop back on the screens.
    public mutating func turnOff(now: TimeInterval) {
        guard case .on = state else { return }
        if event(now) == .takenBack { lock(PrivacyReason.endedLocally, now) } else { show(PrivacyReason.asked, now) }
    }

    /// Turned off in this Mac's settings.
    public mutating func forbid(now: TimeInterval) { lock(PrivacyReason.notAllowed, now) }

    /// A session of `viewer` offers it.
    public mutating func began(viewer: Data, session id: Int, now: TimeInterval, note: @escaping Note = { _, _ in }, tell: @escaping Tell) {
        session = (id, tell, note)
        guard case let .on(v, _) = state else { return }
        if v == viewer {
            state = .on(viewer: v, alone: nil)
            noteBlack()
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
        case .off, .going: return true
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
            let event = event(now)
            // Locked by the viewer, a timeout or a policy: the lock protects the desktop now, and whoever
            // signs in at the computer must not end up in front of a black screen.
            // Locked once more by Glide: a macOS that doesn't say so may only show a screen saver.
            if curtain.isLocked { return lock(event == .takenBack ? PrivacyReason.endedLocally : PrivacyReason.locked, now) }
            switch event {
            case .takenBack:
                log("privacy screen: somebody at this Mac takes it back; locking")
                lock(PrivacyReason.endedLocally, now)
            case let .broken(why):
                log("privacy screen: \(why); locking")
                lock(PrivacyReason.failed, now)
            case nil:
                if let alone, now - alone >= Self.grace {
                    log("privacy screen: the viewer is gone; locking")
                    lock(PrivacyReason.locked, now)
                } else if !guarded(now) {
                    log("privacy screen: nothing would lock this Mac if Glide crashed; locking")
                    lock(PrivacyReason.noGuard, now)
                }
            }
        case let .locking(since, tries, reason):
            _ = guarded(now)
            _ = event(now)
            let isLocked = curtain.isLocked
            let step = lockScreen.look(isLocked: isLocked, shows: { curtain.lockShows }, now: now)
            if step == .over || step == .drawing && now - since >= Self.lockLimit {
                // Somebody signed in meanwhile: nobody may think that it is still locked.
                show(isLocked ? reason : PrivacyReason.notLocked, now)
            } else if step == .drawing {
                break
            } else if now - since >= Self.lockLimit {
                log("privacy screen: this Mac is NOT locked; showing the desktop anyway")
                show(PrivacyReason.notLocked, now)
            } else if now - since >= Self.lockAgain * Double(tries) {
                log("privacy screen: not locked yet; trying again")
                curtain.lock(again: tries)
                state = .locking(since: since, tries: tries + 1, reason: reason)
            }
        case .going: seeItGone(now)
        }
    }

    private mutating func noteBlack() {
        guard let note = session?.note else { return }
        note(true, PrivacyReason.asked)
        notes.append(note)
    }

    /// What happened at the Mac. That somebody takes it back is remembered here, whatever else ends the
    /// privacy screen in the same moment.
    private mutating func event(_ now: TimeInterval) -> PrivacyEvent? {
        let e = curtain.event()
        if e == .takenBack { takenBack = now }
        return e
    }

    /// Locks, and shows the screens when that is done.
    private mutating func lock(_ reason: UInt8, _ now: TimeInterval) {
        guard case .on = state else { return }
        curtain.lock(again: 0)
        lockScreen = LockScreenWait()
        state = .locking(since: now, tries: 1, reason: reason)
    }

    private mutating func show(_ reason: UInt8, _ now: TimeInterval) {
        watcher?.it.going()
        curtain.uncover()
        state = .going(since: now, reason: reason)
        seeItGone(now)
    }

    private mutating func seeItGone(_ now: TimeInterval) {
        guard case let .going(since, reason) = state else { return }
        if curtain.isGone {
            watcher?.it.over()
            watcher = nil
            state = .off
            log("privacy screen: ended (reason \(reason))")
            notes.forEach { $0(false, reason) }
            notes = []
            tell(false, reason)
        } else if now - since >= Self.giveUp {
            log("privacy screen: the black doesn't go away; ending Glide")
            die()
        }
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

    /// The process that types and clicks for the viewer.
    private let glide: Int64

    /// `held`: the flags of the modifier keys that are down now.
    public init(doubleClick: TimeInterval, glide: Int64, held: UInt64 = 0) {
        self.doubleClick = doubleClick
        self.glide = glide
        self.held = held & Self.modifierBits
    }

    /// `sender`: the process that made the event; 0 = a keyboard or mouse. Only those are ignored. What other
    /// programs press goes on, but their Esc and double-click are a way out as well: they may only pass on
    /// what somebody pressed at this Mac. The viewer's input never counts.
    public mutating func see(_ kind: Kind, sender: Int64, at now: TimeInterval) -> Verdict {
        if sender == glide { return .pass }
        if sender != 0 {
            switch kind {
            case .keyDown(code: Self.escape): return .takenBack
            case .buttonDown(0): return clicked(now) ? .takenBack : .pass
            default: return .pass
            }
        }
        switch kind {
        case .keyDown(code: Self.escape): return .takenBack
        case let .keyDown(code):
            keys.insert(code)
            return .drop
        case let .keyUp(code): return keys.remove(code) == nil ? .pass : .drop
        case let .buttonDown(b):
            buttons.insert(b)
            return b == 0 && clicked(now) ? .takenBack : .drop
        case let .buttonUp(b): return buttons.remove(b) == nil ? .pass : .drop
        case let .modifiers(flags):
            let down = flags & Self.modifierBits
            guard down != held, down & ~held == 0 else { return .drop }
            held = down
            return .pass
        case .keyRepeat, .other: return .drop
        }
    }

    /// Whether this was the second click of two.
    private mutating func clicked(_ now: TimeInterval) -> Bool {
        defer { lastClick = now }
        return lastClick.map { now - $0 <= doubleClick } ?? false
    }
}

/// What the second process hears from the first one, and what it makes of it. The same as in
/// windows/src/host/privacy.rs.
public enum PrivacyGuard {
    public static let argument = "--privacy-guard"
    /// It says this once it watches.
    public static let ready = UInt8(ascii: "+")
    public static let beats = UInt8(ascii: "b"), going = UInt8(ascii: "g"), over = UInt8(ascii: ".")
    /// The first time it may take longer: until the screens are black, which can be more than ten seconds.
    public static let first: TimeInterval = 20
    /// It hasn't heard `beats` for so long: the first one hangs.
    public static let hung: TimeInterval = 10
    /// The black has to be gone by then, or the second process ends the one that draws it.
    public static let gone: TimeInterval = 3

    public enum End: Equatable, Sendable {
        /// It was told that everything is over.
        case over
        /// The first process is gone, and the black with it.
        case died
        /// The first process is there, but it hangs, or its black doesn't go away.
        case hangs
    }

    /// `next`: the next byte, nil at the end of the pipe. It runs on a thread of its own.
    public static func listen(first: TimeInterval = first, hung: TimeInterval = hung, gone: TimeInterval = gone, next: @escaping () -> UInt8?) -> End {
        final class Heard: @unchecked Sendable {
            let lock = NSLock(), more = DispatchSemaphore(value: 0)
            var all: [UInt8?] = []
        }
        let heard = Heard()
        Thread.detachNewThread {
            while true {
                let b = next()
                heard.lock.withLock { heard.all.append(b) }
                heard.more.signal()
                if b == nil { return }
            }
        }
        var limit = first
        while true {
            guard heard.more.wait(timeout: .now() + limit) == .success else { return .hangs }
            switch heard.lock.withLock({ heard.all.removeFirst() }) {
            case beats: limit = hung
            case Self.going: limit = gone
            case over: return .over
            default: return .died
            }
        }
    }

    /// Locks the Mac, in every way there is. Not waited for longer than the way out allows. `shows`: also waits for
    /// the lock screen (`PrivacyCurtain.lockShows`). nil: the black is gone already.
    public static func lock(isLocked: () -> Bool, shows: (() -> Bool)?, _ lock: @escaping @Sendable (Int) -> Void) {
        let since = DispatchTime.now().uptimeNanoseconds
        var tries = 0, screen = LockScreenWait()
        while true {
            let t = Double(DispatchTime.now().uptimeNanoseconds - since) / 1e9
            let step = screen.look(isLocked: isLocked(), shows: shows ?? { false }, now: t)
            if step == .over || step == .drawing && shows == nil || t >= PrivacyMachine.lockLimit { return }
            if step == .notLocked, t >= PrivacyMachine.lockAgain * Double(tries) {
                let n = tries
                Thread.detachNewThread { lock(n) }
                tries += 1
            }
            Thread.sleep(forTimeInterval: 0.02)
        }
    }
}

/// `sysadminctl -screenLock status`: when macOS asks for the password after locking.
public enum PasswordAfterLock: Equatable, Sendable {
    case atOnce, after(seconds: Double), never

    /// nil: it doesn't say.
    public static func parse(_ said: String) -> PasswordAfterLock? {
        let s = said.lowercased()
        guard let at = s.range(of: "screenlock ") else { return nil }
        let words = s[at.upperBound...].split(whereSeparator: \.isWhitespace)
        if words.starts(with: ["is", "off"]) { return .never }
        guard words.starts(with: ["delay", "is"]), words.count > 2 else { return nil }
        if words[2] == "immediate" { return .atOnce }
        return Double(words[2]).map { $0 == 0 ? .atOnce : .after(seconds: $0) }
    }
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
