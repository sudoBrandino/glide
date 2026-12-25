import Foundation

/// Decides which of the person's keys, clicks and pointer moves go to the PC's secure screen, which
/// to the normal session, and which nowhere (docs/PROTOCOL.md §10.5).
///
/// **The quiet pause** is one second in a row in which no key and no button is down on this
/// computer. A key pressed during it isn't sent and starts it again: whoever types on doesn't
/// notice that the screen has changed. It runs only while the keyboard is with this session: someone who comes back from
/// another program may not have seen what changed meanwhile.
public struct SecureInputGate: Sendable {
    public static let quiet: TimeInterval = 1
    static let lateRelease: TimeInterval = 0.5
    /// How far the pointer may be from where the button went down, in points.
    public static let clickSlop = 8.0

    public enum Mode: Equatable, Sendable {
        case blocked
        /// The PC's desktop: normal input.
        case normal
        /// A secure screen whose picture is up.
        case secure(prompt: UInt64)
    }

    public struct Point: Equatable, Sendable {
        /// Where in the picture, 0…1.
        public var x: Double, y: Double
        /// In points on this screen, for the distance.
        public var viewX: Double, viewY: Double
        public init(x: Double, y: Double, viewX: Double, viewY: Double) { self.x = x; self.y = y; self.viewX = viewX; self.viewY = viewY }
        var u16: (UInt16, UInt16) {
            func f(_ v: Double) -> UInt16 { v.isFinite ? UInt16(min(max(v, 0), 1) * 65535 + 0.5) : 0 }
            return (f(x), f(y))
        }
    }

    public enum Route: Equatable, Sendable {
        case drop
        /// Send it in the normal session as always.
        case normal
        case secure(prompt: UInt64, SecureInput)
    }

    public private(set) var mode = Mode.blocked
    /// The pause that has to pass before anything counts: when it started. Nil: it has passed.
    private var waitingSince: TimeInterval?
    /// When the latest pause was over. What was pressed before that, and arrives only now because this app was
    /// busy, was typed during the pause.
    private var openedAt: TimeInterval = -.infinity
    /// The keyboard is with a window of this session.
    private var here = true
    /// The normal pointer waits only until every button was up once.
    private var pointerWaits = true
    private var keys = Set<UInt16>()
    private var buttons = Set<UInt8>()
    /// Something that this app didn't see itself is down (`tick`).
    private var othersDown = false
    /// Since when macOS says that nothing is down.
    private var nothingDownSince: TimeInterval?
    private var lastUp: TimeInterval = -.infinity
    private var pressed: (button: SecureInput.Button, at: Point, prompt: UInt64)?
    /// The person typed while the pause held keys back: say so.
    public private(set) var heldBack = false

    public init() {}

    private var allUp: Bool { keys.isEmpty && buttons.isEmpty && !othersDown }

    /// Something was down until then. Events can arrive late and in another order than the time.
    private mutating func wasDown(_ t: TimeInterval) { lastUp = max(lastUp, t) }

    /// A new mode. Everything that isn't blocked starts with the pause.
    public mutating func set(_ m: Mode, now: TimeInterval) {
        guard m != mode else { return }
        mode = m
        restart(now)
        pointerWaits = !buttons.isEmpty
    }

    /// Starts the pause again, after the PC dropped input.
    public mutating func restart(_ now: TimeInterval) {
        waitingSince = now
        heldBack = false
        pressed = nil
    }

    /// A window of this session got the keyboard, or the last one that had it lost it. On the desktop it goes on at once,
    /// unless the pause hadn't passed yet.
    public mutating func keyboard(here: Bool, now: TimeInterval) {
        self.here = here
        if case .secure = mode, here { restart(now) } else if waitingSince != nil { restart(now) }
    }

    /// Whether the pause has passed.
    public mutating func isOpen(_ now: TimeInterval) -> Bool {
        guard mode != .blocked, here || waitingSince == nil else { return false }
        if let t = waitingSince, allUp, now - max(t, lastUp) >= Self.quiet {
            openedAt = max(t, lastUp) + Self.quiet
            waitingSince = nil
            heldBack = false
        }
        return waitingSince == nil
    }

    /// Whether a key or button from this time counts. One from before the pause was over starts it again.
    private mutating func admits(_ event: TimeInterval) -> Bool {
        guard isOpen(event) else { return false }
        if event >= openedAt { return true }
        restart(event)
        return false
    }

    /// Call it a few times a second. `down`: macOS reports a key or a button as down, also one that
    /// went down in another window.
    public mutating func tick(_ now: TimeInterval, down: Bool) {
        if down {
            (othersDown, nothingDownSince) = (true, nil)
            wasDown(now)
        } else {
            if othersDown {
                othersDown = false
                wasDown(now)
            }
            // A release that went to another window never arrives here. One that is only late does.
            let since = nothingDownSince ?? now
            nothingDownSince = since
            if now - since >= Self.lateRelease, !keys.isEmpty || !buttons.isEmpty { forgetHeld(now) }
        }
        _ = isOpen(now)
    }

    /// This window doesn't see the releases any more. `tick` still knows what is down.
    public mutating func forgetHeld(_ now: TimeInterval) {
        if !keys.isEmpty || !buttons.isEmpty { wasDown(now) }
        keys.removeAll()
        buttons.removeAll()
        pressed = nil
        pointerWaits = false
    }

    /// Pressed here and not released yet. The next press of it is only an auto-repeat.
    public func isDown(_ usage: UInt16) -> Bool { keys.contains(usage) }

    private static func isModifier(_ usage: UInt16) -> Bool { (0xE0 ... 0xE7).contains(usage) }

    private var modifiers: SecureInput.Modifiers? {
        // With a Windows key held, a key press means something else.
        guard !keys.contains(0xE3), !keys.contains(0xE7) else { return nil }
        var m: SecureInput.Modifiers = []
        if keys.contains(0xE0) || keys.contains(0xE4) { m.insert(.ctrl) }
        if keys.contains(0xE1) || keys.contains(0xE5) { m.insert(.shift) }
        if keys.contains(0xE2) { m.insert(.alt) }
        if keys.contains(0xE6) { m.insert(.altGr) }
        return m
    }

    /// A key, as USB usage, after the viewer's own shortcuts were taken out. `capsLetter`: Caps Lock
    /// is on here and this key gives a letter in the keyboard layout. `now`, here and below: when it happened,
    /// not when this app got to it.
    public mutating func key(_ usage: UInt16, down: Bool, capsLetter: Bool = false, now: TimeInterval) -> Route {
        let open = admits(now)
        defer { if !down, allUp { wasDown(now) } }
        if down { keys.insert(usage) } else { keys.remove(usage) }
        guard open else {
            if down, mode != .blocked, !Self.isModifier(usage) { heldBack = true }
            wasDown(now)
            return .drop
        }
        switch mode {
        case .blocked: return .drop
        case .normal: return .normal
        case let .secure(prompt):
            // Whole key presses only, so releases mean nothing. An auto-repeat is another press.
            guard down, SecureWire.keyAllowed(usage), var m = modifiers else { return .drop }
            if capsLetter { m.formSymmetricDifference(.shift) }
            return .secure(prompt: prompt, .keyPress(usage: usage, modifiers: m))
        }
    }

    /// `prompt` of a click is the one that was on screen when the button went down.
    public mutating func button(_ b: UInt8, down: Bool, at p: Point, now: TimeInterval) -> Route {
        let open = admits(now)
        if down { buttons.insert(b) } else { buttons.remove(b) }
        defer { if !down, allUp { wasDown(now) } }
        if mode == .normal {
            // The pointer doesn't need the pause.
            if pointerWaits {
                if !open { wasDown(now) }
                pointerWaits = !buttons.isEmpty
                return .drop
            }
            return .normal
        }
        guard open, case let .secure(prompt) = mode else {
            wasDown(now)
            return .drop
        }
        if down {
            pressed = buttons.count == 1 ? SecureInput.Button(rawValue: b).map { ($0, p, prompt) } : nil
            return .drop
        }
        defer { pressed = nil }
        guard let from = pressed, from.button.rawValue == b, from.prompt == prompt,
              hypot(p.viewX - from.at.viewX, p.viewY - from.at.viewY) <= Self.clickSlop else { return .drop }
        let (x, y) = from.at.u16
        return .secure(prompt: prompt, .click(x: x, y: y, button: from.button))
    }

    public mutating func moved(to p: Point, now: TimeInterval) -> Route {
        let open = isOpen(now) && now >= openedAt
        if mode == .normal { return pointerWaits ? .drop : .normal }
        guard open, case let .secure(prompt) = mode else { return .drop }
        let (x, y) = p.u16
        return .secure(prompt: prompt, .pointer(x: x, y: y))
    }

    /// `dy` in notches.
    public mutating func wheel(_ dy: Double, at p: Point, now: TimeInterval) -> Route {
        let open = isOpen(now) && now >= openedAt
        if mode == .normal { return pointerWaits ? .drop : .normal }
        guard open, case let .secure(prompt) = mode, dy.isFinite else { return .drop }
        let n = Int16(min(max((dy * 120).rounded(), -32000), 32000))
        guard n != 0 else { return .drop }
        let (x, y) = p.u16
        return .secure(prompt: prompt, .wheel(x: x, y: y, dy: n))
    }

    /// Ctrl+Alt+Del from the viewer's menu.
    public mutating func secureAttention(_ now: TimeInterval) -> Route {
        guard isOpen(now), case let .secure(prompt) = mode else { return .drop }
        return .secure(prompt: prompt, .secureAttention)
    }
}
