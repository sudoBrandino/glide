import Foundation

/// Each picture owns only the clicks and scroll gestures that started on it.
public struct ViewerPointer {
    public private(set) var buttons: Set<UInt8> = []
    private var scrolling = false

    public init() {}

    /// A click used to recapture the keyboard doesn't call this for its down. Ignore its up,
    /// as well as a late up after the session released everything.
    public mutating func button(_ b: UInt8, down: Bool) -> Bool {
        if down { return buttons.insert(b).inserted }
        return buttons.remove(b) != nil
    }

    public enum Scroll: Sendable { case ignore, position, follow }
    public enum ScrollEvent: Sendable { case wheel, began, continued }

    /// A wheel event stands alone. A trackpad gesture positions the pointer once, and its
    /// momentum can continue it but never start a scroll in another window.
    public mutating func scroll(_ event: ScrollEvent) -> Scroll {
        if event == .continued { return scrolling ? .follow : .ignore }
        scrolling = event == .began
        return .position
    }

    public mutating func stopScrolling() { scrolling = false }
}

/// The viewer's side of the input extensions (PROTOCOL.md §3.6): scrolling with its source, relative
/// mouse motion, lock keys and media keys. Pure model; ViewerSession sends what it returns.
public struct ViewerInput: Sendable {
    /// What the PC takes; empty until it said so (an older Glide never does).
    public var caps: InputCaps = []
    /// A Mac has no Num Lock: its keypad types digits, unless Clear (in Num Lock's place) switched
    /// the PC's keypad to arrows.
    public private(set) var numLock = true
    private var numLockDown = false
    /// Motion below one count, sent with the next.
    private var rest = (x: 0.0, y: 0.0)

    public init() {}

    /// A release elsewhere may never be seen. Keep the chosen keypad mode and the host's capabilities.
    public mutating func forgetHeld() {
        numLockDown = false
        resetMotion()
    }

    /// A new pointer lock starts at rest.
    public mutating func resetMotion() { rest = (0, 0) }

    /// Notches from `ScrollAccumulator`.
    public func scroll(dx: Float, dy: Float, precise: Bool) -> ClientMessage {
        caps.contains(.scroll) ? .scroll(precise: precise, dx: dx, dy: dy) : .mouseWheel(dx: dx, dy: dy)
    }

    /// Relative motion as messages (`dy` > 0 = down), split where it exceeds one message's range.
    public mutating func motion(dx: Double, dy: Double) -> [ClientMessage] {
        guard caps.contains(.relative), dx.isFinite, dy.isFinite else { return [] }
        // Far beyond any mouse; keeps the loop below short.
        let limit = 200_000.0
        rest.x += min(max(dx, -limit), limit)
        rest.y += min(max(dy, -limit), limit)
        var x = Int(rest.x.rounded(.towardZero)), y = Int(rest.y.rounded(.towardZero))
        rest.x -= Double(x)
        rest.y -= Double(y)
        var out: [ClientMessage] = []
        while x != 0 || y != 0 {
            let sx = Int16(clamping: x), sy = Int16(clamping: y)
            out.append(.mouseDelta(dx: sx, dy: sy))
            x -= Int(sx)
            y -= Int(sy)
        }
        return out
    }

    /// The lock keys as they are on this Mac; nil when the PC doesn't take them.
    public func locks(capsLock: Bool) -> ClientMessage? {
        guard caps.contains(.locks) else { return nil }
        return .keyExtra(.lockState((capsLock ? KeyExtra.capsLock : 0) | (numLock ? KeyExtra.numLock : 0)))
    }

    /// The HID usage of Num Lock.
    public static let numLockUsage: UInt16 = 0x53

    /// Clear on the keypad, for a PC that takes lock states. True: Num Lock changed (it doesn't on
    /// the repeats of a held key).
    public mutating func numLockKey(down: Bool) -> Bool {
        defer { numLockDown = down }
        guard down, !numLockDown else { return false }
        numLock.toggle()
        return true
    }

    /// A media key from an `NSEvent` of type `.systemDefined`, as a HID Consumer usage. Volume and
    /// brightness aren't among them: they stay with this Mac, whose screen and speakers are in use.
    public static func mediaKey(subtype: Int16, data1: Int) -> (usage: UInt16, down: Bool)? {
        guard subtype == 8 else { return nil }  // NX_SUBTYPE_AUX_CONTROL_BUTTONS
        let usage: UInt16
        switch (data1 >> 16) & 0xFFFF {
        case 16: usage = 0xCD  // NX_KEYTYPE_PLAY
        case 17, 19: usage = 0xB5  // NX_KEYTYPE_NEXT, _FAST (what Apple keyboards send)
        case 18, 20: usage = 0xB6  // NX_KEYTYPE_PREVIOUS, _REWIND
        default: return nil
        }
        switch (data1 >> 8) & 0xFF {
        case 0x0A: return (usage, true)
        case 0x0B: return (usage, false)
        default: return nil
        }
    }
}
