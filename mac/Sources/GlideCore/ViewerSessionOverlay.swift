import Foundation

// What a Mac viewer session window shows over the video: the status card (connecting, waiting to
// retry, stopped), whether the last frame of an earlier stream stays on screen (dimmed) behind
// it, and the "keyboard released" pill. Pure state, no AppKit: the viewer
// (Sources/glide-host/Viewer/SessionOverlay.swift) draws it.

/// A button on the status card.
public enum SessionCardAction: String, CaseIterable, Equatable, Sendable {
    /// While connecting: give up and go back to the computer list.
    case cancel
    /// While waiting to retry: retry at once instead of waiting for the countdown.
    case reconnectNow
    /// After the session stopped: try again.
    case reconnect
    /// While waiting to retry or after the session stopped: close the session window.
    case backToComputers
    /// The protected connection to a PC is missing (PROTOCOL.md §10.5): use the session without it.
    case continueWithout

    public var title: String {
        switch self {
        case .cancel: return "Cancel"
        case .reconnectNow: return "Reconnect Now"
        case .reconnect: return "Reconnect"
        case .backToComputers: return "Back to Computers"
        case .continueWithout: return SecureScreensText.continueWithout
        }
    }

    /// The default button (Return, drawn in the accent color).
    public var isPrimary: Bool { self == .reconnectNow || self == .reconnect }

    /// Return for the default button, Escape for the way out, and nothing for what must not be pressed by accident.
    public var keyEquivalent: String {
        switch self {
        case .reconnectNow, .reconnect: return "\r"
        case .cancel, .backToComputers: return "\u{1b}"
        case .continueWithout: return ""
        }
    }

    /// `late`: somebody may still be typing a password for a screen that has gone (`KeyboardTurns`). Then no key presses a
    /// button, only a click does.
    public func key(late: Bool) -> String { late ? "" : keyEquivalent }
}

/// The status card over the session's video.
public enum SessionCard: Equatable, Sendable {
    /// Streaming: no card.
    case hidden
    /// Connecting, handshaking, authenticating, waiting for pairing or a cloud approval.
    case busy(title: String, detail: String, showCancel: Bool)
    /// Waiting `secondsRemaining` before the next automatic attempt.
    case retrying(title: String, detail: String, secondsRemaining: Int)
    /// Given up (a final failure, or disconnected): the user decides what's next.
    case stopped(title: String, detail: String)
    /// Still connected, but the host shows a screen the stream can't (PROTOCOL.md §3.7). No
    /// buttons: Return and Escape, pressed for the prompt on the PC, must not end the session.
    case hostScreen(title: String, detail: String)
    /// Still connected, but the PC's protected part has something to say (§10.5).
    case secureScreen(title: String, detail: String, canContinue: Bool)

    public var isVisible: Bool { self != .hidden }

    /// A spinner while something is in progress.
    public var showsSpinner: Bool {
        if case .busy = self { return true }
        return false
    }

    public var title: String {
        switch self {
        case .hidden: return ""
        case let .busy(t, _, _), let .retrying(t, _, _), let .stopped(t, _), let .hostScreen(t, _), let .secureScreen(t, _, _): return t
        }
    }

    public var detail: String {
        switch self {
        case .hidden: return ""
        case let .busy(_, d, _), let .retrying(_, d, _), let .stopped(_, d), let .hostScreen(_, d), let .secureScreen(_, d, _): return d
        }
    }

    /// The live countdown line while waiting to retry, else nil.
    public var countdownText: String? {
        guard case let .retrying(_, _, s) = self else { return nil }
        return SessionCard.countdownText(seconds: s)
    }

    /// The card's buttons, primary first.
    public var actions: [SessionCardAction] {
        switch self {
        case .hidden, .hostScreen: return []
        case let .busy(_, _, cancel): return cancel ? [.cancel] : []
        case .retrying: return [.reconnectNow, .backToComputers]
        case .stopped: return [.reconnect, .backToComputers]
        case let .secureScreen(_, _, can): return can ? [.continueWithout] : []
        }
    }

    /// "Retrying in 5 seconds…", "Retrying in 1 second…", "Retrying now…".
    public static func countdownText(seconds: Int) -> String {
        switch seconds {
        case ...0: return "Retrying now…"
        case 1: return "Retrying in 1 second…"
        default: return "Retrying in \(seconds) seconds…"
        }
    }

    /// Whole seconds left until `deadline` (rounded up, so "1" shows until the retry fires),
    /// never negative; a non-finite or absurd value is clamped (0, or a day).
    public static func secondsRemaining(until deadline: TimeInterval, now: TimeInterval) -> Int {
        let left = deadline - now
        guard left.isFinite, left > 0 else { return 0 }
        return Int(Swift.min(left.rounded(.up), 86_400))
    }
}

/// The overlay's whole state for one session window. Main thread only (a value type: the viewer
/// keeps one and re-renders after each change).
public struct ViewerSessionOverlay: Equatable, Sendable {
    public private(set) var card: SessionCard = .hidden
    /// The session is streaming (ServerHello seen, the connection not dropped since).
    public private(set) var streaming = false
    /// A frame from an earlier stream is still on screen (it stays, dimmed, behind the card while
    /// reconnecting, instead of the window going flat black).
    public private(set) var lastFrameKept = false
    /// ⌃⌥⇧K: keys stay on this Mac.
    public var keyboardReleased = false
    /// When the pending automatic retry fires (system uptime); meaningful while `.retrying`.
    public private(set) var retryDeadline: TimeInterval = 0

    public init() {}

    /// A new session (or one explicitly started over): nothing from an earlier stream stays.
    public mutating func freshStart() {
        card = .hidden
        streaming = false
        lastFrameKept = false
        retryDeadline = 0
    }

    /// The stream started: no card, and new frames replace any kept one.
    public mutating func streamStarted() {
        card = .hidden
        streaming = true
        lastFrameKept = false
        retryDeadline = 0
    }

    /// The host's screen changed (§3.7). Only this shows and clears the message while streaming: a
    /// frame sent earlier may still arrive after it.
    public mutating func hostScreenChanged(_ state: HostScreenState, on host: HostType = .windows) {
        guard streaming else { return }
        let s = state.effective
        card = s.access.contains(.shown) ? .hidden
            : .hostScreen(title: HostScreenText.title(s.screen, on: host), detail: HostScreenText.detail(s.screen, on: host))
    }

    /// What the PC's protected part says; nil: nothing (any more). It takes no other card away.
    public mutating func secureScreen(_ t: SecureScreensText?) {
        guard streaming else { return }
        if let t { card = .secureScreen(title: t.title, detail: t.detail, canContinue: t.canContinue) } else if case .secureScreen = card { card = .hidden }
    }

    /// The connection was dropped. `frameOnScreen`: the video view kept a frame (dimmed).
    public mutating func streamEnded(frameOnScreen: Bool) {
        streaming = false
        lastFrameKept = frameOnScreen
    }

    /// Connecting (or handshaking, pairing, authenticating, waiting for an approval).
    public mutating func busy(title: String, detail: String = "", showCancel: Bool = true) {
        streaming = false
        retryDeadline = 0
        card = .busy(title: title, detail: detail, showCancel: showCancel)
    }

    /// Waiting to retry until `deadline` (system uptime).
    public mutating func retrying(title: String, detail: String, until deadline: TimeInterval, now: TimeInterval) {
        streaming = false
        retryDeadline = deadline
        card = .retrying(title: title, detail: detail,
                         secondsRemaining: SessionCard.secondsRemaining(until: deadline, now: now))
    }

    /// One countdown tick: true if the card's text changed (redraw it).
    @discardableResult
    public mutating func tick(now: TimeInterval) -> Bool {
        guard case let .retrying(t, d, s) = card else { return false }
        let left = SessionCard.secondsRemaining(until: retryDeadline, now: now)
        guard left != s else { return false }
        card = .retrying(title: t, detail: d, secondsRemaining: left)
        return true
    }

    /// Given up. Without a kept frame the window is plain black behind the card.
    public mutating func stopped(title: String, detail: String) {
        streaming = false
        retryDeadline = 0
        card = .stopped(title: title, detail: detail)
    }

    /// Dim the kept frame: only behind a card, and only if there is one.
    public var dimsLastFrame: Bool { lastFrameKept && card.isVisible }

    /// The picture stopped because the host shows another screen: it stays dimmed until the host
    /// says otherwise, whatever frames still arrive.
    public var dimsStoppedPicture: Bool {
        switch card {
        case .hostScreen, .secureScreen: return true
        default: return false
        }
    }

    /// The "keyboard released" pill: only while streaming (the card covers everything else).
    public var showsKeyboardPill: Bool { keyboardReleased && streaming && !card.isVisible }

    public static let keyboardPillText = "Keyboard released — Click to resume"
}

/// A host that leaves pings unanswered: the picture stands still. The Windows and Linux viewers say the same.
public enum ConnectionSilence {
    /// Seconds without a Pong until the window says so.
    public static let unsteady = 3.0
    /// Seconds in which nothing at all arrives until the viewer gives the connection up.
    public static let dead = 6.0
    /// Seconds without a Pong until it does so although something arrives: on a slow line an answer can
    /// wait behind the video, but not for so long.
    public static let unanswered = 20.0

    /// The line over the picture after `seconds` without a Pong. nil: nothing to say.
    public static func text(after seconds: Double, on host: HostType) -> String? {
        guard seconds >= unsteady else { return nil }
        return "Connection unsteady: no answer from \(host.theOther) for \(Int(seconds)) s"
    }
}

/// How long the host hasn't answered. Time in which this app itself stood still doesn't count: the
/// answers may be there, only not read yet. For that, `tick` belongs on the queue that reads the network.
public struct SilenceClock {
    /// Seconds between two calls of `tick`.
    public static let every = 0.5
    private var heardAt = 0.0, receivedAt = 0.0, tickedAt = 0.0

    public init() {}

    public mutating func start(_ now: TimeInterval) { (heardAt, receivedAt, tickedAt) = (now, now, now) }
    public mutating func heard(_ now: TimeInterval) { (heardAt, receivedAt) = (now, now) }

    /// Seconds without an answer. `received`: seconds since anything of the host's arrived, on TCP or UDP;
    /// nil = nothing yet.
    public mutating func tick(_ now: TimeInterval, received: TimeInterval?) -> TimeInterval {
        let late = now - tickedAt - Self.every
        if late > Self.every { (heardAt, receivedAt) = (min(heardAt + late, now), min(receivedAt + late, now)) }
        if let received { receivedAt = max(receivedAt, now - received) }
        tickedAt = now
        return now - heardAt
    }

    /// At the last `tick`, the host was gone.
    public var gone: Bool { tickedAt - receivedAt > ConnectionSilence.dead || tickedAt - heardAt > ConnectionSilence.unanswered }
}

/// What a viewer says while the host shows a screen the stream can't, or that input can't reach.
public enum HostScreenText {
    public static func title(_ s: HostScreen, on host: HostType = .windows) -> String {
        switch s {
        case .desktop: return ""
        case .adminPrompt: return "The \(host.noun) is asking for an administrator's approval"
        case .lock: return "The \(host.noun) is showing its lock or sign-in screen"
        case .protected: return "The \(host.noun) is showing a protected screen"
        case .otherSession: return "The \(host.noun) switched to another user"
        }
    }

    public static func detail(_ s: HostScreen, on host: HostType = .windows) -> String {
        switch s {
        case .desktop: return ""
        case .adminPrompt: return "For now, this prompt can only be answered at the \(host.noun). The picture comes back when it closes."
        case .lock: return "For now, it can only be unlocked at the \(host.noun). The picture comes back when it is."
        case .protected: return "For now, it can only be used at the \(host.noun). The picture comes back when it closes."
        case .otherSession: return "Your account is still signed in, but it isn't the one on the \(host.noun)'s screen. The picture comes back when someone at the \(host.noun) switches back to it."
        }
    }

    /// Shown but not controllable: one line over the picture.
    public static func viewOnly(_ s: HostScreen, on host: HostType = .windows) -> String { "\(title(s, on: host)). It can only be answered at the \(host.noun)." }

    /// One line over the picture for a screen the stream shows, nil when it needs no words. `control`: this
    /// session may send input at all.
    public static func shown(_ state: HostScreenState, on host: HostType, control: Bool) -> String? {
        let s = state.effective
        guard s.screen != .desktop, s.access.contains(.shown) else { return nil }
        if !s.access.contains(.input) { return viewOnly(s.screen, on: host) }
        guard s.screen == .lock else { return nil }
        // A Windows PC's own lock screen takes no input from away: nothing invites a password there.
        let here = control && (host == .mac || host == .linux)
        return "\(title(.lock, on: host))." + (here ? " Unlock it here as you would there." : "")
    }
}

/// The card's titles (the detail line carries the specific reason).
public enum SessionCardText {
    public static func connecting(_ label: String) -> String { "Connecting to \(label)…" }

    /// Waiting to retry: after a stream was lost, or before one ever started.
    public static func retrying(_ label: String, wasStreaming: Bool) -> String {
        wasStreaming ? "Reconnecting to \(label)" : "Can't connect to \(label)"
    }

    /// Given up: after a stream, or before one ever started.
    public static func stopped(_ label: String, wasStreaming: Bool) -> String {
        wasStreaming ? "Disconnected from \(label)" : "Couldn't connect to \(label)"
    }
}
