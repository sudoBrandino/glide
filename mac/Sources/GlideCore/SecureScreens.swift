import CryptoKit
import Foundation

/// Whether this build offers a PC to show its administrator prompts and lock screen (caps bit 23).
/// Packaged Mac viewers advertise support. Access still requires separate setup with the PC's broker.
/// GlideKit shares this file with the Mac. Never enable the offer for iOS.
public enum SecureScreensRelease {
    #if os(macOS) && GLIDE_SECURE_SCREENS
    public static let offered = true
    public static let checkArgument = "--check-secure-screens"
    #else
    public static let offered = false
    #endif

    /// An Away tunnel can switch between a direct path and a relay during the session.
    public static func offers(managed: Bool, away: Bool) -> Bool { offered && !managed && !away }
}

/// Failed pairings with one PC's broker (docs/PROTOCOL.md §10.3 rule 5). Kept with the PC's normal
/// pinned key, not with the broker's, which an attacker can change with every attempt. Saved before
/// msg3 goes out, so that neither a restart of the app nor *Forget* gives a free attempt.
public struct SecurePairingLimit: Codable, Equatable, Sendable {
    public static let attempts = 3
    public static let pause: TimeInterval = 600

    public private(set) var failed = 0
    public private(set) var blockedUntil: Date?

    public init() {}

    /// How long pairing is still refused.
    public func blocked(_ now: Date) -> TimeInterval? {
        guard let left = blockedUntil?.timeIntervalSince(now) else { return nil }
        // More than the pause: this computer's clock was set back.
        return left > 0 && left <= Self.pause ? left : nil
    }

    /// An attempt starts. It counts as failed until `succeeded`.
    public mutating func attempt(_ now: Date) {
        if blockedUntil != nil, blocked(now) == nil { self = Self() }
        failed += 1
        ended(now)
    }

    /// The attempt is over without success: the pause counts from here.
    public mutating func ended(_ now: Date) {
        if failed >= Self.attempts { blockedUntil = now.addingTimeInterval(Self.pause) }
    }

    public mutating func succeeded() { self = Self() }
}

/// The viewer's side of secure screens for one session with a Windows PC (docs/PROTOCOL.md §10):
/// keeps the inner connection, and says whether the normal session may be used. Sans-IO, with the
/// time passed in; not thread-safe.
///
/// With a stored broker key the normal session stays blocked until the *broker* says, on the
/// current inner connection, that the PC shows its desktop. Nothing that the ordinary Glide on the
/// PC says or does can open it.
public final class SecureScreens {
    /// What the session has to do, in this order.
    public enum Out: Equatable, Sendable {
        // Outer messages (§10.1).
        case open(UInt32)
        case data(UInt32, Data)
        case close(UInt32, UInt8)
        /// The normal session was just blocked: send one `ReleaseAll` there, take its picture away,
        /// and announce no clipboard contents or files until `unblocked`.
        case blocked
        /// Normal pictures and the clipboard again. Only what is copied from now on counts.
        case unblocked
        /// Send the release of this key in the normal session.
        case release(UInt16)
        /// Take the secure picture away.
        case clearPicture
        case video(width: Int, height: Int)
        case frame(prompt: UInt64, id: UInt32, keyframe: Bool, data: Data)
        /// Save it now: an attempt to pair is about to start, or succeeded.
        case limit(SecurePairingLimit)
        /// For the overlay: something changed.
        case changed
    }

    /// Why there is no inner connection.
    public enum Missing: Equatable, Sendable {
        /// The connection broke and is being made again.
        case reconnecting
        /// The PC doesn't offer secure screens any more. The way out is *Forget*.
        case notOffered
        case versions
        /// The broker has another key than the stored one. The way out is *Forget*.
        case otherKey
        /// The PC doesn't know this viewer any more: pair again.
        case unknownHere
        case refused(UInt8)
    }

    public enum Pairing: Equatable, Sendable {
        case connecting
        /// Type this code at the PC.
        case typing(UInt32)
        /// Press Ctrl+Alt+Del on the PC: does it show this code?
        case comparing(UInt32)
        case saving
        case done
        case failed(SecureLink.End)
        /// Too many failed attempts.
        case refused(TimeInterval)
    }

    public enum Shows: Equatable, Sendable {
        /// Nothing to add: §3.7 applies. `continued`: after *Continue without it*, where `HostState`
        /// counts, but with access 0 for the screens 1 to 3.
        case normal(continued: Bool)
        case desktop
        case screen(SecureScreen)
        /// This viewer may use the screen, but the PC sends no picture of it yet. It does that while somebody may
        /// be typing there, or while the field isn't empty.
        case waiting(SecureScreen)
        /// `button`: offer *Continue without it*.
        case missing(Missing, button: Bool)
        /// A gap that is still too short to show.
        case shortGap
    }

    static let quietGap: TimeInterval = 1
    static let longGap: TimeInterval = 5
    static let waits: [TimeInterval] = [0, 1, 2, 5]
    static let laterWaits: TimeInterval = 10
    static let lasted: TimeInterval = 60
    /// So long without the first picture of a screen until the viewer says why.
    static let noPicture: TimeInterval = 2
    /// The PC takes `ShowSignIn` only this often.
    static let signInAgain: TimeInterval = 2
    /// The PC refuses input with a challenge that it sent longer ago than this.
    static let fresh: TimeInterval = 2

    private let identity: Curve25519.KeyAgreement.PrivateKey
    private let name: String
    public private(set) var storedKey: Data?
    private let store: (Data) -> Bool
    public private(set) var limit: SecurePairingLimit

    private var out: [Out] = []
    /// The PC sent `SecureCaps` with a version that this viewer knows.
    private var offered = false
    /// Whether this PC can be set up.
    public var isOffered: Bool { offered }
    /// The hint in `SecureCaps`: the set-up window is open.
    public private(set) var windowOpen = false
    private var otherVersion = false

    /// For the setup guide only. Silence can mean that the Windows services haven't started yet.
    /// Even when the PC reports an open window, only the inner connection can prove it.
    public enum SetupStatus: Equatable, Sendable {
        case waiting, windowClosed, windowOpen, versions
    }

    public var setupStatus: SetupStatus {
        if otherVersion { return .versions }
        guard isOffered else { return .waiting }
        return windowOpen ? .windowOpen : .windowClosed
    }

    private var link: SecureLink?
    private var conn: UInt32 = 0
    /// The inner connection that there is now.
    public var connection: UInt32? { link == nil ? nil : conn }
    private var runningSince: TimeInterval = 0
    private var attempts = 0
    private var retryAt: TimeInterval?
    /// Set after an AuthResult or a changed key: no new connection by itself.
    private var halted: Missing?
    private var continued = false
    private var gapSince: TimeInterval
    private var blocked = false

    public private(set) var screen: SecureScreen?
    public private(set) var pairing: Pairing?
    public private(set) var gate = SecureInputGate()
    /// The newest one, and when it arrived.
    private var challenge: (Data, at: TimeInterval)?
    /// When the bytes that are being read arrived.
    private var arrived: TimeInterval = 0
    private var hasVideo = false
    /// A keyframe of the current prompt has arrived.
    private var hasKeyframe = false
    /// The current prompt's picture is on screen.
    private var drawn = false
    /// Its window can be seen, at least in part.
    private var visible = true
    /// The first picture of this prompt was drawn while nobody could see it.
    private var unseen: UInt32?
    /// When the current prompt came up.
    private var promptSince: TimeInterval = 0
    /// The PC dropped input: the number that it waits for.
    private var dropped: UInt32?
    private var tooOld = 0
    /// Two "too old" in a row: the connection is too slow for this screen.
    public var isTooSlow: Bool { tooOld >= 2 }
    /// Some input didn't arrive: clear the field and try again.
    public private(set) var inputLost = false
    /// Something was typed for this screen, and no Enter has sent it off.
    private var unfinished = false
    /// The protected connection ended while a screen was up that takes input, and that screen isn't back yet.
    private var cutOff = false
    /// Too many tries without an unlock: until then the PC takes no keys or clicks from here.
    private var waitUntil: TimeInterval?
    /// How long that still is, in seconds.
    public private(set) var waitLeft: Int?
    private var signInAsked: TimeInterval?
    /// The latest `LockResult` said that the PC couldn't be locked.
    public private(set) var couldNotLock = false

    /// `storedKey`: this PC's broker, if it was set up. `store` saves a new one and says whether that
    /// worked.
    public init(identity: Curve25519.KeyAgreement.PrivateKey, name: String, storedKey: Data?, limit: SecurePairingLimit,
                now: TimeInterval, store: @escaping (Data) -> Bool) {
        self.identity = identity
        self.name = name
        self.storedKey = storedKey
        self.limit = limit
        self.store = store
        gapSince = now
        update(now)
    }

    public func take() -> [Out] { defer { out = [] }; return out }

    // MARK: From the outer session

    /// `SecureCaps`. It is a hint: it can start a connection, never open anything.
    public func caps(version: UInt8, flags: UInt8, now: TimeInterval) {
        otherVersion = version != 1
        offered = !otherVersion
        windowOpen = offered && flags & 1 != 0
        if offered, link == nil, retryAt == nil { retryAt = now }
        advance(now)
        out.append(.changed)
    }

    /// `arrived`: when this computer got them, if that was earlier.
    public func data(_ c: UInt32, _ bytes: Data, arrived: TimeInterval? = nil, now: TimeInterval) {
        guard c == conn, let link else { return }
        self.arrived = min(arrived ?? now, now)
        do {
            for e in try link.receive(bytes, now: now) { event(e, now) }
        } catch let f as SecureLink.Failed {
            for e in f.before { event(e, now) }
            ended(f.end, now, tell: 3)
        } catch { ended(.broken, now, tell: 3) }
        update(now)
    }

    /// `SecureClose`. The reason comes from the ordinary Glide on the PC, so it changes nothing.
    public func closed(_ c: UInt32, now: TimeInterval) {
        guard c == conn, link != nil else { return }
        ended(.dropped, now, tell: nil)
        update(now)
    }

    /// Call it at least ten times a second while there is a session. `down`: macOS reports a key or
    /// a mouse button as down.
    public func tick(_ now: TimeInterval, down: Bool = false) {
        gate.tick(now, down: down)
        advance(now)
    }

    private func advance(_ now: TimeInterval) {
        if let end = link?.tick(now) { ended(end, now, tell: 0) }
        if link == nil, !continued, halted == nil, offered, storedKey != nil, pairing == nil || isPairingOver, let t = retryAt, now >= t {
            retryAt = nil
            connect(pairing: false, now)
        }
        update(now)
        countDown(now)
        sayDropSeen(now)
    }

    private func countDown(_ now: TimeInterval) {
        if let t = waitUntil, now >= t { waitUntil = nil }
        let left = waitUntil.map { Int(($0 - now - 0.001).rounded(.up)) }
        guard left != waitLeft else { return }
        waitLeft = left
        out.append(.changed)
    }

    /// Only after the pause, never at once: nothing may arrive behind a missing letter.
    private func sayDropSeen(_ now: TimeInterval) {
        guard let n = dropped, gate.isOpen(now) else { return }
        dropped = nil
        send(.dropSeen(n))
    }

    // MARK: From the person

    /// Pairs with the PC's broker. One click, one attempt (§10.3 rule 4).
    public func pair(now: TimeInterval, date: Date) {
        if let left = limit.blocked(date) { pairing = .refused(left) } else if offered {
            if link != nil { ended(.dropped, now, tell: 0) }
            pairing = .connecting
            pairingStart = (now, date)
            connect(pairing: true, now)
        } else {
            pairing = .failed(.dropped)
        }
        update(now)
        out.append(.changed)
    }

    private var pairingStart = (now: TimeInterval(0), date: Date.distantPast)

    private var isPairingOver: Bool {
        switch pairing {
        case .done, .failed, .refused: return true
        default: return false
        }
    }

    /// The answer to "does the PC show the same code?". Also `false` to stop.
    public func confirm(_ same: Bool, now: TimeInterval) {
        guard let link, case .comparing = pairing else { return }
        let r = link.confirm(same, now: now) { key in
            guard store(key) else { return false }
            storedKey = key
            // From here on this PC has a broker that has to say when its desktop is up.
            (halted, continued) = (nil, false)
            return true
        }
        if let s = r.send { out.append(.data(conn, s)) }
        if let end = r.end { ended(end, now, tell: 0) } else { pairing = .saving }
        update(now)
        out.append(.changed)
    }

    /// Stops a pairing that is running.
    public func stopPairing(now: TimeInterval) {
        if case .comparing = pairing { return confirm(false, now: now) }
        guard pairing != nil, !isPairingOver, link != nil else { return }
        ended(.notConfirmed, now, tell: 0)
        update(now)
    }

    /// *Continue without it*: valid until this outer session ends.
    public func continueWithout(now: TimeInterval) {
        guard case .missing(_, button: true) = shows(now) else { return }
        if link != nil { ended(.dropped, now, tell: 0) }
        continued = true
        update(now)
        out.append(.changed)
    }

    /// *Forget* in the settings for this PC, after its key was deleted there. The failed attempts stay.
    public func forget(now: TimeInterval) {
        if link != nil { ended(.dropped, now, tell: 0) }
        (storedKey, halted, continued, pairing) = (nil, nil, false, nil)
        update(now)
        out.append(.changed)
    }

    // MARK: Input

    /// Whether to send this in the normal session. Input for a secure screen is sent here. `happened`, here and
    /// below: the time of the event, if this app got to it only later. The pause goes by that. Everything else
    /// goes by `now`: an old event must not make a challenge look newer.
    public func key(_ usage: UInt16, down: Bool, capsLetter: Bool = false, happened: TimeInterval? = nil, now: TimeInterval) -> Bool {
        let letter = down && !(0xE0 ... 0xE7).contains(usage)
        // Not a key that is still held from before the clock.
        if letter, !gate.isDown(usage) { showSignIn(now: now) }
        if letter, cutOff { unfinished = true }
        return route(happened, now) { $0.key(usage, down: down, capsLetter: capsLetter, now: $1) }
    }

    public func button(_ b: UInt8, down: Bool, at p: SecureInputGate.Point, happened: TimeInterval? = nil, now: TimeInterval) -> Bool {
        if down { showSignIn(now: now) }
        return route(happened, now) { $0.button(b, down: down, at: p, now: $1) }
    }

    public func moved(to p: SecureInputGate.Point, happened: TimeInterval? = nil, now: TimeInterval) -> Bool {
        route(happened, now) { $0.moved(to: p, now: $1) }
    }

    public func wheel(_ dy: Double, at p: SecureInputGate.Point, happened: TimeInterval? = nil, now: TimeInterval) -> Bool {
        route(happened, now) { $0.wheel(dy, at: p, now: $1) }
    }

    public func secureAttention(now: TimeInterval) {
        guard screen?.kind == .lock else { return }
        _ = route(nil, now) { $0.secureAttention($1) }
    }

    /// The PC shows the clock of its lock screen, and the person wants the sign-in field: any new key press
    /// or click does this. The key itself never goes out: there is no input without a picture.
    public func showSignIn(now: TimeInterval) {
        guard storedKey != nil, !continued, link?.isRunning == true, screen?.why == .clock,
              signInAsked.map({ now - $0 >= Self.signInAgain }) ?? true else { return }
        signInAsked = now
        send(.showSignIn)
    }

    /// A window of this session got the keyboard, or it went elsewhere.
    public func keyboard(here: Bool, now: TimeInterval) { gate.keyboard(here: here, now: now) }

    /// The window lost the keyboard and the mouse.
    public func forgetHeld(now: TimeInterval) { gate.forgetHeld(now) }

    private func route(_ happened: TimeInterval?, _ now: TimeInterval, _ f: (inout SecureInputGate, TimeInterval) -> SecureInputGate.Route) -> Bool {
        guard storedKey != nil, !continued else { return true }
        let event = min(happened ?? now, now)
        sayDropSeen(event)
        let held = gate.heldBack
        defer { if held != gate.heldBack { out.append(.changed) } }
        switch f(&gate, event) {
        case .drop: return false
        case .normal: return !blocked
        case let .secure(prompt, input):
            guard dropped == nil, screen?.prompt == prompt, screen?.access == .control else { return false }
            if let waitUntil, now < waitUntil {
                if case .pointer = input {} else { return false }
            }
            guard let challenge, now - challenge.at <= Self.fresh else {
                // The PC's part for this screen has gone quiet: the picture may be an old one. As if it had
                // dropped this input, but it didn't get it, so there is no number to wait for.
                if case .pointer = input { return false }
                inputLost = true
                gate.restart(now)
                out.append(.changed)
                return false
            }
            inputLost = false
            if case let .keyPress(usage, _) = input { unfinished = usage != 0x28 && usage != 0x58 }
            send(.input(challenge: challenge.0, prompt: prompt, input))
            return false
        }
    }

    // MARK: Pictures

    /// The first picture of this prompt is on screen. Later ones don't matter.
    public func shown(prompt: UInt64, id: UInt32, now: TimeInterval) {
        guard let screen, screen.prompt == prompt, prompt != 0, hasKeyframe, !drawn else { return }
        guard visible else { return unseen = id }
        (drawn, unseen) = (true, nil)
        send(.shown(prompt: prompt, id: id))
        update(now)
    }

    /// Whether the window with the picture can be seen. While it can't, nothing counts as drawn, and no input goes there.
    public func seen(_ yes: Bool, now: TimeInterval) {
        guard yes != visible else { return }
        visible = yes
        if yes, let unseen, let screen { shown(prompt: screen.prompt, id: unseen, now: now) }
        update(now)
    }

    /// The decoder lost its place.
    public func needKeyframe() {
        guard let screen, screen.prompt != 0 else { return }
        send(.needKeyframe(prompt: screen.prompt))
    }

    // MARK: State

    /// Normal pictures, input and clipboard may be used (input after the pause, `gate`).
    public var isNormalOpen: Bool { !blocked }

    public func shows(_ now: TimeInterval) -> Shows {
        guard storedKey != nil, !continued else { return .normal(continued: storedKey != nil && continued) }
        if let screen, link?.isRunning == true {
            if screen.kind == .desktop { return .desktop }
            return screen.access != .none && !drawn && now - promptSince >= Self.noPicture ? .waiting(screen) : .screen(screen)
        }
        if let halted { return .missing(halted, button: true) }
        let gap = now - gapSince
        if gap < Self.quietGap { return .shortGap }
        let why: Missing = otherVersion ? .versions : offered ? .reconnecting : .notOffered
        return .missing(why, button: gap >= Self.longGap)
    }

    /// What the PC's `HostState` (§3.7) means here. With a stored key it doesn't count, because the ordinary
    /// Glide there says it. After *Continue without it* it may only take something away.
    public func sees(_ state: HostScreenState, _ now: TimeInterval) -> HostScreenState {
        switch shows(now) {
        case .normal(continued: false): return state.effective
        case .normal(continued: true): return state.screen == .desktop ? .desktop : HostScreenState(screen: state.screen, access: [])
        default: return .desktop
        }
    }

    // MARK: Inside

    private func connect(pairing: Bool, _ now: TimeInterval) {
        conn += 1
        let l = SecureLink(identity: identity, name: name, storedKey: storedKey, pairing: pairing, now: now)
        link = l
        out.append(.open(conn))
        for e in l.start() { event(e, now) }
    }

    private func event(_ e: SecureLink.Event, _ now: TimeInterval) {
        switch e {
        case let .send(d):
            // A piece has at most 64 KiB; what the viewer sends is always smaller.
            out.append(.data(conn, d))
        case .attempt:
            limit.attempt(pairingStart.date)
            out.append(.limit(limit))
        case let .code(c): pairing = .typing(c)
            out.append(.changed)
        case let .compare(c): pairing = .comparing(c)
            out.append(.changed)
        case .running:
            runningSince = now
            (halted, continued) = (nil, false)
            if pairing != nil, !isPairingOver {
                pairing = .done
                limit.succeeded()
                out.append(.limit(limit))
            } else { pairing = nil }
            out.append(.changed)
        case let .message(m): message(m, now)
        }
    }

    private func message(_ m: SecureFromBroker, _ now: TimeInterval) {
        switch m {
        case let .challenge(c):
            challenge = (c, arrived)
            send(.alive(c))
        case let .screen(s):
            if s.prompt != screen?.prompt || s.kind != screen?.kind {
                if screen.map({ $0.prompt != 0 }) ?? false, s.prompt != screen?.prompt { out.append(.clearPicture) }
                if s.prompt != screen?.prompt {
                    (hasKeyframe, drawn, unseen, promptSince, tooOld, inputLost, waitUntil) = (false, false, nil, now, 0, false, nil)
                    if !cutOff { unfinished = false }
                }
                if s.kind != .desktop { couldNotLock = false }
            }
            screen = s
            if s.kind == .desktop {
                (cutOff, unfinished) = (false, false)
            } else if cutOff, s.access == .control {
                // The PC clears the field before the first picture. Whatever was typed until now isn't there any more.
                (inputLost, cutOff, unfinished) = (unfinished, false, false)
            }
            update(now)
            out.append(.changed)
        case let .screenVideo(w, h):
            hasVideo = true
            hasKeyframe = false
            out.append(.video(width: Int(w), height: Int(h)))
        case let .frame(prompt, id, keyframe, data):
            guard let screen, prompt == screen.prompt, hasVideo else { return }
            // Without a whole picture first, another one could show parts of the prompt before.
            guard hasKeyframe || keyframe else { return needKeyframe() }
            hasKeyframe = true
            out.append(.frame(prompt: prompt, id: id, keyframe: keyframe, data: data))
        case let .inputDropped(drop, why):
            dropped = drop
            tooOld = why == .tooOld ? tooOld + 1 : 0
            inputLost = true
            if case let .wait(seconds) = why { waitUntil = now + TimeInterval(seconds) }
            gate.restart(now)
            countDown(now)
            out.append(.changed)
        case let .keyHeld(usage): out.append(.release(usage))
        case let .lockResult(locked):
            couldNotLock = !locked
            out.append(.changed)
        case .authResult, .pairReveal: break
        }
    }

    private func send(_ m: SecureToBroker) {
        guard let d = link?.message(m) else { return }
        out.append(.data(conn, d))
    }

    /// `tell`: the reason for a SecureClose; nil if the other side closed it.
    private func ended(_ end: SecureLink.End, _ now: TimeInterval, tell: UInt8?) {
        guard link != nil else { return }
        link = nil
        if let tell { out.append(.close(conn, tell)) }
        if let screen {
            if screen.prompt != 0 { out.append(.clearPicture) }
            if screen.kind != .desktop, screen.access == .control { (cutOff, unfinished) = (true, unfinished || inputLost) }
            gapSince = now
            if now - runningSince >= Self.lasted { attempts = 0 }
        }
        unseen = nil
        (screen, challenge, hasVideo, hasKeyframe, drawn, dropped, inputLost, tooOld, waitUntil, waitLeft) = (nil, nil, false, false, false, nil, false, 0, nil, nil)
        signInAsked = nil
        switch end {
        case .otherKey: halted = .otherKey
        case .refused(1): halted = .unknownHere
        case let .refused(c): halted = .refused(c)
        default: break
        }
        if storedKey == nil { halted = nil }
        if pairing != nil, !isPairingOver {
            pairing = .failed(end)
            if limit.failed > 0 {
                limit.ended(pairingStart.date.addingTimeInterval(now - pairingStart.now))
                out.append(.limit(limit))
            }
        }
        // Never another pairing by itself, only the connection with the stored key (`advance`).
        retryAt = now + (attempts < Self.waits.count ? Self.waits[attempts] : Self.laterWaits)
        attempts += 1
        out.append(.changed)
    }

    /// Whether the normal session is blocked, and what the input gate does.
    private func update(_ now: TimeInterval) {
        let s = link?.isRunning == true ? screen : nil
        let block = storedKey != nil && !continued && s?.kind != .desktop
        if block != blocked {
            blocked = block
            out.append(block ? .blocked : .unblocked)
        }
        if let s, s.kind != .desktop, s.access == .control, drawn, visible {
            gate.set(.secure(prompt: s.prompt), now: now)
        } else {
            gate.set(s?.kind == .desktop ? .normal : .blocked, now: now)
        }
    }
}
