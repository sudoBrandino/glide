import Foundation

/// The viewer's game controllers (PROTOCOL.md §11): which ones the host has, what it is told about them, and when
/// their motors run. Pure model, the same as Windows `viewer::pads`; `SessionPads` hands it what happens.
///
/// States go to the host only while the window has the keyboard. The window has to keep saying so (`focus`):
/// once it hangs, that counts as the end of it. Times are seconds of any clock that doesn't jump.
public struct ViewerPads: Sendable {
    /// A controller of this Mac, for as long as it is connected.
    public typealias ID = UInt64

    public enum Out: Equatable, Sendable {
        case send(PadMessage)
        /// `ClientMessage.releaseAll`.
        case releaseAll
        /// The strong and the weak motor, until the next one.
        case motors(ID, strong: UInt16, weak: UInt16)
        /// For the user.
        case note(String)
    }

    /// A controller that isn't at rest is confirmed after this long, and motors stop after `expireAfter`.
    public static let confirmAfter = 0.5, expireAfter = 2.0
    /// Shortest time between two states that differ only in sticks and triggers.
    public static let stateSpacing = 0.004

    /// Its place on the host.
    private enum Place: Equatable {
        case none, asked(UInt8), has(UInt8)
        /// The host didn't take it.
        case refused

        var number: UInt8? {
            switch self {
            case let .asked(n), let .has(n): return n
            case .none, .refused: return nil
            }
        }
    }

    private struct Device {
        let kind: PadKind
        let rumble: Bool
        var state = PadState()
        /// Buttons that were down before the window got the keyboard, until they are released.
        var masked: PadButtons = []
        var place = Place.none
        /// What the host has, and since when.
        var sent = PadState()
        var sentAt = 0.0
        var motors: (UInt16, UInt16) = (0, 0)
        var motorsAt = 0.0

        var toSend: PadState {
            var s = state
            s.buttons.subtract(masked)
            return s
        }

        /// Sends the state if there is something new in it, or if it has to be confirmed.
        mutating func tell(atOnce: Bool, _ now: Double, _ out: inout [Out]) {
            guard case let .has(pad) = place else { return }
            let s = toSend, since = now - sentAt
            let due = atOnce || (s == sent ? !s.atRest && since >= confirmAfter : s.buttons != sent.buttons || since >= stateSpacing)
            guard due else { return }
            (sent, sentAt) = (s, now)
            out.append(.send(.state(pad: pad, s)))
        }

        mutating func run(_ id: ID, _ m: (UInt16, UInt16), _ out: inout [Out]) {
            guard rumble, m != motors else { return }
            motors = m
            out.append(.motors(id, strong: m.0, weak: m.1))
        }
    }

    /// The setting.
    public private(set) var on: Bool
    public private(set) var active = false
    private var said = 0.0
    /// The host's `PadCaps`. nil = it can't, or hasn't said yet.
    private var caps: (status: UInt8, max: UInt8, features: UInt32)?
    /// What the host says it is (§3.8), for the notes.
    public var host: HostType?
    private var devices: [ID: Device] = [:]
    /// Why nothing happens was said on this connection.
    private var explained = false

    public init(on: Bool) { self.on = on }

    private var ids: [ID] { devices.keys.sorted() }

    /// A connection starts or ends.
    public mutating func restart(_ out: inout [Out]) {
        caps = nil
        host = nil
        explained = false
        forgetAll(&out)
    }

    /// The host has none of them any more.
    private mutating func forgetAll(_ out: inout [Out]) {
        for id in ids {
            devices[id]?.place = .none
            rest(id, &out)
        }
    }

    /// The host has it at rest; so are the motors.
    private mutating func rest(_ id: ID, _ out: inout [Out]) {
        devices[id]?.sent = PadState()
        devices[id]?.run(id, (0, 0), &out)
    }

    public mutating func turn(_ on: Bool, _ out: inout [Out]) {
        guard on != self.on else { return }
        self.on = on
        if !on {
            for id in ids { if let n = devices[id]?.place.number { out.append(.send(.detach(pad: n))) } }
            forgetAll(&out)
        }
        lend(&out)
    }

    /// The window has the keyboard, and nothing of Glide's own has taken it. Again at least every
    /// half second.
    public mutating func focus(_ active: Bool, _ now: Double, _ out: inout [Out]) {
        said = now
        guard active != self.active else { return }
        self.active = active
        guard !active else {
            for id in ids { hold(id, now, &out) }
            return
        }
        // The window releases its keys too, but maybe it can't any more.
        if devices.values.contains(where: { !$0.sent.atRest }) { out.append(.releaseAll) }
        for id in ids { rest(id, &out) }
    }

    /// What is pressed now was pressed for something else.
    private mutating func hold(_ id: ID, _ now: Double, _ out: inout [Out]) {
        guard let d = devices[id] else { return }
        devices[id]?.masked = d.state.buttons
        devices[id]?.tell(atOnce: true, now, &out)
    }

    public mutating func hostSays(_ m: PadMessage, _ now: Double, _ out: inout [Out]) {
        switch m {
        case let .caps(status, maxPads, features):
            caps = (status, maxPads, features)
            if status != PadMessage.statusOK { forgetAll(&out) }
            explained = false
            lend(&out)
        case let .result(pad, result):
            guard let id = ids.first(where: { devices[$0]?.place.number == pad }), let d = devices[id] else { return }
            let the = (host ?? .unknown).theOther
            if result == PadMessage.resultConnected {
                if d.place == .asked(pad) {
                    devices[id]?.place = .has(pad)
                    out.append(.note("Controller connected to \(the)"))
                }
                if active { hold(id, now, &out) }
                return
            }
            devices[id]?.place = .refused
            rest(id, &out)
            out.append(.note(result == PadMessage.resultTooMany ? "No room for another controller on \(the)" : "The controller couldn’t be connected to \(the)"))
        case let .rumble(pad, strong, weak):
            guard active, let id = ids.first(where: { devices[$0]?.place == .has(pad) }) else { return }
            devices[id]?.motorsAt = now
            devices[id]?.run(id, (strong, weak), &out)
        case .attach, .state, .detach:
            break  // only a viewer says these
        }
    }

    public mutating func plugged(_ id: ID, _ kind: PadKind, rumble: Bool, _ out: inout [Out]) {
        gone(id, &out)
        devices[id] = Device(kind: kind, rumble: rumble)
        lend(&out)
    }

    public mutating func gone(_ id: ID, _ out: inout [Out]) {
        guard let d = devices.removeValue(forKey: id) else { return }
        if let n = d.place.number { out.append(.send(.detach(pad: n))) }
        lend(&out)
    }

    public mutating func state(_ id: ID, _ s: PadState, _ now: Double, _ out: inout [Out]) {
        guard let d = devices[id] else { return }
        devices[id]?.state = s
        devices[id]?.masked = d.masked.intersection(s.buttons)
        guard active else { return }
        devices[id]?.tell(atOnce: false, now, &out)
        if !s.buttons.isSubset(of: d.state.buttons) { explain(&out) }
    }

    /// Offers the host every controller it has room for.
    private mutating func lend(_ out: inout [Out]) {
        guard on, let c = caps, c.status == PadMessage.statusOK else { return }
        var taken = Set(devices.values.compactMap(\.place.number))
        for id in ids {
            guard let d = devices[id], d.place == .none else { continue }
            guard let pad = (0..<min(c.max, PadMessage.maxPads)).first(where: { !taken.contains($0) }) else { return }
            taken.insert(pad)
            devices[id]?.place = .asked(pad)
            out.append(.send(.attach(pad: pad, kind: d.kind, features: d.rumble ? c.features & PadMessage.featureRumble : 0)))
        }
    }

    /// Somebody tries to play where that can't work: says why, once.
    private mutating func explain(_ out: inout [Out]) {
        guard on, !explained, let c = caps, c.status != PadMessage.statusOK else { return }
        explained = true
        out.append(.note(Self.cannot(c.status, host ?? .unknown)))
    }

    /// Why controllers do nothing on this host.
    static func cannot(_ status: UInt8, _ host: HostType) -> String {
        switch (status, host) {
        case (PadMessage.statusMissing, .windows): return "Game controllers need the ViGEmBus driver on the PC, and it isn’t installed there"
        case (PadMessage.statusMissing, .linux): return "Game controllers aren’t set up on the Linux computer yet: its Glide log says how"
        case (PadMessage.statusMissing, _): return "Something is missing on \(host.theOther) for game controllers"
        case (PadMessage.statusOff, _): return "Game controllers are turned off on \(host.theOther)"
        case (_, .mac): return "Game controllers can’t be used on a Mac yet"
        default: return "Game controllers can’t be used on \(host.theOther)"
        }
    }

    /// Repeats and ends what is due.
    public mutating func tick(_ now: Double, _ out: inout [Out]) {
        if active, now - said >= Self.expireAfter {
            let before = said
            focus(false, now, &out)
            said = before
        }
        for id in ids {
            if let d = devices[id], d.motors != (0, 0), now - d.motorsAt >= Self.expireAfter { devices[id]?.run(id, (0, 0), &out) }
            if active { devices[id]?.tell(atOnce: false, now, &out) }
        }
    }

    /// Seconds until `tick` has something to do. nil: nothing, until something happens.
    public func dueIn(_ now: Double) -> Double? {
        var due: [Double] = []
        for d in devices.values {
            if d.motors != (0, 0) { due.append(d.motorsAt + Self.expireAfter) }
            guard active, case .has = d.place else { continue }
            if d.toSend != d.sent { due.append(d.sentAt + Self.stateSpacing) } else if !d.sent.atRest { due.append(d.sentAt + Self.confirmAfter) }
        }
        if active, !devices.isEmpty { due.append(said + Self.expireAfter) }
        return due.min().map { max($0 - now, 0) }
    }
}
