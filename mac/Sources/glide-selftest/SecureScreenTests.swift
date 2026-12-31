import CryptoKit
import Foundation
import GlideCore

// Secure screens, viewer side (docs/PROTOCOL.md §10): the shared vectors, and the rules that keep
// a password out of the reach of the ordinary Glide on the PC, which carries every byte here.

private typealias Key = Curve25519.KeyAgreement.PrivateKey

private func key(_ n: UInt8) -> Key { try! Key(rawRepresentation: Data(repeating: n, count: 32)) }

func secureScreenTests(vectors path: String) {
    secureStoreTests()
    secureTextTests()
    secureOuterTests()
    secureVectorTests(path)
    secureInputGateTests()
    secureSessionTests()
    secureSetupTests()
    securePairingTests()
    secureLateTests()
    secureShownTests()
    // What the viewer really sends.
    func offers(managed: Bool, away: Bool = false) -> Bool? {
        let hello = ViewerHello.message(viewW: 1920, viewH: 1080, maxFps: 60, name: "test", clipboard: true, files: true, udp: true, managed: managed, away: away)
        guard case let .hello(_, caps, _, _, _, _, _)? = try? ClientMessage.decode(hello.encoded) else { return nil }
        return caps.rawValue & (1 << 23) != 0
    }
    #if os(macOS) && GLIDE_SECURE_SCREENS
    check(offers(managed: false) == true, "secure screens: offered on a direct Mac session")
    #else
    check(!SecureScreensRelease.offered && offers(managed: false) == false, "secure screens: not offered in this build")
    #endif
    check(offers(managed: true) == false, "secure screens: never in a managed session")
    check(offers(managed: false, away: true) == false, "secure screens: never through an Away tunnel")
    check(ManagedPermissions.viewerCaps([.h264, .secureScreens], .full) == [.h264], "secure screens: even a full cloud grant strips the bit")
    check(!ViewerHello.caps(clipboard: false, files: true, udp: true).contains(.secureScreens), "secure screens: absent from the shared iOS capability set")
}

// MARK: - Outer messages

/// The same bytes as in windows/src/secure/outer.rs.
private func secureOuterTests() {
    let bytes: [(SecureOuter, [UInt8])] = [
        (.caps(version: 1, flags: 1), [0xC0, 1, 1]),
        (.open(0x0403_0201), [0xC1, 1, 2, 3, 4]),
        (.data(7, Data([9, 8])), [0xC2, 7, 0, 0, 0, 9, 8]),
        (.close(7, 3), [0xC3, 7, 0, 0, 0, 3]),
    ]
    for (m, b) in bytes {
        check(m.encoded == Data(b) && (try? SecureOuter.decode(Data(b))) == m && SecureOuter.isOuter(Data(b)), "secure outer: \(m)")
        // Part of a larger buffer, as it comes from the session.
        check((try? SecureOuter.decode(Data([0] + b).dropFirst())) == m, "secure outer: \(m) from the middle of a buffer")
        check((try? SecureOuter.decode(Data(b.dropLast(m == bytes[2].0 ? 2 : 1)))) == nil, "secure outer: \(m) cut off")
    }
    check((try? SecureOuter.decode(Data([0xC0, 2, 0xFF, 5, 6]))) == .caps(version: 2, flags: 0xFF), "secure outer: a newer version")
    let most = SecureOuter.data(1, Data(count: SecureOuter.maxData)).encoded
    check((try? SecureOuter.decode(most)) != nil && (try? SecureOuter.decode(most + [0])) == nil, "secure outer: at most 64 KiB")
    for b: [UInt8] in [[], [0xC1, 1, 0, 0, 0, 0], [0xC3, 1, 0, 0, 0, 0, 0], [0xC4, 1, 0, 0, 0], [0xBF, 1, 1]] {
        check((try? SecureOuter.decode(Data(b))) == nil, "secure outer: \(b) isn't one")
    }
    check(!SecureOuter.isOuter(Data()) && !SecureOuter.isOuter(Data([0xC4])) && !SecureOuter.isOuter(Data([0xBF])), "secure outer: which types")
}

// MARK: - Vectors

private func name(_ m: SecureToBroker) -> (String, [String: Any]) {
    switch m {
    case let .pairConfirm(y): return ("PairConfirm", ["yes": y])
    case let .alive(c): return ("Alive", ["challenge": c.hex])
    case let .shown(p, id): return ("Shown", ["prompt": String(p), "frame_id": id])
    case let .input(_, _, .keyPress(u, m)): return ("KeyPress", ["usage": u, "modifiers": m.rawValue])
    case let .input(_, _, .pointer(x, y)): return ("Pointer", ["x": x, "y": y])
    case let .input(_, _, .click(x, y, b)): return ("Click", ["x": x, "y": y, "button": b.rawValue])
    case let .input(_, _, .wheel(x, y, dy)): return ("Wheel", ["x": x, "y": y, "dy": dy])
    case .input(_, _, .secureAttention): return ("SecureAttention", [:])
    case let .dropSeen(n): return ("DropSeen", ["drop": n])
    case let .needKeyframe(p): return ("NeedKeyframe", ["prompt": String(p)])
    case .showSignIn: return ("ShowSignIn", [:])
    }
}

private func name(_ m: SecureFromBroker) -> (String, [String: Any]) {
    switch m {
    case let .authResult(c): return ("AuthResult", ["code": c])
    case let .pairReveal(n): return ("PairReveal", ["nonce": n.hex])
    case let .challenge(c): return ("Challenge", ["challenge": c.hex])
    case let .screen(s): return ("Screen", ["prompt": String(s.prompt), "screen": s.kind.rawValue, "access": s.access.rawValue, "reason": s.why.rawValue])
    case let .screenVideo(w, h): return ("ScreenVideo", ["width": w, "height": h])
    case let .frame(p, id, k, d): return ("Frame", ["prompt": String(p), "frame_id": id, "keyframe": k, "data": d.hex])
    case let .inputDropped(n, .wait(s)): return ("InputDropped", ["drop": n, "reason": 3, "seconds": s])
    case let .inputDropped(n, why): return ("InputDropped", ["drop": n, "reason": why.reason])
    case let .keyHeld(u): return ("KeyHeld", ["usage": u])
    case let .lockResult(locked): return ("LockResult", ["state": locked ? 0 : 1])
    }
}

/// Fields as text, so that numbers from JSON and from Swift compare.
private func text(_ f: [String: Any]) -> [String: String] {
    f.mapValues { v in (v as? Bool).map { $0 ? "1" : "0" } ?? "\(v)" }
}

private func secureVectorTests(_ path: String) {
    guard let raw = FileManager.default.contents(atPath: path), let d = (try? JSONSerialization.jsonObject(with: raw)) as? [String: Any],
          let sessions = d["sessions"] as? [[String: Any]], let messages = d["messages"] as? [String: [[String: Any]]] else {
        check(false, "secure vectors: cannot read \(path)"); return
    }
    func hex(_ v: Any?) -> Data { Data(hex: v as? String ?? "") ?? Data() }
    func priv(_ v: Any?) -> Key { (try? Key(rawRepresentation: hex(v))) ?? Key() }
    check(GlideHandshake.clientPreamble(.secure) == hex(d["client_preamble"]) && GlideHandshake.hostPreamble(.secure, status: 0) == hex(d["broker_preamble"]),
          "secure vectors: preambles")
    for s in sessions {
        let kind = s["kind"] as? String ?? "?"
        let flights = (s["flights"] as? [[String: Any]] ?? []).map { hex($0["bytes"]) }
        do {
            let v = GlideHandshake.Viewer(.secure, identity: priv(d["viewer_static"]), name: s["viewer_name"] as? String ?? "",
                                          ephemeral: priv(s["viewer_ephemeral"]), nonce: hex(s["viewer_nonce"]))
            let first = v.firstFlight()
            let b = try GlideHandshake.Host(.secure, identity: priv(d["broker_static"]), preamble: first.prefix(24), msg1: Data(first.dropFirst(26)),
                                            ephemeral: priv(s["broker_ephemeral"]), nonce: hex(s["broker_nonce"]))
            let second = try b.writeMsg2(flags: UInt8(s["broker_flags"] as? Int ?? 0))
            _ = try v.readMsg2(Data(second.dropFirst(10)), preambleVersion: 1)
            let third = try v.writeMsg3(flags: UInt8(s["viewer_flags"] as? Int ?? 0))
            try b.readMsg3(Data(third.dropFirst(2)))
            check(Array(flights.prefix(3)) == [first, second, third], "secure vectors, \(kind): the handshake's bytes")
            let e = try v.finish()
            let sas = GlideHandshake.sasText(GlideHandshake.sasCode(handshakeHash: e.handshakeHash, viewerNonce: v.nonce, hostNonce: b.nonce, suite: .secure))
            check(e.handshakeHash == hex(s["handshake_hash"]) && sas == s["sas"] as? String
                  && GlideHandshake.commitment(b.nonce, suite: .secure) == hex(s["commitment"]), "secure vectors, \(kind): hash, code, commitment")
            let up = RecordCipher(key: e.sendKey), down = RecordCipher(key: e.recvKey)
            var ok = true
            for r in s["records"] as? [[String: Any]] ?? [] {
                let plain = hex(r["plaintext"]), record = hex(r["record"])
                if r["from"] as? String == "viewer" {
                    ok = try ok && up.seal(plain) == record && SecureToBroker.decode(plain).encoded == plain
                } else {
                    ok = try ok && down.open(Data(record.dropFirst(4))) == plain && SecureFromBroker.decode(plain).encoded == plain
                }
            }
            check(ok, "secure vectors, \(kind): records")
        } catch { check(false, "secure vectors, \(kind): \(error)") }
    }
    var wrong: [String] = []
    for m in messages["to_broker"] ?? [] {
        let got = try? SecureToBroker.decode(hex(m["bytes"]))
        let n = got.map { name($0) }
        if got?.encoded != hex(m["bytes"]) || n?.0 != m["name"] as? String || text(n?.1 ?? [:]) != text(m["fields"] as? [String: Any] ?? [:]) { wrong.append("\(m)") }
    }
    for m in messages["to_viewer"] ?? [] {
        let got = try? SecureFromBroker.decode(hex(m["bytes"]))
        let n = got.map { name($0) }
        if got?.encoded != hex(m["bytes"]) || n?.0 != m["name"] as? String || text(n?.1 ?? [:]) != text(m["fields"] as? [String: Any] ?? [:]) { wrong.append("\(m)") }
    }
    for m in messages["bad_to_broker"] ?? [] where (try? SecureToBroker.decode(hex(m["bytes"]))) != nil { wrong.append("\(m)") }
    for m in messages["bad_to_viewer"] ?? [] where (try? SecureFromBroker.decode(hex(m["bytes"]))) != nil { wrong.append("\(m)") }
    let n = messages.values.map(\.count).reduce(0, +)
    check(wrong.isEmpty && n > 100, "secure vectors: \(n) messages, good and bad \(wrong.first ?? "")")
    check((0 ... 0xFFFF).filter { SecureWire.keyAllowed(UInt16($0)) } == d["keys"] as? [Int] ?? [], "secure vectors: the allowed keys")
    securePhaseTests(d["phases"] as? [String: [[String: Any]]] ?? [:], messages["to_viewer"] ?? [])
}

// MARK: - A broker to test against

/// The broker's end of one inner connection, as docs/PROTOCOL.md describes it.
private final class TestBroker {
    let identity: Key
    let windowOpen: Bool
    private var hs: GlideHandshake.Host?
    private var input = Data()
    private var seal: RecordCipher?, open: RecordCipher?
    private(set) var code: UInt32 = 0
    private(set) var pairRequest = false
    private(set) var got: [SecureToBroker] = []
    /// Bytes for the viewer.
    var out = Data()

    init(_ identity: Key, windowOpen: Bool = false) { self.identity = identity; self.windowOpen = windowOpen }

    func receive(_ d: Data) {
        input.append(d)
        if hs == nil, input.count >= 26 + 32 {
            hs = try! GlideHandshake.Host(.secure, identity: identity, preamble: Data(input.prefix(24)), msg1: Data(input[26 ..< 58]))
            input = Data(input.dropFirst(58))
            out += try! hs!.writeMsg2(flags: windowOpen ? 1 : 0)
        }
        if let hs, seal == nil, input.count >= 2 {
            let n = Int(input[0]) | Int(input[1]) << 8
            let (_, info) = try! hs.readMsg3(Data(input[2 ..< 2 + n]))
            input = Data(input.dropFirst(2 + n))
            let e = try! hs.finish()
            (seal, open) = (RecordCipher(key: e.sendKey), RecordCipher(key: e.recvKey))
            pairRequest = info.pairRequest
            code = GlideHandshake.sasCode(handshakeHash: e.handshakeHash, viewerNonce: info.nonce, hostNonce: hs.nonce, suite: .secure)
        }
        while seal != nil, input.count >= 4 {
            let n = Int(input[0]) | Int(input[1]) << 8
            got.append(try! SecureToBroker.decode(try! open!.open(Data(input[4 ..< 4 + n]))))
            input = Data(input.dropFirst(4 + n))
        }
    }

    var finished: Bool { seal != nil }
    func say(_ m: SecureFromBroker) { raw(m.encoded) }
    func raw(_ plain: Data) { out += seal!.seal(plain) }
    func reveal() { say(.pairReveal(hs!.nonce)) }
    func take() -> [SecureToBroker] { defer { got = [] }; return got }
    func forget(_ m: SecureToBroker) { got.removeAll { $0 == m } }
}

/// A viewer, the PC's broker and the relay between them, on a clock that the test moves.
private final class Rig {
    let s: SecureScreens
    var now: TimeInterval = 1000
    var date = Date(timeIntervalSince1970: 1_800_000_000)
    var brokerKey = key(100)
    var windowOpen = false
    /// The PC's broker answers.
    var reachable = true
    var broker: TestBroker?
    var conn: UInt32 = 0
    /// Everything but the bytes, since `take`.
    var out: [SecureScreens.Out] = []
    /// When each connection was opened.
    var opened: [TimeInterval] = []
    var limit = SecurePairingLimit()
    var saved: Data?
    var down = false
    /// The broker says nothing any more.
    var hangs = false
    private static let life = Data(repeating: 1, count: 16)
    private var lifeAt: TimeInterval = 0

    init(stored: Bool = true, limit: SecurePairingLimit = .init(), canSave: Bool = true) {
        var save: ((Data) -> Bool)?
        s = SecureScreens(identity: key(1), name: "Studio Mac", storedKey: stored ? key(100).publicKey.rawRepresentation : nil, limit: limit, now: 1000) { save!($0) }
        save = { [unowned self] k in if canSave { self.saved = k }; return canSave }
        pump()
    }

    func pump() {
        while true {
            let o = s.take()
            for x in o {
                switch x {
                case let .open(c):
                    conn = c
                    opened.append(now)
                    broker = reachable ? TestBroker(brokerKey, windowOpen: windowOpen) : nil
                case let .data(c, d): if c == conn { broker?.receive(d) }
                case let .close(c, _):
                    if c == conn { broker = nil }
                    out.append(x)
                case let .limit(l): limit = l
                case .changed: break
                default: out.append(x)
                }
            }
            if let b = broker, !b.out.isEmpty {
                let d = b.out
                b.out = Data()
                s.data(conn, d, now: now)
            } else if o.isEmpty { return }
        }
    }

    func take() -> [SecureScreens.Out] { defer { out = [] }; return out }

    func pass(_ t: TimeInterval) {
        let end = now + t
        while now < end - 1e-9 {
            now = min(now + 0.1, end)
            date += 0.1
            if s.screen.map({ $0.prompt != 0 }) ?? false, now - lifeAt >= 1 - 1e-9 { alive() }
            s.tick(now, down: down)
            pump()
        }
    }

    /// The broker's challenge, every second at a secure screen. The answer isn't kept for `take`.
    private func alive() {
        guard !hangs, broker?.finished == true else { return }
        lifeAt = now
        say(.challenge(Self.life))
        broker?.forget(.alive(Self.life))
    }

    func say(_ m: SecureFromBroker...) {
        for x in m { broker?.say(x) }
        pump()
    }

    func caps(_ version: UInt8 = 1, _ flags: UInt8 = 0) { s.caps(version: version, flags: flags, now: now); pump() }

    /// Connected, and the broker says that the desktop is up.
    static func atDesktop() -> Rig {
        let r = Rig()
        r.caps()
        r.say(.screen(.desktop), .challenge(Data(repeating: 1, count: 16)))
        r.pass(1.1)
        _ = r.broker?.take()
        _ = r.take()
        return r
    }

    /// At a prompt whose picture has been on screen for longer than the pause.
    static func atPrompt(_ p: UInt64 = 5) -> Rig {
        let r = atDesktop()
        r.prompt(p)
        r.pass(1.1)
        _ = r.broker?.take()
        _ = r.take()
        return r
    }

    func prompt(_ p: UInt64, _ kind: SecureScreen.Kind = .prompt) {
        say(.screen(SecureScreen(prompt: p, kind: kind, access: .control)), .screenVideo(width: 1280, height: 720),
            .frame(prompt: p, id: 1, keyframe: true, data: Data([0, 0, 0, 1, 0x67])))
        s.shown(prompt: p, id: 1, now: now)
        pump()
        alive()
    }

    /// Presses and releases a key. Whether each went to the normal session.
    @discardableResult func type(_ usage: UInt16, caps: Bool = false) -> [Bool] {
        let r = [s.key(usage, down: true, capsLetter: caps, now: now), s.key(usage, down: false, now: now)]
        pump()
        return r
    }

    /// The input that reached the broker.
    func arrived() -> [SecureInput] {
        (broker?.take() ?? []).compactMap { if case let .input(_, _, i) = $0 { return i } else { return nil } }
    }
}

// MARK: - The gate for keys and clicks

private func at(_ x: Double, _ y: Double) -> SecureInputGate.Point { .init(x: x, y: y, viewX: x * 1000, viewY: y * 1000) }

private func secureInputGateTests() {
    var g = SecureInputGate()
    check(g.key(4, down: true, now: 0) == .drop && g.key(4, down: false, now: 0) == .drop && g.moved(to: at(0, 0), now: 0) == .drop, "secure gate: starts blocked")
    g.set(.secure(prompt: 5), now: 10)
    check(g.key(4, down: true, now: 10.9) == .drop && g.heldBack && g.key(4, down: false, now: 11) == .drop, "secure gate: nothing in the first second, and it says so")
    check(g.key(4, down: true, now: 11.9) == .drop && g.key(4, down: false, now: 12) == .drop, "secure gate: a key starts the pause again")
    let a = SecureInputGate.Route.secure(prompt: 5, .keyPress(usage: 4, modifiers: []))
    check(g.key(4, down: true, now: 13.01) == a && !g.heldBack && g.key(4, down: true, now: 13.4) == a && g.key(4, down: false, now: 13.5) == .drop,
          "secure gate: whole key presses, auto-repeat as another press, releases not at all")

    // Someone types fast: every key is up between two letters, but never for a second.
    g.set(.secure(prompt: 6), now: 20)
    var through = 0, t = 20.0
    while t < 26 { t += 0.15; if g.key(5, down: true, now: t) != .drop { through += 1 }; t += 0.08; _ = g.key(5, down: false, now: t) }
    check(through == 0, "secure gate: typing on doesn't get through, however long")

    // A key held from before, and one held in another window.
    g.set(.normal, now: 30); g.set(.secure(prompt: 7), now: 30)
    _ = g.key(0xE2, down: true, now: 30.1)
    check(!g.isOpen(40), "secure gate: a held Alt keeps it closed")
    _ = g.key(0xE2, down: false, now: 41)
    check(!g.isOpen(41.9) && g.isOpen(42), "secure gate: a second after the release")
    g.restart(50)
    g.tick(50.9, down: true); g.tick(52, down: true)
    check(!g.isOpen(52.1), "secure gate: something is down in another window")
    g.tick(52.2, down: false)
    check(!g.isOpen(53.1) && g.isOpen(53.2), "secure gate: a second after that")

    // Modifiers.
    func press(_ mods: [UInt16], _ usage: UInt16, caps: Bool = false) -> SecureInputGate.Route {
        for m in mods { _ = g.key(m, down: true, now: 60) }
        defer { for m in [usage] + mods { _ = g.key(m, down: false, now: 60) } }
        return g.key(usage, down: true, capsLetter: caps, now: 60)
    }
    func sends(_ u: UInt16, _ m: SecureInput.Modifiers) -> SecureInputGate.Route { .secure(prompt: 7, .keyPress(usage: u, modifiers: m)) }
    check(press([0xE2], 0x1C) == sends(0x1C, .alt) && press([0xE4, 0xE1], 4) == sends(4, [.ctrl, .shift]) && press([0xE6], 0x14) == sends(0x14, .altGr),
          "secure gate: modifiers go with the key")
    check(press([], 4, caps: true) == sends(4, .shift) && press([0xE5], 4, caps: true) == sends(4, []), "secure gate: Caps Lock is this computer's")
    check(press([0xE3], 0x0F) == .drop && press([], 0x46) == .drop && press([], 0x39) == .drop && g.key(0xE1, down: true, now: 60) == .drop
          && g.key(0xE1, down: false, now: 60) == .drop, "secure gate: no Windows keys, no lock keys, no modifier alone")

    // Clicks.
    func click(_ from: SecureInputGate.Point, _ to: SecureInputGate.Point, _ b: UInt8 = 0) -> SecureInputGate.Route {
        check(g.button(b, down: true, at: from, now: 61) == .drop, "secure gate: nothing when the button goes down")
        _ = g.moved(to: to, now: 61)
        return g.button(b, down: false, at: to, now: 61)
    }
    check(click(at(0.5, 0.25), at(0.505, 0.25)) == .secure(prompt: 7, .click(x: 32768, y: 16384, button: .left)), "secure gate: a click, where the button went down")
    check(click(at(0.5, 0.5), at(0.52, 0.5)) == .drop && click(at(0.5, 0.5), at(0.5, 0.5), 2) == .drop, "secure gate: moving away cancels; no middle button")
    _ = g.button(0, down: true, at: at(0.5, 0.5), now: 62)
    g.set(.secure(prompt: 8), now: 62)
    check(g.button(0, down: false, at: at(0.5, 0.5), now: 63) == .drop, "secure gate: a click never ends on another prompt")
    // The state of the button can be ahead of its event.
    g.tick(70, down: false)
    _ = g.button(0, down: true, at: at(0.5, 0.5), now: 70.2)
    g.tick(70.2, down: true); g.tick(70.3, down: false)
    check(g.button(0, down: false, at: at(0.5, 0.5), now: 70.31) != .drop, "secure gate: a late release still makes a click")
    check(g.moved(to: at(2, .nan), now: 71) == .secure(prompt: 8, .pointer(x: 65535, y: 0))
          && g.wheel(-1.5, at: at(0, 0), now: 71) == .secure(prompt: 8, .wheel(x: 0, y: 0, dy: -180)) && g.wheel(0, at: at(0, 0), now: 71) == .drop,
          "secure gate: pointer and wheel")

    // The normal session: the pointer at once, keys after the pause.
    _ = g.button(0, down: true, at: at(0, 0), now: 80)
    g.set(.normal, now: 80)
    check(g.moved(to: at(0, 0), now: 80) == .drop && g.button(0, down: false, at: at(0, 0), now: 80.1) == .drop, "secure gate: a button from before doesn't count")
    check(g.moved(to: at(0, 0), now: 80.1) == .normal && g.button(0, down: true, at: at(0, 0), now: 80.2) == .normal
          && g.button(0, down: false, at: at(0, 0), now: 80.3) == .normal, "secure gate: the next one does")
    check(g.key(4, down: true, now: 80.4) == .drop && g.key(4, down: false, now: 80.5) == .drop && g.key(4, down: true, now: 81.5) == .normal
          && g.key(4, down: false, now: 81.6) == .normal, "secure gate: keys wait on the desktop too")

    // They come back from another program: the screen can have changed meanwhile.
    g.set(.secure(prompt: 9), now: 90)
    check(g.key(4, down: true, now: 91.1) == .secure(prompt: 9, .keyPress(usage: 4, modifiers: [])) && g.key(4, down: false, now: 91.2) == .drop, "secure gate: open")
    g.keyboard(here: false, now: 92); g.set(.secure(prompt: 10), now: 93)
    check(!g.isOpen(99), "secure gate: the pause doesn't pass while the keyboard is elsewhere")
    g.keyboard(here: true, now: 100)
    check(g.key(4, down: true, now: 100.5) == .drop && g.key(4, down: false, now: 100.6) == .drop && g.heldBack && !g.isOpen(101.5) && g.isOpen(101.6), "secure gate: only from then on")
    g.keyboard(here: false, now: 103); g.keyboard(here: true, now: 104)
    check(!g.isOpen(104.9) && g.isOpen(105), "secure gate: the same screen, and a second all the same")
    g.keyboard(here: true, now: 106)
    check(!g.isOpen(106.9) && g.isOpen(107), "secure gate: another window of the session too")
    g.keyboard(here: false, now: 108); g.set(.normal, now: 109)
    check(!g.isOpen(115), "secure gate: the desktop came back meanwhile: they may type on")
    g.keyboard(here: true, now: 116)
    check(g.key(4, down: true, now: 116.5) == .drop && g.key(4, down: false, now: 116.6) == .drop && g.isOpen(117.6), "secure gate: a second there as well")
    g.keyboard(here: false, now: 118); g.keyboard(here: true, now: 119)
    check(g.key(4, down: true, now: 119) == .normal && g.key(4, down: false, now: 119.1) == .normal, "secure gate: but not each time on the desktop")
}

// MARK: - Events that this app gets to late

private func secureLateTests() {
    // Typed during the pause, while this app was busy for two seconds.
    var g = SecureInputGate()
    g.set(.secure(prompt: 5), now: 10)
    g.tick(12, down: false)
    check(g.isOpen(12), "secure late: the pause is over")
    check(g.key(4, down: true, now: 10.5) == .drop && g.heldBack && g.key(4, down: false, now: 10.6) == .drop, "secure late: a key from the pause doesn't count afterwards")
    check(g.key(4, down: true, now: 11.4) == .drop && g.key(4, down: false, now: 11.5) == .drop, "secure late: and starts it again")
    check(g.key(4, down: true, now: 12.6) == .secure(prompt: 5, .keyPress(usage: 4, modifiers: [])), "secure late: a second after the last one")
    _ = g.key(4, down: false, now: 12.7)
    check(g.key(5, down: true, now: 12.65) != .drop, "secure late: events in another order than their times")

    // Enter for the desktop, which arrives when a prompt is up and open already.
    let r = Rig.atDesktop()
    let before = r.now
    r.prompt(5); r.pass(1.5)
    _ = r.broker!.take()
    check(!r.s.key(0x28, down: true, happened: before, now: r.now) && !r.s.key(0x28, down: false, happened: before + 0.05, now: r.now), "secure late: not for the normal session")
    r.pump()
    check(r.arrived().isEmpty, "secure late: Enter for something else never answers a prompt")
    // A time from the future is now.
    r.pass(1.1)
    _ = r.s.key(0x1C, down: true, happened: r.now + 100, now: r.now); r.pump()
    check(r.arrived() == [.keyPress(usage: 0x1C, modifiers: [])], "secure late: a time that hasn't come yet")
    _ = r.s.key(0x1C, down: false, now: r.now)
    r.pass(1.1); r.type(0x1D)
    check(r.arrived() == [.keyPress(usage: 0x1D, modifiers: [])], "secure late: and it changes nothing for later ones")
}

// MARK: - What the window shows

private func secureShownTests() {
    let claimed = HostScreenState(screen: .lock, access: [.shown, .input])
    // The ordinary Glide's word about the screen.
    var r = Rig.atDesktop()
    check(r.s.sees(claimed, r.now) == .desktop, "secure shown: with a stored key the ordinary Glide's word doesn't count")
    r.reachable = false
    r.s.closed(r.conn, now: r.now); r.pass(6)
    check(r.s.sees(claimed, r.now) == .desktop, "secure shown: nor while the connection is missing")
    r.s.continueWithout(now: r.now); r.pump()
    check(r.s.sees(claimed, r.now) == HostScreenState(screen: .lock, access: []) && r.s.sees(.desktop, r.now) == .desktop, "secure shown: after Continue it can only take away")
    r.s.forget(now: r.now); r.pump()
    check(r.s.sees(claimed, r.now) == claimed, "secure shown: without a set-up it's as before")

    // A screen without its picture.
    r = .atDesktop()
    let lock = SecureScreen(prompt: 5, kind: .lock, access: .control)
    r.say(.screen(lock))
    check(r.s.shows(r.now) == .screen(lock) && SecureScreensText.card(r.s.shows(r.now), pc: "desk") == nil, "secure shown: the first moment")
    r.pass(2.1)
    check(r.s.shows(r.now) == .waiting(lock) && SecureScreensText.card(r.s.shows(r.now), pc: "desk")?.detail.contains("someone may be typing") == true, "secure shown: then why there is no picture")
    r.prompt(5, .lock)
    check(r.s.shows(r.now) == .screen(lock), "secure shown: until it comes")

    // The card in the window.
    typealias T = SecureScreensText
    var o = ViewerSessionOverlay()
    let missing = T.card(.missing(.reconnecting, button: true), pc: "desk")
    o.secureScreen(missing)
    check(o.card == .hidden, "secure shown: no card without a stream")
    o.streamStarted()
    o.secureScreen(missing)
    check(o.card.actions == [.continueWithout] && o.card.detail.contains(T.warning) && o.dimsStoppedPicture, "secure shown: the card with its button and warning")
    check(SessionCardAction.continueWithout.keyEquivalent.isEmpty && !SessionCardAction.continueWithout.isPrimary, "secure shown: no key presses that button")
    o.secureScreen(T.card(.missing(.reconnecting, button: false), pc: "desk"))
    check(o.card.isVisible && o.card.actions.isEmpty, "secure shown: the card without it")
    o.secureScreen(nil)
    check(o.card == .hidden, "secure shown: gone")
    o.hostScreenChanged(HostScreenState(screen: .lock, access: []))
    let ordinary = o.card
    o.secureScreen(nil)
    check(o.card == ordinary && o.card.isVisible, "secure shown: the ordinary message stays")

    // The menu.
    var m = SessionMenuState(computer: "desk", streaming: true)
    func inMenu() -> Bool { SessionMenu.build(m).contains { if case let .command(c, _, _, _) = $0 { return c == .secureScreens } else { return false } } }
    check(!inMenu(), "secure shown: nothing in the menu without setup support in this session")
    m.secureScreens = false
    check(inMenu(), "secure shown: the Windows setup guide before pairing")
    m.hostType = .mac
    check(!inMenu(), "secure shown: no Windows guide for a Mac")
    m.hostType = .windows
    m.control = false
    check(!inMenu(), "secure shown: not for somebody who only watches")

    // What stays here while the session is blocked.
    // Chosen in Glide's menu, not typed.
    check(!ClientMessage.powerCommand(action: 1).isInput && !ClientMessage.privacySwitch(on: 1).isInput, "secure screens: power and the privacy screen aren't input")
    check(!ClientMessage.sound(.codec(2)).isInput, "secure screens: neither is the sound; the microphone stops by itself (ViewerMicrophone)")
    check(!ClientMessage.releaseAll.isInput && ClientMessage.key(usage: 4, down: true).isInput && ClientMessage.mouseMove(x: 0, y: 0).isInput, "secure shown: ReleaseAll isn't input")
    check(SecureScreensText.windowTitle("🔒 PC 🔐🔓", protected: false) == " PC " && SecureScreensText.windowTitle("🔒 PC", protected: true) == "🔒  PC" && SecureScreensText.windowTitle("Büro 🖥", protected: false) == "Büro 🖥", "secure shown: only Glide puts a lock into a title")
    let other = { (m: ClientMessage) in ClientMessage.stream(.data(stream: 1, inner: m.encoded)) }
    check(other(.mouseMove(x: 0, y: 0)).isInput && !other(.requestKeyframe).isInput && !ClientMessage.stream(.focus(stream: 1)).isInput, "secure shown: input for another display is input")
    keyboardTurnTests()
    protectedClipboardTests()
    secureUnseenTests()
}

/// What is copied while a protected screen is up in one session goes to no computer, however short it was up.
private func protectedClipboardTests() {
    let screens = ProtectedScreens()
    var any = false, copies = 0
    /// Another session's sync, which looks by itself only now and then.
    var gate = ClipboardLockGate(), seen = 0, sent: [Int] = []
    func look() {
        let changed = copies != seen
        seen = copies
        if gate.poll(locked: screens.isAny, changed: changed) == .look, changed { sent.append(copies) }
    }
    func follow(_ now: Bool) { any = now; screens.follow({ any }, look: look) }
    look()
    copies = 1
    look()
    check(sent == [1], "protected clipboard: a copy goes out while no protected screen is up")

    // Up and gone between two looks.
    follow(true)
    check(screens.isAny, "protected clipboard: up")
    copies = 2
    follow(false)
    check(!screens.isAny, "protected clipboard: gone")
    look(); look()
    check(sent == [1], "protected clipboard: copied in between, it stays here")
    copies = 3
    look()
    check(sent == [1, 3], "protected clipboard: what is copied after that goes")

    // Copied right before it came, and not looked at yet: it could be the password for it.
    copies = 4
    follow(true)
    follow(false)
    look()
    check(sent == [1, 3], "protected clipboard: copied just before, it stays here too")

    // Nothing to look at while nothing changes.
    var looks = 0
    for now in [false, false, true, true, false, false] {
        any = now
        screens.follow({ any }) { looks += 1 }
    }
    check(looks == 2, "protected clipboard: once when it comes, once when it goes")

    // To look can end the session that shows it, or bring the next one.
    any = true
    screens.follow({ any }) { any = false; screens.follow({ any }) { looks += 100 } }
    check(!screens.isAny && looks == 2, "protected clipboard: it was over while they looked")
    any = true
    screens.follow({ any }) {}
    any = false
    screens.follow({ any }) { any = true }
    check(screens.isAny, "protected clipboard: the next one came while they looked")
    any = false
    screens.follow({ any }) {}
    check(!screens.isAny, "protected clipboard: at rest")
}

/// Nothing that another computer causes takes the keyboard from somebody who types on a protected screen.
private func keyboardTurnTests() {
    let quiet = SecureInputGate.quiet
    let t = KeyboardTurns<Int>()
    var now: TimeInterval = 100
    var up: [String] = []
    func ask(_ s: Int, _ what: String, _ text: String? = nil) { t.ask(s, what) { up.append(text ?? "\(s) \(what)") } }
    func take() -> [String] { defer { up = [] }; return up }
    func set(_ s: Int, _ shown: Bool, holds: Bool = true, keys: Bool?) { t.set(s, shown: shown, holds: holds, keys: keys, now: now) }
    func pass(_ time: TimeInterval, typed: Bool = false) { for _ in 0 ..< Int((time * 10).rounded()) { now += 0.1; t.look(now, typed: typed) } }

    ask(1, "question")
    check(take() == ["1 question"], "keyboard: at once without a protected screen")
    check(!t.isAnyProtected, "keyboard: no session shows a protected screen")
    set(1, true, keys: true)
    check(t.isAnyProtected, "keyboard: one session does")
    ask(1, "question"); ask(1, "alert"); ask(2, "pairing")
    pass(5)
    check(take() == [] && !t.isFree(for: 1) && !t.isFree(for: 2) && !t.isPausing, "keyboard: nothing comes up, in no session")
    ask(1, "question", "newer")
    set(1, true, keys: true)
    check(take() == [], "keyboard: still nothing")
    set(1, true, keys: false)
    check(take() == [], "keyboard: another window has it now, and macOS can have chosen that")
    pass(quiet + 0.1)
    check(take() == ["2 pairing"] && !t.isFree(for: 1), "keyboard: after a second that one may ask, the protected one not")
    set(2, true, keys: true)
    set(1, false, keys: false)
    pass(5)
    check(take() == [] && !t.isFree(for: 1), "keyboard: gone here, but somebody types on the other one")
    set(2, false, keys: true)
    check(take() == [] && t.isPausing, "keyboard: gone there too, and they may not have noticed")
    pass(quiet + 0.1)
    check(take() == ["1 alert", "newer"] && !t.isPausing, "keyboard: then in turn, each once, and the latest of a kind")

    // They type on. That has no limit, but a click in Glide ends it.
    let gone: [(String, () -> Void)] = [
        ("the screen goes", { set(1, false, keys: true) }),
        ("the connection goes, and the next one shows none", { set(1, false, keys: true); set(1, false, keys: nil) }),
        ("the session is over", { t.forget(1, now: now) }),
        ("*Continue without it* is offered", { set(1, true, holds: false, keys: true) }),
    ]
    for (what, end) in gone {
        for click in [false, true] {
            set(1, true, keys: true)
            ask(2, "question")
            let before = now
            now += 0.2
            end()
            pass(30, typed: true)
            check(take() == [] && !t.isFree(for: 2) && !t.isFree(for: 1), "keyboard: \(what), and they type on")
            if click {
                t.clicked(at: before)
                check(take() == [], "keyboard: \(what): a click from before that was meant for something else")
                t.clicked(at: now)
            } else {
                pass(quiet - 0.2)
                check(take() == [], "keyboard: \(what): not yet")
                pass(0.4)
            }
            check(take() == ["2 question"] && t.isFree(for: 2) && t.isFree(for: 1) == !what.hasPrefix("*"), "keyboard: \(what), and then they have stopped")
        }
    }
    set(1, false, keys: false)
    t.clicked(at: now + 1)
    check(!t.isPausing, "keyboard: at rest")

    // What this computer was too busy to see while it looked nowhere: a key since then counts.
    set(1, true, keys: true)
    set(1, false, keys: true)
    ask(1, "question")
    now += 5
    t.look(now, typed: true)
    check(take() == [], "keyboard: pressed while Glide was busy")
    pass(quiet + 0.1)
    check(take() == ["1 question"], "keyboard: and then nothing any more")

    // Glide isn't in front: it is still the turn of whoever had the keyboard last.
    set(1, true, keys: true)
    set(1, true, keys: nil)
    set(2, false, keys: nil)
    ask(2, "question")
    pass(5)
    check(take() == [] && !t.isPausing, "keyboard: they are in another program and come back to the protected screen")
    set(1, false, keys: nil)
    pass(quiet + 0.1)
    check(take() == ["2 question"], "keyboard: it has gone meanwhile")
    set(1, true, keys: nil)
    check(!t.isFree(for: 2), "keyboard: it comes while they are away, in the session where they were")
    set(1, true, keys: false); set(2, false, keys: true)
    pass(quiet + 0.1)
    check(t.isFree(for: 2) && !t.isFree(for: 1), "keyboard: they come back to another one")
    set(1, false, keys: false)

    // A protected screen where nobody was holds nobody up, and coming back to one ends the pause.
    check(!t.isPausing && t.isFree(for: 1), "keyboard: nobody was there")
    set(1, true, keys: true); set(1, false, keys: true); set(1, true, keys: true)
    check(!t.isPausing && !t.isFree(for: 2), "keyboard: it is back")

    // What comes up can bring a protected screen with it, or ask for more.
    t.ask(2, "first") { up.append("first"); set(3, true, keys: true); t.ask(2, "more") { up.append("more") } }
    ask(2, "second")
    set(1, false, keys: false)
    t.clicked(at: now + 1)
    check(take() == ["first"], "keyboard: the rest waits again")
    set(3, false, keys: false)
    pass(quiet + 0.1)
    check(take() == ["2 second", "more"], "keyboard: and comes after that")
    set(1, true, keys: true)
    ask(1, "question"); ask(2, "question")
    t.forget(1, now: now)
    pass(quiet + 0.1)
    check(take() == ["2 question"] && t.isFree(for: 1), "keyboard: a session that is over asks nothing and holds nothing up")

    for a in SessionCardAction.allCases { check(a.key(late: true) == "" && a.key(late: false) == a.keyEquivalent, "keyboard: no key presses “\(a.title)” while they may be typing") }
    let line = SecureScreensText.notLocked(pc: "a" + String(repeating: "b", count: 200))
    check(line.hasPrefix("“abb") && line.contains("…” is NOT locked."), "keyboard: the line with a long name still says it")

    // "It is NOT locked" after it had to wait.
    func open() -> HostPower {
        var p = HostPower()
        p.connected()
        p.offered(PowerCaps(actions: 0xFF), near: true)
        _ = p.privacy(on: false, reason: PrivacyReason.notLocked, on: .windows)
        return p
    }
    var p = open()
    check(p.saysNotLocked && !HostPower().saysNotLocked, "keyboard: “not locked” is still to be asked")
    check(p.notLockedNow(on: "PC")?.question?.title == "“PC” is NOT locked" && !p.saysNotLocked && p.notLockedNow(on: "PC") == nil, "keyboard: “not locked” is asked once")
    p.notLockedLater()
    check(p.notLockedNow(on: "PC") != nil, "keyboard: and again after it was taken away")
    let ends: [(String, (inout HostPower) -> Void)] = [
        ("the lock screen came", { $0.isLocked() }),
        ("it was locked from here", { _ = $0.answered(action: PowerAction.lock.rawValue, status: PowerStatus.ok, on: .windows, now: 1) }),
        ("its screens are black again", { _ = $0.privacy(on: true, reason: 0, on: .windows) }),
        ("it says something newer", { _ = $0.privacy(on: false, reason: PrivacyReason.locked, on: .windows) }),
        ("another connection", { $0.connected(); $0.offered(PowerCaps(actions: 0xFF), near: true) }),
    ]
    for (why, end) in ends {
        var p = open()
        end(&p)
        check(p.notLockedNow(on: "PC") == nil, "keyboard: “not locked” is dropped: \(why)")
    }
    var failed = open()
    _ = failed.answered(action: PowerAction.lock.rawValue, status: PowerStatus.notPossible, on: .windows, now: 1)
    check(failed.notLockedNow(on: "PC") != nil, "keyboard: not when locking it didn't work")
}

// MARK: - The session

private func secureSessionTests() {
    // Before the broker has said anything.
    var r = Rig()
    check(r.take() == [.blocked] && !r.s.isNormalOpen && r.s.shows(r.now) == .shortGap, "secure: with a stored key the session starts blocked")
    check(r.type(4) == [false, false], "secure: and no key goes out")
    r.pass(2)
    check(r.s.shows(r.now) == .missing(.notOffered, button: false), "secure: the PC doesn't offer it")
    r.s.continueWithout(now: r.now)
    check(!r.s.isNormalOpen, "secure: no way around it in the first 5 seconds")
    r.pass(3)
    check(r.s.shows(r.now) == .missing(.notOffered, button: true) && r.opened.isEmpty, "secure: after 5 seconds with the button")
    r.caps(2)
    check(r.s.shows(r.now) == .missing(.versions, button: true) && r.opened.isEmpty, "secure: another version")
    r.caps()
    check(r.opened.count == 1 && r.broker?.finished == true && r.broker?.pairRequest == false && !r.s.isNormalOpen, "secure: connects, still blocked")
    r.say(.challenge(Data(count: 16)))
    check(r.broker == nil && !r.s.isNormalOpen, "secure: a message before Screen ends it")

    // The desktop.
    r = Rig()
    r.caps()
    r.say(.screen(.desktop))
    check(r.take() == [.blocked, .unblocked] && r.s.isNormalOpen && r.s.shows(r.now) == .desktop, "secure: only the broker's Screen 0 opens the session")
    check(r.type(4) == [false, false] && r.s.moved(to: at(0, 0), now: r.now), "secure: the pointer at once, keys after the pause")
    r.pass(1.1)
    check(r.type(4) == [true, true], "secure: then keys")

    // The relay ends the connection in the middle of typing.
    _ = r.take()
    r.s.closed(r.conn, now: r.now)
    check(r.type(5) == [false, false] && !r.s.isNormalOpen, "secure: the connection ends: blocked at once")
    r.pump()
    check(r.take() == [.blocked], "secure: and says so once")
    r.pass(0.1)
    check(r.opened.count == 2, "secure: connects again at once")
    r.pass(3)
    check(!r.s.isNormalOpen, "secure: a new connection opens nothing by itself")

    // A prompt.
    r = .atDesktop()
    r.say(.screen(SecureScreen(prompt: 5, kind: .prompt, access: .control)))
    check(r.take() == [.blocked] && r.type(0x28) == [false, false] && r.broker!.take().isEmpty, "secure: a prompt blocks the normal session, and nothing is sent yet")
    r.say(.frame(prompt: 5, id: 1, keyframe: true, data: Data([1])))
    check(r.take().isEmpty, "secure: no picture without its size")
    r.say(.screenVideo(width: 1280, height: 720), .frame(prompt: 5, id: 2, keyframe: false, data: Data([1])))
    check(r.take() == [.video(width: 1280, height: 720)] && r.broker!.take() == [.needKeyframe(prompt: 5)], "secure: starts with a whole picture")
    r.say(.frame(prompt: 4, id: 3, keyframe: true, data: Data([1])))
    check(r.take().isEmpty, "secure: no picture of another prompt")
    r.s.shown(prompt: 5, id: 3, now: r.now)
    r.say(.frame(prompt: 5, id: 4, keyframe: true, data: Data([1])))
    check(r.broker!.take().isEmpty, "secure: nothing counts as shown before that")
    r.s.shown(prompt: 5, id: 4, now: r.now); r.s.shown(prompt: 5, id: 4, now: r.now); r.pump()
    check(r.broker!.take() == [.shown(prompt: 5, id: 4)], "secure: shown, once")
    r.pass(0.9)
    r.type(0x1C)
    check(r.arrived().isEmpty && r.s.gate.heldBack, "secure: a second without keys first")
    r.pass(1.1)
    r.type(0x1C)
    check(r.arrived() == [.keyPress(usage: 0x1C, modifiers: [])], "secure: then the answer")

    // The next prompt right behind it.
    r = .atPrompt(5)
    _ = r.s.key(0x28, down: true, now: r.now)
    r.prompt(6)
    check(r.take().prefix(1) == [.clearPicture], "secure: the old picture goes away at once")
    r.pump()
    _ = r.broker!.take()
    for _ in 0 ..< 30 { r.now += 0.1; _ = r.s.key(0x28, down: true, now: r.now) }  // Enter is held down.
    r.pump()
    check(r.arrived().isEmpty, "secure: a held Enter never reaches the next prompt")
    _ = r.s.key(0x28, down: false, now: r.now)
    r.pass(1.1)
    r.type(0x29)
    check(r.arrived() == [.keyPress(usage: 0x29, modifiers: [])], "secure: a new key does")

    // Closing it.
    r.say(.screen(.desktop), .keyHeld(0x2C))
    check(r.take() == [.clearPicture, .unblocked, .release(0x2C)] && r.type(4) == [false, false], "secure: the desktop is back, keys wait again")

    // Dropped input.
    r = .atPrompt(5)
    r.type(4)
    r.say(.inputDropped(drop: 1, why: .tooOld))
    check(r.s.inputLost && !r.s.isTooSlow, "secure: says that input was lost")
    check(SecureScreensText.notice(r.s, pc: "PC") == "Something you sent didn't arrive. If you were typing, clear the field and try again.", "secure: also right for a prompt without a field")
    _ = r.broker!.take()
    r.type(5)
    r.pass(0.9)
    check(r.broker!.take().isEmpty, "secure: nothing behind a lost letter, and no DropSeen yet")
    r.now += 0.2
    r.type(6)  // Before the next tick.
    check(r.broker!.take() == [.dropSeen(1), .input(challenge: Data(repeating: 1, count: 16), prompt: 5, .keyPress(usage: 6, modifiers: []))],
          "secure: DropSeen after the pause, then input again")
    r.say(.inputDropped(drop: 2, why: .tooOld))
    check(r.s.isTooSlow, "secure: two in a row: too slow")

    // Too many tries: nothing goes out until the PC takes it again, and the Mac counts down.
    r = .atPrompt(5)
    r.type(4)
    r.say(.inputDropped(drop: 1, why: .wait(120)))
    _ = r.broker!.take()
    check(SecureScreensText.notice(r.s, pc: "PC") == "Too many tries. You can use this screen again in 2 minutes, and at PC right away.", "secure: says how long to wait")
    r.pass(60)
    check(r.s.waitLeft == 60 && SecureScreensText.notice(r.s, pc: "PC")!.contains("in 60 seconds"), "secure: counts down")
    _ = r.broker!.take()
    r.type(5)
    r.pass(1)
    check(r.arrived().isEmpty, "secure: no key goes out while the PC doesn't take any")
    r.pass(60)
    check(r.s.waitLeft == nil && SecureScreensText.notice(r.s, pc: "PC")!.contains("try again"), "secure: then try again")
    r.type(6)
    check(r.arrived() == [.keyPress(usage: 6, modifiers: [])] && SecureScreensText.notice(r.s, pc: "PC") == nil, "secure: and it goes on")

    // A newer PC has a reason that this Mac doesn't know: a general text, and it goes on.
    r = .atPrompt(5)
    r.type(4)
    r.broker!.raw(Data([0x24, 1, 0, 0, 0, 200, 9, 9, 9]))
    r.pump()
    _ = r.broker!.take()
    check(r.s.waitLeft == nil && SecureScreensText.notice(r.s, pc: "PC")!.contains("try again"), "secure: an unknown reason only says that input was lost")
    r.pass(1.1)
    r.type(6)
    check(r.arrived() == [.keyPress(usage: 6, modifiers: [])], "secure: and the connection stays")

    // The PC's part for secure screens goes quiet: the Mac still has the last screen.
    r = .atPrompt(5)
    r.pass(0.5)
    r.hangs = true
    r.pass(1)
    r.type(4)
    check(r.arrived().count == 1 && !r.s.inputLost, "secure: a challenge that is late by a moment is fine")
    r.pass(1.5)
    check(r.s.moved(to: at(0.1, 0.1), now: r.now) == false && r.arrived().isEmpty && !r.s.inputLost, "secure: no pointer to a screen that went quiet, and no words about it")
    _ = r.s.key(0xE1, down: true, now: r.now); _ = r.s.key(0xE1, down: false, now: r.now)
    check(!r.s.inputLost, "secure: Shift alone loses nothing")
    check(r.type(5) == [false, false] && r.arrived().isEmpty && r.s.inputLost, "secure: a key to it isn't sent, and the Mac says so")
    r.hangs = false
    r.pass(0.5)
    r.type(6)
    check(r.arrived().isEmpty, "secure: nothing behind that missing letter")
    r.pass(1.1)
    check(r.broker!.take().isEmpty && r.s.inputLost, "secure: the PC dropped nothing, so no DropSeen")
    r.type(7)
    check(r.arrived() == [.keyPress(usage: 7, modifiers: [])] && !r.s.inputLost, "secure: after the pause it goes on")
    // Half a password before the gap, the rest in it: nothing of the rest goes out later, however long it takes.
    r = .atPrompt(5)
    for u: UInt16 in [4, 5] { r.type(u) }
    check(r.arrived().count == 2, "secure: typed before the gap")
    r.hangs = true
    r.pass(2.2)
    for u: UInt16 in [6, 7, 0x28] { r.type(u); r.pass(0.2) }
    r.hangs = false
    r.pass(20)
    check(r.arrived().isEmpty && r.s.inputLost, "secure: nothing typed in a gap is sent after it, and the Mac still says so")

    r.hangs = true
    r.pass(2.2)
    let spot = at(0.5, 0.5)
    _ = r.s.button(0, down: true, at: spot, now: r.now); _ = r.s.button(0, down: false, at: spot, now: r.now); r.pump()
    check(r.arrived().isEmpty && r.s.inputLost, "secure: a click neither")

    // No access, other screens.
    r = .atDesktop()
    for (k, a, p) in [(SecureScreen.Kind.prompt, SecureScreen.Access.none, UInt64(0)), (.lock, .see, 9), (.other, .none, 0), (.otherSession, .none, 0)] {
        r.say(.screen(SecureScreen(prompt: p, kind: k, access: a)))
        r.s.shown(prompt: p, id: 1, now: r.now)
        r.pass(1.1)
        check(r.type(4) == [false, false] && r.arrived().isEmpty && !r.s.isNormalOpen, "secure: nothing goes out at screen \(k), access \(a)")
    }

    // The clock of the lock screen.
    r = .atDesktop()
    let clock = SecureScreen(prompt: 0, kind: .lock, access: .none, why: .clock)
    _ = r.s.key(7, down: true, now: r.now); r.pump(); r.down = true
    r.say(.screen(clock))
    _ = r.broker!.take()
    for _ in 0 ..< 5 { r.pass(0.5); _ = r.s.key(7, down: true, now: r.now); r.pump() }
    check(!r.broker!.take().contains(.showSignIn), "secure: a key held since before the clock doesn't ask for the sign-in field")
    _ = r.s.key(7, down: false, now: r.now); r.down = false
    _ = r.take(); r.pass(3)
    check(!r.broker!.take().contains(.showSignIn), "secure: nobody asks for the sign-in field by itself")
    _ = r.s.key(0xE1, down: true, now: r.now); _ = r.s.key(0xE1, down: false, now: r.now); r.pump()
    check(!r.broker!.take().contains(.showSignIn), "secure: Shift alone doesn't")
    for u: UInt16 in [4, 5, 6, 0x28] { check(r.type(u) == [false, false], "secure: nothing typed at the clock goes to the normal session") }
    check(r.broker!.take() == [.showSignIn], "secure: a key asks for it, once, and nothing typed there is sent")
    r.pass(2.1)
    _ = r.broker!.take()
    check(!r.s.button(0, down: true, at: .init(x: 0.5, y: 0.5, viewX: 9, viewY: 9), now: r.now), "secure: a click at the clock isn't sent")
    _ = r.s.button(0, down: false, at: .init(x: 0.5, y: 0.5, viewX: 9, viewY: 9), now: r.now); r.pump()
    check(r.broker!.take() == [.showSignIn], "secure: a click asks again")
    r.prompt(6, .lock)
    r.type(4)
    check(r.arrived().isEmpty, "secure: the rest of a password typed at the clock waits for the pause")
    for s in [SecureScreen(prompt: 0, kind: .lock, access: .none, why: .clockNeedsPC), SecureScreen(prompt: 0, kind: .lock, access: .none), .desktop] {
        r.say(.screen(s)); r.pass(2.1); _ = r.broker!.take()
        r.type(4)
        check(!r.broker!.take().contains(.showSignIn), "secure: \(s) isn't a clock to ask at")
    }

    // Ctrl+Alt+Del.
    r = .atPrompt(5)
    r.s.secureAttention(now: r.now); r.pump()
    check(r.arrived().isEmpty, "secure: no Ctrl+Alt+Del at a prompt")
    r.prompt(6, .lock); r.pass(1.1)
    r.s.secureAttention(now: r.now); r.pump()
    check(r.arrived() == [.secureAttention], "secure: Ctrl+Alt+Del on the lock screen")
    r.say(.lockResult(locked: false))
    check(r.s.couldNotLock, "secure: the PC couldn't be locked")

    // Signs of life and silence.
    r = .atDesktop()
    r.say(.challenge(Data(repeating: 7, count: 16)))
    check(r.broker!.take() == [.alive(Data(repeating: 7, count: 16))], "secure: answers a challenge at once")
    r.pass(14.8)
    check(r.opened.count == 1, "secure: 15 seconds of silence")
    r.pass(0.4)
    check(r.opened.count == 2 && !r.s.isNormalOpen, "secure: then it's over")

    // Waiting times: at once, 1, 2, 5, then every 10 seconds.
    r = .atDesktop()
    let lost = r.now
    r.reachable = false
    r.s.closed(r.conn, now: r.now)
    while r.now < lost + 60 { r.pass(0.1); if r.opened.last! > lost { r.s.closed(r.conn, now: r.now); r.pump() } }
    let waits = zip(r.opened.dropFirst(2), r.opened.dropFirst()).map { ($0 - $1).rounded() }
    check(waits.prefix(5) == [1, 2, 5, 10, 10], "secure: waits \(waits)")
    check(r.s.shows(r.now) == .missing(.reconnecting, button: true), "secure: says that the connection is missing")
    r.s.continueWithout(now: r.now); r.pump()
    check(r.s.isNormalOpen && r.s.shows(r.now) == .normal(continued: true) && r.type(4) == [true, true], "secure: continue without it")
    let n = r.opened.count
    r.pass(30)
    check(r.opened.count == n, "secure: no more connections then")

    // A connection that didn't last a minute doesn't start the waiting times over.
    r = .atDesktop()
    for _ in 0 ..< 4 { r.s.closed(r.conn, now: r.now); r.pass(5.2); r.say(.screen(.desktop)) }
    let before = r.now
    r.s.closed(r.conn, now: r.now); r.pass(9)
    check(r.opened.last! < before, "secure: short connections count")
    r.pass(1.2); r.say(.screen(.desktop))
    for _ in 0 ..< 13 { r.pass(5); r.say(.challenge(Data(count: 16))) }
    r.s.closed(r.conn, now: r.now); r.pass(0.1)
    check(r.opened.last! >= r.now - 0.11, "secure: one that lasted a minute does")

    // Answers that end it.
    r = Rig()
    r.brokerKey = key(101)
    r.caps()
    check(r.broker == nil && r.s.shows(r.now) == .missing(.otherKey, button: true), "secure: another key: says so at once")
    r.pass(20)
    check(r.opened.count == 1, "secure: and doesn't try again")
    r = Rig()
    r.caps()
    r.say(.authResult(1))
    r.pass(20)
    check(r.opened.count == 1 && r.s.shows(r.now) == .missing(.unknownHere, button: true) && !r.s.isNormalOpen, "secure: not known there any more")
    r.s.forget(now: r.now); r.pump()
    check(r.s.isNormalOpen && r.s.shows(r.now) == .normal(continued: false) && r.type(4) == [true, true], "secure: Forget ends all of it")

    // What the relay can do with other connections and with junk.
    r = .atDesktop()
    r.s.data(r.conn + 1, Data(count: 9), now: r.now); r.s.closed(r.conn &- 1, now: r.now); r.pump()
    check(r.s.isNormalOpen, "secure: other connections don't count")
    r.s.data(r.conn, Data([0xFF, 0xFF, 0xFF, 0x7F]), now: r.now); r.pump()
    check(!r.s.isNormalOpen && r.take().contains(.close(1, 3)), "secure: a record that is too large ends it before it is read")
    r = .atDesktop()
    r.broker!.say(.screen(.desktop))
    var forged = r.broker!.out
    r.broker!.out = Data()
    forged[7] ^= 1
    r.s.data(r.conn, forged, now: r.now)
    check(!r.s.isNormalOpen, "secure: a changed record ends it")
}

// MARK: - Pairing

/// What the person can't see, and what doesn't arrive.
private func secureUnseenTests() {
    func shown(_ r: Rig) -> [SecureToBroker] { (r.broker?.take() ?? []).filter { if case .shown = $0 { return true } else { return false } } }
    var r = Rig.atDesktop()
    r.s.seen(false, now: r.now)
    r.prompt(5)
    r.pass(5)
    check(shown(r).isEmpty && r.type(4) == [false, false] && r.arrived().isEmpty, "secure unseen: a picture in a window that is covered doesn't count")
    r.s.seen(true, now: r.now); r.pump()
    check(shown(r) == [.shown(prompt: 5, id: 1)], "secure unseen: it does once the window can be seen")
    r.type(4)
    check(r.arrived().isEmpty, "secure unseen: the pause begins then")
    r.pass(1.1); r.type(4)
    check(r.arrived() == [.keyPress(usage: 4, modifiers: [])], "secure unseen: after that keys go there")
    r.s.seen(false, now: r.now); r.type(5); r.pass(3); r.type(5)
    check(r.arrived().isEmpty, "secure unseen: covered again, no key goes there")
    r.s.seen(true, now: r.now); r.pump(); r.type(5)
    check(shown(r).isEmpty && r.arrived().isEmpty, "secure unseen: shown was said once")
    r.pass(1.1); r.type(5)
    check(r.arrived().count == 1, "secure unseen: and a second later it goes on")
    // Another prompt comes while nobody sees the first.
    r = .atDesktop()
    r.s.seen(false, now: r.now)
    r.prompt(5)
    r.say(.screen(SecureScreen(prompt: 6, kind: .prompt, access: .control)))
    r.s.seen(true, now: r.now); r.pump()
    check(shown(r).isEmpty, "secure unseen: an old picture doesn't count for a new prompt")

    // From the desktop to another program: a prompt comes up there, and the next key is for the desktop.
    r = .atDesktop()
    r.s.keyboard(here: false, now: r.now)
    r.prompt(5)
    r.pass(5)
    r.s.keyboard(here: true, now: r.now)
    r.type(0x28)
    check(r.arrived().isEmpty, "secure unseen: the first key after coming back doesn't answer it")
    r.pass(1.1); r.type(4)
    check(r.arrived().count == 1, "secure unseen: after a second they have seen it")

    // The protected connection ends in the middle of a password, and the same screen comes back with an empty field.
    func lost(_ r: Rig) -> Bool { SecureScreensText.notice(r.s, pc: "PC")?.contains("try again") == true }
    func again(_ r: Rig, _ meanwhile: () -> Void = {}) {
        r.s.closed(r.conn, now: r.now)
        r.broker = nil
        r.pump()
        meanwhile()
        for _ in 0 ..< 100 where r.broker?.finished != true { r.pass(0.1) }
    }
    for (what, before, meanwhile, says) in [
        ("in the middle", [4, 5], [], true), ("after Enter", [4, 5, 0x28], [], false), ("before anything", [], [], false),
        ("after Enter, and more while it was gone", [4, 0x28], [6], true), ("only while it was gone", [], [6], true), ("only Shift", [], [0xE1], false),
    ] as [(String, [UInt16], [UInt16], Bool)] {
        r = .atPrompt(5)
        for k in before { r.type(k) }
        check(!lost(r), "secure unseen: \(what): all arrived")
        again(r) { for k in meanwhile { r.type(k) } }
        r.say(.screen(SecureScreen(prompt: 0, kind: .lock, access: .none)))
        r.prompt(5)
        check(lost(r) == says, "secure unseen: \(what): \(says ? "it says that letters are missing" : "nothing is missing")")
        r.pass(1.1); r.type(4)
        check(!lost(r), "secure unseen: \(what): until they type again")
    }
    r = .atPrompt(5)
    r.type(4)
    again(r)
    r.say(.screen(.desktop)); r.pass(2)
    r.prompt(7)
    check(!lost(r), "secure unseen: that screen is over")
}

private func secureSetupTests() {
    typealias Step = SecureScreensText.SetupStep
    let r = Rig(stored: false)
    func guide() -> Step { Step(started: false, pairing: .done, status: r.s.setupStatus) }
    check(guide().status == .waiting && guide().pairing == nil && !guide().canStart, "secure setup: before the services start, ignore an old result")
    r.caps(2, 1)
    check(guide().status == .versions && !guide().canStart, "secure setup: wrong version even with an open hint")
    r.caps(1, 0)
    check(guide().status == .windowClosed && !guide().canStart, "secure setup: waiting for the window")
    r.caps(1, 1)
    check(guide().canStart, "secure setup: ready for an explicit click")
    r.pass(5)
    check(r.opened.isEmpty && r.s.pairing == nil && r.saved == nil && r.limit.failed == 0, "secure setup: no attempt from a hint")
    r.s.pair(now: r.now, date: r.date); r.pump()
    check(r.s.pairing == .failed(.windowClosed) && r.limit.failed == 0 && r.saved == nil, "secure setup: the broker can contradict the open hint")
    r.caps(1, 0)
    check(!guide().canStart, "secure setup: window closed again")
    for p in [SecureScreens.Pairing.connecting, .typing(123), .comparing(123), .saving, .done, .refused(60)] {
        let step = Step(started: true, pairing: p, status: .windowOpen)
        check(step.pairing == p && !step.canStart && step == Step(started: true, pairing: p, status: .versions), "secure setup: a hint never interrupts a step")
    }
    let failed = SecureScreens.Pairing.failed(.notConfirmed)
    let retry = Step(started: true, pairing: failed, status: .windowOpen)
    let closed = Step(started: true, pairing: failed, status: .windowClosed)
    check(retry.pairing == failed && retry.canStart && !closed.canStart, "secure setup: retry only with the window open")
    check(closed.text(pc: "desk", again: false, words: nil).detail.contains("Don't type a password"), "secure setup: keep the warning while waiting to retry")
}

private func securePairingTests() {
    func pairing(_ r: Rig) {
        r.windowOpen = true
        r.caps(1, 1)
        r.s.pair(now: r.now, date: r.date)
        r.pump()
    }
    var r = Rig(stored: false)
    check(r.s.isNormalOpen && r.s.shows(r.now) == .normal(continued: false), "secure pairing: without a stored key nothing changes")
    r.caps()
    r.pass(5)
    check(r.opened.isEmpty, "secure pairing: and nothing connects by itself")
    pairing(r)
    check(r.broker?.pairRequest == true && r.limit.failed == 1 && r.s.pairing == .connecting, "secure pairing: counts from msg3")
    r.broker!.reveal(); r.pump()
    check(r.s.pairing == .typing(r.broker!.code), "secure pairing: shows the code")
    r.s.confirm(true, now: r.now); r.pump()
    check(r.saved == nil, "secure pairing: can't confirm yet")
    r.say(.authResult(0))
    check(r.s.pairing == .comparing(r.broker!.code) && r.saved == nil && r.s.isNormalOpen, "secure pairing: the PC's yes stores nothing")
    r.s.confirm(true, now: r.now); r.pump()
    check(r.saved == key(100).publicKey.rawRepresentation && r.broker!.take() == [.pairConfirm(true)] && r.s.pairing == .saving && !r.s.isNormalOpen,
          "secure pairing: stored after the comparison, not done yet")
    r.say(.screen(.desktop))
    check(r.s.pairing == .done && r.limit == SecurePairingLimit() && r.s.isNormalOpen, "secure pairing: done with the first Screen")

    // Every way to fail counts, and nothing is stored.
    let ways: [(String, SecureLink.End, (Rig) -> Void)] = [
        ("a drop", .dropped, { $0.s.closed($0.conn, now: $0.now); $0.pump() }),
        ("the wrong code", .refused(3), { $0.broker!.reveal(); $0.say(.authResult(3)) }),
        ("busy", .refused(5), { $0.say(.authResult(5)) }),
        ("no reveal", .broken, { $0.say(.authResult(0)) }),
        ("another nonce", .broken, { $0.say(.pairReveal(Data(count: 32))) }),
        ("Screen instead", .broken, { $0.broker!.reveal(); $0.say(.screen(.desktop)) }),
        ("silence", .dropped, { $0.pass(6) }),
        ("nobody types", .dropped, { $0.broker!.reveal(); $0.pump(); $0.pass(71) }),
        ("nobody compares", .notConfirmed, { $0.broker!.reveal(); $0.say(.authResult(0)); $0.pass(121) }),
        ("doesn't match", .notConfirmed, { $0.broker!.reveal(); $0.say(.authResult(0)); $0.s.confirm(false, now: $0.now); $0.pump() }),
        ("stopped", .notConfirmed, { $0.broker!.reveal(); $0.pump(); $0.s.stopPairing(now: $0.now); $0.pump() }),
        ("a message too early", .broken, { $0.broker!.reveal(); $0.say(.authResult(0), .screen(.desktop)) }),
    ]
    for (what, end, f) in ways {
        r = Rig(stored: false)
        pairing(r)
        f(r)
        check(r.s.pairing == .failed(end) && r.saved == nil && r.limit.failed == 1 && r.s.isNormalOpen, "secure pairing fails: \(what)")
        r.pass(20)
        check(r.opened.count == 1, "secure pairing fails: \(what): never again by itself")
    }
    r = Rig(stored: false)
    r.caps()
    r.s.pair(now: r.now, date: r.date); r.pump()
    check(r.s.pairing == .failed(.windowClosed) && r.limit.failed == 0, "secure pairing: a closed window isn't an attempt")
    r = Rig(stored: false, canSave: false)
    pairing(r)
    r.broker!.reveal(); r.say(.authResult(0))
    r.s.confirm(true, now: r.now)
    check(r.s.pairing == .failed(.notSaved) && r.s.storedKey == nil && r.s.isNormalOpen, "secure pairing: a key that can't be saved isn't used")

    // Three attempts, then ten minutes, also in a new session and after Forget.
    r = Rig(stored: false)
    for _ in 0 ..< 3 { pairing(r); r.s.closed(r.conn, now: r.now); r.pump() }
    pairing(r)
    check(r.opened.count == 3 && r.s.pairing == .refused(600), "secure pairing: three attempts")
    r.s.forget(now: r.now)
    let saved = try! JSONDecoder().decode(SecurePairingLimit.self, from: JSONEncoder().encode(r.limit))
    let again = Rig(stored: false, limit: saved)
    again.date = r.date + 599
    pairing(again)
    check(again.opened.isEmpty, "secure pairing: a restart doesn't help")
    again.date = r.date + 601
    pairing(again)
    check(again.opened.count == 1 && again.limit.failed == 1, "secure pairing: ten minutes later the count starts at zero")
    check(saved.blocked(r.date - 9999) == nil, "secure pairing: a clock that was set back doesn't block for ever")

    // The confirmation gets lost: a key here, no entry there.
    r = Rig(stored: false)
    pairing(r)
    r.broker!.reveal(); r.say(.authResult(0))
    r.s.confirm(true, now: r.now); r.pump()
    r.s.closed(r.conn, now: r.now); r.pump()
    check(r.s.pairing == .failed(.dropped) && !r.s.isNormalOpen, "secure pairing: the end got lost")
    r.pass(0.2)
    check(r.opened.count == 2 && r.broker?.pairRequest == false, "secure pairing: connects as usual")
    r.say(.authResult(1))
    check(r.s.shows(r.now) == .missing(.unknownHere, button: true), "secure pairing: the PC doesn't know it")
    pairing(r)
    r.broker!.reveal(); r.say(.authResult(0))
    r.s.confirm(true, now: r.now); r.pump()
    r.say(.screen(.desktop))
    check(r.s.pairing == .done && r.s.isNormalOpen, "secure pairing: a second pairing repairs it")
}

/// Every message in every phase, with the table in docs/secure-vectors.json.
private func securePhaseTests(_ phases: [String: [[String: Any]]], _ messages: [[String: Any]]) {
    var wrong: [String] = [], n = 0
    for (i, phase) in (phases["viewer"] ?? []).enumerated() {
        let accepts = phase["accepts"] as? [String] ?? []
        for m in messages {
            let bytes = Data(hex: m["bytes"] as! String)!
            var name = m["name"] as! String
            if name == "AuthResult" { name += bytes[1] == 0 ? " 0" : " other than 0" }
            let r = Rig(stored: i >= 3)
            r.windowOpen = i < 3
            r.caps(1, 1)
            if i < 3 { r.s.pair(now: r.now, date: r.date); r.pump() }
            if i == 1 || i == 2 { r.broker!.reveal(); r.pump() }
            if i == 2 { r.say(.authResult(0)) }
            if i == 4 { r.say(.screen(.desktop)) }
            guard let b = r.broker else { wrong.append("phase \(i) not reached"); continue }
            // The real nonce, otherwise the commitment doesn't fit.
            if name == "PairReveal" { b.reveal() } else { b.raw(bytes) }
            r.pump()
            // An AuthResult other than 0 is accepted and ends the connection too, but with its number.
            let refused = name == "AuthResult other than 0"
            let ok: Bool
            if refused, accepts.contains(name) {
                ok = r.broker == nil && (i < 3 ? r.s.pairing == .failed(.refused(3)) : r.s.shows(r.now) == .missing(.refused(3), button: true))
            } else if accepts.contains(name) { ok = r.broker != nil } else { ok = r.broker == nil && r.take().contains(.close(r.conn, 3)) }
            if !ok { wrong.append("\(name) in \(phase["phase"] ?? "")") }
            n += 1
        }
    }
    check(wrong.isEmpty && n == 105, "secure vectors: every message in every phase \(wrong)")
}
