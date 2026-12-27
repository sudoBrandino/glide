import Foundation

// Power commands and the privacy screen on the viewer's side (docs/PROTOCOL.md §12): what the menu offers,
// what the person is asked and told, and what a lost connection means after a command. The same as
// windows/src/viewer/power.rs. Pure state: ViewerSession.swift shows the questions and sends the messages, on an
// iPhone or iPad SessionLink.swift does.

/// What the menu shows of it.
public struct PowerMenu: Equatable, Sendable {
    /// `asks`: a question comes first ("…").
    public var actions: [(action: PowerAction, asks: Bool)]
    /// Whether the other computer's own screens are black; nil = it can't.
    public var hidden: Bool?

    public init(actions: [(action: PowerAction, asks: Bool)], hidden: Bool?) { self.actions = actions; self.hidden = hidden }

    public static func == (a: Self, b: Self) -> Bool {
        a.hidden == b.hidden && a.actions.elementsEqual(b.actions) { $0 == $1 }
    }
}

/// To ask before something happens over there.
public struct PowerQuestion: Equatable, Sendable {
    public var title: String
    public var text: String
    public var yes: String
    /// Work can get lost.
    public var danger: Bool
}

public struct HostPower: Sendable {
    /// So long after a command, a connection that ends has ended because of it: a program with unsaved
    /// work can hold a restart up for a while.
    static let because: TimeInterval = 600

    /// Something in the menu that may wait for an answer.
    public struct Chosen: Equatable, Sendable {
        enum What: Equatable, Sendable { case act(PowerAction), hide(Bool) }
        let what: What
        let connection: Int
    }

    /// What the end of a connection was.
    public enum Ended: Equatable, Sendable { case restarting, asleep, signedOut, off }

    public private(set) var caps: PowerCaps?
    /// Its own screens are black now.
    public private(set) var hidden = false
    /// It is in a network of this device, so it can be woken from here.
    private var near = false
    /// "This Mac can’t wake it": what this device is.
    private let device: String
    /// Whether this device can wake a sleeping computer in the same network at all.
    private let canWake: Bool
    /// Which connection this is about.
    private var connection = 0
    /// The last command that it accepted.
    private var accepted: (action: PowerAction, at: TimeInterval)?
    /// It said that it isn't locked, and the person wasn't asked yet what to do about that.
    private var openThere = false

    public init(device: String = "Mac", canWake: Bool = true) { (self.device, self.canWake) = (device, canWake) }

    /// A new connection. Whether its screens are still black, the host says itself: nothing is asked for
    /// again, because somebody may be using that computer by now.
    public mutating func connected() {
        let n = connection + 1
        self = HostPower(device: device, canWake: canWake)
        connection = n
    }

    /// `PowerCaps`. `near`: one of its cards is in a network of this device (`Wake.plan`), and it can wake it.
    public mutating func offered(_ c: PowerCaps, near: Bool) { (caps, self.near) = (c, near) }

    /// The person is asked first: also where this device couldn't wake it again.
    private func asksFirst(_ c: PowerCaps, _ a: PowerAction) -> Bool { c.asksFirst(a) || a == .sleep && !near }

    public var menu: PowerMenu? {
        guard let c = caps else { return nil }
        let actions = PowerAction.allCases.filter(c.has).map { ($0, asksFirst(c, $0)) }
        let hidden = c.hidesScreen ? self.hidden : nil
        return actions.isEmpty && hidden == nil ? nil : PowerMenu(actions: actions, hidden: hidden)
    }

    /// A command of the menu: what to ask first (nil: nothing), and what a yes means. That is settled here,
    /// whatever happens until the answer.
    public func chosen(_ a: PowerAction, on name: String, _ type: HostType) -> (question: PowerQuestion?, chosen: Chosen) {
        (question(a, name, type), Chosen(what: .act(a), connection: connection))
    }

    /// Hides the screens, or shows them again.
    public func choseHiding(on name: String) -> (question: PowerQuestion?, chosen: Chosen) {
        (hidden ? nil : privacyQuestion(name), Chosen(what: .hide(!hidden), connection: connection))
    }

    /// After `PrivacyReason.notLocked`: the person has to know, and may try to lock it.
    public func notLocked(on name: String) -> (question: PowerQuestion?, chosen: Chosen)? {
        guard let c = caps, c.has(.lock) else { return nil }  // it was said before the screens went black
        let text = "Its screens show your desktop again. Anyone there can use it until it is locked."
        return (PowerQuestion(title: "“\(name)” is NOT locked", text: text, yes: "Lock It Now", danger: false), Chosen(what: .act(.lock), connection: connection))
    }

    /// The question that is still to be asked, once. It can have waited (`KeyboardTurns`): nil when it doesn't apply any more.
    public mutating func notLockedNow(on name: String) -> (question: PowerQuestion?, chosen: Chosen)? {
        guard openThere else { return nil }
        openThere = false
        return notLocked(on: name)
    }

    /// That question still has to be asked.
    public var saysNotLocked: Bool { openThere && caps?.has(.lock) == true }

    /// The question went away without an answer.
    public mutating func notLockedLater() { openThere = true }

    /// It shows its lock screen, so it is locked by now.
    public mutating func isLocked() { openThere = false }

    /// The person wants it: what to send. nil: that connection is over, and the one there is now may be to
    /// another computer.
    public func confirmed(_ c: Chosen) -> ClientMessage? {
        guard c.connection == connection else { return nil }
        switch c.what {
        case let .act(a): return .powerCommand(action: a.rawValue)
        case let .hide(on): return .privacySwitch(on: on ? 1 : 0)
        }
    }

    private func question(_ a: PowerAction, _ name: String, _ type: HostType) -> PowerQuestion? {
        guard let c = caps, asksFirst(c, a) else { return nil }
        let unsaved = type == .linux ? "Programs there are closed without a question, and unsaved work can be lost."
            : "Programs there are asked to close. If one has unsaved work, it can stop this, and you see its question here."
        switch a {
        case .lock:
            return PowerQuestion(title: "Lock “\(name)”?", text: "You can't unlock it from here. Somebody has to sign in at that computer before you can use it again.", yes: "Lock", danger: false)
        case .signOut:
            return PowerQuestion(title: "Sign out of “\(name)”?", text: "\(unsaved) Glide stops there with everything else, until somebody signs in at that computer again.", yes: "Sign Out", danger: true)
        case .restart:
            // It locks before it restarts, and a locked computer rarely signs anybody in by itself.
            let back = hidden ? "Its screen is hidden, so it locks first. Somebody will probably have to sign in at that computer before Glide works there again."
                : "Glide connects again when it's back. If that computer asks for a password when it starts, somebody may have to sign in there first."
            return PowerQuestion(title: "Restart “\(name)”?", text: "\(unsaved)\n\n\(back)", yes: "Restart", danger: true)
        case .shutDown:
            let back = !near ? "Somebody has to switch it on again."
                : "Afterwards, somebody may have to switch it on again: not every computer can be woken when it is off."
            return PowerQuestion(title: "Shut down “\(name)”?", text: "\(unsaved)\n\n\(back)", yes: "Shut Down", danger: true)
        case .sleep:
            let why = canWake ? "This \(device) can’t wake it: that works only from the same network." : "This \(device) can’t wake it."
            return PowerQuestion(title: "Put “\(name)” to sleep?", text: "\(why) Somebody has to wake it there before you can use it again.", yes: "Sleep", danger: false)
        }
    }

    /// Before the privacy screen starts: what it doesn't do there. nil: nothing to say.
    private func privacyQuestion(_ name: String) -> PowerQuestion? {
        guard let p = caps?.privacy, p.contains(.partsShow) || !p.contains(.locks) || p.contains(.passwordUnknown) else { return nil }
        var text = ["Its own screens go black, and only you see the desktop."]
        if p.contains(.partsShow) {
            text.append("Not everything is hidden: notifications, the Start menu and questions for an administrator still show there, above the black. While a program that runs as administrator is in front, the keyboard and mouse there work, too.")
        }
        let wayOut = p.contains(.endsOnUse) ? "Whoever uses the keyboard or mouse there" : "Whoever presses Esc or double-clicks there"
        if !p.contains(.locks) {
            text.append("\(wayOut) gets the desktop as you left it: that computer can't lock itself, or it has no password.")
        } else if p.contains(.passwordUnknown) {
            text.append("\(wayOut) takes it back, and it locks. That only helps if it has a password; Glide can't tell.")
        } else {
            text.append("\(wayOut) takes it back, and it locks.")
        }
        text.append("Sound still plays there.")
        return PowerQuestion(title: "Hide the screen of “\(name)”?", text: text.joined(separator: "\n\n"), yes: "Hide It", danger: false)
    }

    /// Its answer to a command, for the person.
    public mutating func answered(action: UInt8, status: UInt8, on type: HostType, now: TimeInterval) -> String? {
        guard let a = PowerAction(rawValue: action) else { return nil }
        let the = type.theOther
        if status == PowerStatus.ok {
            accepted = (a, now)
            if a == .lock { openThere = false }
            switch a {
            case .lock: return "Locking \(the)…"
            case .sleep: return "Putting \(the) to sleep…"
            case .signOut: return "Signing out of \(the)…"
            case .restart: return "Restarting \(the)…"
            case .shutDown: return "Shutting \(the) down…"
            }
        }
        if accepted?.action == a { accepted = nil }
        switch status {
        case PowerStatus.notAllowed: return "“\(a.title)” isn’t allowed on \(the)."
        case PowerStatus.notPossible: return "“\(a.title)” isn’t possible on \(the)."
        case PowerStatus.needsPermission:
            return "\(capital(the)) needs permission for this. Allow it in the question on its screen, or there in System Settings → Privacy & Security → Automation. Then try again."
        default: return "\(capital(the)) didn’t \(a.words)."
        }
    }

    /// `PrivacyState`, for the person. nil: nothing new.
    public mutating func privacy(on: Bool, reason: UInt8, on type: HostType) -> String? {
        let was = hidden, the = type.theOther
        hidden = on
        openThere = !on && reason == PrivacyReason.notLocked
        if on {
            return was ? nil : "The screens of \(the) are black now. Only you see the desktop."
        }
        switch reason {
        case PrivacyReason.asked: return was ? "The screens of \(the) show the desktop again." : nil
        case PrivacyReason.endedLocally: return "Somebody at \(the) took it back. It is locked now."
        case PrivacyReason.notLocked: return "\(capital(the)) is NOT locked: its screens show the desktop."
        case PrivacyReason.noGuard:
            return was ? "The part of Glide that locks \(the) after a crash stopped working, so it is locked now and its screens aren’t black any more."
                : "Glide doesn’t hide the screen of \(the): the part that would lock it after a crash didn’t start there."
        case PrivacyReason.noPassword: return "Glide doesn’t hide the screen of \(the): it is set not to ask for a password after locking."
        case PrivacyReason.takenBack: return "Somebody at \(the) took the screen back a short while ago. You can hide it again 10 minutes after that."
        case PrivacyReason.locked: return was ? "\(capital(the)) is locked, so its screens aren’t black any more." : "\(capital(the)) is locked: its screens show nothing of yours."
        case PrivacyReason.notAllowed: return was ? "Hiding the screen was turned off on \(the). It is locked now." : "Hiding the screen isn’t allowed on \(the)."
        default: return was ? "The screens of \(the) couldn’t be kept black, so it was locked." : "The screens of \(the) can’t be made black now."
        }
    }

    /// The connection is lost: because of what?
    public func ended(now: TimeInterval) -> Ended? {
        guard let a = accepted, now - a.at <= Self.because else { return nil }
        switch a.action {
        case .lock: return nil
        case .sleep: return .asleep
        case .signOut: return .signedOut
        case .restart: return .restarting
        case .shutDown: return .off
        }
    }

    /// Connecting from here wakes it.
    public var wakes: Bool { near }

    private func capital(_ s: String) -> String { s.prefix(1).uppercased() + s.dropFirst() }
}

extension HostPower.Ended {
    /// The card's line when the viewer stays away. `wakes`: connecting can wake it.
    public func line(_ name: String, wakes: Bool) -> String {
        switch self {
        case .asleep: return wakes ? "\(name) is asleep. Connecting wakes it." : "\(name) is asleep."
        case .signedOut: return "You signed out of \(name). Somebody has to sign in there first."
        case .off: return "\(name) is shut down."
        case .restarting: return "\(name) hasn’t come back after the restart. Somebody may have to sign in there first."
        }
    }
}

public enum WakeText {
    public static func waking(_ name: String) -> String { "Waking \(name)…" }
    public static let wakingDetail = "It doesn’t answer and may be asleep. This can take a minute."

    /// "Wake" in the list of computers, when its packets went out.
    public static func sent(_ name: String, _ cards: [PowerCard]) -> (title: String, text: String) {
        ("Waking “\(name)”", "It can take a minute until it answers. Connecting wakes it as well, so you can simply connect.\n\nIf it doesn’t wake up: \(Wake.advice(cards))")
    }

    public static func notFromHere(_ name: String) -> (title: String, text: String) {
        ("Can’t wake “\(name)” from here", "This Mac isn’t in the same network as “\(name)”. A computer can only be woken from its own network, for example at home or in the same office.")
    }
}
