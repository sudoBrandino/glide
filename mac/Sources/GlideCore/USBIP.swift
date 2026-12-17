import Foundation

// USB redirection (PROTOCOL.md §8, design in docs/USB_REDIRECTION.md): the session messages
// (types 0xA0–0xA4, carried as ClientMessage / HostMessage `.usb`) and the USB/IP URB phase they
// carry. Glide's own fields are little-endian; the USB/IP bytes inside UsbData are USB/IP's own,
// big-endian (Linux Documentation/usb/usbip_protocol.rst). Same rules as tools/mock_host.py,
// checked against docs/usb-vectors.json. The checks and the host's device channels are in
// USBRedirect.swift.

/// §8 constants and detach reasons.
public enum USB {
    /// Largest UsbData payload.
    public static let dataMax = 16 * 1024
    /// Unacknowledged stream bytes a sender may have per device and direction.
    public static let window: UInt64 = 256 * 1024
    /// Ack at least every this many consumed bytes (§8.4).
    public static let ackEvery: UInt64 = 64 * 1024
    /// Devices attached at once in a session.
    public static let maxDevices = 8
    /// Longest name / detail a sender writes (UTF-8 bytes, cut at a character boundary).
    public static let textMax = 255
    /// Largest `transfer_buffer_length` of one submit.
    public static let urbMax: UInt32 = 1 << 20
    /// The viewer's gate: requests (submits and unlinks) pending per device, cancelled submits
    /// included (§8.5 rule 7).
    public static let maxPending = 64
    /// The viewer's gate: sum of the pending and cancelled submits' `transfer_buffer_length` per
    /// device.
    public static let maxPendingBytes: UInt64 = 4 << 20
    /// Completed request numbers remembered, for an unlink that crossed its reply.
    public static let recent = 64
    /// Buffer bytes that inferred endpoint aborts may release per device before a later RET_SUBMIT
    /// on the endpoint confirms them (§8.5 rule 7).
    public static let unconfirmedBytes: UInt64 = 16 << 20
    /// ... and requests.
    public static let unconfirmed = 1024
    /// Seconds the viewer waits for anything about a device it attached.
    public static let attachTimeout = 10
    /// Seconds the viewer's gate may hold a submit back with no reply from usbipd (reason 6).
    public static let holdTimeout = 10
    // Descriptor caps (§8.5): a device over any of them is refused (reason 2) before more is read.
    /// bNumConfigurations.
    public static let maxConfigs = 8
    /// wTotalLength of a configuration or other-speed configuration.
    public static let configMax = 4096
    /// Interface descriptors (alternate settings included) in one configuration.
    public static let maxInterfaces = 32
    /// A HID report descriptor's length, declared or read.
    public static let reportMax = 4096

    // USB/IP speeds (Linux enum usb_device_speed); UsbCaps.speeds bit n = speed n.
    public static let speedLow: UInt8 = 1, speedFull: UInt8 = 2, speedHigh: UInt8 = 3, speedSuper: UInt8 = 5
    /// Low, full and high speed: what v1 offers.
    public static let speedsV1: UInt32 = (1 << 1) | (1 << 2) | (1 << 3)

    // UsbDetach reasons (§8.8).
    public static let detached: UInt8 = 0
    public static let notEnabled: UInt8 = 1
    public static let notAllowed: UInt8 = 2
    public static let unavailable: UInt8 = 3
    public static let unplugged: UInt8 = 4
    public static let tooMany: UInt8 = 5
    public static let protocolError: UInt8 = 6
    public static let ioError: UInt8 = 7
    public static let unsupported: UInt8 = 8
    public static let badUSBIP: UInt8 = 9

    public static func isUSBType(_ t: UInt8) -> Bool { t >= 0xA0 && t <= 0xA4 }

    /// `s` cut to at most `textMax` UTF-8 bytes, never inside a character's encoding.
    static func cut(_ s: String) -> String { SecurityKeyMessage.cut(s) }
}

/// Interface categories (§8.6); `UsbCaps.categories` and host.json `usb.allow` use them.
public struct USBCategories: OptionSet, Hashable, Sendable {
    public let rawValue: UInt32
    public init(rawValue: UInt32) { self.rawValue = rawValue }

    /// HID without keyboard or pointer usages (security keys' FIDO interface).
    public static let hid = USBCategories(rawValue: 1 << 0)
    /// HID keyboards and pointers (a YubiKey's OTP interface included).
    public static let hidInput = USBCategories(rawValue: 1 << 1)
    /// CCID (0x0B).
    public static let smartCard = USBCategories(rawValue: 1 << 2)
    /// Any other class v1 carries.
    public static let other = USBCategories(rawValue: 1 << 3)

    public static let all: USBCategories = [.hid, .hidInput, .smartCard, .other]
    /// What a host presents unless its user says otherwise: security keys and smart cards.
    public static let defaultAllowed: USBCategories = [.hid, .smartCard]

    /// The names host.json, the grant and the vectors use, in bit order.
    public static let names = ["hid", "hid_input", "smart_card", "other"]

    public init(names: [String]) {
        self = USBCategories(rawValue: names.reduce(UInt32(0)) { m, n in
            m | (Self.names.firstIndex(of: n).map { UInt32(1) << UInt32($0) } ?? 0)
        })
    }

    public var names: [String] {
        Self.names.enumerated().filter { rawValue & (UInt32(1) << UInt32($0.offset)) != 0 }.map(\.element)
    }
}

/// UsbAttach (0xA1): the device fields of usbipd's OP_REP_IMPORT, little-endian, and its name.
public struct USBAttach: Equatable, Sendable {
    public var device: UInt32
    /// `busnum << 16 | devnum`: every USB/IP command's `devid`.
    public var devid: UInt32
    /// USB/IP speed (`USB.speedLow` …).
    public var speed: UInt8
    public var vendor: UInt16
    public var product: UInt16
    public var bcdDevice: UInt16
    public var deviceClass: UInt8
    public var deviceSubclass: UInt8
    public var deviceProtocol: UInt8
    /// The active configuration's bConfigurationValue (0: unconfigured).
    public var configuration: UInt8
    public var numConfigurations: UInt8
    public var numInterfaces: UInt8
    /// Informational (the product name the PC shows).
    public var name: String

    public init(device: UInt32, devid: UInt32, speed: UInt8, vendor: UInt16, product: UInt16, bcdDevice: UInt16 = 0,
                deviceClass: UInt8 = 0, deviceSubclass: UInt8 = 0, deviceProtocol: UInt8 = 0, configuration: UInt8 = 1,
                numConfigurations: UInt8 = 1, numInterfaces: UInt8 = 1, name: String = "") {
        self.device = device; self.devid = devid; self.speed = speed; self.vendor = vendor; self.product = product
        self.bcdDevice = bcdDevice; self.deviceClass = deviceClass; self.deviceSubclass = deviceSubclass
        self.deviceProtocol = deviceProtocol; self.configuration = configuration
        self.numConfigurations = numConfigurations; self.numInterfaces = numInterfaces; self.name = name
    }
}

/// One §8 message. Decoding is structural: it fails only on a truncated message; bytes after the
/// defined fields are ignored, UsbData's payload is the rest of the message, invalid UTF-8 is
/// replaced.
public enum USBMessage: Equatable, Sendable {
    /// 0xA0 H→C: what the host can present.
    case caps(speeds: UInt32, maxDevices: UInt8, categories: UInt32)
    /// 0xA1 C→H: a new device channel.
    case attach(USBAttach)
    /// 0xA2 either way: the next bytes of the device's URB-phase stream.
    case data(device: UInt32, data: Data)
    /// 0xA3 either way: stream bytes of this device the ack's sender has consumed so far.
    case ack(device: UInt32, bytes: UInt64)
    /// 0xA4 either way: the device is gone, or refused.
    case detach(device: UInt32, reason: UInt8, detail: String)

    /// The device a message belongs to (nil for caps).
    public var device: UInt32? {
        switch self {
        case .caps: return nil
        case let .attach(a): return a.device
        case let .data(d, _), let .ack(d, _), let .detach(d, _, _): return d
        }
    }

    public var encoded: Data {
        var w = ByteWriter(capacity: 16)
        switch self {
        case let .caps(s, m, c): w.u8(0xA0); w.u32(s); w.u8(m); w.u32(c)
        case let .attach(a):
            w.u8(0xA1); w.u32(a.device); w.u32(a.devid); w.u8(a.speed); w.u16(a.vendor); w.u16(a.product)
            w.u16(a.bcdDevice); w.u8(a.deviceClass); w.u8(a.deviceSubclass); w.u8(a.deviceProtocol)
            w.u8(a.configuration); w.u8(a.numConfigurations); w.u8(a.numInterfaces); w.str(USB.cut(a.name))
        case let .data(d, data): w.u8(0xA2); w.u32(d); w.bytes(data)
        case let .ack(d, n): w.u8(0xA3); w.u32(d); w.u64(n)
        case let .detach(d, r, detail): w.u8(0xA4); w.u32(d); w.u8(r); w.str(USB.cut(detail))
        }
        return w.data
    }

    public static func decode(_ d: Data) throws -> USBMessage {
        var r = ByteReader(d)
        let t = try r.u8()
        switch t {
        case 0xA0: return .caps(speeds: try r.u32(), maxDevices: try r.u8(), categories: try r.u32())
        case 0xA1:
            let device = try r.u32(), devid = try r.u32(), speed = try r.u8(), vendor = try r.u16(), product = try r.u16()
            let bcd = try r.u16(), cls = try r.u8(), sub = try r.u8(), proto = try r.u8()
            let cfg = try r.u8(), ncfg = try r.u8(), nif = try r.u8()
            return .attach(USBAttach(device: device, devid: devid, speed: speed, vendor: vendor, product: product, bcdDevice: bcd,
                                     deviceClass: cls, deviceSubclass: sub, deviceProtocol: proto, configuration: cfg,
                                     numConfigurations: ncfg, numInterfaces: nif, name: try r.str()))
        case 0xA2:
            let dev = try r.u32()
            return .data(device: dev, data: r.rest())
        case 0xA3:
            let dev = try r.u32()
            return .ack(device: dev, bytes: try r.u64())
        case 0xA4:
            let dev = try r.u32(), reason = try r.u8()
            return .detach(device: dev, reason: reason, detail: try r.str())
        default: throw WireError.unknownMessage(t)
        }
    }
}

// MARK: - USB/IP URB phase

/// USB/IP's URB phase (usbip_protocol.rst): 48-byte big-endian headers, a submit's OUT data after
/// its header and a RET_SUBMIT's IN data after its own.
public enum USBIP {
    public static let headerSize = 48
    public static let cmdSubmit: UInt32 = 1
    public static let cmdUnlink: UInt32 = 2
    public static let retSubmit: UInt32 = 3
    public static let retUnlink: UInt32 = 4
    public static let dirOut: UInt32 = 0
    public static let dirIn: UInt32 = 1
    /// Linux's URB_DIR_IN, which vhci puts in an IN submit's `transfer_flags`.
    public static let urbDirIn: UInt32 = 0x200
    /// `-ECONNRESET`: the status of an unlink that won.
    public static let econnreset: Int32 = -104
    /// `-EPIPE`: a stall.
    public static let epipe: Int32 = -32

    /// Not isochronous: `number_of_packets` 0xFFFFFFFF (the spec) or 0 (as Linux often sends).
    public static func notIsochronous(_ n: UInt32) -> Bool { n == 0 || n == 0xFFFF_FFFF }

    /// USBIP_CMD_SUBMIT. `numberOfPackets` 0 is what Linux's vhci sends for a non-isochronous
    /// transfer, and what usbipd-win (which reads any positive count as isochronous) expects.
    public static func submit(seqnum: UInt32, devid: UInt32, direction: UInt32, ep: UInt32, length: UInt32,
                              setup: [UInt8] = [UInt8](repeating: 0, count: 8), data: Data = Data(), flags: UInt32? = nil,
                              startFrame: UInt32 = 0, numberOfPackets: UInt32 = 0, interval: UInt32 = 0) -> Data {
        var w = BEWriter()
        w.words([cmdSubmit, seqnum, devid, direction, ep, flags ?? (direction == dirIn ? urbDirIn : 0), length, startFrame,
                 numberOfPackets, interval])
        w.bytes(setup.count == 8 ? setup : [UInt8](repeating: 0, count: 8))
        w.bytes(data)
        return w.data
    }

    public static func unlink(seqnum: UInt32, devid: UInt32, target: UInt32, direction: UInt32 = 0, ep: UInt32 = 0) -> Data {
        var w = BEWriter()
        w.words([cmdUnlink, seqnum, devid, direction, ep, target])
        w.bytes([UInt8](repeating: 0, count: 24))
        return w.data
    }

    public static func retSubmit(seqnum: UInt32, status: Int32, actual: UInt32, data: Data = Data(), startFrame: UInt32 = 0,
                                 numberOfPackets: UInt32 = 0xFFFF_FFFF) -> Data {
        var w = BEWriter()
        w.words([retSubmit, seqnum, 0, 0, 0, UInt32(bitPattern: status), actual, startFrame, numberOfPackets, 0])
        w.bytes([UInt8](repeating: 0, count: 8))
        w.bytes(data)
        return w.data
    }

    public static func retUnlink(seqnum: UInt32, status: Int32) -> Data {
        var w = BEWriter()
        w.words([retUnlink, seqnum, 0, 0, 0, UInt32(bitPattern: status)])
        w.bytes([UInt8](repeating: 0, count: 24))
        return w.data
    }
}

/// One 48-byte USB/IP header, any command. Field names follow usbip_protocol.rst; which of the
/// five command-specific words means what depends on `command`.
public struct USBIPHeader: Equatable, Sendable {
    public var command: UInt32
    public var seqnum: UInt32
    public var devid: UInt32
    public var direction: UInt32
    public var ep: UInt32
    /// The five command-specific words (offsets 20–39).
    public var words: [UInt32]
    /// Bytes 40–47: a submit's setup packet.
    public var setup: [UInt8]

    /// Parses the first 48 bytes of `b` (nil if shorter).
    public init?<C: Collection>(_ b: C) where C.Element == UInt8 {
        guard b.count >= USBIP.headerSize else { return nil }
        let a = Array(b.prefix(USBIP.headerSize))
        func w(_ i: Int) -> UInt32 { UInt32(a[i]) << 24 | UInt32(a[i + 1]) << 16 | UInt32(a[i + 2]) << 8 | UInt32(a[i + 3]) }
        command = w(0); seqnum = w(4); devid = w(8); direction = w(12); ep = w(16)
        words = (0..<5).map { w(20 + 4 * $0) }
        setup = Array(a[40..<48])
    }

    // CMD_SUBMIT
    public var transferFlags: UInt32 { words[0] }
    public var transferBufferLength: UInt32 { words[1] }
    public var startFrame: UInt32 { words[2] }
    public var numberOfPackets: UInt32 { words[3] }
    public var interval: UInt32 { words[4] }
    // CMD_UNLINK
    public var unlinkSeqnum: UInt32 { words[0] }
    // RET_SUBMIT / RET_UNLINK
    public var status: Int32 { Int32(bitPattern: words[0]) }
    public var actualLength: UInt32 { words[1] }
}

/// Big-endian writer for USB/IP headers.
struct BEWriter {
    var data = Data()
    mutating func words(_ ws: [UInt32]) {
        for v in ws { data.append(contentsOf: [UInt8(v >> 24), UInt8(v >> 16 & 0xFF), UInt8(v >> 8 & 0xFF), UInt8(v & 0xFF)]) }
    }
    mutating func bytes(_ b: [UInt8]) { data.append(contentsOf: b) }
    mutating func bytes(_ d: Data) { data.append(d) }
}

/// A byte queue for the stream parsers: appends at the end, takes from the front, compacts now and
/// then so a stream fed a byte at a time stays linear.
struct ByteQueue {
    private var buf: [UInt8] = []
    private var head = 0

    var count: Int { buf.count - head }
    var isEmpty: Bool { count == 0 }

    mutating func append(_ d: Data) { buf.append(contentsOf: d) }

    /// The first `n` bytes (n ≤ count), left in place.
    func peek(_ n: Int) -> ArraySlice<UInt8> { buf[head ..< head + n] }

    mutating func take(_ n: Int) -> ArraySlice<UInt8> {
        let s = buf[head ..< head + n]
        head += n
        if head == buf.count {
            buf.removeAll(keepingCapacity: true); head = 0
        } else if head >= 4096 && head * 2 >= buf.count {
            buf.removeFirst(head); head = 0
        }
        return s
    }
}

/// Complete USB/IP commands out of a command stream (a header, then a submit's OUT data), for a
/// side that has already checked them (the viewer after its gate, the tests' mock device).
public struct USBIPCommandReader {
    public struct Command: Equatable, Sendable {
        public var header: USBIPHeader
        /// A submit's OUT data (empty for IN and for an unlink).
        public var data: Data
    }

    private var q = ByteQueue()
    public init() {}

    /// Commands completed by `d`. A header whose command isn't 1 or 2, or a submit over
    /// `USB.urbMax`, ends the stream (nil).
    public mutating func feed(_ d: Data) -> [Command]? {
        q.append(d)
        var out: [Command] = []
        while q.count >= USBIP.headerSize {
            guard let h = USBIPHeader(q.peek(USBIP.headerSize)) else { break }
            guard h.command == USBIP.cmdSubmit || h.command == USBIP.cmdUnlink,
                  h.command == USBIP.cmdUnlink || h.transferBufferLength <= USB.urbMax else { return nil }
            let body = h.command == USBIP.cmdSubmit && h.direction == USBIP.dirOut ? Int(h.transferBufferLength) : 0
            guard q.count >= USBIP.headerSize + body else { break }
            _ = q.take(USBIP.headerSize)
            out.append(Command(header: h, data: Data(q.take(body))))
        }
        return out
    }
}
