import Foundation

// Game controllers (PROTOCOL.md §11, docs/design/CONTROLLERS.md): the wire messages (types 0xD8–0xDD, carried
// as ClientMessage / HostMessage `.pad`). Same rules as Windows `pads::proto`, checked against docs/pad-vectors.json.

/// What a controller looks like, as in PadAttach.
public enum PadKind: UInt8, Sendable { case unknown = 0, xbox = 1, playStation = 2, nintendo = 3 }

/// `PadState.buttons`, by place and not by label.
public struct PadButtons: OptionSet, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }
    public static let south = PadButtons(rawValue: 1 << 0), east = PadButtons(rawValue: 1 << 1)
    public static let west = PadButtons(rawValue: 1 << 2), north = PadButtons(rawValue: 1 << 3)
    public static let leftShoulder = PadButtons(rawValue: 1 << 4), rightShoulder = PadButtons(rawValue: 1 << 5)
    public static let back = PadButtons(rawValue: 1 << 6), start = PadButtons(rawValue: 1 << 7), guide = PadButtons(rawValue: 1 << 8)
    public static let leftStick = PadButtons(rawValue: 1 << 9), rightStick = PadButtons(rawValue: 1 << 10)
    public static let up = PadButtons(rawValue: 1 << 11), down = PadButtons(rawValue: 1 << 12)
    public static let left = PadButtons(rawValue: 1 << 13), right = PadButtons(rawValue: 1 << 14)
    public static let share = PadButtons(rawValue: 1 << 15)
    /// The first of four, up to bit 19.
    public static let paddle1 = PadButtons(rawValue: 1 << 16)
    public static let touchpad = PadButtons(rawValue: 1 << 20)
}

/// A controller's whole state. Sticks are positive to the right and down; `PadState()` is at rest.
public struct PadState: Equatable, Sendable {
    public var buttons: PadButtons = []
    public var leftTrigger: UInt16 = 0, rightTrigger: UInt16 = 0
    public var leftX: Int16 = 0, leftY: Int16 = 0, rightX: Int16 = 0, rightY: Int16 = 0
    public init() {}
    public var atRest: Bool { self == PadState() }

    /// -1...1, as Apple has it, for one of the sticks' fields.
    public static func axis(_ v: Float) -> Int16 {
        guard v.isFinite else { return 0 }
        return Int16(clamping: Int((min(max(v, -1), 1) * (v < 0 ? 32768 : 32767)).rounded()))
    }
    /// 0...1 for a trigger, a motor or a pen's pressure.
    public static func part(_ v: Float) -> UInt16 { v.isFinite ? UInt16((min(max(v, 0), 1) * 65535).rounded()) : 0 }
}

public enum PadMessage: Equatable, Sendable {
    /// 0xD8 H→C: whether and how many controllers the host presents.
    case caps(status: UInt8, maxPads: UInt8, features: UInt32)
    /// 0xD9 C→H
    case attach(pad: UInt8, kind: PadKind, features: UInt32)
    /// 0xDA C→H
    case state(pad: UInt8, PadState)
    /// 0xDB C→H
    case detach(pad: UInt8)
    /// 0xDC H→C
    case rumble(pad: UInt8, strong: UInt16, weak: UInt16)
    /// 0xDD H→C
    case result(pad: UInt8, result: UInt8)

    /// Pad numbers are below this.
    public static let maxPads: UInt8 = 16
    /// `caps` status: it works; this kind of computer offers no way to; something is missing on it; set not to.
    public static let statusOK: UInt8 = 0, statusImpossible: UInt8 = 1, statusMissing: UInt8 = 2, statusOff: UInt8 = 3
    public static let featureRumble: UInt32 = 1 << 0
    public static let resultConnected: UInt8 = 0, resultTooMany: UInt8 = 1, resultFailed: UInt8 = 2
    /// What a Mac host says: presenting a controller takes an entitlement that Apple grants per app.
    public static let macCaps = PadMessage.caps(status: statusImpossible, maxPads: 0, features: 0)

    public var encoded: Data {
        var w = ByteWriter(capacity: 18)
        switch self {
        case let .caps(status, maxPads, features): w.u8(0xD8); w.u8(status); w.u8(maxPads); w.u32(features)
        case let .attach(pad, kind, features): w.u8(0xD9); w.u8(pad); w.u8(kind.rawValue); w.u32(features)
        case let .state(pad, s):
            w.u8(0xDA); w.u8(pad); w.u32(s.buttons.rawValue); w.u16(s.leftTrigger); w.u16(s.rightTrigger)
            for v in [s.leftX, s.leftY, s.rightX, s.rightY] { w.u16(UInt16(bitPattern: v)) }
        case let .detach(pad): w.u8(0xDB); w.u8(pad)
        case let .rumble(pad, strong, weak): w.u8(0xDC); w.u8(pad); w.u16(strong); w.u16(weak)
        case let .result(pad, result): w.u8(0xDD); w.u8(pad); w.u8(result)
        }
        return w.data
    }

    /// Bytes after the fields are ignored.
    public static func decode(_ d: Data) throws -> PadMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        func pad() throws -> UInt8 {
            let p = try r.u8()
            guard p < maxPads else { throw WireError.malformed("controller \(p)") }
            return p
        }
        switch t {
        case 0xD8: return .caps(status: try r.u8(), maxPads: try r.u8(), features: try r.u32())
        case 0xD9: return .attach(pad: try pad(), kind: PadKind(rawValue: try r.u8()) ?? .unknown, features: try r.u32())
        case 0xDA:
            let p = try pad()
            var s = PadState()
            s.buttons = PadButtons(rawValue: try r.u32())
            s.leftTrigger = try r.u16()
            s.rightTrigger = try r.u16()
            s.leftX = Int16(bitPattern: try r.u16())
            s.leftY = Int16(bitPattern: try r.u16())
            s.rightX = Int16(bitPattern: try r.u16())
            s.rightY = Int16(bitPattern: try r.u16())
            return .state(pad: p, s)
        case 0xDB: return .detach(pad: try pad())
        case 0xDC: return .rumble(pad: try pad(), strong: try r.u16(), weak: try r.u16())
        case 0xDD: return .result(pad: try pad(), result: try r.u8())
        default: throw WireError.unknownMessage(t)
        }
    }
}
