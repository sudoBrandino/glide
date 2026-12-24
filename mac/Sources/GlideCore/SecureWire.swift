import Foundation

/// Messages of the inner connection between this viewer and a Windows PC's broker (docs/PROTOCOL.md
/// §10.4). Every message has one fixed size, except `frame`. Anything else is an error, and the
/// connection ends.
public enum SecureWire {
    /// Largest record body (ciphertext and tag) that the viewer may send.
    public static let maxFromViewer = 1024
    /// Largest record body that the broker may send.
    public static let maxFromBroker = 4 * 1024 * 1024
    public static let maxWidth: UInt16 = 3840, maxHeight: UInt16 = 2160

    /// The keys that a KeyPress may name (Keyboard page). Print Screen, the lock keys, Menu and the
    /// Windows keys are missing on purpose: some of them switch on accessibility features.
    public static func keyAllowed(_ usage: UInt16) -> Bool {
        switch usage {
        case 0x04 ... 0x38, 0x3A ... 0x45, 0x4A ... 0x52, 0x54 ... 0x64, 0x87, 0x89: return true
        default: return false
        }
    }
}

/// `Screen` (§10.4): what the PC shows, and what this viewer may do with it.
public struct SecureScreen: Equatable, Sendable {
    public enum Kind: UInt8, Sendable { case desktop = 0, prompt, lock, other, otherSession }
    public enum Access: UInt8, Sendable { case none = 0, see = 1, control = 3 }
    /// Why there is no access. For the text, except `clock`.
    public enum Why: UInt8, Sendable {
        case none = 0, notAllowed, policy, otherWindow, accessibilityMenu
        /// The lock screen shows its clock. The viewer may ask for the sign-in field.
        case clock
        /// The same, but only Ctrl+Alt+Del at the PC gets past it.
        case clockNeedsPC
    }

    /// The PC's number for the window in front; 0 without access and for the desktop.
    public var prompt: UInt64
    public var kind: Kind
    public var access: Access
    public var why: Why

    public init(prompt: UInt64, kind: Kind, access: Access, why: Why = .none) {
        self.prompt = prompt; self.kind = kind; self.access = access; self.why = why
    }

    public static let desktop = SecureScreen(prompt: 0, kind: .desktop, access: .control)

    /// The combinations that §10.4 allows.
    public var isValid: Bool {
        if why == .clock || why == .clockNeedsPC, kind != .lock || access != .none { return false }
        switch kind {
        case .desktop: return access == .control && prompt == 0
        case .otherSession: return access == .none && prompt == 0
        case .prompt, .lock, .other: return (access == .none) == (prompt == 0)
        }
    }
}

/// Broker → viewer.
public enum SecureFromBroker: Equatable, Sendable {
    public enum Dropped: Equatable, Sendable {
        case tooOld, tooEarly, otherPrompt
        /// Too many tries without an unlock: the next one counts in so many seconds.
        case wait(UInt16)
        /// A reason that a newer PC has. What it means is unknown here, but the input is lost all the same.
        case other(UInt8)

        public var reason: UInt8 {
            switch self {
            case .tooOld: return 0
            case .tooEarly: return 1
            case .otherPrompt: return 2
            case .wait: return 3
            case let .other(reason): return reason
            }
        }
    }

    case authResult(UInt8)
    case pairReveal(Data)
    case challenge(Data)
    case screen(SecureScreen)
    case screenVideo(width: UInt16, height: UInt16)
    case frame(prompt: UInt64, id: UInt32, keyframe: Bool, data: Data)
    case inputDropped(drop: UInt32, why: Dropped)
    case keyHeld(UInt16)
    /// False: the PC couldn't be locked.
    case lockResult(locked: Bool)

    public var encoded: Data {
        var w = ByteWriter()
        switch self {
        case let .authResult(c): w.u8(0x08); w.u8(c)
        case let .pairReveal(n): w.u8(0x09); w.bytes(n)
        case let .challenge(c): w.u8(0x20); w.bytes(c)
        case let .screen(s): w.u8(0x21); w.u64(s.prompt); w.u8(s.kind.rawValue); w.u8(s.access.rawValue); w.u8(s.why.rawValue)
        case let .screenVideo(width, height): w.u8(0x22); w.u16(width); w.u16(height)
        case let .frame(prompt, id, keyframe, data): w.u8(0x23); w.u64(prompt); w.u32(id); w.u8(keyframe ? 1 : 0); w.bytes(data)
        case let .inputDropped(drop, why): w.u8(0x24); w.u32(drop); w.u8(why.reason)
            if case let .wait(seconds) = why { w.u16(seconds) }
        case let .keyHeld(usage): w.u8(0x25); w.u16(usage)
        case let .lockResult(locked): w.u8(0x26); w.u8(locked ? 0 : 1)
        }
        return w.data
    }

    public static func decode(_ d: Data) throws -> SecureFromBroker {
        var r = ByteReader(d)
        let m: SecureFromBroker
        switch try r.u8() {
        case 0x08: m = .authResult(try r.u8())
        case 0x09: m = .pairReveal(try r.bytes(32))
        case 0x20: m = .challenge(try r.bytes(16))
        case 0x21:
            let prompt = try r.u64(), kind = try r.u8(), access = try r.u8(), why = try r.u8()
            guard let k = SecureScreen.Kind(rawValue: kind), let a = SecureScreen.Access(rawValue: access), let y = SecureScreen.Why(rawValue: why)
            else { throw WireError.malformed("unknown screen") }
            let s = SecureScreen(prompt: prompt, kind: k, access: a, why: y)
            guard s.isValid else { throw WireError.malformed("screen and access don't fit") }
            m = .screen(s)
        case 0x22:
            let w = try r.u16(), h = try r.u16()
            guard w > 0, h > 0, w % 2 == 0, h % 2 == 0, w <= SecureWire.maxWidth, h <= SecureWire.maxHeight else { throw WireError.malformed("picture size") }
            m = .screenVideo(width: w, height: h)
        case 0x23:
            let prompt = try r.u64(), id = try r.u32(), keyframe = try r.flag(), data = r.rest()
            guard prompt != 0, !data.isEmpty else { throw WireError.malformed("empty frame") }
            m = .frame(prompt: prompt, id: id, keyframe: keyframe, data: data)
        case 0x24:
            let drop = try r.u32()
            switch try r.u8() {
            case 0: m = .inputDropped(drop: drop, why: .tooOld)
            case 1: m = .inputDropped(drop: drop, why: .tooEarly)
            case 2: m = .inputDropped(drop: drop, why: .otherPrompt)
            case 3: m = .inputDropped(drop: drop, why: .wait(try r.u16()))
            // More can follow it, for those who know it.
            case let reason: return .inputDropped(drop: drop, why: .other(reason))
            }
        case 0x25: m = .keyHeld(try r.u16())
        case 0x26: m = .lockResult(locked: !(try r.flag()))
        case let t: throw WireError.unknownMessage(t)
        }
        guard r.remaining == 0 else { throw WireError.malformed("too long") }
        return m
    }
}

/// `Input` (§10.4). Positions are relative to the picture: 0 = left or top edge, 65535 = right or
/// bottom edge. Key presses and clicks are whole ones, so nothing can stay held on the PC.
public enum SecureInput: Equatable, Sendable {
    public enum Button: UInt8, Sendable { case left = 0, right = 1 }
    public struct Modifiers: OptionSet, Sendable, Hashable {
        public let rawValue: UInt8
        public init(rawValue: UInt8) { self.rawValue = rawValue }
        public static let ctrl = Modifiers(rawValue: 1), shift = Modifiers(rawValue: 2), alt = Modifiers(rawValue: 4), altGr = Modifiers(rawValue: 8)
    }

    case keyPress(usage: UInt16, modifiers: Modifiers)
    case pointer(x: UInt16, y: UInt16)
    case click(x: UInt16, y: UInt16, button: Button)
    case wheel(x: UInt16, y: UInt16, dy: Int16)
    /// Ctrl+Alt+Del, on the lock screen only.
    case secureAttention

    func write(_ w: inout ByteWriter) {
        var used = 0
        switch self {
        case let .keyPress(usage, modifiers): w.u8(0); w.u16(usage); w.u8(modifiers.rawValue); used = 3
        case let .pointer(x, y): w.u8(1); w.u16(x); w.u16(y); used = 4
        case let .click(x, y, button): w.u8(2); w.u16(x); w.u16(y); w.u8(button.rawValue); used = 5
        case let .wheel(x, y, dy): w.u8(3); w.u16(x); w.u16(y); w.u16(UInt16(bitPattern: dy)); used = 6
        case .secureAttention: w.u8(4)
        }
        w.bytes(Data(count: 8 - used))
    }

    static func read(_ r: inout ByteReader) throws -> SecureInput {
        let kind = try r.u8()
        var b = ByteReader(try r.bytes(8))
        let m: SecureInput
        switch kind {
        case 0:
            let usage = try b.u16(), mods = try b.u8()
            guard SecureWire.keyAllowed(usage), mods < 16 else { throw WireError.malformed("key") }
            m = .keyPress(usage: usage, modifiers: Modifiers(rawValue: mods))
        case 1: m = .pointer(x: try b.u16(), y: try b.u16())
        case 2:
            let x = try b.u16(), y = try b.u16()
            guard let button = Button(rawValue: try b.u8()) else { throw WireError.malformed("button") }
            m = .click(x: x, y: y, button: button)
        case 3: m = .wheel(x: try b.u16(), y: try b.u16(), dy: Int16(bitPattern: try b.u16()))
        case 4: m = .secureAttention
        default: throw WireError.malformed("unknown input")
        }
        guard b.rest().allSatisfy({ $0 == 0 }) else { throw WireError.malformed("unused bytes aren't 0") }
        return m
    }
}

/// Viewer → broker. Decoding is for tests: the broker is written in Rust.
public enum SecureToBroker: Equatable, Sendable {
    case pairConfirm(Bool)
    case alive(Data)
    case shown(prompt: UInt64, id: UInt32)
    case input(challenge: Data, prompt: UInt64, SecureInput)
    case dropSeen(UInt32)
    case needKeyframe(prompt: UInt64)
    /// Bring up the sign-in field, instead of the clock.
    case showSignIn

    public var encoded: Data {
        var w = ByteWriter()
        switch self {
        case let .pairConfirm(yes): w.u8(0x0A); w.u8(yes ? 1 : 0)
        case let .alive(c): w.u8(0x30); w.bytes(c)
        case let .shown(prompt, id): w.u8(0x31); w.u64(prompt); w.u32(id)
        case let .input(challenge, prompt, input): w.u8(0x32); w.bytes(challenge); w.u64(prompt); input.write(&w)
        case let .dropSeen(n): w.u8(0x33); w.u32(n)
        case let .needKeyframe(prompt): w.u8(0x34); w.u64(prompt)
        case .showSignIn: w.u8(0x35)
        }
        return w.data
    }

    public static func decode(_ d: Data) throws -> SecureToBroker {
        var r = ByteReader(d)
        let m: SecureToBroker
        switch try r.u8() {
        case 0x0A: m = .pairConfirm(try r.flag())
        case 0x30: m = .alive(try r.bytes(16))
        case 0x31: m = .shown(prompt: try r.u64(), id: try r.u32())
        case 0x32: m = .input(challenge: try r.bytes(16), prompt: try r.u64(), try SecureInput.read(&r))
        case 0x33: m = .dropSeen(try r.u32())
        case 0x34: m = .needKeyframe(prompt: try r.u64())
        case 0x35: m = .showSignIn
        case let t: throw WireError.unknownMessage(t)
        }
        guard r.remaining == 0 else { throw WireError.malformed("too long") }
        return m
    }
}

extension ByteReader {
    /// A byte that must be 0 or 1.
    mutating func flag() throws -> Bool {
        switch try u8() {
        case 0: return false
        case 1: return true
        default: throw WireError.malformed("not 0 or 1")
        }
    }
}
