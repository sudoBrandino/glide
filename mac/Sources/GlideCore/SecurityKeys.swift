import Foundation

// Security-key forwarding (PROTOCOL.md §7, design in docs/SECURITY_KEYS.md): the wire messages
// (types 0x90–0x95, carried as ClientMessage / HostMessage `.securityKey`) and which kinds a side
// may offer. The host implements ssh-agent (`SecurityKeyPolicy.implementedKinds`); its channels
// are HostSecurityKeyChannels (SecurityKeyChannels.swift) and its socket AgentSocket.swift. Same
// rules as Windows `seckey` and tools/mock_host.py, checked against docs/sk-vectors.json.

/// One §7 message. Decoding is structural: it fails only on a truncated message; bytes after the
/// defined fields are ignored, SkData's payload is the rest of the message, invalid UTF-8 is
/// replaced.
public enum SecurityKeyMessage: Equatable, Sendable {
    /// 0x90 H→C: the kinds the host offers.
    case caps(kinds: UInt32)
    /// 0x91 C→H: the kinds the user switched on for this session.
    case enable(kinds: UInt32)
    /// 0x92 H→C: a new channel. `label` is informational (logs only).
    case open(channel: UInt32, kind: UInt8, label: String)
    /// 0x93 either way: the next bytes of the channel's stream.
    case data(channel: UInt32, data: Data)
    /// 0x94 either way: SkData bytes of this channel the ack's sender has consumed so far.
    case ack(channel: UInt32, bytes: UInt64)
    /// 0x95 either way: the channel is gone (or refused).
    case close(channel: UInt32, reason: UInt8, detail: String)

    /// An OpenSSH agent connection (the agent protocol, carried opaquely).
    public static let kindSSHAgent: UInt8 = 1
    /// Reserved: the Chromium webAuthenticationProxy bridge (SECURITY_KEYS.md design B).
    public static let kindWebAuthnProxy: UInt8 = 2
    /// Reserved: raw CTAP for a virtual CTAPHID device (SECURITY_KEYS.md design A).
    public static let kindCTAP: UInt8 = 3
    /// Every kind this protocol version defines, as `kinds` bits (bit n = kind n).
    public static let kindsDefined: UInt32 = kindBit(kindSSHAgent) | kindBit(kindWebAuthnProxy) | kindBit(kindCTAP)

    /// Largest SkData payload.
    public static let dataMax = 16 * 1024
    /// Unacknowledged SkData bytes a sender may have per channel and direction.
    public static let window: UInt64 = 256 * 1024
    /// Channels open at once in a session.
    public static let maxChannels = 8
    /// Longest label / detail a sender writes (UTF-8 bytes, cut at a character boundary).
    public static let textMax = 255

    // SkClose reasons (PROTOCOL.md §7.6).
    public static let closeClosed: UInt8 = 0
    public static let closeNotEnabled: UInt8 = 1
    public static let closePolicy: UInt8 = 2
    public static let closeUnavailable: UInt8 = 3
    public static let closeDenied: UInt8 = 4
    public static let closeTooMany: UInt8 = 5
    public static let closeProtocol: UInt8 = 6
    public static let closeIO: UInt8 = 7
    public static let closeRateLimited: UInt8 = 8

    /// The `kinds` bit of `kind` (0 for a value that has none).
    public static func kindBit(_ kind: UInt8) -> UInt32 { kind < 32 ? UInt32(1) << UInt32(kind) : 0 }

    public static func isSecurityKeyType(_ t: UInt8) -> Bool { t >= 0x90 && t <= 0x95 }

    /// `s` cut to at most `textMax` UTF-8 bytes, never inside a character's encoding.
    static func cut(_ s: String) -> String {
        if s.utf8.count <= textMax { return s }
        var scalars = String.UnicodeScalarView()
        var n = 0
        for u in s.unicodeScalars {
            let w = u.value < 0x80 ? 1 : u.value < 0x800 ? 2 : u.value < 0x10000 ? 3 : 4
            if n + w > textMax { break }
            n += w
            scalars.append(u)
        }
        return String(scalars)
    }

    /// The channel a message belongs to (nil for caps / enable).
    public var channel: UInt32? {
        switch self {
        case .caps, .enable: return nil
        case let .open(ch, _, _), let .data(ch, _), let .ack(ch, _), let .close(ch, _, _): return ch
        }
    }

    public var encoded: Data {
        var w = ByteWriter(capacity: 16)
        switch self {
        case let .caps(k): w.u8(0x90); w.u32(k)
        case let .enable(k): w.u8(0x91); w.u32(k)
        case let .open(ch, kind, label): w.u8(0x92); w.u32(ch); w.u8(kind); w.str(Self.cut(label))
        case let .data(ch, d): w.u8(0x93); w.u32(ch); w.bytes(d)
        case let .ack(ch, n): w.u8(0x94); w.u32(ch); w.u64(n)
        case let .close(ch, r, d): w.u8(0x95); w.u32(ch); w.u8(r); w.str(Self.cut(d))
        }
        return w.data
    }

    public static func decode(_ d: Data) throws -> SecurityKeyMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        switch t {
        case 0x90: return .caps(kinds: try r.u32())
        case 0x91: return .enable(kinds: try r.u32())
        case 0x92:
            let ch = try r.u32(), kind = try r.u8()
            return .open(channel: ch, kind: kind, label: try r.str())
        case 0x93:
            let ch = try r.u32()
            return .data(channel: ch, data: r.rest())
        case 0x94:
            let ch = try r.u32()
            return .ack(channel: ch, bytes: try r.u64())
        case 0x95:
            let ch = try r.u32(), reason = try r.u8()
            return .close(channel: ch, reason: reason, detail: try r.str())
        default: throw WireError.unknownMessage(t)
        }
    }
}

/// host.json `"securityKeys": {"enabled": false}`: whether this Mac offers security-key
/// forwarding (today the SSH agent) to viewers at all (PROTOCOL.md §7.8). Off by default (Settings
/// → Sharing → "Let a connected PC lend its security keys (SSH)").
public struct SecurityKeySettings: Codable, Equatable, Sendable {
    public var enabled: Bool?

    public init(enabled: Bool? = nil) { self.enabled = enabled }

    public var isEnabled: Bool { enabled ?? false }
}

/// Which kinds a side may offer (host: SkCaps) or enable (viewer: SkEnable): its own switch, and
/// in a Glide Cloud session the grant's `security_keys` (ENTERPRISE.md §6.3), which denies
/// everything unless it says otherwise. Same rule as Windows `seckey::allowed_kinds` and
/// mock_host.py `sk_policy` (docs/sk-vectors.json "policy").
public enum SecurityKeyPolicy {
    /// Kinds this build's host implements: ssh-agent (SECURITY_KEYS.md §9 phase 5). The Mac viewer
    /// implements none and never sets caps bit 17.
    public static let implementedKinds: UInt32 = SecurityKeyMessage.kindBit(SecurityKeyMessage.kindSSHAgent)

    /// `permissions` nil = a LAN session.
    public static func allowedKinds(setting: Bool, permissions: CloudPermissions?) -> UInt32 {
        guard setting else { return 0 }
        guard let p = permissions else { return SecurityKeyMessage.kindsDefined }
        return ManagedPermissions.effective(p).securityKeys.kinds
    }

    /// What the host puts in SkCaps (0 = it doesn't send SkCaps). Nothing in a Glide Cloud
    /// session for now, whatever the grant says: forwarding there waits for the
    /// `session.security_key` audit events (SECURITY_KEYS.md §9 phase 5), and the Windows viewer
    /// clears caps bit 17 in managed sessions until then too. `allowedKinds` (the shared policy
    /// vectors) and the transport filter (`ManagedPermissions.securityKeyAllowed`) stay as
    /// specified, so lifting this gate is the only change needed once the audit events exist.
    public static func usableKinds(setting: Bool, permissions: CloudPermissions?) -> UInt32 {
        guard permissions == nil else { return 0 }
        return allowedKinds(setting: setting, permissions: permissions) & implementedKinds
    }
}
