import Foundation

/// The host's side of the security-key channels (PROTOCOL.md §7.2–7.5), sans-IO: the session
/// feeds it the viewer's §7 messages (`receive`) and what this host offers (`setOffer`); the agent
/// socket driver opens channels for the connections it accepts (`open`) and moves stream bytes in
/// and out (`peek` / `consume`, `send`, `finish`, `close`); the session writes what it hands back
/// (`pollControl` first, then `pollData`). No sockets, no clocks: one instance per session,
/// dropped when the session ends (which closes everything, §7.4 "Session end"). The mirror image
/// of the viewer's `seckey::channel` (windows/src/seckey/channel.rs).
///
/// What it enforces:
/// - Negotiation (§7.2, §7.7): nothing unless the viewer set caps bit 17; no `SkCaps{0}` to start
///   a session; §7 messages before this side's first `SkCaps`, or in the wrong direction
///   (`SkCaps`, `SkOpen` from the viewer), are ignored. The enabled set is the latest offer ∩ the
///   latest `SkEnable` (bits outside the offer ignored), and a kind the host withdraws is
///   forgotten, so only a new `SkEnable` turns it on again. A kind leaving the enabled set closes
///   its channels with reason 1 on this side too (§7.2 step 5).
/// - Channels (§7.4): only of enabled kinds; ids nonzero and strictly increasing, never reused;
///   at most `SecurityKeyMessage.maxChannels`; stale messages (for a channel that isn't open)
///   ignored.
/// - Flow control (§7.5): `window` per channel and direction both ways, `dataMax` per `SkData`, an
///   ack once the channel's input is drained or every `window / 4` consumed, violations closing
///   the channel with reason 6.
/// - Bounded replies (§7.5): at most one `SkAck` queued per channel (a newer one replaces it) and
///   at most one `SkClose` per channel; open channels plus queued closes never exceed
///   `maxChannels`, so nothing the viewer sends makes the queues grow without bound.
public final class HostSecurityKeyChannels {
    /// Ack at least every this many consumed bytes (§7.5).
    public static let ackEvery: UInt64 = SecurityKeyMessage.window / 4

    /// What the driver has to act on, in order (`pollEvent`).
    public enum Event: Equatable, Sendable {
        /// The enabled set changed. The agent socket exists only while ssh-agent is in it.
        case enabledChanged(kinds: UInt32)
        /// Stream bytes are waiting on a channel that had none: write them to the client
        /// (`peek`, then `consume` what was written).
        case readable(channel: UInt32)
        /// The channel is gone and its local end should close: the viewer closed or refused it
        /// (`byViewer`), or this side did on a protocol error (reason 6) or because its kind was
        /// disabled (reason 1). Not sent for the driver's own `close` / `finish`. `leftover`: when
        /// the viewer closed it, the stream bytes it sent that weren't consumed yet (its agent's
        /// last reply), for the driver to hand the client before closing; empty otherwise.
        case closed(channel: UInt32, reason: UInt8, detail: String, byViewer: Bool, leftover: Data = Data())
    }

    /// Why `open` gave no channel.
    public enum OpenResult: Equatable, Sendable {
        case opened(UInt32)
        /// The kind isn't in the enabled set (forwarding off for this session).
        case notEnabled
        /// `maxChannels` are open (or still closing).
        case tooMany
    }

    private final class Channel {
        let kind: UInt8
        /// Received stream bytes not consumed yet (at most `window`: more is a violation).
        var inbox = Data()
        /// Stream bytes received on this channel.
        var received: UInt64 = 0
        /// Stream bytes consumed (written to the client): what `SkAck` reports.
        var consumed: UInt64 = 0
        /// The `SkAck` waiting to be written, if any (one per channel: a newer one replaces it).
        var ackQueued: UInt64?
        /// The last `SkAck` written: the viewer may be `window` ahead of it.
        var ackSent: UInt64 = 0
        /// Bytes the client wrote that aren't in an `SkData` yet.
        var outbox = Data()
        /// Stream bytes sent (in `SkData` handed to the session).
        var sent: UInt64 = 0
        /// The viewer's latest `SkAck` for this channel.
        var acked: UInt64 = 0
        /// `finish` was called: send what is left of `outbox`, then `SkClose` reason 0.
        var finishing = false

        init(kind: UInt8) { self.kind = kind }

        /// Bytes this side may still put on the wire before the viewer acks more.
        var windowLeft: UInt64 { SecurityKeyMessage.window - (sent - acked) }
    }

    /// The viewer set caps bit 17 (§7.2 step 1). False: everything here does nothing.
    public let negotiated: Bool
    /// The latest offer (`SkCaps.kinds`) sent or queued.
    public private(set) var offer: UInt32 = 0
    /// An `SkCaps` was sent or queued in this session (§7.7: nothing is accepted before).
    public private(set) var offered = false
    /// The latest `SkEnable`, within the offer.
    public private(set) var enable: UInt32 = 0
    /// The highest channel id used (§7.4).
    private var lastId: UInt32 = 0
    private var channels: [UInt32: Channel] = [:]
    /// SkCaps, SkOpen and SkClose in the order they were decided.
    private var control: [SecurityKeyMessage] = []
    /// `SkClose` messages in `control`: their channels are still open on the viewer's side.
    private var closesQueued = 0
    private var events: [Event] = []
    /// The channel `pollData` served last (round robin).
    private var lastData: UInt32 = 0

    public init(negotiated: Bool) { self.negotiated = negotiated }

    /// The enabled set (§7.2 step 5).
    public var enabled: UInt32 { offer & enable }

    /// Open channels and their kinds, by id.
    public var openChannels: [(channel: UInt32, kind: UInt8)] {
        channels.keys.sorted().map { (channel: $0, kind: channels[$0]!.kind) }
    }

    public func isOpen(_ channel: UInt32) -> Bool { channels[channel] != nil }

    /// What this host offers now (`SecurityKeyPolicy.usableKinds`). Queues an `SkCaps` when it
    /// changed (§7.2 step 3); the first one only once something is offered (step 2: never
    /// `SkCaps{0}` to start). A withdrawn kind is dropped from the viewer's choice too, and its
    /// channels close with reason 1.
    public func setOffer(_ kinds: UInt32) {
        guard negotiated else { return }
        let k = kinds & SecurityKeyMessage.kindsDefined
        if offered ? (k == offer) : (k == 0) { return }
        let before = enabled
        offer = k
        offered = true
        control.append(.caps(kinds: k))
        enable &= k
        closeDisabled()
        noteEnabled(before)
    }

    /// One §7 message from the viewer. Before this side's `SkCaps`, in the wrong direction, or
    /// for a channel that isn't open, it is ignored (§7.4, §7.7).
    public func receive(_ m: SecurityKeyMessage) {
        guard negotiated, offered else { return }
        switch m {
        case .caps, .open:
            return  // H→C only
        case let .enable(kinds):
            let before = enabled
            enable = kinds & offer  // any other bit is ignored (§7.2 step 4)
            closeDisabled()
            noteEnabled(before)
        case let .data(channel, data):
            onData(channel, data)
        case let .ack(channel, bytes):
            onAck(channel, bytes)
        case let .close(channel, reason, detail):
            if let c = channels.removeValue(forKey: channel) {
                events.append(.closed(channel: channel, reason: reason, detail: detail, byViewer: true, leftover: c.inbox))
            }
        }
    }

    /// A client connected (an `ssh` to the agent socket): a new channel of `kind`, announced with
    /// `SkOpen`. Data may follow at once, within the window (§7.4 "Opening").
    public func open(kind: UInt8, label: String) -> OpenResult {
        guard negotiated, enabled & SecurityKeyMessage.kindBit(kind) != 0 else { return .notEnabled }
        // A channel whose SkClose isn't written yet is still open on the viewer's side: it counts.
        guard channels.count + closesQueued < SecurityKeyMessage.maxChannels, lastId < UInt32.max else { return .tooMany }
        lastId += 1
        channels[lastId] = Channel(kind: kind)
        control.append(.open(channel: lastId, kind: kind, label: label))
        return .opened(lastId)
    }

    private func noteEnabled(_ before: UInt32) {
        if enabled != before { events.append(.enabledChanged(kinds: enabled)) }
    }

    /// Close every channel whose kind left the enabled set (§7.2 step 5: both sides send reason 1).
    private func closeDisabled() {
        let on = enabled
        for (id, c) in channels.sorted(by: { $0.key < $1.key }) where on & SecurityKeyMessage.kindBit(c.kind) == 0 {
            closeWithEvent(id, SecurityKeyMessage.closeNotEnabled, "kind not enabled")
        }
    }

    private func onData(_ channel: UInt32, _ data: Data) {
        guard let c = channels[channel] else { return }
        if data.isEmpty || data.count > SecurityKeyMessage.dataMax {
            closeWithEvent(channel, SecurityKeyMessage.closeProtocol, "bad data size")
            return
        }
        let received = c.received + UInt64(data.count)
        if received - c.ackSent > SecurityKeyMessage.window {
            closeWithEvent(channel, SecurityKeyMessage.closeProtocol, "window exceeded")
            return
        }
        c.received = received
        if c.finishing { return }  // the client is gone: nothing will consume it, nothing is acked
        let wasEmpty = c.inbox.isEmpty
        c.inbox.append(data)
        if wasEmpty { events.append(.readable(channel: channel)) }
    }

    private func onAck(_ channel: UInt32, _ bytes: UInt64) {
        guard let c = channels[channel] else { return }
        if bytes < c.acked || bytes > c.sent {
            closeWithEvent(channel, SecurityKeyMessage.closeProtocol, "bad ack")
            return
        }
        c.acked = bytes
    }

    /// Stream bytes from the viewer waiting on `channel`. `.readable` comes only when a channel
    /// with nothing waiting gets data, so the driver checks this again whenever its client can
    /// take more.
    public func pending(_ channel: UInt32) -> Int { channels[channel]?.inbox.count ?? 0 }

    /// Up to `max` waiting bytes of `channel`, left in place: `consume` what the client took.
    public func peek(_ channel: UInt32, max: Int) -> Data {
        guard let c = channels[channel], max > 0 else { return Data() }
        return Data(c.inbox.prefix(max))
    }

    /// `count` waiting bytes of `channel` reached the client. They count as consumed, and an
    /// `SkAck` is queued once the channel has nothing more waiting or `window / 4` were consumed
    /// since the last one (§7.5).
    public func consume(_ channel: UInt32, _ count: Int) {
        guard let c = channels[channel], count > 0 else { return }
        let n = min(count, c.inbox.count)
        c.inbox = n == c.inbox.count ? Data() : Data(c.inbox.dropFirst(n))
        c.consumed += UInt64(n)
        let last = c.ackQueued ?? c.ackSent
        if c.consumed > last && (c.inbox.isEmpty || c.consumed - last >= Self.ackEvery) {
            c.ackQueued = c.consumed
        }
    }

    /// How many bytes `send` would take for `channel` now: what the window leaves after what is
    /// already queued. The driver reads its client only this far, so nothing grows unbounded.
    public func sendRoom(_ channel: UInt32) -> Int {
        guard let c = channels[channel], !c.finishing else { return 0 }
        return max(0, Int(c.windowLeft) - c.outbox.count)
    }

    /// Queue stream bytes from the client for the viewer. Takes at most `sendRoom` bytes and
    /// returns how many it took (0 for a channel that isn't open or is finishing).
    @discardableResult
    public func send(_ channel: UInt32, _ data: Data) -> Int {
        let n = min(data.count, sendRoom(channel))
        guard n > 0, let c = channels[channel] else { return 0 }
        c.outbox.append(data.prefix(n))
        return n
    }

    /// The client closed its end (EOF): send what is queued, then `SkClose` reason 0. Data the
    /// viewer sends meanwhile is dropped.
    public func finish(_ channel: UInt32) {
        guard let c = channels[channel] else { return }
        c.finishing = true
        c.inbox = Data()
        c.ackQueued = nil
        if c.outbox.isEmpty { closeQuiet(channel, SecurityKeyMessage.closeClosed, "") }
    }

    /// Close a channel now, dropping whatever is queued on it (a client I/O error, the session
    /// turning forwarding off). No `.closed` event follows.
    public func close(_ channel: UInt32, reason: UInt8, detail: String) {
        closeQuiet(channel, reason, detail)
    }

    private func closeQuiet(_ channel: UInt32, _ reason: UInt8, _ detail: String) {
        guard channels.removeValue(forKey: channel) != nil else { return }
        control.append(.close(channel: channel, reason: reason, detail: detail))
        closesQueued += 1
    }

    private func closeWithEvent(_ channel: UInt32, _ reason: UInt8, _ detail: String) {
        guard channels[channel] != nil else { return }
        closeQuiet(channel, reason, detail)
        events.append(.closed(channel: channel, reason: reason, detail: detail, byViewer: false))
    }

    public func pollEvent() -> Event? {
        events.isEmpty ? nil : events.removeFirst()
    }

    /// The next small message to write (`SkCaps`, `SkOpen`, `SkClose`, then `SkAck`), queued with
    /// control messages (§7.5 "Priority"). Drain it before `pollData`: an `SkOpen` goes out
    /// before its channel's data.
    public func pollControl() -> SecurityKeyMessage? {
        if !control.isEmpty {
            let m = control.removeFirst()
            if case .close = m { closesQueued -= 1 }
            return m
        }
        for id in channels.keys.sorted() {
            guard let c = channels[id], let bytes = c.ackQueued else { continue }
            c.ackQueued = nil
            c.ackSent = bytes
            return .ack(channel: id, bytes: bytes)
        }
        return nil
    }

    /// The next `SkData` (at most `dataMax`, within the window), channels served in turn. A
    /// finishing channel whose queue drained is closed here (its `SkClose` comes from the next
    /// `pollControl`).
    public func pollData() -> SecurityKeyMessage? {
        let ids = channels.keys.sorted()
        for id in ids.filter({ $0 > lastData }) + ids.filter({ $0 <= lastData }) {
            guard let c = channels[id] else { continue }
            let n = min(c.outbox.count, SecurityKeyMessage.dataMax, Int(c.windowLeft))
            if n == 0 { continue }
            let data = Data(c.outbox.prefix(n))
            c.outbox = n == c.outbox.count ? Data() : Data(c.outbox.dropFirst(n))
            c.sent += UInt64(n)
            if c.finishing && c.outbox.isEmpty { closeQuiet(id, SecurityKeyMessage.closeClosed, "") }
            lastData = id
            return .data(channel: id, data: data)
        }
        return nil
    }
}
