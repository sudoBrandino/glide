import Foundation

// Touch and pen (PROTOCOL.md §3.10): the wire messages, the pen on a Mac host (`HostPen`) and the pen of the Mac
// viewer (`ViewerPen`). A Mac has no touchscreen of its own and no way to inject touch; the iPad sends `Touch`.

/// One finger in a Touch message. `x`, `y`: 0...1 across the streamed display.
public struct TouchContact: Equatable, Sendable {
    /// `cancelled`: the contact ends without being a tap.
    public enum Phase: UInt8, Sendable { case down = 0, moved = 1, up = 2, cancelled = 3 }
    public var id: UInt8
    public var phase: Phase
    public var x: Float, y: Float
    /// 0 = the screen reports none.
    public var pressure: UInt16
    public init(id: UInt8, phase: Phase, x: Float, y: Float, pressure: UInt16) {
        self.id = id; self.phase = phase; self.x = x; self.y = y; self.pressure = pressure
    }

    /// Fingers down at once, and in one message.
    public static let max = 10

    static func encode(_ contacts: [TouchContact]) -> Data {
        var w = ByteWriter(capacity: 2 + contacts.count * 12)
        w.u8(0x1B); w.u8(UInt8(clamping: contacts.count))
        for c in contacts { w.u8(c.id); w.u8(c.phase.rawValue); w.f32(c.x); w.f32(c.y); w.u16(c.pressure) }
        return w.data
    }

    /// After the type. Anything malformed (§3.10 "Rules for both") is refused as a whole.
    static func read(_ r: inout ByteReader) throws -> [TouchContact] {
        let n = Int(try r.u8())
        guard (1...max).contains(n), r.remaining == n * 12 else { throw WireError.malformed("touch") }
        var out: [TouchContact] = []
        for _ in 0..<n {
            let id = try r.u8()
            guard let phase = Phase(rawValue: try r.u8()), !out.contains(where: { $0.id == id }) else { throw WireError.malformed("touch") }
            let limit = ClientMessage.maxMouseCoordinate
            out.append(TouchContact(id: id, phase: phase, x: try ClientMessage.inputF32(&r, limit: limit), y: try ClientMessage.inputF32(&r, limit: limit), pressure: try r.u16()))
        }
        return out
    }
}

/// The pen's whole state (`Pen`).
public struct PenState: Equatable, Sendable {
    public struct Flags: OptionSet, Sendable {
        public let rawValue: UInt8
        public init(rawValue: UInt8) { self.rawValue = rawValue }
        public static let inRange = Flags(rawValue: 1 << 0), touches = Flags(rawValue: 1 << 1)
        public static let barrel = Flags(rawValue: 1 << 2), barrel2 = Flags(rawValue: 1 << 3), eraser = Flags(rawValue: 1 << 4)
    }
    public var flags: Flags
    public var x: Float, y: Float
    public var pressure: UInt16
    /// Degrees from upright, positive to the right and towards the user.
    public var tiltX: Int8, tiltY: Int8
    /// Degrees clockwise, or `noRotation`.
    public var rotation: UInt16

    public init(flags: Flags, x: Float, y: Float, pressure: UInt16 = 0, tiltX: Int8 = 0, tiltY: Int8 = 0, rotation: UInt16 = PenState.noRotation) {
        self.flags = flags; self.x = x; self.y = y; self.pressure = pressure; self.tiltX = tiltX; self.tiltY = tiltY; self.rotation = rotation
    }

    public static let noRotation = UInt16.max
    /// The pen is away from the screen.
    public static let gone = PenState(flags: [], x: 0, y: 0)

    public var touches: Bool { flags.contains(.touches) }
    public var inRange: Bool { !flags.isDisjoint(with: [.inRange, .touches]) }
    public var eraser: Bool { flags.contains(.eraser) }

    /// The viewer repeats what is held after this long without a message about it; the host ends a pen it has
    /// heard nothing about for `expireAfter`. Seconds.
    public static let confirmAfter = 0.5, expireAfter = 2.0

    /// A Mac says tilt as -1...1, with up as the positive way, and both here are the whole 90 degrees.
    public static func degrees(_ v: Double) -> Int8 { v.isFinite ? Int8((min(max(v, -1), 1) * 90).rounded()) : 0 }

    var encoded: Data {
        var w = ByteWriter(capacity: 16)
        w.u8(0x1C); w.u8(flags.rawValue); w.f32(x); w.f32(y); w.u16(pressure)
        w.u8(UInt8(bitPattern: tiltX)); w.u8(UInt8(bitPattern: tiltY)); w.u16(rotation)
        return w.data
    }

    static func read(_ r: inout ByteReader) throws -> PenState {
        guard r.remaining == 15 else { throw WireError.malformed("pen") }
        let flags = Flags(rawValue: try r.u8()), limit = ClientMessage.maxMouseCoordinate
        return PenState(flags: flags, x: try ClientMessage.inputF32(&r, limit: limit), y: try ClientMessage.inputF32(&r, limit: limit), pressure: try r.u16(),
                        tiltX: Int8(bitPattern: try r.u8()), tiltY: Int8(bitPattern: try r.u8()), rotation: try r.u16())
    }
}

/// The pen on a Mac host: what the tablet events say, one after the other. Nothing stays down.
public struct HostPen: Sendable {
    public enum Step: Equatable, Sendable {
        /// It comes near, or goes away. Programs learn from it which end it is.
        case near(eraser: Bool), away(eraser: Bool)
        case hovers(PenState)
        /// `button`: a barrel button makes it the right or middle one, as the drivers of tablets do.
        case down(PenState, button: UInt8), dragged(PenState, button: UInt8), up(PenState, button: UInt8)
    }

    private var now: PenState?
    private var heard = 0.0
    /// While it touches.
    private var button: UInt8?

    public init() {}
    public var inRange: Bool { now != nil }

    /// Where a message says the pen is, when several displays are sent (§13).
    public enum Place: Equatable, Sendable {
        case here
        /// It was over another display: lift it there first.
        case elsewhere
        /// It left a display that it isn't on any more: nothing to do.
        case overtaken
    }

    /// `is`: the display of the pen as it is now, `new`: the one a message with `p` is about. nil = the main one.
    public func place(_ p: PenState, is display: UInt32?, new: UInt32?) -> Place {
        guard inRange, display != new else { return .here }
        return p.inRange ? .elsewhere : .overtaken
    }

    public mutating func pen(_ new: PenState, at time: Double) -> [Step] {
        guard new.inRange else { return lift() }
        // Another end of the pen is another tool.
        var out = now.map { $0.eraser != new.eraser } == true ? lift() : []
        var p = new
        p.flags.insert(.inRange)
        p.x = min(max(p.x, 0), 1)
        p.y = min(max(p.y, 0), 1)
        if !p.touches { p.pressure = 0 }
        p.tiltX = min(max(p.tiltX, -90), 90)
        p.tiltY = min(max(p.tiltY, -90), 90)
        if p.rotation != PenState.noRotation { p.rotation %= 360 }
        let was = now
        (now, heard) = (p, time)
        guard was != p else { return out }
        if was == nil { out.append(.near(eraser: p.eraser)) }
        if p.touches {
            if let b = button { out.append(.dragged(p, button: b)); return out }
            let b: UInt8 = p.flags.contains(.barrel) ? 1 : p.flags.contains(.barrel2) ? 2 : 0
            if was == nil { out.append(.hovers(Self.lifted(p))) }
            button = b
            out.append(.down(p, button: b))
        } else if let b = button {
            button = nil
            out.append(.up(p, button: b))
        } else {
            out.append(.hovers(p))
        }
        return out
    }

    private static func lifted(_ p: PenState) -> PenState {
        var p = p
        p.flags.remove(.touches)
        p.pressure = 0
        return p
    }

    /// Takes the pen away.
    public mutating func lift() -> [Step] {
        guard let p = now else { return [] }
        defer { now = nil; button = nil }
        return (button.map { [.up(Self.lifted(p), button: $0)] } ?? []) + [.away(eraser: p.eraser)]
    }

    /// The same once the viewer has said nothing about it for too long. Call it a few times a second.
    public mutating func expire(at time: Double) -> [Step] { time - heard >= PenState.expireAfter ? lift() : [] }
}

/// The viewer's pen. For a host that takes none it stays a mouse, which is what macOS makes of it anyway.
public struct ViewerPen: Sendable {
    private var sent: (state: PenState, at: Double)?
    private var touching = false
    /// It has touched since before `release`: ignored until it is lifted.
    private var stale = false
    /// It touched down as a mouse, and stays one until it was lifted.
    private var asMouse = false

    public init() {}
    /// The host has it: call `tick`.
    public var held: Bool { sent != nil }

    /// `takes`: the host takes pens, and nothing of Glide's own is under it. `isMouse`: what happened counts as
    /// the mouse's.
    public mutating func pen(_ p: PenState, takes: Bool, at time: Double) -> (send: [PenState], isMouse: Bool) {
        let touched = touching
        touching = p.touches
        stale = stale && p.touches
        if stale { return ([], false) }
        guard p.inRange else { return (left(), false) }
        // It stays with whoever has it while it touches, and the last thing about that is the lifting.
        let mouse = touched ? asMouse : !takes
        asMouse = mouse && p.touches
        guard !mouse else { return (away(), true) }
        sent = (p, time)
        return ([p], false)
    }

    private mutating func away() -> [PenState] {
        defer { sent = nil }
        return sent == nil ? [] : [.gone]
    }

    /// It left the window or the tablet.
    public mutating func left() -> [PenState] {
        (touching, stale, asMouse) = (false, false, false)
        return away()
    }

    /// The host was told to let go of everything.
    public mutating func release() {
        sent = nil
        stale = touching && !asMouse
    }

    /// Repeats what is due. Call it a few times a second while `held`.
    public mutating func tick(at time: Double) -> [PenState] {
        guard let s = sent, time - s.at >= PenState.confirmAfter else { return [] }
        sent = (s.state, time)
        return [s.state]
    }
}

/// The pen over the windows of one session (§13). There is only one: before it comes to another window it
/// leaves the last one.
public struct SessionPen<Window: Equatable> {
    public typealias Sent = (window: Window, state: PenState)
    private var pen = ViewerPen()
    /// Where it was last.
    private var window: Window?

    public init() {}
    public var held: Bool { pen.held }

    /// As `ViewerPen.pen`; `send` says which window's stream each state goes to.
    public mutating func pen(_ p: PenState, in w: Window, takes: Bool, at time: Double) -> (send: [Sent], isMouse: Bool) {
        var before: [Sent] = []
        if let last = window, last != w { before = left(last) }
        window = w
        let r = pen.pen(p, takes: takes, at: time)
        return (before + r.send.map { (w, $0) }, r.isMouse)
    }

    /// It left this window. The next one may have said first that it is there.
    public mutating func left(_ w: Window) -> [Sent] {
        guard window == w else { return [] }
        window = nil
        return pen.left().map { (w, $0) }
    }

    public mutating func release() { pen.release() }

    public mutating func tick(at time: Double) -> [Sent] {
        guard let w = window else { return [] }
        return pen.tick(at: time).map { (w, $0) }
    }
}
