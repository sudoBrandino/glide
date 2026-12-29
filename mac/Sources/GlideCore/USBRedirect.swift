import Foundation

// USB redirection (PROTOCOL.md §8): the two stream checks, the host's descriptor checks and the
// host's device channels, all sans-IO. Same rules as tools/mock_host.py (`UsbReplyParser`,
// `UsbGate`, `usb_check_device`, `UsbDescriptorStore`, `usb_caps_effect`), checked against
// docs/usb-vectors.json by glide-selftest. The virtual host controller that presents a device to
// macOS sits behind `USBControllerBackend` (phase U2); until it exists the host never sends UsbCaps.

// MARK: - Pending requests

/// One device's pending requests, as a side that tracks them sees them.
///
/// Cancelled submits (§8.5 rule 7) still count against both limits: an unlink reply ends a submit
/// for the stream, but usbipd-win can't cancel one transfer, so it keeps the buffer until the
/// endpoint is aborted (`AttachedEndpoint.HandleUnlinkAsync`: once it has had an unlink for every
/// submit pending there) or the transfer completes. A submit's endpoint is its `ep` with 0x80 for
/// IN (usbipd's `RawEndpoint`). Same rule as tools/mock_host.py's `UsbPending` and the Windows
/// viewer's `Pending`.
///
/// An abort is inferred, not seen: usbipd can lose a race (its reader queues the unlink, its
/// writer answers -ECONNRESET before the reader looks the target up, and that unlink then never
/// counts toward an abort). So what inferred aborts released stays in `unconfirmed` until a later
/// RET_SUBMIT on that endpoint proves it gone, and past `USB.unconfirmedBytes` or
/// `USB.unconfirmed` no abort is inferred: the cancelled submits count, and the gate holds back.
public struct USBPending: Sendable {
    public struct Submit: Equatable, Sendable {
        public var isIn: Bool
        public var length: UInt32
        public init(isIn: Bool, length: UInt32) { self.isIn = isIn; self.length = length }
    }

    /// A submit an unlink reply ended that usbipd may still hold.
    public struct Cancelled: Equatable, Sendable {
        /// Its endpoint (nil: a submit of a known state given whole).
        public var endpoint: UInt8?
        public var length: UInt32
        /// The order it went through among the device's submits.
        public var order: UInt64
    }

    public private(set) var submits: [UInt32: Submit] = [:]
    /// Pending unlinks: their seqnum → the submit they name.
    public private(set) var unlinks: [UInt32: UInt32] = [:]
    /// The last `USB.recent` submits that completed (oldest first).
    public private(set) var recent: [UInt32] = []
    /// Cancelled submits: seqnum → where it was and how long.
    public private(set) var cancelled: [UInt32: Cancelled] = [:]
    /// Sum of the pending and cancelled submits' lengths.
    public private(set) var bytes: UInt64 = 0
    /// Pending submits' endpoint and order (absent: a known state given whole).
    private var at: [UInt32: (endpoint: UInt8, order: UInt64)] = [:]
    /// Pending submits an unlink has named.
    private var unlinked: Set<UInt32> = []
    /// Unlink seqnum → what its endpoint held, when that unlink aborts the endpoint (if it wins).
    private var aborts: [UInt32: [UInt32]] = [:]
    /// Pending submits whose endpoint was aborted (usbipd freed their buffers).
    private var aborted: Set<UInt32> = []
    /// What inferred aborts released, until a later RET_SUBMIT on its endpoint. Not counted.
    private var unconfirmed: [Cancelled] = []
    private var order: UInt64 = 0

    /// A known state (the reply vectors start from one): no endpoint is known.
    public init(submits: [UInt32: Submit] = [:], unlinks: [UInt32: UInt32] = [:], recent: [UInt32] = []) {
        for (s, v) in submits { add(s, v) }
        self.unlinks = unlinks
        self.recent = Array(recent.suffix(USB.recent))
    }

    /// A pending submit of a known state, endpoint unknown.
    public mutating func add(_ seq: UInt32, _ s: Submit) {
        if let old = submits.updateValue(s, forKey: seq) { bytes -= UInt64(old.length) }
        bytes += UInt64(s.length)
    }

    /// A pending unlink of a known state.
    public mutating func addUnlink(_ seq: UInt32, target: UInt32) { unlinks[seq] = target }

    /// A submit goes to usbipd on `ep` (0–15), IN or OUT.
    public mutating func submit(_ seq: UInt32, _ s: Submit, ep: UInt8) {
        add(seq, s)
        at[seq] = ((ep & 0x0F) | (s.isIn ? 0x80 : 0), order)
        order += 1
    }

    private func endpoint(_ seq: UInt32) -> (endpoint: UInt8?, order: UInt64) {
        at[seq].map { ($0.endpoint, $0.order) } ?? (nil, 0)
    }

    /// An unlink goes to usbipd. If it names a pending submit and every submit its endpoint holds
    /// (pending or cancelled) has now been named by an unlink, usbipd aborts the endpoint, provided
    /// the unlink wins (its reply is -ECONNRESET: usbipd still had the submit when it read it).
    /// Never on endpoint 0: whether aborting 0x00 or 0x80 frees the control pipe's transfers
    /// isn't known.
    public mutating func unlink(_ seq: UInt32, target: UInt32) {
        unlinks[seq] = target
        guard submits[target] != nil else { return }
        unlinked.insert(target)
        let e = endpoint(target).endpoint
        if let e, e & 0x7F == 0 { return }
        let live = submits.keys.filter { endpoint($0).endpoint == e }
        guard live.allSatisfy({ unlinked.contains($0) }) else { return }
        aborts[seq] = live + cancelled.filter { $0.value.endpoint == e }.map(\.key)
    }

    /// The reply to pending unlink `seq`. Returns the submit it ended, if that was still pending
    /// (it ends whatever the status); nil if `seq` isn't a pending unlink.
    public mutating func unlinkReply(_ seq: UInt32, status: Int32) -> (ended: UInt32?, known: Bool) {
        guard let target = unlinks.removeValue(forKey: seq) else { return (nil, false) }
        if let held = aborts.removeValue(forKey: seq), status == USBIP.econnreset {
            // What of `held` the gate still counts: the abort releases it, within the caps.
            let freed: [Cancelled] = held.compactMap { s in
                if let c = cancelled[s] { return c }
                guard let a = at[s], let p = submits[s] else { return nil }
                return Cancelled(endpoint: a.endpoint, length: p.length, order: a.order)
            }
            let total = { (v: [Cancelled]) in v.reduce(UInt64(0)) { $0 + UInt64($1.length) } }
            if !freed.isEmpty, unconfirmed.count + freed.count <= USB.unconfirmed,
               total(unconfirmed) + total(freed) <= USB.unconfirmedBytes {
                unconfirmed += freed
                for s in held {
                    if let c = cancelled.removeValue(forKey: s) {
                        bytes -= UInt64(c.length)
                    } else if submits[s] != nil {
                        aborted.insert(s)
                    }
                }
            }
        }
        guard let s = submits[target] else { return (nil, true) }
        if !aborted.contains(target) {
            let (e, o) = endpoint(target)
            cancelled[target] = Cancelled(endpoint: e, length: s.length, order: o)
            bytes += UInt64(s.length)
        }
        retire(target)
        return (target, true)
    }

    /// A RET_SUBMIT for pending submit `seq`: transfers complete in order on an endpoint, so every
    /// cancelled submit before it there is done too, and so is what an inferred abort there
    /// released before it.
    public mutating func submitReply(_ seq: UInt32) {
        let (e, o) = endpoint(seq)
        unconfirmed.removeAll { $0.endpoint == e && $0.order < o }
        for (s, c) in cancelled where c.endpoint == e && c.order < o {
            cancelled[s] = nil
            bytes -= UInt64(c.length)
        }
        retire(seq)
    }

    /// The submit is done: it leaves the pending set for the recent list. False if it wasn't pending.
    @discardableResult
    private mutating func retire(_ seq: UInt32) -> Bool {
        at[seq] = nil
        unlinked.remove(seq)
        aborted.remove(seq)
        guard let s = submits.removeValue(forKey: seq) else { return false }
        bytes -= UInt64(s.length)
        recent.append(seq)
        if recent.count > USB.recent { recent.removeFirst(recent.count - USB.recent) }
        return true
    }

    /// The seqnum is that of a pending request, a cancelled submit or a recently completed submit.
    public func inUse(_ seq: UInt32) -> Bool {
        submits[seq] != nil || unlinks[seq] != nil || cancelled[seq] != nil || recent.contains(seq)
    }

    /// Requests counted against `USB.maxPending`: pending submits and unlinks, and cancelled submits.
    public var count: Int { submits.count + unlinks.count + cancelled.count }

    /// Either cancellations already count against pending, or cancelling the outstanding
    /// submits could fill an unconfirmed limit. Never use this estimate to free anything.
    fileprivate var cancellationPressure: Bool {
        !cancelled.isEmpty || unconfirmed.count + submits.count >= USB.unconfirmed
            || unconfirmed.reduce(bytes) { $0 + UInt64($1.length) } >= USB.unconfirmedBytes
    }
}

// MARK: - The reply check (§8.5 "The host, on the viewer's replies")

/// The replies of one device's stream. The host checks the viewer's with it before its USB stack
/// sees them, and the viewer's gate reads usbipd's with the same rules to know what is pending. A
/// failed check is reason 9 (the gate turns it into 7: its own usbipd misbehaved). An unlink reply
/// ends the submit it named if that is still pending, whatever its status; a RET_SUBMIT for a
/// submit that is no longer pending (an unlink reply ended it, or it was never sent) is 9.
public final class USBReplyCheck {
    public struct Reply: Equatable, Sendable {
        public enum Kind: Equatable, Sendable { case submit, unlink }
        public var kind: Kind
        public var seqnum: UInt32
        public var status: Int32
        /// RET_SUBMIT: `actual_length`.
        public var actual: UInt32
        /// RET_SUBMIT of an IN submit: its data (`actual` bytes).
        public var data: Data
        /// RET_UNLINK: the submit it named, if this reply ended it (it was still pending).
        public var ended: UInt32?
    }

    public var pending: USBPending
    /// Stream bytes checked and taken (headers and the data after them).
    public private(set) var consumed: UInt64 = 0
    /// The check failed at stream offset `at`; nothing more is read.
    public private(set) var failure: (reason: UInt8, at: UInt64)?
    /// A RET_SUBMIT whose header was checked and whose IN data is still arriving.
    public private(set) var inProgress: Reply?

    private var q = ByteQueue()
    private var bodyLeft = 0

    public init(_ pending: USBPending = USBPending()) { self.pending = pending }

    /// Bytes held back: an incomplete header.
    public var held: Int { q.count }

    /// Feeds the next stream bytes; returns the replies they complete, in order.
    public func feed(_ d: Data) -> [Reply] {
        guard failure == nil else { return [] }
        q.append(d)
        var out: [Reply] = []
        while failure == nil {
            if bodyLeft > 0, var r = inProgress {
                let n = min(bodyLeft, q.count)
                if n == 0 { break }
                inProgress = nil  // r holds the only reference: appending doesn't copy the data
                r.data.append(contentsOf: q.take(n))
                bodyLeft -= n; consumed += UInt64(n)
                if bodyLeft > 0 { inProgress = r; break }
                inProgress = nil
                out.append(r)
                continue
            }
            guard q.count >= USBIP.headerSize, let h = USBIPHeader(q.peek(USBIP.headerSize)) else { break }
            if h.command == USBIP.retUnlink {
                let (ended, known) = pending.unlinkReply(h.seqnum, status: h.status)
                guard known else { fail(); break }
                take()
                out.append(Reply(kind: .unlink, seqnum: h.seqnum, status: h.status, actual: 0, data: Data(), ended: ended))
                continue
            }
            guard h.command == USBIP.retSubmit, let s = pending.submits[h.seqnum],
                  USBIP.notIsochronous(h.numberOfPackets), h.actualLength <= s.length else { fail(); break }
            pending.submitReply(h.seqnum)
            take()
            let r = Reply(kind: .submit, seqnum: h.seqnum, status: h.status, actual: h.actualLength, data: Data(), ended: nil)
            bodyLeft = s.isIn ? Int(h.actualLength) : 0
            if bodyLeft > 0 { inProgress = r } else { out.append(r) }
        }
        return out
    }

    private func take() { _ = q.take(USBIP.headerSize); consumed += UInt64(USBIP.headerSize) }
    private func fail() { failure = (USB.badUSBIP, consumed) }
}

// MARK: - The viewer's gate (§8.5 "The viewer, on the host's commands")

/// The viewer's check of the host's command stream, before any byte reaches usbipd. It reads the
/// replies it relays from usbipd too, to know what is pending: at `USB.maxPending` requests or
/// `USB.maxPendingBytes` of submit buffers, cancelled submits included (`USBPending`), it holds
/// the next submit's header back instead of detaching. The Windows viewer has its own (windows/src/usb/); this one serves the selftest's
/// mock viewer and keeps the Swift side checked against every gate vector.
public final class USBGate {
    public let devid: UInt32
    public let replies = USBReplyCheck()
    /// Command-stream bytes checked and passed on.
    public private(set) var forwarded: UInt64 = 0
    /// Commands checked (submits and unlinks).
    public private(set) var commands = 0
    /// The last run stopped at a submit held by the limits.
    public private(set) var blocked = false
    /// The gate failed (reason, command-stream offset); nothing more passes.
    public private(set) var failure: (reason: UInt8, at: UInt64)?

    private var q = ByteQueue()
    private var bodyLeft = 0

    public init(devid: UInt32) { self.devid = devid }

    /// Command bytes held back: an incomplete header, or one the limits hold.
    public var held: Int { q.count }

    /// The host's next command bytes; returns those that may go to usbipd now.
    public func feedCommands(_ d: Data) -> Data {
        q.append(d)
        return run()
    }

    /// usbipd's next reply bytes (relayed to the host as they are); returns command bytes a reply
    /// let through.
    public func feedReplies(_ d: Data) -> (completed: [USBReplyCheck.Reply], forward: Data) {
        let done = replies.feed(d)
        if replies.failure != nil && failure == nil { failure = (USB.ioError, forwarded) }  // usbipd's own stream didn't parse
        return (done, run())
    }

    private func run() -> Data {
        blocked = false
        var out = Data()
        while failure == nil {
            if bodyLeft > 0 {
                let n = min(bodyLeft, q.count)
                if n == 0 { break }
                out.append(contentsOf: q.take(n)); bodyLeft -= n; forwarded += UInt64(n)
                continue
            }
            guard q.count >= USBIP.headerSize, let h = USBIPHeader(q.peek(USBIP.headerSize)) else { break }
            guard (h.command == USBIP.cmdSubmit || h.command == USBIP.cmdUnlink) && h.devid == devid,
                  !replies.pending.inUse(h.seqnum) else { fail(USB.badUSBIP); break }
            if h.command == USBIP.cmdUnlink {
                let target = h.unlinkSeqnum
                guard replies.pending.submits[target] != nil || replies.pending.recent.contains(target),
                      !replies.pending.unlinks.values.contains(target) else { fail(USB.badUSBIP); break }
                replies.pending.unlink(h.seqnum, target: target)
                out.append(contentsOf: q.take(USBIP.headerSize)); forwarded += UInt64(USBIP.headerSize); commands += 1
                continue
            }
            guard h.direction <= 1, h.ep <= 15 else { fail(USB.badUSBIP); break }
            guard USBIP.notIsochronous(h.numberOfPackets) else { fail(USB.unsupported); break }
            let length = h.transferBufferLength
            guard length <= USB.urbMax else { fail(USB.badUSBIP); break }
            if replies.pending.count >= USB.maxPending || replies.pending.bytes + UInt64(length) > USB.maxPendingBytes {
                blocked = true
                break
            }
            replies.pending.submit(h.seqnum, .init(isIn: h.direction == USBIP.dirIn, length: length), ep: UInt8(h.ep))
            out.append(contentsOf: q.take(USBIP.headerSize)); forwarded += UInt64(USBIP.headerSize); commands += 1
            bodyLeft = h.direction == USBIP.dirOut ? Int(length) : 0
        }
        return out
    }

    private func fail(_ reason: UInt8) { failure = (reason, forwarded) }
}

// MARK: - Descriptors (§8.5 "The host, on descriptors", §8.6 categories)

public enum USBDescriptors {
    public struct Malformed: Error, Equatable, CustomStringConvertible {
        public let why: String
        public var description: String { why }
    }

    /// One interface descriptor of a configuration (any alternate setting).
    public struct Interface: Equatable, Sendable {
        public var number: UInt8, alternate: UInt8, cls: UInt8, subclass: UInt8, proto: UInt8
        /// wDescriptorLength of the report descriptor its HID descriptor names, if any.
        public var reportLength: UInt16?
        /// One of its endpoint descriptors is isochronous (refused: the controller doesn't carry them).
        public var isochronous = false
    }

    public enum Check: Equatable, Sendable {
        case ok(USBCategories)
        case refuse(reason: UInt8, why: String)
    }

    /// Classes v1 never carries: audio, hub, video, audio/video.
    public static let neverClasses: Set<UInt8> = [0x01, 0x09, 0x0E, 0x10]
    /// The only usage pages a `hid` report descriptor may use: FIDO Alliance (0xF1D0) and the
    /// vendor-defined pages (0xFF00–0xFFFF). Everything else may type, point, scroll, wake or
    /// sleep the Mac, dial, or drive a game controller: `hid_input` (§8.6).
    public static func isHIDPage(_ page: UInt32) -> Bool { page == 0xF1D0 || (0xFF00...0xFFFF).contains(page) }

    /// A HID report descriptor's category: `.hid` only if every page it uses is a FIDO or
    /// vendor-defined page (`isHIDPage`), else `.hidInput`. Throws if it doesn't parse (truncated
    /// item, reserved item type, Pop without Push).
    ///
    /// An allowlist (§8.6): every Usage Page item must name such a page (a value above 0xFFFF
    /// doesn't); a 4-byte usage's own page must be one, and a page 0 there counts as the page in
    /// effect too; a short usage (Usage, Usage Minimum, Usage Maximum) counts with the page in
    /// effect where it is declared and at the next Main item, so a usage before any Usage Page
    /// (page 0) is `hid_input`.
    public static func reportCategory<C: Collection>(_ rd: C) throws -> USBCategories where C.Element == UInt8, C.Index == Int {
        let b = Array(rd)
        var i = 0, page: UInt32 = 0, stack: [UInt32] = [], input = false
        /// A short usage was declared since the last Main item: the page there counts too.
        var pendingShort = false
        while i < b.count {
            let p = b[i]
            if p == 0xFE {  // long item: bDataSize, bLongItemTag, data
                guard i + 3 <= b.count, i + 3 + Int(b[i + 1]) <= b.count else { throw Malformed(why: "truncated long item") }
                i += 3 + Int(b[i + 1])
                continue
            }
            let size = [0, 1, 2, 4][Int(p & 3)], type = (p >> 2) & 3, tag = p >> 4
            guard type != 3, i + 1 + size <= b.count else { throw Malformed(why: "reserved or truncated item") }
            var data: UInt32 = 0
            for k in 0..<size { data |= UInt32(b[i + 1 + k]) << (8 * UInt32(k)) }
            i += 1 + size
            switch (type, tag) {
            case (0, 0x8), (0, 0x9), (0, 0xA), (0, 0xB), (0, 0xC):  // Main: Input, Output, Collection, Feature, End Collection
                if pendingShort && !isHIDPage(page) { input = true }
                pendingShort = false
            case (1, 0x0):  // Usage Page
                page = data
                if !isHIDPage(page) { input = true }
            case (1, 0xA): stack.append(page)  // Push
            case (1, 0xB):  // Pop
                guard let top = stack.popLast() else { throw Malformed(why: "Pop without Push") }
                page = top
            case (2, 0x0), (2, 0x1), (2, 0x2):  // Usage, Usage Minimum, Usage Maximum
                if size == 4 {
                    let own = data >> 16
                    if !isHIDPage(own) || (own == 0 && !isHIDPage(page)) { input = true }
                } else {
                    if !isHIDPage(page) { input = true }
                    pendingShort = true
                }
            default: break
            }
        }
        return input ? .hidInput : .hid
    }

    /// Every interface descriptor of a full configuration (or other-speed configuration),
    /// alternate settings included. Throws if it is malformed: shorter or longer than its
    /// wTotalLength, a descriptor with bLength < 2 or running past wTotalLength, an interface
    /// descriptor shorter than 9 bytes; or over the caps: wTotalLength over `USB.configMax`, more
    /// than `USB.maxInterfaces` interface descriptors. An endpoint descriptor marks the interface
    /// before it isochronous if its bmAttributes say so.
    public static func configInterfaces<C: Collection>(_ cfg: C) throws -> [Interface] where C.Element == UInt8, C.Index == Int {
        let b = Array(cfg)
        guard b.count >= 9, b[0] >= 9, b[1] == 2 || b[1] == 7 else { throw Malformed(why: "not a configuration descriptor") }
        let total = Int(b[2]) | Int(b[3]) << 8
        guard total <= USB.configMax else { throw Malformed(why: "wTotalLength over \(USB.configMax)") }
        guard total >= 9, total == b.count else { throw Malformed(why: "wTotalLength") }
        var out: [Interface] = [], p = 0
        while p < total {
            guard total - p >= 2, b[p] >= 2, p + Int(b[p]) <= total else { throw Malformed(why: "descriptor length") }
            let len = Int(b[p])
            if b[p + 1] == 4 {
                guard len >= 9 else { throw Malformed(why: "short interface descriptor") }
                guard out.count < USB.maxInterfaces else { throw Malformed(why: "more than \(USB.maxInterfaces) interfaces") }
                out.append(Interface(number: b[p + 2], alternate: b[p + 3], cls: b[p + 5], subclass: b[p + 6], proto: b[p + 7]))
            } else if b[p + 1] == 0x21, len >= 9, let last = out.indices.last, out[last].cls == 0x03, out[last].reportLength == nil {
                // HID descriptor: bNumDescriptors, then (bDescriptorType, wDescriptorLength) pairs.
                var k = p + 6
                while k + 3 <= p + len {
                    if b[k] == 0x22 { out[last].reportLength = UInt16(b[k + 1]) | UInt16(b[k + 2]) << 8; break }
                    k += 3
                }
            } else if b[p + 1] == 5, len >= 7, let last = out.indices.last, b[p + 3] & 3 == 1 {
                out[last].isochronous = true
            }
            p += len
        }
        return out
    }

    /// An interface's category; nil for a class v1 never carries. A HID interface is `hid_input`
    /// if it is a boot keyboard or mouse, or if its report descriptor (once read) says so.
    public static func interfaceCategory(cls: UInt8, subclass: UInt8, proto: UInt8, report: [UInt8]?) throws -> USBCategories? {
        if neverClasses.contains(cls) { return nil }
        if cls == 0x03 {
            if subclass == 1 && (proto == 1 || proto == 2) { return .hidInput }
            return try report.map { try reportCategory($0) } ?? .hid
        }
        return cls == 0x0B ? .smartCard : .other
    }

    /// The host's check of a device's descriptors against its UsbAttach and the categories it
    /// presents. `configs`: every configuration and other-speed configuration read in full;
    /// `reports`: the report descriptors read so far, by interface number (each classified once).
    public static func checkDevice(vendor: UInt16, product: UInt16, device: [UInt8], configs: [[UInt8]],
                                   reports: [UInt8: [UInt8]], allow: USBCategories) -> Check {
        var cache: [UInt8: Result<USBCategories, Malformed>] = [:]
        return checkDevice(vendor: vendor, product: product, device: device, configs: configs,
                           reportLengths: reports.mapValues(\.count), allow: allow) { n in
            if let c = cache[n] { return c }
            guard let rd = reports[n] else { return nil }
            let c: Result<USBCategories, Malformed>
            do { c = .success(try reportCategory(rd)) } catch { c = .failure(error as? Malformed ?? Malformed(why: "\(error)")) }
            cache[n] = c
            return c
        }
    }

    /// The same, with the report descriptors already classified (`USBDescriptorReads` does it once,
    /// on each full read): `reportLengths` by interface number, and `category(n)` the category of
    /// interface n's report descriptor, nil if none was read.
    public static func checkDevice(vendor: UInt16, product: UInt16, device: [UInt8], configs: [[UInt8]],
                                   reportLengths: [UInt8: Int], allow: USBCategories,
                                   category: (UInt8) -> Result<USBCategories, Malformed>?) -> Check {
        guard device.count >= 18, device[0] == 18, device[1] == 1 else { return .refuse(reason: USB.notAllowed, why: "malformed device descriptor") }
        guard UInt16(device[8]) | UInt16(device[9]) << 8 == vendor, UInt16(device[10]) | UInt16(device[11]) << 8 == product else {
            return .refuse(reason: USB.notAllowed, why: "vendor or product differs from UsbAttach")
        }
        if device[4] == 0x09 { return .refuse(reason: USB.unsupported, why: "hub") }
        if device[17] == 0 { return .refuse(reason: USB.notAllowed, why: "no configuration") }
        if device[17] > USB.maxConfigs { return .refuse(reason: USB.notAllowed, why: "more than \(USB.maxConfigs) configurations") }
        var cats: USBCategories = []
        // bDeviceClass: 0 (per interface) and 0xEF (miscellaneous, interface associations) defer to
        // the interfaces; any other class must itself be a category this host presents.
        if device[4] != 0x00 && device[4] != 0xEF {
            let cls = String(format: "device class 0x%02x", device[4])
            guard let c = try? interfaceCategory(cls: device[4], subclass: 0, proto: 0, report: nil) else {
                return .refuse(reason: USB.unsupported, why: cls)
            }
            guard allow.contains(c) else { return .refuse(reason: USB.notAllowed, why: "\(cls): \(c.names.first ?? "?") not allowed") }
            cats.formUnion(c)
        }
        for (n, len) in reportLengths.sorted(by: { $0.key < $1.key }) where len > USB.reportMax {
            return .refuse(reason: USB.notAllowed, why: "report descriptor of interface \(n) over \(USB.reportMax) bytes")
        }
        for cfg in configs {
            let ifaces: [Interface]
            do { ifaces = try configInterfaces(cfg) } catch { return .refuse(reason: USB.notAllowed, why: "malformed configuration: \(error)") }
            if ifaces.isEmpty { return .refuse(reason: USB.notAllowed, why: "a configuration with no interface") }
            for i in ifaces {
                var c: USBCategories?
                if i.cls == 0x03 && !(i.subclass == 1 && (i.proto == 1 || i.proto == 2)), let r = category(i.number) {
                    switch r {
                    case let .success(x): c = x
                    case let .failure(e): return .refuse(reason: USB.notAllowed, why: "malformed report descriptor: \(e)")
                    }
                } else {
                    c = try? interfaceCategory(cls: i.cls, subclass: i.subclass, proto: i.proto, report: nil)
                }
                guard let c else { return .refuse(reason: USB.unsupported, why: String(format: "class 0x%02x", i.cls)) }
                if i.isochronous { return .refuse(reason: USB.unsupported, why: "isochronous endpoint") }
                guard allow.contains(c) else { return .refuse(reason: USB.notAllowed, why: "\(c.names.first ?? "?") not allowed") }
                cats.formUnion(c)
            }
        }
        return .ok(cats)
    }

    /// Every HID interface of `configs` (all alternate settings), by interface number, with the
    /// report descriptor length its HID descriptor declares (nil if none). A report descriptor is
    /// read by interface number, so two HID interfaces with the same number that declare different
    /// lengths can't both be checked, nor one over `USB.reportMax`: `.failure` with that number.
    /// Configurations that don't parse are skipped (the device check refuses them).
    public static func hidInterfaces(_ configs: [[UInt8]]) -> Result<[UInt8: UInt16?], Malformed> {
        var out: [UInt8: UInt16?] = [:]
        for cfg in configs {
            for i in (try? configInterfaces(cfg)) ?? [] where i.cls == 0x03 {
                if let old = out[i.number], old != i.reportLength {
                    return .failure(Malformed(why: "interface \(i.number) declares two report descriptors"))
                }
                if let n = i.reportLength, Int(n) > USB.reportMax {
                    return .failure(Malformed(why: "interface \(i.number) declares a report descriptor over \(USB.reportMax) bytes"))
                }
                out[i.number] = i.reportLength
            }
        }
        return .success(out)
    }
}

/// Which descriptor a GET_DESCRIPTOR read: the device's, configuration n, other-speed
/// configuration n, or the report descriptor of interface n.
public enum USBDescriptorKey: Hashable, Sendable, CustomStringConvertible {
    case device, config(UInt8), otherSpeed(UInt8), report(UInt8)

    /// The descriptor a control setup packet asks for, if it is a standard GET_DESCRIPTOR the host
    /// checks (types 1, 2, 7 and 0x22).
    public init?(setup s: [UInt8]) {
        guard s.count == 8, s[0] & 0x80 != 0, s[0] & 0x60 == 0, s[1] == 6 else { return nil }
        switch s[3] {
        case 1: self = .device
        case 2: self = .config(s[2])
        case 7: self = .otherSpeed(s[2])
        case 0x22: self = .report(s[4])
        default: return nil
        }
    }

    /// The vectors' names: "device", "config:N", "other:N", "report:N".
    public init?(name: String) {
        let parts = name.split(separator: ":")
        if parts == ["device"] { self = .device; return }
        guard parts.count == 2, let n = UInt8(parts[1]) else { return nil }
        switch parts[0] {
        case "config": self = .config(n)
        case "other": self = .otherSpeed(n)
        case "report": self = .report(n)
        default: return nil
        }
    }

    public var description: String {
        switch self {
        case .device: return "device"
        case let .config(n): return "config:\(n)"
        case let .otherSpeed(n): return "other:\(n)"
        case let .report(n): return "report:\(n)"
        }
    }
}

/// Every read of a descriptor while the device is attached must agree with the earlier reads of
/// the same one on their common length; the first read of full length is kept, and nothing longer
/// is accepted after it (§8.5 rule 5).
public struct USBDescriptorStore: Sendable {
    public struct Kept: Equatable, Sendable { public var data: [UInt8]; public var full: Bool }
    public private(set) var kept: [USBDescriptorKey: Kept] = [:]

    public init() {}

    /// False: the read differs from an earlier one (reason 2).
    public mutating func read(_ key: USBDescriptorKey, _ data: [UInt8], full: Bool) -> Bool {
        let old = kept[key] ?? Kept(data: [], full: false)
        let m = min(old.data.count, data.count)
        if data[..<m] != old.data[..<m] || (old.full && data.count > old.data.count) { return false }
        if data.count > old.data.count || (full && !old.full) { kept[key] = Kept(data: data, full: full) }
        return true
    }

    /// The full read of `key`, if one was kept.
    public func full(_ key: USBDescriptorKey) -> [UInt8]? { kept[key].flatMap { $0.full ? $0.data : nil } }

    /// Every configuration and other-speed configuration read in full, by index.
    public var fullConfigs: [[UInt8]] {
        kept.compactMap { k, v -> (Int, [UInt8])? in
            guard v.full else { return nil }
            switch k {
            case let .config(n): return (Int(n), v.data)
            case let .otherSpeed(n): return (256 + Int(n), v.data)
            default: return nil
            }
        }.sorted { $0.0 < $1.0 }.map(\.1)
    }

    /// The report descriptors read in full, by interface number.
    public var fullReports: [UInt8: [UInt8]] {
        var out: [UInt8: [UInt8]] = [:]
        for (k, v) in kept where v.full { if case let .report(n) = k { out[n] = v.data } }
        return out
    }
}

/// The host's check of each GET_DESCRIPTOR reply while a device is attached (§8.5), before the
/// controller sees it, with the descriptors kept. Each report descriptor is classified once, when
/// its full read is kept. `usb_probe` / `UsbDescriptorReads` in tools/mock_host.py are the
/// reference ("probes" in docs/usb-vectors.json).
public struct USBDescriptorReads: Sendable {
    public enum Outcome: Equatable, Sendable {
        /// Not a GET_DESCRIPTOR the host checks, or empty.
        case ignored
        /// Kept, but not the whole descriptor.
        case partial
        /// The whole descriptor: run the device check (`check`).
        case full
        case refuse(reason: UInt8, why: String)
    }

    public private(set) var store = USBDescriptorStore()
    private var categories: [UInt8: Result<USBCategories, USBDescriptors.Malformed>] = [:]

    public init() {}

    public mutating func read(setup: [UInt8], data: [UInt8]) -> Outcome {
        guard !data.isEmpty, let key = USBDescriptorKey(setup: setup) else { return .ignored }
        let b = data
        let full: Bool
        switch key {
        case .device: full = b.count >= 18
        case .config, .otherSpeed:
            guard b.count >= 4 else { full = false; break }
            let total = Int(b[2]) | Int(b[3]) << 8
            if total > USB.configMax { return .refuse(reason: USB.notAllowed, why: "\(key): wTotalLength over \(USB.configMax)") }
            if b.count > total { return .refuse(reason: USB.notAllowed, why: "\(key) longer than its wTotalLength") }
            full = b.count == total
        case let .report(n):
            // Every configuration counts, not just the one the viewer named: the stack may select
            // any of them.
            let hids: [UInt8: UInt16?]
            switch USBDescriptors.hidInterfaces(store.fullConfigs) {
            case let .success(h): hids = h
            case let .failure(e): return .refuse(reason: USB.notAllowed, why: e.why)
            }
            guard let declared = hids[n] else {
                return .refuse(reason: USB.notAllowed, why: "\(key): not a HID interface in any configuration")
            }
            if b.count > USB.reportMax { return .refuse(reason: USB.notAllowed, why: "\(key): over \(USB.reportMax) bytes") }
            let wLength = Int(setup[6]) | Int(setup[7]) << 8
            full = b.count < wLength || declared.map { Int($0) == b.count } ?? false
            // A partial read is checked only against a full one kept earlier (the reread rule).
            if !full && store.full(key) == nil {
                return .refuse(reason: USB.notAllowed, why: "\(key): partial read before a full one")
            }
        }
        let wasFull = store.full(key) != nil
        guard store.read(key, b, full: full) else { return .refuse(reason: USB.notAllowed, why: "\(key) differs from an earlier read") }
        if case let .report(n) = key, full, !wasFull {
            do { categories[n] = .success(try USBDescriptors.reportCategory(b)) } catch {
                categories[n] = .failure(error as? USBDescriptors.Malformed ?? USBDescriptors.Malformed(why: "\(error)"))
            }
        }
        return full ? .full : .partial
    }

    /// The device check over every full read kept; nil before the device descriptor is.
    public func check(vendor: UInt16, product: UInt16, allow: USBCategories) -> USBDescriptors.Check? {
        guard let dev = store.full(.device) else { return nil }
        return USBDescriptors.checkDevice(vendor: vendor, product: product, device: dev, configs: store.fullConfigs,
                                          reportLengths: store.fullReports.mapValues(\.count), allow: allow) { categories[$0] }
    }
}

// MARK: - UsbCaps (§8.1)

/// What a host offers in UsbCaps.
public struct USBOffer: Equatable, Sendable {
    public var speeds: UInt32
    public var maxDevices: UInt8
    public var categories: USBCategories

    public init(speeds: UInt32, maxDevices: UInt8, categories: USBCategories) {
        self.speeds = speeds; self.maxDevices = maxDevices; self.categories = categories
    }

    public static let none = USBOffer(speeds: 0, maxDevices: 0, categories: [])

    /// Something can be attached: speeds and max_devices nonzero (§8.1 step 3).
    public var isOpen: Bool { speeds != 0 && maxDevices != 0 }
    /// A session may start with it: every field nonzero (§8.1 step 2).
    public var canStart: Bool { isOpen && !categories.isEmpty }

    public var message: USBMessage { .caps(speeds: speeds, maxDevices: maxDevices, categories: categories.rawValue) }

    /// What a repeated UsbCaps detaches (§8.1 step 3): `attached` in attach order as (device,
    /// speed, categories). Withdrawn: everything, reason 1; a speed left out: reason 1; a category
    /// left out: reason 2; past a smaller `maxDevices`, the most recently attached: reason 5.
    public func detaches(_ attached: [(device: UInt32, speed: UInt8, categories: USBCategories)]) -> [UInt32: UInt8] {
        if !isOpen { return Dictionary(attached.map { ($0.device, USB.notEnabled) }, uniquingKeysWith: { a, _ in a }) }
        var out: [UInt32: UInt8] = [:], kept: [UInt32] = []
        for a in attached {
            if a.speed >= 32 || speeds >> UInt32(a.speed) & 1 == 0 {
                out[a.device] = USB.notEnabled
            } else if !categories.isSuperset(of: a.categories) {
                out[a.device] = USB.notAllowed
            } else {
                kept.append(a.device)
            }
        }
        for d in kept.dropFirst(min(Int(maxDevices), USB.maxDevices)) { out[d] = USB.tooMany }
        return out
    }
}

/// host.json `"usb": {"enabled": false, "allow": ["hid", "smart_card"]}` (PROTOCOL.md §8.7): whether
/// this Mac presents a viewer's USB devices at all, and which interface categories. Off by default;
/// `hid_input` (keyboards and pointers) and `other` only when its user adds them.
public struct USBSettings: Codable, Equatable, Sendable {
    public var enabled: Bool?
    public var allow: [String]?

    public init(enabled: Bool? = nil, allow: [String]? = nil) { self.enabled = enabled; self.allow = allow }

    public var isEnabled: Bool { enabled ?? false }
    /// The categories `allow` names (unknown names ignored); security keys and smart cards if unset.
    public var categories: USBCategories { allow.map { USBCategories(names: $0) } ?? .defaultAllowed }
    /// Keyboards and pointers (`hid_input`) are presented (Settings: "Keyboards and pointers").
    public var allowsInput: Bool { categories.contains(.hidInput) }

    /// Settings' switches, as host.json keeps them: `enabled` only when on, `allow` only when it
    /// differs from the default. Nil: everything at its default (the key is left out).
    public static func from(enabled: Bool, categories: USBCategories) -> USBSettings? {
        let c = categories.intersection(.all)
        let s = USBSettings(enabled: enabled ? true : nil, allow: c == .defaultAllowed ? nil : c.names)
        return s == USBSettings() ? nil : s
    }

    /// The same settings with "Keyboards and pointers" on or off.
    public func allowingInput(_ on: Bool) -> USBSettings? {
        Self.from(enabled: isEnabled, categories: on ? categories.union(.hidInput) : categories.subtracting(.hidInput))
    }

    /// The same settings with the main switch on or off (the categories are kept).
    public func enabling(_ on: Bool) -> USBSettings? { Self.from(enabled: on, categories: categories) }
}

/// What the host puts in UsbCaps (`.none`: it sends none).
public enum USBPolicy {
    /// - `controller`: the virtual controller can present devices (on macOS the
    ///   `com.apple.developer.usb.host-controller-interface` entitlement and a controller that
    ///   started). Without it nothing is offered, so nothing reaches users before phase U2/U3.
    /// - `permissions` nil = a LAN session. Glide Cloud sessions get nothing until the grant's
    ///   `usb` object and the `session.usb` audit events exist (USB_REDIRECTION.md §4.5, §8 U3).
    /// - `managedOff`: `DisableUSBRedirection` (it can only make things stricter).
    public static func offer(settings: USBSettings?, permissions: CloudPermissions?, controller: USBControllerBackend?,
                             managedOff: Bool = false) -> USBOffer {
        guard let s = settings, s.isEnabled, !managedOff, permissions == nil,
              let c = controller, c.isAvailable else { return .none }
        let speeds = c.speeds & USB.speedsV1
        let maxd = UInt8(max(0, min(c.maxDevices, USB.maxDevices)))
        let o = USBOffer(speeds: speeds, maxDevices: maxd, categories: s.categories.intersection(.all))
        return o.canStart ? o : .none
    }
}

// MARK: - The controller seam (phase U2)

/// A checked device, ready for a port.
public struct USBPresentedDevice: Equatable, Sendable {
    public var attach: USBAttach
    /// Its interfaces' categories, from its descriptors.
    public var categories: USBCategories
    /// The descriptors read before presenting it (device, every configuration, the reports).
    public var descriptors: [USBDescriptorKey: [UInt8]]

    public init(attach: USBAttach, categories: USBCategories, descriptors: [USBDescriptorKey: [UInt8]]) {
        self.attach = attach
        self.categories = categories
        self.descriptors = descriptors
    }
}

/// The virtual host controller (`IOUSBHostControllerInterface` in phase U2; a mock in the
/// selftest). It presents a checked device on a port, turns the transfers macOS queues on it into
/// `HostUSBDevices.submit`, and completes them from the replies. It completes port reset,
/// enable, suspend, resume and SET_ADDRESS itself (§8.4).
public protocol USBControllerBackend: AnyObject {
    /// The controller works: it may be offered (`USBPolicy.offer`).
    var isAvailable: Bool { get }
    /// UsbCaps.speeds bits it can present.
    var speeds: UInt32 { get }
    /// Ports.
    var maxDevices: Int { get }
    /// Put a checked device on a free port. False: the port couldn't take it (it is detached,
    /// reason 3).
    func present(_ device: UInt32, _ info: USBPresentedDevice) -> Bool
    /// A transfer submitted with `HostUSBDevices.submit` is done: USB/IP status (0, a negative
    /// errno, `USBIP.econnreset` when aborted) and an IN transfer's data.
    func complete(_ device: UInt32, transfer: UInt64, status: Int32, data: Data)
    /// The device is gone (an unplug for the stack): fail its pending transfers, free its port.
    func remove(_ device: UInt32, reason: UInt8)
}

/// A transfer the controller asks for.
public struct USBTransfer: Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        case control
        case bulk
        /// `interval`: the endpoint's bInterval (at least 1).
        case interrupt(interval: UInt32)
        case isochronous
    }

    public var endpoint: UInt8
    public var isIn: Bool
    public var kind: Kind
    /// Control transfers: the 8-byte setup packet.
    public var setup: [UInt8]
    /// IN: bytes asked for; OUT: `data.count`.
    public var length: UInt32
    public var data: Data

    public init(endpoint: UInt8, isIn: Bool, kind: Kind, setup: [UInt8] = [UInt8](repeating: 0, count: 8), length: UInt32 = 0, data: Data = Data()) {
        self.endpoint = endpoint; self.isIn = isIn; self.kind = kind; self.setup = setup
        self.length = isIn ? length : UInt32(clamping: data.count); self.data = isIn ? Data() : data
    }

    public static func control(_ setup: [UInt8], data: Data = Data()) -> USBTransfer {
        let isIn = setup.count == 8 && setup[0] & 0x80 != 0
        let wLength = setup.count == 8 ? UInt32(setup[6]) | UInt32(setup[7]) << 8 : 0
        return USBTransfer(endpoint: 0, isIn: isIn, kind: .control, setup: setup, length: wLength, data: data)
    }

    /// A standard GET_DESCRIPTOR setup packet.
    public static func getDescriptor(type: UInt8, index: UInt8, length: UInt16, interface: UInt8? = nil) -> [UInt8] {
        let w = interface.map { UInt16($0) } ?? 0
        return [interface == nil ? 0x80 : 0x81, 6, index, type, UInt8(w & 0xFF), UInt8(w >> 8), UInt8(length & 0xFF), UInt8(length >> 8)]
    }
}

// MARK: - The host's device channels

/// The host's side of the device channels (PROTOCOL.md §8.1–8.5), sans-IO: the session feeds it
/// the viewer's §8 messages (`receive`) and what this host offers (`setOffer`); the controller
/// submits and aborts transfers on presented devices; the session writes what it hands back
/// (`pollControl` first, then `pollData`). No sockets, no clocks: one instance per session,
/// dropped when the session ends (which detaches everything, §8.3 "Session end").
///
/// What it enforces:
/// - Negotiation (§8.1, §8.6): nothing unless the viewer set caps bit 18; no UsbCaps to start a
///   session unless every field is nonzero; messages before this side's first UsbCaps, or in the
///   wrong direction, are ignored. A repeated UsbCaps detaches what it no longer covers.
/// - Devices (§8.3): ids nonzero and increasing (others ignored); refused with a reason when the
///   offer is withdrawn (1), the controller is gone (3), there are too many (5) or the speed isn't
///   offered (8); at most `USB.maxDevices` refusals queued.
/// - Descriptors (§8.5): before presenting a device it reads the device descriptor, every
///   configuration in full and the report descriptor of every HID interface of every
///   configuration and alternate setting (by interface number), and presents it only if they
///   pass. A device with no configuration, or two HID interfaces with one number that declare
///   different report descriptors, is refused. While it is attached, every GET_DESCRIPTOR reply
///   for a device, configuration, other-speed configuration or report descriptor is checked before
///   the controller sees it: a report read for an interface that isn't HID in any configuration,
///   or a partial report read before a full one was kept, is refused too. A failure detaches the
///   device without completing the transfer.
/// - Replies (§8.5): every reply matched to a pending request (`USBReplyCheck`), reason 9 otherwise.
/// - Limits (§8.5 rule 7): a submit goes out only while fewer than `USB.maxPending` requests are
///   pending and the pending submits' buffers, its own included, stay within `USB.maxPendingBytes`;
///   the rest wait here, in order. The viewer enforces its own tally. A submit this
///   side unlinked still counts, as cancelled, after the unlink's reply ended it, until usbipd
///   frees it (`USBPending`): an unlink that wins once every submit counted on its endpoint has
///   had one (never endpoint 0), or a later transfer's reply on that endpoint.
/// - Flow control (§8.4): `USB.window` per device and direction, `USB.dataMax` per UsbData, an ack
///   once the input is drained or every `USB.ackEvery`, violations detaching with reason 6.
public final class HostUSBDevices {
    public enum Event: Equatable, Sendable {
        /// Checks passed: present it on a port (`USBControllerBackend.present`).
        case present(device: UInt32, info: USBPresentedDevice)
        /// A controller transfer is done.
        case complete(device: UInt32, transfer: UInt64, status: Int32, data: Data)
        /// The device is gone: by the viewer's UsbDetach (`byViewer`), or this side detached it (a
        /// check, the window, a new UsbCaps). `presented`: it was on a port. Not sent for the
        /// controller's own `detach`.
        case removed(device: UInt32, reason: UInt8, detail: String, byViewer: Bool, presented: Bool)
        /// A UsbAttach ignored without a reply (§8.3 "Ids"), for the log.
        case ignored(device: UInt32, why: String)
    }

    public enum SubmitResult: Equatable, Sendable {
        /// Sent (or queued) to the device; `complete` follows.
        case queued
        /// Done on this side (SET_ADDRESS, §8.4): complete it with status 0.
        case local
        /// Not sent: the device isn't presented, a transfer v1 doesn't carry, a transfer id in
        /// use, or too much queued. The controller fails the transfer.
        case refused(String)
    }

    /// `tombstone`: an aborted transfer, already completed on this side; its reply (RET_SUBMIT
    /// or the RET_UNLINK that ends it) is still awaited, and its data discarded.
    private enum Owner: Equatable { case probe, transfer(UInt64), tombstone }

    private struct Request {
        var owner: Owner
        var setup: [UInt8]?
        var endpoint: UInt8
    }

    private final class Device {
        let attach: USBAttach
        var presented = false
        var categories: USBCategories = []
        let replies = USBReplyCheck()
        var reads = USBDescriptorReads()
        var nextSeq: UInt32 = 1
        var requests: [UInt32: Request] = [:]
        var seqOfTransfer: [UInt64: UInt32] = [:]
        var probing = false
        /// The probe's last GET_DESCRIPTOR setup packet.
        var lastProbe: [UInt8]?
        // Viewer → host.
        var received: UInt64 = 0
        var ackQueued: UInt64?
        var ackSent: UInt64 = 0
        // Host → viewer.
        var outbox = ByteQueue()
        /// Transfers not yet on the wire: the host keeps within `USB.maxPending` requests and
        /// `USB.maxPendingBytes` of submit buffers itself (§8.5 rule 7), cancelled submits
        /// included, in order.
        var waiting: [(owner: Owner, transfer: USBTransfer)] = []
        var waitingBytes = 0
        var sent: UInt64 = 0
        var acked: UInt64 = 0

        init(_ a: USBAttach) { attach = a }

        var windowLeft: UInt64 { USB.window - (sent - acked) }

        func allocSeq() -> UInt32 {
            while nextSeq == 0 || replies.pending.inUse(nextSeq) { nextSeq &+= 1 }
            defer { nextSeq &+= 1 }
            return nextSeq
        }
    }

    /// Fallback length for a report descriptor whose HID descriptor names none.
    static let reportReadMax = UInt16(USB.reportMax)
    /// Command bytes a device may have queued beyond what the window lets out.
    static let outboxMax = Int(USB.window) + Int(USB.urbMax)

    /// The viewer set caps bit 18 (§8.1 step 1). False: everything here does nothing.
    public let negotiated: Bool
    /// The latest offer sent or queued.
    public private(set) var offer = USBOffer.none
    /// A UsbCaps was sent or queued in this session (§8.6: nothing is accepted before).
    public private(set) var offered = false
    /// The highest device id seen (§8.3).
    private var lastId: UInt32 = 0
    /// Attached devices, in attach order.
    private var order: [UInt32] = []
    private var devices: [UInt32: Device] = [:]
    /// UsbCaps and UsbDetach, in the order decided; `refusal`: a UsbDetach for an attach this side
    /// never took (at most `USB.maxDevices` queued, §8.4).
    private var control: [(message: USBMessage, refusal: Bool)] = []
    private var refusalsQueued = 0
    private var events: [Event] = []
    private var lastData: UInt32 = 0

    public init(negotiated: Bool) { self.negotiated = negotiated }

    /// A macOS driver that matches a device by vendor and product whatever its class
    /// (USBDriverIndex), by name for the host's log; such a device is refused at UsbAttach (reason
    /// 2), with a detail that names no driver (what is installed on the Mac isn't the viewer's to
    /// know). nil: no check (tests; glide-host always sets it). Apple's vendor id is refused
    /// whatever this says.
    public var driverMatch: ((_ vendor: UInt16, _ product: UInt16) -> String?)?

    public var attached: [UInt32] { order }
    public func isPresented(_ device: UInt32) -> Bool { devices[device]?.presented ?? false }
    public func categories(_ device: UInt32) -> USBCategories? { devices[device]?.categories }

    /// At least one category, every one `hid` or `smart_card`: queued with control messages (§8.4
    /// "Priority"); anything else goes with file chunks.
    public func isPriority(_ device: UInt32) -> Bool {
        guard let d = devices[device], d.presented, !d.categories.isEmpty else { return false }
        return d.categories.isSubset(of: [.hid, .smartCard])
    }

    /// What this host offers now (`USBPolicy.offer`). Queues a UsbCaps when it changed: the first
    /// only once every field is nonzero (§8.1 step 2); later ones detach, right after, what they
    /// no longer cover (step 3).
    public func setOffer(_ o: USBOffer) {
        guard negotiated else { return }
        let new = USBOffer(speeds: o.speeds, maxDevices: min(o.maxDevices, UInt8(USB.maxDevices)), categories: o.categories.intersection(.all))
        if offered ? new == offer : !new.canStart { return }
        offer = new
        offered = true
        control.append((new.message, false))
        let gone = new.detaches(order.compactMap { id in devices[id].map { (id, $0.attach.speed, $0.categories) } })
        for id in order where gone[id] != nil {
            let r = gone[id]!
            remove(id, r, r == USB.notEnabled ? "withdrawn by this Mac" : r == USB.notAllowed ? "category no longer allowed" : "too many devices",
                   byViewer: false)
        }
    }

    /// The controller became unavailable (or available): same as a new offer.
    public func controllerChanged(_ o: USBOffer) { setOffer(o) }

    /// One §8 message from the viewer. Before this side's UsbCaps, in the wrong direction, or for a
    /// device that isn't attached, it is ignored (§8.3, §8.6).
    public func receive(_ m: USBMessage) {
        guard negotiated, offered else { return }
        switch m {
        case .caps: return  // H→C only
        case let .attach(a): onAttach(a)
        case let .data(device, data): onData(device, data)
        case let .ack(device, bytes): onAck(device, bytes)
        case let .detach(device, reason, detail):
            guard let d = devices[device] else { return }
            drop(device)
            events.append(.removed(device: device, reason: reason, detail: detail, byViewer: true, presented: d.presented))
        }
    }

    /// The controller couldn't present it (`present` returned false) or its user detached it:
    /// UsbDetach with `reason`. No `.removed` event follows.
    public func detach(_ device: UInt32, reason: UInt8, detail: String) {
        guard devices[device] != nil else { return }
        drop(device)
        control.append((.detach(device: device, reason: reason, detail: detail), false))
    }

    /// This side takes a presented (or probing) device away: UsbDetach with `reason`, and a
    /// `.removed` event, so the controller unplugs it (a driver outside HID and CCID bound to it).
    public func eject(_ device: UInt32, reason: UInt8, detail: String) {
        remove(device, reason, detail, byViewer: false)
    }

    private func onAttach(_ a: USBAttach) {
        guard a.device != 0, a.device > lastId else {
            events.append(.ignored(device: a.device, why: a.device == 0 ? "id 0" : "id not greater than \(lastId)"))
            return
        }
        lastId = a.device
        func refuse(_ r: UInt8, _ why: String) {
            guard refusalsQueued < USB.maxDevices else { return }
            refusalsQueued += 1
            control.append((.detach(device: a.device, reason: r, detail: why), true))
        }
        if !offer.isOpen { return refuse(USB.notEnabled, "USB devices are off on this Mac") }
        if devices.count >= Int(offer.maxDevices) { return refuse(USB.tooMany, "too many devices") }
        if a.speed >= 32 || offer.speeds >> UInt32(a.speed) & 1 == 0 { return refuse(USB.unsupported, "speed \(a.speed) not offered") }
        if a.deviceClass == 0x09 { return refuse(USB.unsupported, "hub") }
        if a.vendor == USBDriverIndex.appleVendor { return refuse(USB.notAllowed, "Apple's vendor id") }
        if driverMatch?(a.vendor, a.product) != nil {
            return refuse(USB.notAllowed, "a macOS driver matches its vendor and product")
        }
        let d = Device(a)
        devices[a.device] = d
        order.append(a.device)
        d.probing = true
        probeNext(a.device, d)
    }

    // MARK: probing: read the descriptors before presenting (§8.5)

    /// Ask for the next descriptor the checks need, or present the device once there is none left.
    private func probeNext(_ id: UInt32, _ d: Device) {
        guard d.probing else { return }
        func read(_ type: UInt8, _ index: UInt8, _ len: UInt16, interface: UInt8? = nil) {
            let setup = USBTransfer.getDescriptor(type: type, index: index, length: len, interface: interface)
            // The same read again means the last one came back too short to make progress.
            if setup == d.lastProbe { return remove(id, USB.notAllowed, "\(USBDescriptorKey(setup: setup)!): short read", byViewer: false) }
            d.lastProbe = setup
            send(id, d, .control(setup), owner: .probe)
        }
        guard let dev = d.reads.store.full(.device) else { return read(1, 0, 18) }
        for i in 0..<dev[17] {
            guard let k = d.reads.store.kept[.config(i)], k.data.count >= 4 else { return read(2, i, 9) }
            if !k.full { return read(2, i, UInt16(k.data[2]) | UInt16(k.data[3]) << 8) }
        }
        let hids: [UInt8: UInt16?]
        switch USBDescriptors.hidInterfaces((0..<dev[17]).compactMap { d.reads.store.full(.config($0)) }) {
        case let .success(h): hids = h
        case let .failure(e): return remove(id, USB.notAllowed, e.why, byViewer: false)
        }
        for (n, len) in hids.sorted(by: { $0.key < $1.key }) where d.reads.store.full(.report(n)) == nil {
            return read(0x22, 0, len ?? Self.reportReadMax, interface: n)
        }
        d.probing = false
        guard recheck(id, d) else { return }
        let info = USBPresentedDevice(attach: d.attach, categories: d.categories,
                                      descriptors: d.reads.store.kept.compactMapValues { $0.full ? $0.data : nil })
        d.presented = true
        events.append(.present(device: id, info: info))
    }

    /// Run the device check over every full read kept; detach on failure. True if it passed.
    @discardableResult
    private func recheck(_ id: UInt32, _ d: Device) -> Bool {
        switch d.reads.check(vendor: d.attach.vendor, product: d.attach.product, allow: offer.categories) {
        case nil: return true
        case let .ok(c):
            d.categories = c
            return true
        case let .refuse(reason, why):
            remove(id, reason, why, byViewer: false)
            return false
        }
    }

    /// A GET_DESCRIPTOR reply: the read checks (`USBDescriptorReads`), then (for a full read) the
    /// device check. False if the device was detached.
    private func checkDescriptor(_ id: UInt32, _ d: Device, _ setup: [UInt8], _ data: Data) -> Bool {
        switch d.reads.read(setup: setup, data: [UInt8](data)) {
        case .ignored, .partial: return true
        case .full: return recheck(id, d)
        case let .refuse(reason, why):
            remove(id, reason, why, byViewer: false)
            return false
        }
    }

    // MARK: the controller's transfers

    /// An endpoint pause may keep an idle read under cancellation pressure (§8.4). Recheck
    /// on resume, too. Even a partial header could be its reply, and once the full header
    /// arrives the submit leaves the pending set even if its data is still arriving.
    func canKeepRead(_ device: UInt32, transfer: UInt64, resuming: Bool) -> Bool {
        guard let d = devices[device], let seq = d.seqOfTransfer[transfer], d.replies.held == 0,
              d.replies.pending.submits[seq]?.isIn == true, !d.replies.pending.unlinks.values.contains(seq) else { return false }
        return resuming || d.replies.pending.cancellationPressure
    }

    /// A transfer the controller queued on a presented device (`transfer`: its own id, unique
    /// among its pending transfers on the device).
    public func submit(_ device: UInt32, transfer: UInt64, _ t: USBTransfer) -> SubmitResult {
        guard let d = devices[device], d.presented else { return .refused("device not presented") }
        guard d.seqOfTransfer[transfer] == nil, !d.waiting.contains(where: { $0.owner == .transfer(transfer) }) else {
            return .refused("transfer id in use")
        }
        guard t.endpoint <= 15 else { return .refused("endpoint \(t.endpoint)") }
        if t.kind == .isochronous { return .refused("isochronous transfers aren't carried") }
        guard t.length <= USB.urbMax else { return .refused("over \(USB.urbMax) bytes") }
        if t.kind == .control && t.setup.count == 8 && t.setup[0] == 0x00 && t.setup[1] == 0x05 { return .local }  // SET_ADDRESS (§8.4)
        guard d.outbox.count + d.waitingBytes <= Self.outboxMax else { return .refused("too much queued") }
        if !canReceiveReply(d), !fits(d, t) {
            return .refused("cancelled USB transfers still occupy the pending limit")
        }
        send(device, d, t, owner: .transfer(transfer))
        return .queued
    }

    /// The controller aborted a transfer. `completeNow` (the kernel paused or dropped its
    /// endpoint): it completes at once (status `USBIP.econnreset`), so nothing is written to its
    /// buffer after the abort (§8.4); if it is on the wire, USBIP_CMD_UNLINK for it, and its seqnum
    /// stays as a tombstone: the reply that ends it is still checked and consumed, its data
    /// discarded, and later transfers on the same endpoint number wait for it (usbipd-win aborts
    /// the whole endpoint, which could take them too). Otherwise (the other direction of a paused
    /// endpoint number): only the unlink; its real result completes it, so an OUT the device
    /// already took isn't sent twice. One still waiting here is left to wait (the tombstone holds
    /// it back until the abort is over).
    public func abort(_ device: UInt32, transfer: UInt64, completeNow: Bool = true) {
        guard let d = devices[device] else { return }
        if let i = d.waiting.firstIndex(where: { $0.owner == .transfer(transfer) }) {
            // Never sent: nothing to unlink.
            guard completeNow else { return }
            let w = d.waiting.remove(at: i)
            if !w.transfer.isIn { d.waitingBytes -= w.transfer.data.count }
            events.append(.complete(device: device, transfer: transfer, status: USBIP.econnreset, data: Data()))
            return
        }
        guard let seq = d.seqOfTransfer[transfer], d.requests[seq] != nil else { return }
        if completeNow {
            d.seqOfTransfer[transfer] = nil
            d.requests[seq]?.owner = .tombstone
            events.append(.complete(device: device, transfer: transfer, status: USBIP.econnreset, data: Data()))
        }
        guard d.replies.pending.submits[seq] != nil, !d.replies.pending.unlinks.values.contains(seq) else { return }
        let u = d.allocSeq()
        d.replies.pending.unlink(u, target: seq)
        d.outbox.append(USBIP.unlink(seqnum: u, devid: d.attach.devid, target: seq))
    }

    private func send(_ id: UInt32, _ d: Device, _ t: USBTransfer, owner: Owner) {
        if !d.waiting.isEmpty || !fits(d, t) {
            d.waiting.append((owner, t))
            if !t.isIn { d.waitingBytes += t.data.count }
            return
        }
        wire(d, t, owner: owner)
    }

    /// Room on the viewer's gate for one more submit (§8.5 rule 7): fewer than `USB.maxPending`
    /// requests pending or cancelled, and its buffer within `USB.maxPendingBytes` with theirs; and
    /// nothing on its endpoint number still being aborted: no aborted transfer awaiting its end,
    /// and no request with an unlink unanswered (a paused endpoint's sibling, in either direction:
    /// usbipd-win may abort the whole number, which would cancel the new submit unasked).
    private func fits(_ d: Device, _ t: USBTransfer) -> Bool {
        guard d.replies.pending.count < USB.maxPending, d.replies.pending.bytes + UInt64(t.length) <= USB.maxPendingBytes else { return false }
        let n = t.endpoint & 0x0F
        let unlinking = d.replies.pending.unlinks.isEmpty ? [] : Set(d.replies.pending.unlinks.values)
        return !d.requests.contains { seq, r in r.endpoint == n && (r.owner == .tombstone || unlinking.contains(seq)) }
    }

    /// A real abort (reset, replacement, etc.) must still unlink. If only cancelled buffers
    /// remain, no reply can make room and the viewer cannot time out a header we never sent.
    private func canReceiveReply(_ d: Device) -> Bool {
        !d.requests.isEmpty || !d.replies.pending.unlinks.isEmpty
    }

    /// Sends what waits, in order, while it fits. A final unlink reply can leave an already
    /// queued transfer permanently blocked. Fail it locally without releasing any buffers.
    private func flushWaiting(_ d: Device) {
        while let w = d.waiting.first {
            let ready = fits(d, w.transfer)
            if !ready && canReceiveReply(d) { break }
            d.waiting.removeFirst()
            if !w.transfer.isIn { d.waitingBytes -= w.transfer.data.count }
            if ready {
                wire(d, w.transfer, owner: w.owner)
            } else if case let .transfer(x) = w.owner {
                events.append(.complete(device: d.attach.device, transfer: x, status: -5, data: Data()))  // -EIO
            }
        }
    }

    private func wire(_ d: Device, _ t: USBTransfer, owner: Owner) {
        let seq = d.allocSeq()
        let interval: UInt32
        switch t.kind {
        case let .interrupt(i): interval = max(1, i)
        default: interval = 0  // control, bulk: usbipd-win reads interval 0 as bulk (§8.4)
        }
        d.replies.pending.submit(seq, .init(isIn: t.isIn, length: t.length), ep: t.endpoint)
        d.requests[seq] = Request(owner: owner, setup: t.kind == .control ? t.setup : nil, endpoint: t.endpoint & 0x0F)
        if case let .transfer(x) = owner { d.seqOfTransfer[x] = seq }
        d.outbox.append(USBIP.submit(seqnum: seq, devid: d.attach.devid, direction: t.isIn ? USBIP.dirIn : USBIP.dirOut,
                                     ep: UInt32(t.endpoint), length: t.length, setup: t.kind == .control ? t.setup : [UInt8](repeating: 0, count: 8),
                                     data: t.isIn ? Data() : t.data, interval: interval))
    }

    // MARK: the viewer's stream

    private func onData(_ id: UInt32, _ data: Data) {
        guard let d = devices[id] else { return }
        if data.isEmpty || data.count > USB.dataMax { return remove(id, USB.protocolError, "bad data size", byViewer: false) }
        let received = d.received + UInt64(data.count)
        if received - d.ackSent > USB.window { return remove(id, USB.protocolError, "window exceeded", byViewer: false) }
        d.received = received
        let done = d.replies.feed(data)
        // Consumed: taken into the transfer buffers of pending requests (§8.4), the replies' whole
        // stream but an incomplete header.
        let consumed = d.replies.consumed
        // Everything that can be taken is taken at once, so "nothing more waits" holds after every
        // UsbData: one ack (a newer one replaces it) for what was consumed.
        if consumed > (d.ackQueued ?? d.ackSent) { d.ackQueued = consumed }
        for r in done {
            guard devices[id] === d else { return }
            onReply(id, d, r)
        }
        guard devices[id] === d else { return }
        if let f = d.replies.failure { return remove(id, f.reason, "reply at stream offset \(f.at) answers nothing pending", byViewer: false) }
        flushWaiting(d)
    }

    private func onReply(_ id: UInt32, _ d: Device, _ r: USBReplyCheck.Reply) {
        switch r.kind {
        case .unlink:
            d.requests.removeValue(forKey: r.seqnum)
            guard let target = r.ended, let req = d.requests.removeValue(forKey: target) else { return }
            if case let .transfer(x) = req.owner {
                d.seqOfTransfer[x] = nil
                events.append(.complete(device: id, transfer: x, status: USBIP.econnreset, data: Data()))
            }
        case .submit:
            guard let req = d.requests.removeValue(forKey: r.seqnum) else { return }
            if req.owner == .tombstone { return }  // completed at the abort: the late reply's data is discarded
            if let setup = req.setup, !checkDescriptor(id, d, setup, r.data) { return }
            switch req.owner {
            case .probe:
                if r.status != 0 || r.data.isEmpty {
                    return remove(id, USB.notAllowed, "couldn't read its descriptors (status \(r.status))", byViewer: false)
                }
                probeNext(id, d)
            case let .transfer(x):
                d.seqOfTransfer[x] = nil
                events.append(.complete(device: id, transfer: x, status: r.status, data: r.data))
            case .tombstone: break
            }
        }
    }

    private func onAck(_ id: UInt32, _ bytes: UInt64) {
        guard let d = devices[id] else { return }
        if bytes < d.acked || bytes > d.sent { return remove(id, USB.protocolError, "bad ack", byViewer: false) }
        d.acked = bytes
    }

    // MARK: detaching

    private func drop(_ id: UInt32) {
        devices[id] = nil
        order.removeAll { $0 == id }
    }

    /// This side detaches: UsbDetach to the viewer, `.removed` for the controller.
    private func remove(_ id: UInt32, _ reason: UInt8, _ detail: String, byViewer: Bool) {
        guard let d = devices[id] else { return }
        drop(id)
        control.append((.detach(device: id, reason: reason, detail: detail), false))
        events.append(.removed(device: id, reason: reason, detail: detail, byViewer: byViewer, presented: d.presented))
    }

    // MARK: output

    public func pollEvent() -> Event? { events.isEmpty ? nil : events.removeFirst() }

    /// The next small message to write (UsbCaps, UsbDetach, then UsbAck). Drain it before
    /// `pollData`.
    public func pollControl() -> USBMessage? {
        if !control.isEmpty {
            let m = control.removeFirst()
            if m.refusal { refusalsQueued -= 1 }
            return m.message
        }
        for id in order {
            guard let d = devices[id], let n = d.ackQueued else { continue }
            d.ackQueued = nil
            d.ackSent = n
            return .ack(device: id, bytes: n)
        }
        return nil
    }

    /// The next UsbData (at most `USB.dataMax`, within the window), devices served in turn.
    public func pollData() -> USBMessage? {
        let ids = order.sorted()
        for id in ids.filter({ $0 > lastData }) + ids.filter({ $0 <= lastData }) {
            guard let d = devices[id] else { continue }
            let n = min(d.outbox.count, USB.dataMax, Int(d.windowLeft))
            if n == 0 { continue }
            let data = Data(d.outbox.take(n))
            d.sent += UInt64(n)
            lastData = id
            return .data(device: id, data: data)
        }
        return nil
    }
}

// MARK: - Glue

/// Connects a session's `HostUSBDevices` to a controller: events become `present`, `complete` and
/// `remove` calls; a device the controller can't take is detached with reason 3.
public final class USBRedirectHost {
    public let devices: HostUSBDevices
    public let controller: USBControllerBackend

    public init(devices: HostUSBDevices, controller: USBControllerBackend) {
        self.devices = devices; self.controller = controller
    }

    /// Deliver every pending event. Returns those for the log (`.ignored`, `.removed`, `.present`).
    @discardableResult
    public func pump() -> [HostUSBDevices.Event] {
        var log: [HostUSBDevices.Event] = []
        while let e = devices.pollEvent() {
            switch e {
            case let .present(id, info):
                log.append(e)
                if !controller.present(id, info) { devices.detach(id, reason: USB.unavailable, detail: "the virtual port failed") }
            case let .complete(id, x, status, data):
                controller.complete(id, transfer: x, status: status, data: data)
            case let .removed(id, reason, _, _, presented):
                log.append(e)
                if presented { controller.remove(id, reason: reason) }
            case .ignored:
                log.append(e)
            }
        }
        return log
    }
}
