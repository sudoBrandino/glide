import CoreGraphics
import Foundation

// The Mac viewer's (glide-viewer) pure logic, unit-tested by glide-selftest: Mac key codes to
// USB HID usages with the modifier remap, pointer normalization over the drawn video, scroll
// conversion, ClientHello contents, reconnect timing and status texts.

/// CursorShape and CursorShapeRef (§3). Visibility is independent of the selected shape.
public struct ViewerCursorCache {
    // The host forgets the same definitions when the viewer has to start over.
    public static let maxShapes = 1024
    public static let maxBytes = 64 << 20

    public struct Shape: Equatable, Sendable {
        public let w: Int, h: Int, hotX: Int, hotY: Int
        /// Top-down BGRA, premultiplied once for Core Graphics.
        public let bgra: Data
    }

    private var shapes: [UInt32: Shape] = [:]
    private var bytes = 0
    private var selected: UInt32?
    public var current: Shape? { selected.flatMap { shapes[$0] } }

    public init() {}

    /// Return to the system arrow without forgetting definitions the host can still reference.
    public mutating func clearSelection() { selected = nil }

    /// Both operations return a shape only when the displayed image or hotspot changes.
    public mutating func select(_ id: UInt32) -> Shape? {
        guard selected != id, let shape = shapes[id] else { return nil }
        selected = id
        return shape
    }

    public mutating func define(_ id: UInt32, w: UInt16, h: UInt16, hotX: UInt16, hotY: UInt16, bgra: Data) -> Shape? {
        guard (1...256).contains(w), (1...256).contains(h), bgra.count == Int(w) * Int(h) * 4 else { return nil }
        var pixels = bgra
        pixels.withUnsafeMutableBytes { (p: UnsafeMutableRawBufferPointer) in
            for i in stride(from: 0, to: p.count, by: 4) {
                let a = Int(p[i + 3])
                if a == 255 { continue }
                for c in i..<(i + 3) { p[c] = UInt8((Int(p[c]) * a + 127) / 255) }
            }
        }
        let shape = Shape(w: Int(w), h: Int(h), hotX: Int(min(hotX, w - 1)), hotY: Int(min(hotY, h - 1)), bgra: pixels)
        if shapes[id] == shape { return select(id) }
        if let old = shapes.removeValue(forKey: id) { bytes -= old.bgra.count }
        if shapes.count >= Self.maxShapes || bytes + pixels.count > Self.maxBytes {
            shapes.removeAll()
            bytes = 0
        }
        shapes[id] = shape
        bytes += pixels.count
        selected = id
        return shape
    }
}

/// macOS virtual key code (kVK_*) -> USB HID Keyboard page (0x07) usage: the inverse of
/// `HIDKeymap`, so a key typed here lands on the same key at the host.
public enum MacKeymap {
    /// Mac key codes several HID usages map to: which usage this viewer sends.
    static let preferred: [UInt16: UInt16] = [
        0x2A: 0x31,  // backslash (0x32 non-US # shares the Mac key)
        0x69: 0x46,  // F13 position = Print Screen
        0x6B: 0x47,  // F14 position = Scroll Lock
        0x71: 0x48,  // F15 position = Pause
        0x72: 0x49,  // Help position = Insert
        0x5F: 0x85,  // JIS keypad comma
        0x68: 0x90,  // Kana = LANG1
        0x66: 0x91,  // Eisu = LANG2
    ]

    static let table: [UInt16: UInt16] = {
        var t: [UInt16: UInt16] = [:]
        for usage in HIDKeymap.table.keys.sorted() {
            guard let code = HIDKeymap.table[usage], t[code] == nil else { continue }
            t[code] = usage
        }
        for (code, usage) in MacKeymap.preferred { t[code] = usage }
        return t
    }()

    /// Mac key codes with a usage (for tests).
    public static var mappedKeyCodes: [UInt16] { table.keys.sorted() }

    /// The HID usage for a Mac key code, without remapping. `iso`: this Mac's keyboard is ISO,
    /// where macOS swaps the key left of 1 (kVK_ISO_Section) and the extra key left of Z
    /// (kVK_ANSI_Grave) relative to their HID usages (see `HIDKeymap.macKeyCode`).
    public static func usage(forMacKeyCode code: UInt16, iso: Bool = false) -> UInt16? {
        if iso {
            switch code {
            case 0x0A: return 0x35
            case 0x32: return 0x64
            default: break
            }
        }
        return table[code]
    }

    /// docs/WINDOWS_HOST.md "Keyboard mapping": Command -> Control, Control -> Windows (GUI),
    /// Option -> Alt (already Alt). Other usages pass through.
    public static func remap(_ usage: UInt16) -> UInt16 {
        switch usage {
        case 0xE3: return 0xE0  // left Command -> left Control
        case 0xE7: return 0xE4  // right Command -> right Control
        case 0xE0: return 0xE3  // left Control -> left GUI
        case 0xE4: return 0xE7  // right Control -> right GUI
        default: return usage
        }
    }

    /// Whether modifiers change places in a session: when that is wanted, but never for another Mac, whose
    /// keys are the same.
    public static func remaps(wanted: Bool, host: HostType) -> Bool { wanted && host != .mac }

    /// The usage to send for a Mac key code.
    public static func hidUsage(forMacKeyCode code: UInt16, iso: Bool = false, remap doRemap: Bool) -> UInt16? {
        guard let u = usage(forMacKeyCode: code, iso: iso) else { return nil }
        return doRemap ? remap(u) : u
    }

    public static let capsLockKeyCode: UInt16 = 0x39
    /// The modifier keys `modifierIsDown` tracks: left/right Shift, Control, Option, Command.
    public static let modifierKeyCodes: [UInt16] = [0x38, 0x3C, 0x3B, 0x3E, 0x3A, 0x3D, 0x37, 0x36]

    /// The modifier keys physically down, per key (`isDown`: e.g. `CGEventSource.keyState`).
    /// Not from flags: `NSEvent.modifierFlags` has no left/right bits, so both sides would look down.
    public static func modifiersDown(_ isDown: (UInt16) -> Bool) -> [UInt16] { modifierKeyCodes.filter(isDown) }

    // Device-dependent modifier bits (IOKit NX_DEVICE*KEYMASK), present in NSEvent.modifierFlags
    // and CGEventFlags raw values, plus the device-independent masks.
    static let lCtl: UInt64 = 0x0001, lShift: UInt64 = 0x0002, rShift: UInt64 = 0x0004, lCmd: UInt64 = 0x0008
    static let rCmd: UInt64 = 0x0010, lAlt: UInt64 = 0x0020, rAlt: UInt64 = 0x0040, rCtl: UInt64 = 0x2000
    static let shiftMask: UInt64 = 0x20000, controlMask: UInt64 = 0x40000, optionMask: UInt64 = 0x80000, commandMask: UInt64 = 0x100000

    /// For a flags-changed event of modifier key `code`: is that key now down? nil = not a
    /// modifier this tracks (Caps Lock and Fn are not). Uses the left/right device bits, falling
    /// back to the generic mask when an event carries no device bits for that modifier.
    public static func modifierIsDown(keyCode code: UInt16, flags: UInt64) -> Bool? {
        func side(_ bit: UInt64, _ pair: UInt64, _ generic: UInt64) -> Bool {
            flags & pair != 0 ? flags & bit != 0 : flags & generic != 0
        }
        switch code {
        case 0x38: return side(lShift, lShift | rShift, shiftMask)
        case 0x3C: return side(rShift, lShift | rShift, shiftMask)
        case 0x3B: return side(lCtl, lCtl | rCtl, controlMask)
        case 0x3E: return side(rCtl, lCtl | rCtl, controlMask)
        case 0x3A: return side(lAlt, lAlt | rAlt, optionMask)
        case 0x3D: return side(rAlt, lAlt | rAlt, optionMask)
        case 0x37: return side(lCmd, lCmd | rCmd, commandMask)
        case 0x36: return side(rCmd, lCmd | rCmd, commandMask)
        default: return nil
        }
    }
}

/// Pointer position -> `MouseMove` coordinates (PROTOCOL.md §3).
public enum PointerMath {
    /// The rectangle `content` occupies when fitted (aspect kept, centered) in `bounds`.
    public static func fitRect(content: CGSize, in bounds: CGRect) -> CGRect {
        guard content.width > 0, content.height > 0, bounds.width > 0, bounds.height > 0 else { return bounds }
        let s = min(bounds.width / content.width, bounds.height / content.height)
        let w = content.width * s, h = content.height * s
        return CGRect(x: bounds.minX + (bounds.width - w) / 2, y: bounds.minY + (bounds.height - h) / 2, width: w, height: h)
    }

    /// Where to draw a video of `content` pixels in `bounds` (points) on a screen with `scale` pixels per
    /// point, on whole pixels, and how many of them a video pixel gets each way. Use a whole
    /// multiple when it fills at least 15/16 of the limiting axis. Ignore the bars on the other
    /// axis, as in the Windows viewer. `times` 0: resized to fit.
    public static func videoRect(content: CGSize, in bounds: CGRect, scale: CGFloat) -> (rect: CGRect, times: Int) {
        let bw = (bounds.width * scale).rounded(), bh = (bounds.height * scale).rounded()
        guard content.width > 0, content.height > 0, bw >= 1, bh >= 1, scale > 0 else { return (bounds, 0) }
        var times = Int(min(bw / content.width, bh / content.height))
        var w = content.width * CGFloat(times), h = content.height * CGFloat(times)
        if times == 0 || (bw - w > (bw / 16).rounded(.down) && bh - h > (bh / 16).rounded(.down)) {
            times = 0
            let k = min(bw / content.width, bh / content.height)
            w = max(1, min((content.width * k).rounded(), bw))
            h = max(1, min((content.height * k).rounded(), bh))
        }
        let x = ((bw - w) / 2).rounded(.down), y = ((bh - h) / 2).rounded(.down)
        return (CGRect(x: bounds.minX + x / scale, y: bounds.minY + y / scale, width: w / scale, height: h / scale), times)
    }

    /// `p` (view points, y down) over the drawn video `rect` (view points), on a screen with
    /// `scale` physical pixels per point: the center of the physical pixel under the pointer,
    /// `(px + 0.5) / rect_width_px`, clamped to 0...1 over letterbox bars.
    public static func normalize(_ p: CGPoint, in rect: CGRect, scale: CGFloat) -> (x: Float, y: Float) {
        let n = position(p, in: rect, scale: scale)
        return (Float(min(max(n.x, 0), 1)), Float(min(max(n.y, 0), 1)))
    }

    /// The same without the clamp: a drag may be outside the picture (PROTOCOL.md §13).
    public static func position(_ p: CGPoint, in rect: CGRect, scale: CGFloat) -> (x: Double, y: Double) {
        func axis(_ v: CGFloat, _ origin: CGFloat, _ size: CGFloat) -> Double {
            let sizePx = (size * scale).rounded()
            guard sizePx >= 1 else { return 0.5 }
            let px = ((v - origin) * scale).rounded(.down)
            return Double((px + 0.5) / sizePx)
        }
        return (axis(p.x, rect.minX, rect.width), axis(p.y, rect.minY, rect.height))
    }
}

/// NSEvent scroll deltas -> `MouseWheel` notches. Quantized to Windows `WHEEL_DELTA` units
/// (1/120 notch) with the remainder carried, so slow touchpad motion still adds up.
public struct ScrollAccumulator {
    /// Touchpad / precise points per notch (the host scrolls 48 px per precise notch, §3.6).
    public var pointsPerNotch: Double = 48
    private var rest = (x: 0.0, y: 0.0)
    private var lastPrecise: Bool?

    public init() {}

    /// `dx`, `dy`: NSEvent `scrollingDeltaX/Y` (points when `precise`, else lines ≈ notches).
    /// Mac deltas say where content moves (natural scrolling already applied): positive Y =
    /// content down = scroll up, which is `MouseWheel` dy > 0; positive X = content right = scroll
    /// left, so dx is negated. nil when nothing reaches 1/120 notch yet.
    public mutating func add(dx: Double, dy: Double, precise: Bool) -> (dx: Float, dy: Float)? {
        guard dx.isFinite, dy.isFinite, dx != 0 || dy != 0 else { return nil }
        // Keep the remainder in wheel units. At 48 points per notch, each point is exactly
        // 2.5 units. A trackpad's last fraction mustn't turn a wheel detent into 119 units.
        let units = precise ? 120 / pointsPerNotch : 120
        let x = -dx * units, y = dy * units
        guard units > 0, x.isFinite, y.isFinite else { return nil }
        if lastPrecise != precise { rest = (0, 0) }
        lastPrecise = precise
        rest.x += x
        rest.y += y
        let qx = rest.x.rounded(.towardZero), qy = rest.y.rounded(.towardZero)
        guard qx != 0 || qy != 0 else { return nil }
        rest.x -= qx
        rest.y -= qy
        let lim = Double(ClientMessage.maxWheelNotches) / 2
        return (Float(min(max(qx / 120, -lim), lim)), Float(min(max(qy / 120, -lim), lim)))
    }

    public mutating func reset() { rest = (0, 0) }
}

/// The viewer's ClientHello (PROTOCOL.md §3): H.264, HEVC 4:2:0 if this Mac decodes it, the features the
/// viewer has, fast mode (hybrid where the viewer can show it).
public enum ViewerHello {
    /// `clipboard`: whether clipboard sync is on. It can go on later in the session, so the rest of it is
    /// asked for either way (PROTOCOL.md §5). `files`: whether file transfer is on (§6), and with it
    /// pasting files copied here on the other computer (§6.8). `udp`: whether the video may come over UDP (§9).
    /// `sharp`: this computer decodes and shows the 4:4:4 layer, so hybrid mode is asked for (§3.1). It lies
    /// on HEVC 4:2:0, so not without `hevc`. Only the Mac session hello below adds secure screens.
    /// `microphone`: whether this Mac could send one (§14). `pastes`: whether files copied on the other computer can be
    /// pasted here (§6.7), if files are on.
    public static func caps(clipboard: Bool, files: Bool, udp: Bool, hevc: Bool = true, sharp: Bool = false, microphone: Bool = false, pastes: Bool = false) -> CodecCaps {
        var c: CodecCaps = [.h264, .audioPCM, .audioOpus, .inputExt, .displays, .streams, .hostState, .clipboardPrivacy, .clipboardSwitch,
                            .power, .gamepads, .pointerInput]
        if hevc { c.insert(.hevc420) }
        if clipboard { c.insert(.clipboard) }
        if files { c.formUnion([.files, .viewerFileClip]) }
        if files, pastes { c.insert(.fileClip) }
        if udp { c.insert(.udpVideo) }
        if hevc, sharp { c.insert(.hevc444) }
        if microphone { c.insert(.microphone) }
        return c
    }

    public static func message(viewW: Int, viewH: Int, maxFps: Int, name: String, clipboard: Bool, files: Bool, udp: Bool, hevc: Bool = true, sharp: Bool = false, managed: Bool = false, away: Bool = false, microphone: Bool = false, pastes: Bool = false) -> ClientMessage {
        var c = caps(clipboard: clipboard, files: files, udp: udp, hevc: hevc, sharp: sharp, microphone: microphone, pastes: pastes)
        if SecureScreensRelease.offers(managed: managed, away: away) { c.insert(.secureScreens) }
        return .hello(version: GlideHandshake.version, caps: c, viewW: UInt16(clamping: max(viewW, 0)), viewH: UInt16(clamping: max(viewH, 0)),
               mode: hevc && sharp ? .hybrid : .fast, maxFps: UInt8(clamping: max(maxFps, 1)), name: name)
    }
}

/// Where clipboard sync with the computer being controlled stands (PROTOCOL.md §5).
public struct ViewerClipboard: Equatable, Sendable {
    public struct Offer: Equatable, Sendable {
        public var formats: UInt32
        public var maxBytes: Int
        public var privacy: Bool { formats & ClipboardData.capsPrivacy != 0 }
        /// It follows `ClipboardSwitch`.
        public var switches: Bool { formats & ClipboardData.capsSwitch != 0 }
    }

    /// What a change of the setting takes.
    public enum Change: Equatable, Sendable { case none, start(Offer), stop, reconnect }

    /// The setting (viewer.json `clipboard`).
    public private(set) var on: Bool
    /// This connection's ClientHello said that it is on. All that an older Glide looks at.
    public private(set) var asked = false
    /// It said that this viewer can switch it.
    private var switches = false
    /// What the other computer takes the setting for.
    private var told = false
    /// The other computer's `ClipboardCaps`.
    public private(set) var offer: Offer?

    public init(on: Bool) { self.on = on }

    /// `caps`: what this connection's ClientHello says, with a managed session's permissions applied.
    public mutating func hello(_ caps: CodecCaps) {
        asked = caps.contains(.clipboard)
        switches = caps.contains(.clipboardSwitch)
        told = asked
        offer = nil
    }

    /// The host's answer. nil = nothing to start (it is off here, or this connection didn't ask).
    public mutating func offered(formats: UInt32, maxBytes: UInt32) -> Offer? {
        guard asked || switches else { return nil }
        let o = Offer(formats: formats, maxBytes: min(Int(maxBytes), ClipboardData.maxBytes))
        offer = o
        return on ? o : nil
    }

    /// Call after `offered` and `set`: what `ClipboardSwitch` has to say now. nil = the other computer
    /// knows, or is too old to be told.
    public mutating func toTell() -> Bool? {
        guard let offer, offer.switches, told != on else { return nil }
        told = on
        return on
    }

    public mutating func ended() { asked = false; switches = false; offer = nil }

    /// `streaming`: a session runs, and it may be connected again to change what was negotiated.
    public mutating func set(_ on: Bool, streaming: Bool) -> Change {
        guard on != self.on else { return .none }
        self.on = on
        if !on { return offer == nil ? .none : .stop }
        if let offer { return .start(offer) }
        return streaming && !asked ? .reconnect : .none
    }

    /// The checkmark in the menu. nil = this session has none: the organization doesn't allow it
    /// (`allowed`), or the other computer was asked and offers none (an older Glide, or off there).
    public func checked(streaming: Bool, allowed: Bool) -> Bool? {
        guard allowed, !(streaming && asked && offer == nil) else { return nil }
        return on
    }
}

/// Only a sleeping session waits for a screen wake and a fresh network path.
/// An ordinary screen wake must never interrupt a stream or bypass retry backoff.
public enum ViewerSleepGate {
    case active, asleep, waitingForNetwork

    /// Start a fresh path monitor once, whether the display woke or stayed on throughout sleep.
    public mutating func wake(displayAwake: Bool) -> Bool {
        guard self == .asleep, displayAwake else { return false }
        self = .waitingForNetwork
        return true
    }

    /// Manual Reconnect and teardown both retire any pending automatic resume.
    public mutating func cancelWait() { self = .active }

    public mutating func pathChanged(satisfied: Bool) -> Bool {
        guard self == .waitingForNetwork, satisfied else { return false }
        self = .active
        return true
    }
}

/// Redial delays after a lost or failed connection: 1 s doubling to 30 s; reset by a session.
public struct ReconnectBackoff: Equatable {
    public static let first: TimeInterval = 1
    public static let max: TimeInterval = 30
    public private(set) var failures = 0
    public init() {}

    public mutating func next() -> TimeInterval {
        let d = Swift.min(ReconnectBackoff.first * pow(2, Double(Swift.min(failures, 10))), ReconnectBackoff.max)
        failures += 1
        return d
    }

    public mutating func reset() { failures = 0 }
}

/// User-facing texts for handshake and auth outcomes (PROTOCOL.md §1.2, §2.2).
public enum ViewerStatusText {
    public static func secureConnectionFailed(host: String) -> String {
        "Couldn't establish a secure connection to \(host). Verify the address and update Glide on both devices."
    }

    public static func refused(status: UInt16, version: UInt16, host: String) -> String {
        switch status {
        case GlideHandshake.statusUnsupportedVersion:
            return "\(host) reported handshake v\(version). This viewer supports v\(GlideHandshake.legacyVersion) and v\(GlideHandshake.hybridVersion). Update the older side."
        case GlideHandshake.statusPaused: return "\(host) isn't accepting connections. Resume Glide there if paused, or ask its administrator about local access."
        case GlideHandshake.statusRateLimited: return "\(host) blocked new attempts after too many failures. Wait a moment before trying again."
        default: return "\(host) refused the connection (status \(status)). Check whether Glide allows connections there."
        }
    }

    /// What to go by for advice about a computer: what it said, else what Tailscale says it is.
    public static func kind(of saved: SavedConnection?, target: ViewerTarget?, status: TailscaleStatus?) -> HostType {
        let known = saved?.kind ?? .unknown
        guard known == .unknown, let target else { return known }
        return status?.findPeer(matching: target.host)?.os.hostType ?? .unknown
    }

    public static func authResult(_ code: AuthCode, host: String, type: HostType) -> String {
        switch code {
        case .ok: return "Paired with \(host)."
        case .unknownViewer: return "\(host) doesn't recognize this Mac. \(startPairing(type)); a code will appear here."
        case .pairingClosed: return pairingClosed(host: host, type: type)
        case .declined: return "Pairing was declined on \(type.theOther). Check with the person there before trying again."
        case .timeout: return "Pairing timed out. \(startPairing(type)), then confirm the new code on both devices."
        case .identityRefused: return "\(host) couldn’t verify this device."
        case .busy: return "\(host) is busy: another device asked to pair at the same time (so \(host) stopped pairing), or another session is running. If you were pairing, start it again. \(startPairing(type)). If that wasn't you, someone else may be trying to pair."
        }
    }

    /// How to open pairing on the other computer, in its own words. No full stop.
    public static func startPairing(_ type: HostType) -> String {
        switch type {
        case .windows: return "On the PC open Glide → This computer and choose Pair a computer"
        case .mac: return "On the Mac open Glide → Settings → This Computer and choose Pair New Viewer…"
        case .linux: return "On the other computer run “glide host pair”"
        case .unknown: return "On the other computer choose Pair a computer (Windows) or Pair New Viewer… (Mac), or run “glide host pair” (Linux)"
        }
    }

    /// The pairing question. Windows and Linux ask for the code and never show it; a Mac shows it, too.
    public static func pairing(_ type: HostType) -> (text: String, confirm: String) {
        let the = type.theOther
        let stop = "If the codes differ, or it refuses the code, cancel: someone may be intercepting the connection."
        switch type {
        case .windows, .linux: return ("Type this code on \(the). Confirm here once it was accepted there. " + stop, "Code Accepted — Pair")
        case .mac: return ("Check that \(the) shows the same code, then confirm on both. " + stop, "Codes Match — Pair")
        case .unknown: return ("Type this code on \(the), or check that it shows the same one, then confirm on both. " + stop, "Codes Match — Pair")
        }
    }

    /// A tailnet presence report is independent of the host's listener and firewall.
    public static func setupHint(target: ViewerTarget, status: TailscaleStatus?, paired: Bool, mayPair: Bool, type: HostType) -> String {
        let peer = status?.findPeer(matching: target.host)
        if peer?.online == false { return "Offline on Tailscale. Wake \(type.theOther) and check its Tailscale connection." }
        if peer == nil && Tailscale.isTailscaleAddress(target.host) && status == nil {
            return "Tailscale is unavailable on this Mac. Check Tailscale before connecting."
        }
        let route = peer == nil ? "" : "Online on Tailscale. "
        if paired { return route + "Paired. Ready to connect." }
        if !mayPair { return route + "Your organization disabled local pairing. Ask your administrator for access to this computer." }
        let then: String
        switch type {
        case .windows, .linux: then = "type the code there"
        case .mac: then = "compare the codes"
        case .unknown: then = "type or compare the code"
        }
        return route + startPairing(type) + ". Then connect and \(then)."
    }

    /// Instead of `portHint`: nothing was asked yet, so its settings and firewall have no part in it.
    public static func nameUnknown(_ name: String) -> String {
        "“\(name)” wasn't found. Check the spelling, or use the computer's IP address."
    }

    /// What to check on the other computer when nothing answers on `port`.
    public static func portHint(_ port: UInt16, type: HostType) -> String {
        switch type {
        case .windows:
            return "On the PC open Glide → This computer. “Allow this computer to be controlled” must be on, with port \(port), and Windows Firewall must let Glide through."
        case .mac:
            return "On the Mac open Glide → Settings → This Computer. “Allow this computer to be controlled” must be on, with port \(port), and the firewall must let Glide through."
        case .linux:
            return "On the other computer run “glide host”. It must be on, with port \(port), and the firewall must let that port through."
        case .unknown:
            return "On the other computer “Allow this computer to be controlled” must be on (Linux: “glide host on”), and the firewall must let port \(port) through."
                + (port == ViewerTarget.linuxDefaultPort ? "" : " Linux uses port \(ViewerTarget.linuxDefaultPort) unless that was changed.")
        }
    }

    public static func pairingClosed(host: String, type: HostType) -> String {
        "Not paired with \(host) yet, and it isn't accepting pairing. \(startPairing(type)); a code will appear here."
    }

    /// Before Unpair, for the connection's or Tailscale computer's address.
    public static func unpairing(_ address: String, type: HostType) -> String {
        "This Mac forgets the key of \(address), for every address that computer was reached at. The next connection pairs again with a 6-digit code. \(startPairing(type))."
    }

    /// A new address turned out to be a computer that is paired already.
    public static func known(_ name: String) -> String { name.isEmpty ? "This computer is already paired." : "This is \(name), already paired." }

    public static func hostKeyChanged(host: String, presented: Data, type: HostType) -> String {
        "HOST KEY CHANGED for \(host) (now \(GlideHandshake.fingerprint(presented))). This could be an impersonation attempt. "
            + "If you reset or reinstalled Glide on \(type.theOther), unpair it in the computer list (or run glide-viewer --forget \(host)), then pair again."
    }
}
