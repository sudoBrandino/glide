import CryptoKit
import Foundation
import GlideCore

// The meeting point and the tunnel (docs/AWAY_PROTOCOL.md): every entry of docs/away-vectors.json,
// the tunnel's rules, hostile packets, and the tunnel in a small simulated network. The same tests
// with more networks: windows/src/away.

private typealias Obj = [String: Any]
private func hex(_ v: Any?) -> Data { Data(hex: v as! String)! }
private func num(_ v: Any?) -> UInt64 { (v as! NSNumber).uint64Value }

func awayTests(vectorsDir: URL) throws {
    print("away:")
    let raw = try Data(contentsOf: vectorsDir.appendingPathComponent("away-vectors.json"))
    let v = try JSONSerialization.jsonObject(with: raw) as! Obj
    linkTests(v)
    keyTests(v)
    meetingMessageTests(v)
    packetTests(v)
    handoverTests(v)
    stunTests()
    rangeTests()
    tunnelRuleTests()
    pathRecoveryTests()
    hostileFrameTests()
    try settingsTests()
    doormanTests()
    restTests()
    hostTests()
    networkTests()
}

private func link(_ host: String) -> AwayLink { AwayLink("https://\(host)/#" + String(repeating: "A", count: 26))! }

private func settingsTests() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-away-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let file = dir.appendingPathComponent(AwaySettings.file)
    let a = link("a.example"), b = link("b.example")
    let mac = Data(repeating: 1, count: 32), other = Data(repeating: 2, count: 32)
    var paired = [mac, other]
    let h = AwayHandover(file: file, closed: false, paired: { paired.contains($0) }, log: { _ in })
    let closed = AwayHandover(file: file, closed: true, paired: { paired.contains($0) }, log: { _ in })
    func now() -> AwaySettings { try! AwaySettings.load(file) }
    closed.heard(.at(a.text), viewer: "Mac", key: mac)
    check(h.says == .none && closed.says == .off && !FileManager.default.fileExists(atPath: file.path), "away settings: nothing set, and nothing taken by a host limited to Tailscale")
    h.heard(.at("https://nonsense"), viewer: "Mac", key: mac)
    h.heard(.at("http://127.0.0.1:8080/#" + String(repeating: "A", count: 26)), viewer: "Mac", key: mac)
    h.heard(.off, viewer: "Mac", key: mac)
    check(h.says == .none, "away settings: only a good link is taken, and none without TLS")
    h.heard(.at(a.text), viewer: "Stranger", key: Data(repeating: 3, count: 32))
    check(h.says == .none, "away settings: only from a paired computer")
    check(h.heard(.at(a.text), viewer: "Mac\u{202e}Book", key: mac) && now().link == a && now().from == "MacBook" && now().unseen, "away settings: a server from a paired computer is taken and announced")
    check(h.says == .at(a.text) && now().offers == nil, "away settings: said to this host's viewers, offered to no other host")
    check(!h.heard(.at(b.text), viewer: "Other", key: other) && h.says == .at(a.text), "away settings: the first one stays")
    check(closed.link == nil && closed.says == .off, "away settings: limited to Tailscale since then")
    try AwaySettings.seen(file)
    check(!now().unseen, "away settings: seen")
    try AwaySettings.turnOff(file)
    h.heard(.at(b.text), viewer: "Other", key: other)
    check(h.says == .off && now().link == nil, "away settings: off stays off")
    try AwaySettings.set(file, b)
    h.heard(.at(a.text), viewer: "Mac", key: mac)
    check(h.says == .at(b.text) && now().offers == b && closed.says == .at(b.text), "away settings: a typed one counts, and is never replaced")
    paired = []
    check(!h.check() && h.says == .at(b.text), "away settings: a typed one doesn't depend on who is paired")
    // The giver is removed: not used from that moment on, and said once.
    paired = [mac, other]
    try FileManager.default.removeItem(at: file)
    h.heard(.at(a.text), viewer: "Mac", key: mac)
    check(!h.check() && h.link == a, "away settings: used while its giver is paired")
    paired = [other]
    check(h.link == nil && h.says == .none, "away settings: a removed computer's server isn't used")
    check(h.check() && !h.check() && now().server == nil && now().from == nil && now().fromKey == nil && now().gone == "Mac" && !now().off, "away settings: and is given up")
    h.heard(.at(b.text), viewer: "Other", key: other)
    check(h.link == b && now().gone == nil, "away settings: another one's can take its place")
    paired = []
    check(h.check(), "away settings: until that one is removed, too")
    try AwaySettings.seen(file)
    check(now().gone == nil, "away settings: seen, too")
    try Data("{ \"server\": \"\(a.text)\", \"from\": \"Mac\" }".utf8).write(to: file)
    paired = [mac]
    check(h.link == nil, "away settings: a giver without its key counts as removed")
    // What a running connection from away asks.
    var was = AwaySettings(), new = AwaySettings()
    new.server = a.text
    check(!new.ends(was) && !new.ends(new), "away settings: a first server ends no connection")
    was.server = b.text
    check(new.ends(was) && AwaySettings().ends(was), "away settings: another one does")
    new = was
    new.off = true
    check(new.ends(was), "away settings: turning it off does")
    try AwaySettings.set(file, b)
    check(!String(reflecting: now()).contains("AAAA"), "away settings: the key isn't printed")
    try Data("{ \"server\": \"\(a.text)\", \"later\": [1] }".utf8).write(to: file)
    try AwaySettings.turnOff(file)
    check(try String(contentsOf: file, encoding: .utf8).contains("later"), "away settings: keys of later versions stay")
    for bad in ["{ oops", "{ \"server\": [\"\(a.text)\"] }"] {
        try Data(bad.utf8).write(to: file)
        var said = ""
        AwayHandover(file: file, closed: false, paired: { _ in true }, log: { said += $0 }).heard(.at(a.text), viewer: "Mac", key: mac)
        check(try h.says == .off && String(contentsOf: file, encoding: .utf8) == bad && !said.isEmpty && !said.contains("AAAA"), "away settings: a file that can't be read is neither used nor lost")
    }

    var c = ViewerConfig()
    let t = ViewerTarget.parse("192.168.1.20")!, key = Data(repeating: 7, count: 32)
    c.pin(t, key: key, name: "PC", at: Date())
    check(!c.setAway(t, key: Data(repeating: 8, count: 32), a.text) && c.setAway(t, key: key, a.text) && !c.setAway(t, key: key, a.text), "away settings: a pin remembers its computer's server")
    c.renamePin(t, key: key, name: "Studio")
    let back = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c))
    check(back.pinnedHosts[t.pinKey]?.away == a.text && back.pinnedHosts[t.pinKey]?.name == "Studio", "away settings: also after it was renamed and saved")
}

private func doormanTests() {
    let own = Curve25519.KeyAgreement.PrivateKey(), viewer = Curve25519.KeyAgreement.PrivateKey()
    let host = AwayPair(host: own, viewer: viewer.publicKey.rawRepresentation)!, caller = AwayPair(viewer: viewer, host: own.publicKey.rawRepresentation)!
    let box = host.box(at: "a.example:443"), key = viewer.publicKey.rawRepresentation
    func ring(_ i: Int) -> Data { caller.sealRing(box: box, viewer: Data(repeating: UInt8(i & 255), count: 15) + [UInt8(i >> 8)]) }
    var d = AwayDoorman(0)
    let first = ring(0)
    check(d.ring(0, viewer: key, host, box: box, first) != nil && d.ring(0, viewer: key, host, box: box, first) == nil, "doorman: a repeated ring gets no answer")
    check(d.ring(0, viewer: key, host, box: box, Data(count: 60)) == nil, "doorman: a ring that nobody sealed gets none")
    var answers = (1..<30).filter { d.ring(0, viewer: key, host, box: box, ring($0)) != nil }.count
    check(answers == 3, "doorman: six rings at once for one viewer (\(answers) more)")
    answers = (30..<90).filter { d.ring(Double($0), viewer: key, host, box: box, ring($0)) != nil }.count
    check((12...19).contains(answers), "doorman: then one every five seconds (\(answers) in a minute)")
    d = AwayDoorman(0)
    _ = (0..<200).filter { d.ring(0, viewer: key, host, box: box, ring($0)) != nil }
    answers = (200..<240).filter { d.ring(0, viewer: Data([1]), host, box: box, ring($0)) != nil }.count
    check(answers == 6, "doorman: however much one viewer rings, another has its whole share (\(answers))")
    d = AwayDoorman(0)
    answers = (0..<200).filter { i in d.ring(0, viewer: Data([UInt8(i)]), host, box: box, ring(i)) != nil }.count
    check(answers == 60, "doorman: at most 60 rings a minute are opened (\(answers))")
}

/// The host agent with a server that this test plays: which calls it takes, and which it ends.
private func hostTests() {
    final class Server: CloudWebSocket, @unchecked Sendable {
        private let lock = NSLock()
        private var waiting: [WSMessage] = [], reader: ((Result<WSMessage, Error>) -> Void)?, said: [Data] = []
        private(set) var closed = false
        var upgradeStatus: Int? { nil }
        var closeCode: Int? { nil }
        func start() { hear(Data([0x10, 1, 1, 0, 0, 0, 0, 0])) }
        func send(_ m: WSMessage, completion: @escaping (Error?) -> Void) {
            if case let .binary(d) = m { lock.withLock { said.append(d) } }
            completion(nil)
        }
        func receive(_ completion: @escaping (Result<WSMessage, Error>) -> Void) {
            let m: WSMessage? = lock.withLock {
                if waiting.isEmpty { reader = completion; return nil }
                return waiting.removeFirst()
            }
            if let m { completion(.success(m)) }
        }
        func close(code: Int) { lock.withLock { closed = true } }
        func hear(_ d: Data) {
            let r: ((Result<WSMessage, Error>) -> Void)? = lock.withLock {
                defer { reader = nil }
                if reader == nil { waiting.append(.binary(d)) }
                return reader
            }
            r?(.success(.binary(d)))
        }
        /// What the host said about this call. The messages look the same in both directions.
        func about(_ call: UInt32) -> (answer: Data?, ended: Bool) {
            var r: (answer: Data?, ended: Bool) = (nil, false)
            for m in lock.withLock({ said }).compactMap(AwayWire.fromServer) {
                switch m {
                case .answer(call, let sealed): r.answer = sealed
                case .end(call, _): r.ended = true
                default: break
                }
            }
            return r
        }
    }
    final class State: @unchecked Sendable {
        private let lock = NSLock()
        private var _link: AwayLink?, _viewers: [Data] = [], _calls: [(carrier: AwayCarrier, over: Bool)] = []
        var link: AwayLink? { get { lock.withLock { _link } } set { lock.withLock { _link = newValue } } }
        var viewers: [Data] { get { lock.withLock { _viewers } } set { lock.withLock { _viewers = newValue } } }
        var over: [Bool] { lock.withLock { _calls.map(\.over) } }
        var last: AwayCarrier? { lock.withLock { _calls.last?.carrier } }
        func add(_ c: AwayCarrier) {
            let i = lock.withLock { () -> Int in _calls.append((c, false)); return _calls.count - 1 }
            c.onOver { self.lock.withLock { self._calls[i].over = true } }
        }
    }
    func within(_ f: () -> Bool) -> Bool {
        for _ in 0..<1000 { if f() { return true }; usleep(5000) }
        return false
    }
    let a = link("a.example"), own = Curve25519.KeyAgreement.PrivateKey(), state = State(), server = Server()
    let people = (0..<3).map { _ in Curve25519.KeyAgreement.PrivateKey() }
    let pairs = people.map { AwayPair(viewer: $0, host: own.publicKey.rawRepresentation)! }
    (state.link, state.viewers) = (a, people.map(\.publicKey.rawRepresentation))
    let ready = DispatchSemaphore(value: 0)
    let agent = AwayHost(own: own, hooks: .init(link: { state.link }, viewers: { state.viewers }, session: { c, _ in state.add(c) },
                                               changed: { if $0 == .ready { ready.signal() } }, log: { _ in }), factory: { _ in server })
    check(ready.wait(timeout: .now() + 5) == .success, "away host: waits")
    var call: UInt32 = 0x8000_0000
    /// Rings, and returns the answer and whether the host ended the call.
    func ring(_ who: Int, box: Data? = nil, nonsense: Bool = false) -> (status: AwayPair.Status?, ended: Bool) {
        call += 1
        let nV = Data((0..<16).map { _ in UInt8.random(in: 0...255) }), at = pairs[who].box(at: a.origin)
        server.hear(AwayWire.ring(call, box: box ?? at, sealed: nonsense ? Data(count: 60) : pairs[who].sealRing(box: at, viewer: nV)))
        let this = call
        _ = within { server.about(this).answer != nil || server.about(this).ended }
        let status = server.about(this).answer.flatMap { pairs[who].openAnswer(box: at, viewer: nV, $0)?.0 }
        return (status, status == .yes ? server.about(this).ended : within { server.about(this).ended })
    }
    check(ring(0, box: Data(count: 32)) == (nil, true) && ring(0, nonsense: true) == (nil, true), "away host: a ring that gets no answer doesn't keep its place")
    check(ring(0) == (.yes, false) && ring(0) == (.yes, false) && within { state.over == [true, false] }, "away host: a viewer's second call replaces the one that still waits")
    check(ring(1) == (.yes, false) && state.over == [true, false, false], "away host: another viewer finds a place")
    check(ring(2) == (.busy, true), "away host: a busy host ends the call")
    state.viewers.removeFirst()
    check(ring(0) == (.notNow, true), "away host: and so does one that doesn't take this viewer")
    var off = false
    state.last?.end(when: { off }, every: 0.01)
    usleep(50000)
    check(state.over == [true, true, false], "away host: a call goes on")
    off = true
    check(within { state.over == [true, true, true] }, "away host: until its end is asked for")
    check(ring(1) == (.yes, false) && ring(2) == (.yes, false), "away host: then there are places again")
    state.link = link("b.example")
    agent.check()
    check(within { state.over == [Bool](repeating: true, count: 5) && server.closed }, "away host: another server ends every call at once")
    agent.stop()
}

private func restTests() {
    let a = link("a.example"), b = link("b.example")
    var r = AwayRests()
    check(r.mayCall(a, now: 0), "away rests: the first call at once")
    r.failed(.notThere, now: 0)
    check(!r.mayCall(a, now: 2.9) && r.mayCall(a, now: 3) && r.last == .notThere, "away rests: 3 s after the first failure")
    for _ in 0..<5 { r.failed(.notThere, now: 10) }
    check(!r.mayCall(a, now: 39) && r.mayCall(a, now: 40), "away rests: 30 s at most")
    check(r.mayCall(b, now: 11) && r.last == nil, "away rests: another server is called at once")
    r.failed(.line(.key), now: 0)
    check(!r.mayCall(b, now: 29), "away rests: 30 s after a link that isn't accepted")
    r.worked()
    check(r.mayCall(b, now: 1), "away rests: none after a connection")

    var own = AwaySettings()
    check(AwayRests.server(own: own, learned: nil) == nil && AwayRests.server(own: own, learned: a.text)?.learned == true, "away: the server that the computer named")
    own.server = b.text
    check(AwayRests.server(own: own, learned: nil).map { $0.link == b && !$0.learned } == true && AwayRests.server(own: own, learned: a.text)?.link == a, "away: else this computer's own")
    own.from = "PC"
    check(AwayRests.server(own: own, learned: nil) == nil, "away: but not one that another computer gave")
    own.from = nil
    let say = { (m: AwayServer, offer: Bool) in AwayRests.heard(m, own: own, mayOffer: offer) }
    check(say(.none, true) == (b, .at(b.text)) && say(.none, false) == (nil, nil), "away: offered to a host without one")
    check(say(.at(a.text), true) == (a, nil) && say(.off, true) == (nil, nil) && say(.at("x"), true).learned == nil, "away: not to a host with one, or that turned it off")
    own.off = true
    check(AwayRests.server(own: own, learned: a.text) == nil, "away: turned off here")
    check(AwayRests.homeSaysMore(answered: true, learned: true, away: .notThere) && AwayRests.homeSaysMore(answered: false, learned: false, away: .notThere)
        && !AwayRests.homeSaysMore(answered: false, learned: true, away: .notThere) && !AwayRests.homeSaysMore(answered: false, learned: false, away: .line(.key)), "away: which error is shown")
}

private func linkTests(_ v: Obj) {
    var bad: [String] = []
    for l in v["links"] as! [Obj] {
        let text = l["text"] as! String, got = AwayLink(text), want = l["is"] as? Obj
        var ok = (got == nil) == (want == nil)
        if let got, let want {
            ok = got.tls == want["tls"] as? Bool && got.origin == want["origin"] as? String && got.key == want["key"] as? String
                && got.text == want["text"] as? String && AwayLink(got.text) == got && !"\(got) \(String(reflecting: got))".contains(got.key)
        }
        if !ok { bad.append(text) }
    }
    check(bad.isEmpty, "away: links \(bad)")
    bad = (v["may_send"] as! [Obj]).filter {
        AwayAddress(ip: $0["ip"] as! String, port: UInt16(num($0["port"])))?.maySend != $0["ok"] as? Bool
    }.map { $0["ip"] as! String }
    check(bad.isEmpty, "away: addresses never sent to \(bad)")
    let ask = ["9.9.9.9", "2606:4700::1", "9.9.9.9:53", "127.0.0.1", "::1", "192.168.0.1", "100.64.0.1", "fd00::1", "fe80::1", "224.0.0.1"].filter { t in
        AwayAddress(ip: t.replacingOccurrences(of: ":53", with: ""), port: t.hasSuffix(":53") ? 53 : 3478)!.mayAsk
    }
    check(ask == ["9.9.9.9", "2606:4700::1"], "away: STUN servers that are asked \(ask)")
    let loose = ["01.2.3.4", "1.2.3.04", "1.2.3.00", "1.2.3", "0x1.2.3.4", "fe80::1%en0", "::1%1", "::ffff:01.2.3.4"].filter { AwayAddress(ip: $0, port: 1) != nil }
    let plain = ["0.0.0.0", "10.0.0.1", "::", "fd00::1", "::ffff:10.0.0.1"].filter { AwayAddress(ip: $0, port: 1) == nil }
    check(loose.isEmpty && plain.isEmpty, "away: addresses only in their plain form \(loose + plain)")
}

private func keyTests(_ v: Obj) {
    let k = v["keys"] as! Obj
    let own = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: hex(k["host_private"]))
    let other = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: hex(k["viewer_private"]))
    let host = AwayPair(host: own, viewer: hex(k["viewer_public"]))!, viewer = AwayPair(viewer: other, host: hex(k["host_public"]))!
    for (p, name) in [(host, "host"), (viewer, "viewer")] {
        let boxes = (k["boxes"] as! [Obj]).allSatisfy { p.box(at: $0["origin"] as! String) == hex($0["box"]) }
        let t = p.tunnel(viewer: hex(k["n_v"]), host: hex(k["n_h"]))
        let keys = [t.v2h, t.h2v].map { $0.withUnsafeBytes { Data($0) } } == [hex(k["key_v2h"]), hex(k["key_h2v"])]
        check(boxes && keys, "away: boxes and tunnel keys on the \(name)")
    }
    let low = v["low_order_public_keys"] as! [String]
    check(low.allSatisfy { AwayPair(host: own, viewer: Data(hex: $0)!) == nil && AwayPair(viewer: own, host: Data(hex: $0)!) == nil }, "away: keys of low order refused")

    let r = v["ring"] as! Obj, a = v["answer"] as! Obj, box = hex(r["box"]), nV = hex(r["n_v"])
    check(viewer.sealRing(box: box, viewer: nV, nonce: hex(r["nonce"])) == hex(r["sealed"]), "away: ring")
    check(host.sealAnswer(box: box, viewer: nV, .yes, host: hex(a["n_h"]), nonce: hex(a["nonce"])) == hex(a["sealed"]), "away: answer")
    var bad = (v["open_ring"] as! [Obj]).filter { host.openRing(box: box, hex($0["sealed"]))?.hex != $0["n_v"] as? String }
    bad += (v["open_answer"] as! [Obj]).filter {
        let got = viewer.openAnswer(box: box, viewer: nV, hex($0["sealed"]))
        guard let want = $0["is"] as? Obj else { return got != nil }
        return got?.0 != [AwayPair.Status.yes, .busy, .notNow][Int(num(want["status"]))] || got?.host != hex(want["n_h"])
    }
    check(bad.isEmpty, "away: opening rings and answers \(bad.map { $0["name"] as! String })")
    let one = viewer.sealRing(box: box, viewer: nV)
    check(one != viewer.sealRing(box: box, viewer: nV) && host.openRing(box: box, one) == nV, "away: a new nonce each time")
}

private func meetingMessageTests(_ v: Obj) {
    for x in v["meet"] as! [Obj] {
        let m = x["message"] as! Obj, bytes = hex(x["bytes"]), type = m["type"] as! String
        let call = UInt32((m["call"] as? NSNumber)?.uint64Value ?? 0), got = AwayWire.fromServer(bytes)
        var ok = false
        switch type {
        case "welcome": ok = got == .welcome(.init(relays: num(m["flags"]) & 1 != 0, relayKbps: UInt32(num(m["relay_kbps"])), stun: m["stun"] as! [String]))
        case "wait": ok = AwayWire.wait((m["boxes"] as! [String]).map { Data(hex: $0)! }) == bytes
        case "ring":
            let box = hex(m["box"]), sealed = hex(m["sealed"])
            ok = AwayWire.ring(call, box: box, sealed: sealed) == bytes && got == .ring(call: call, box: box, sealed: sealed)
        case "answer": ok = AwayWire.answer(call, sealed: hex(m["sealed"])) == bytes && got == .answer(call: call, sealed: hex(m["sealed"]))
        case "data":
            let want = (m["packets"] as! [String]).map { Data(hex: $0)! }
            var msg = Data()
            ok = want.allSatisfy { AwayWire.addData(&msg, call, $0) } && msg == bytes && got == .data(call: call, packets: want)
        case "end": ok = AwayWire.end(call, reason: UInt8(num(m["reason"]))) == bytes && got == .end(call: call, why: .left)
        default: break
        }
        check(ok, "away: message \(type)")
    }
    // The app never gets a `Wait`, and passes over types it doesn't know.
    let bad = (v["meet_bad"] as! [String]).filter { ![nil, .other].contains(AwayWire.fromServer(Data(hex: $0)!)) }
    check(bad.isEmpty, "away: malformed messages \(bad)")
    var msg = Data()
    while AwayWire.addData(&msg, 1, Data(count: AwayWire.maxPacket)) {}
    check(msg.count <= AwayWire.maxData && AwayWire.fromServer(msg) != nil, "away: a full message")
}

private func frame(_ f: Obj) -> AwayWire.Frame {
    switch f["type"] as! String {
    case "pad": return .pad(Int(num(f["len"])))
    case "ping": return .ping(num(f["id"]))
    case "pong": return .pong(num(f["id"]))
    case "stream": return .stream(offset: num(f["offset"]), hex(f["data"]))
    case "finish": return .finish(num(f["length"]))
    case "ack":
        let ranges = (f["ranges"] as! [[NSNumber]]).map { AwayWire.AckRange(skip: $0[0].uint32Value, count: $0[1].uint32Value) }
        return .ack(largest: num(f["largest"]), delayUs: UInt32(num(f["delay_us"])), credit: num(f["credit"]), ranges)
    case "addresses": return .addresses((f["list"] as! [String]).map(address))
    default: return .close(UInt8(num(f["reason"])))
    }
}
/// `1.2.3.4:5` or `[::1]:5`.
private func address(_ s: String) -> AwayAddress {
    let i = s.lastIndex(of: ":")!
    return AwayAddress(ip: s[..<i].trimmingCharacters(in: CharacterSet(charactersIn: "[]")), port: UInt16(s[s.index(after: i)...])!)!
}
private func plain(_ frames: [AwayWire.Frame]) -> Data {
    var w = ByteWriter()
    frames.forEach { $0.put(&w) }
    return w.data
}

private func packetTests(_ v: Obj) {
    for p in v["packets"] as! [Obj] {
        let key = SymmetricKey(data: hex((v["keys"] as! Obj)["key_\(p["dir"] as! String)"])), want = (p["frames"] as! [Obj]).map(frame)
        let inner = plain(want), sealed = AwayWire.seal(key, num(p["seq"]), inner)
        check(inner == hex(p["plain"]) && sealed == hex(p["packet"]), "away: packet \(p["seq"]!) written")
        check(AwayWire.open(key, sealed) == inner && AwayWire.claimed(sealed) == num(p["seq"]) && AwayWire.frames(inner) == want, "away: packet \(p["seq"]!) read")
        let forged = sealed.indices.contains { i in
            var bad = sealed
            bad[i] ^= 1
            return AwayWire.open(key, bad) != nil
        }
        check(!forged, "away: packet \(p["seq"]!) changed")
    }
    let bad = (v["frames_bad"] as! [Obj]).filter { AwayWire.frames(hex($0["plain"])) != ($0["frames"] as! [Obj]).map(frame) }
    check(bad.isEmpty, "away: malformed frames \(bad.map { $0["name"] as! String })")
}

private func handoverTests(_ v: Obj) {
    var bad: [String] = []
    for x in v["handover"] as! [Obj] {
        let bytes = hex(x["message"])
        var host: AwayServer?, viewer: AwayServer?, want: AwayServer?
        if case let .awayServer(m)? = try? HostMessage.decode(bytes) { host = m }
        if case let .awayServer(m)? = try? ClientMessage.decode(bytes) { viewer = m }
        if let w = x["is"] as? Obj { want = num(w["state"]) == 0 ? AwayServer.none : num(w["state"]) == 1 ? .at(w["link"] as! String) : .off }
        let again = want.map { bytes.starts(with: HostMessage.awayServer($0).encoded) && bytes.starts(with: ClientMessage.awayServer($0).encoded) } ?? true
        if host != want || viewer != want || !again { bad.append(x["message"] as! String) }
    }
    check(bad.isEmpty, "away: the handover message \(bad)")
    check(!"\(AwayServer.at("https://a.example/#KEY"))".contains("KEY") || !String(reflecting: AwayServer.at("https://a.example/#KEY")).contains("KEY"), "away: its key stays out of logs")
}

private func stunTests() {
    let id = Data(hex: "b7e7a701bc34d686fa87dfae")!
    func answer(_ parts: String...) -> Data {
        let body = Data(hex: parts.joined())!
        return Data([1, 1, 0, UInt8(body.count), 0x21, 0x12, 0xa4, 0x42]) + id + body
    }
    // RFC 5769 §2.2 and §2.3.
    let software = "8022000b7465737420766563746f7220", xor = "002000080001a147e112a643", old = "000100080001805" + "5c0000201"
    let v6 = "002000140002a1470113a9faa5d3f179bc25f4b5bed2b9d9", want = address("192.0.2.1:32853")
    check(AwayStun.address(answer(software, xor, "80280004" + "61626364"), id: id) == want, "away stun: IPv4")
    check(AwayStun.address(answer(v6), id: id) == address("[2001:db8:1234:5678:11:2233:4455:6677]:32853"), "away stun: IPv6")
    check(AwayStun.address(answer(old), id: id) == want && AwayStun.address(answer(old, xor), id: id) == want, "away stun: the old attribute")
    let good = answer(old, xor)
    check(AwayStun.address(good, id: Data(count: 12)) == nil && (0..<good.count).allSatisfy { AwayStun.address(good.prefix($0), id: id) == nil }, "away stun: another question's, and cut ones")
    for i in good.indices { for x: UInt8 in [0, 1, 0x7f, 0xff] { var b = good; b[i] = x; _ = AwayStun.address(b, id: id) } }
    let q = AwayStun.question(id)
    check(AwayStun.isMessage(q) && q.count == 48 && !AwayStun.isMessage(Data(repeating: 0xc5, count: 40)) && !AwayStun.isMessage(Data(repeating: 0xc1, count: 40)), "away stun: the question")
}

private func rangeTests() {
    // Against a plain table of flags, with every operation on small numbers.
    var rnd: UInt32 = 7
    func next(_ n: UInt32) -> Int {
        rnd = rnd &* 1_664_525 &+ 1_013_904_223
        return Int((rnd >> 8) % n)
    }
    var set = AwayRanges(), flags = [Bool](repeating: false, count: 40), ok = true
    for _ in 0..<5000 {
        let from = next(40), to = min(from + next(10), 40), add = next(2) == 0
        if add { set.add(UInt64(from), UInt64(to)) } else { set.remove(UInt64(from), UInt64(to)) }
        for i in from..<to { flags[i] = add }
        ok = ok && set.ranges.flatMap { Array($0) } == (0..<40).filter { flags[$0] }.map(UInt64.init)
            && zip(set.ranges, set.ranges.dropFirst()).allSatisfy { $0.upperBound < $1.lowerBound }
            && set.missing(5, 30).flatMap { Array($0) } == (5..<30).filter { !flags[$0] }.map(UInt64.init)
            && set.sum == UInt64(flags.filter { $0 }.count)
    }
    check(ok, "away: a set of ranges")
}

// MARK: The tunnel

private let keys: AwayPair.TunnelKeys = {
    let h = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data(repeating: 1, count: 32))
    let v = try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data(repeating: 2, count: 32))
    return AwayPair(host: h, viewer: v.publicKey.rawRepresentation)!.tunnel(viewer: Data(repeating: 3, count: 16), host: Data(repeating: 4, count: 16))
}()
/// The viewer's end, then the host's.
private func ends(relays: Bool = true) -> [AwayTunnel] {
    [true, false].map { AwayTunnel(0, viewer: $0, relays: relays, relayKbps: 0, keys: keys) }
}
private func drain(_ t: AwayTunnel, _ now: Us) -> [(AwayTunnel.Way, Data)] {
    var out: [(AwayTunnel.Way, Data)] = []
    while let p = t.poll(now) { out.append(p) }
    return out
}
/// Passes packets between the two over a server that is 1 ms away.
private func run(_ e: [AwayTunnel], _ now: inout Us, until: Us) {
    while now < until {
        let sent = e.map { drain($0, now) }
        now += awayMs
        for i in 0..<2 { for (way, p) in sent[i] where way == .relay { e[1 - i].received(now, from: .relay, p) } }
    }
}

private func pathRecoveryTests() {
    let viewer = address("10.0.0.8:50000"), host = address("10.0.0.9:50001")
    // Lose the first burst of full probes but answer every small ping.
    let t = ends()[1]
    t.received(0, from: .relay, AwayWire.seal(keys.v2h, 0, plain([.addresses([viewer])])))
    var seq: UInt64 = 1, full = 0
    for now in stride(from: Us(0), to: 8 * awaySecond, by: 10_000) {
        for (way, packet) in drain(t, now) where way == .direct(viewer) {
            if packet.count == AwayWire.maxPacket {
                full += 1
                if full <= 4 { continue }
                check(now >= 2500 * awayMs, "tunnel: allow time for the first burst to arrive")
            }
            let frames = AwayWire.frames(AwayWire.open(keys.h2v, packet)!)
            guard case let .ping(id) = frames.first else { fatalError("expected a probe") }
            check(t.direct == nil, "tunnel: small pongs alone never prove a path")
            t.received(now + awayMs, from: way, AwayWire.seal(keys.v2h, seq, plain([.pong(id)])))
            seq += 1
        }
        if t.direct != nil { break }
    }
    check(t.direct == viewer && full == 5, "tunnel: lost full probes don't pin a call to the relay")

    // Only one of eight addresses works. When it fails, restarting probes must leave room for a new mapping.
    let busy = ends()[1]
    let old = (1...8).map { address("10.0.0.\($0):50000") }
    busy.received(0, from: .relay, AwayWire.seal(keys.v2h, 0, plain([.addresses(old)])))
    seq = 1
    for now in stride(from: Us(0), to: 11 * awaySecond, by: 50_000) {
        for (way, packet) in drain(busy, now) where way == .direct(viewer) {
            guard case let .ping(id) = AwayWire.frames(AwayWire.open(keys.h2v, packet)!).first else { continue }
            busy.received(now + awayMs, from: way, AwayWire.seal(keys.v2h, seq, plain([.pong(id)])))
            seq += 1
        }
    }
    check(busy.direct == viewer, "tunnel: one path worked")
    _ = drain(busy, 14 * awaySecond)
    let changed = 14 * awaySecond + awayMs
    busy.received(changed, from: .relay, AwayWire.seal(keys.v2h, seq, plain([.addresses([host])])))
    check(busy.direct == nil && drain(busy, changed).contains { $0.0 == .direct(host) }, "tunnel: try a new mapping after path loss")

    let waiting = ends()[1]
    waiting.received(0, from: .relay, AwayWire.seal(keys.v2h, 0, plain([.addresses([viewer])])))
    _ = drain(waiting, 0)
    waiting.relayGone()
    check(waiting.poll(5 * awayMs) == nil && waiting.wake(5 * awayMs) == 100 * awayMs, "tunnel: a pending ACK waits for a path")

    // Drop everything the host sent through the relay, including the end of the stream.
    let e = ends(), v = e[0], h = e[1]
    v.setAddresses([viewer])
    for (_, p) in drain(v, 0) { h.received(awayMs, from: .relay, p) }
    let bytes = Data("last bytes".utf8)
    _ = h.write(bytes)
    h.finish()
    for now in [awayMs, 3 * awayMs] {
        for (way, p) in drain(h, now) where way == .direct(viewer) { v.received(now + awayMs, from: .direct(host), p) }
        for (way, p) in drain(v, now + awayMs) where way == .direct(host) { h.received(now + 2 * awayMs, from: .direct(viewer), p) }
    }
    check(h.direct == viewer, "tunnel: direct path ready")
    h.relayGone()
    for (way, p) in drain(h, 5 * awayMs) where way == .direct(viewer) { v.received(6 * awayMs, from: .direct(host), p) }
    check(v.read(max: 100) == bytes && v.ended, "tunnel: a lost relay hands outstanding bytes to the direct path")
}

private func tunnelRuleTests() {
    var e = ends(), now: Us = 0
    _ = e[0].write(Data("question".utf8))
    e[0].finish()
    run(e, &now, until: awaySecond)
    let first = e[1].read(max: 3), early = e[1].ended
    check(first == Data("que".utf8) && !early && e[1].read(max: 100) == Data("stion".utf8) && e[1].ended, "tunnel: one way")
    check(e[0].delivered && !e[0].ended && e[0].over == nil, "tunnel: half closed")
    _ = e[1].write(Data("answer".utf8))
    e[1].finish()
    check(e[1].write(Data("too late".utf8)) == 8, "tunnel: bytes after the end are dropped")
    run(e, &now, until: 2 * awaySecond)
    check(e[0].read(max: 100) == Data("answer".utf8) && e[0].ended, "tunnel: the other way")
    run(e, &now, until: 3 * awaySecond)
    check(e.allSatisfy { $0.over == .done && $0.wake(now) == .max && drain($0, now).isEmpty }, "tunnel: over on both sides")

    // The host is silent until it hears the viewer.
    e = ends()
    _ = e[1].write(Data("hello".utf8))
    e[1].setAddresses([address("192.168.1.2:50000")])
    e[1].received(0, from: .relay, AwayWire.seal(SymmetricKey(size: .bits256), 0, plain([.ping(1)])))
    e[1].received(0, from: .relay, Data(repeating: 0xc5, count: 40))
    check(stride(from: 0, to: 9 * awaySecond, by: 100_000).allSatisfy { e[1].poll($0) == nil } && !e[1].wantsAddresses(), "tunnel: the host waits for the viewer")
    now = 9 * awaySecond
    let hello = e[0].poll(0)!.1
    e[1].received(now, from: .relay, hello)
    check(e[1].wantsAddresses() && !e[1].wantsAddresses() && !drain(e[1], now).isEmpty, "tunnel: and then answers")
    e[1].received(now + 1, from: .direct(address("192.168.1.9:50000")), hello)
    check(drain(e[1], now + 1).isEmpty, "tunnel: the same packet again does nothing")

    // Silence.
    (e, now) = (ends(), 0)
    run(e, &now, until: 30 * awaySecond)
    check(e[0].over == nil, "tunnel: an idle one lives")
    let gone = now
    while e[0].over == nil && now < gone + 11 * awaySecond {
        now = max(e[0].wake(now), now + 1)
        _ = drain(e[0], now)
    }
    check(e[0].over == .silent && now > gone + 6 * awaySecond, "tunnel: silence ends it")

    // A reader that stops holds the sender back.
    (e, now) = (ends(), 0)
    var written = 0
    func fill() {
        for _ in 0..<3000 {
            while true {
                let n = e[0].write(Data(repeating: 9, count: 8192))
                written += n
                if n < 8192 { break }
            }
            run(e, &now, until: now + 1)
        }
    }
    fill()
    let before = written
    check(e[1].readable == AwayTunnel.buffer && before <= 2 * Int(AwayTunnel.buffer), "tunnel: a full buffer")
    _ = e[1].read(max: 2 << 20)
    fill()
    check(written >= before + 2 << 20 && e[1].readable == AwayTunnel.buffer, "tunnel: goes on after reading")

    // Breaking the rules.
    let x = Data("x".utf8)
    let cases: [[AwayWire.Frame]] = [[.stream(offset: AwayTunnel.buffer, x)], [.finish(2), .stream(offset: 2, x)],
                                     [.stream(offset: 0, Data("xyz".utf8)), .finish(2)], [.finish(2), .finish(3)]]
    check(cases.allSatisfy { frames in
        let h = ends()[1]
        h.received(0, from: .relay, AwayWire.seal(keys.v2h, 0, plain(frames)))
        return h.over == .error && drain(h, 1).count == 3
    }, "tunnel: breaking the rules ends it")
    let h = ends()[1]
    for seq: UInt64 in 0..<200 { h.received(0, from: .relay, AwayWire.seal(keys.v2h, seq, plain((0..<80).map { .stream(offset: (seq * 80 + $0) * 2, x) }))) }
    check(h.over == .error, "tunnel: thousands of single bytes")

    // A paired computer gone bad can't aim much at others.
    let bad = ends()[1]
    var sent: [AwayAddress: Int] = [:], seq: UInt64 = 0
    now = 0
    while now < 60 * awaySecond {
        var list = (0..<6).map { AwayAddress(ip: [8, 8, UInt8(seq >> 8), UInt8(seq & 255)], port: 2000 + $0) }
        list += [address("127.0.0.1:5000"), address("8.8.4.4:53")]
        bad.received(now, from: .relay, AwayWire.seal(keys.v2h, seq, plain([.addresses(list), .ping(seq)])))
        seq += 1
        for case let (.direct(to), p) in drain(bad, now) { sent[to, default: 0] += p.count + 28 }
        now += 50 * awayMs
    }
    check(sent.count <= 64 && sent.keys.allSatisfy(\.maySend) && sent.values.allSatisfy { $0 <= 62 * 48 }, "tunnel: at most a little to addresses it was told (\(sent.count))")
}

private struct Random: RandomNumberGenerator {
    var state: UInt64
    init(_ seed: UInt64) { state = seed &* 0x9e37_79b9_7f4a_7c15 | 1 }
    mutating func next() -> UInt64 {
        state ^= state << 13; state ^= state >> 7; state ^= state << 17
        return state &* 0x2545_f491_4f6c_dd1d
    }
}

private func hostileFrameTests() {
    var tooLong = false
    for seed: UInt64 in 1..<30 {
        var r = Random(seed), now: Us = 0, seq: UInt64 = 0
        func pick(_ n: UInt64) -> UInt64 { UInt64.random(in: 0..<n, using: &r) }
        let t = ends(relays: seed % 2 == 0)[1]
        for _ in 0..<300 {
            var frames: [AwayWire.Frame] = []
            for _ in 0...pick(4) {
                let near = [0, 1, 1175, AwayTunnel.buffer - 1, AwayTunnel.buffer, .max, (1 << 63) - 2][Int(pick(7))]
                let data = Data(repeating: 7, count: 1 + Int(pick(200)))
                switch pick(10) {
                case 0: frames.append(.ping(pick(9)))
                case 1: frames.append(.pong(pick(40)))
                case 2, 3: frames.append(.stream(offset: pick(20_000), data))
                case 4: frames.append(.stream(offset: near, data))
                case 5: frames.append(.ack(largest: pick(seq + 3), delayUs: UInt32(pick(1 << 32)), credit: near, [.init(skip: 0, count: 1 + UInt32(pick(4))), .init(skip: 1 + UInt32(pick(3)), count: 1)]))
                case 6: frames.append(.ack(largest: near, delayUs: 0, credit: pick(9000), [.init(skip: 0, count: .max)]))
                case 7: frames.append(.addresses([address("8.8.8.8:3000"), AwayAddress(ip: [1, 1, 1, UInt8(pick(20))], port: UInt16(pick(1 << 16)))]))
                case 8 where pick(40) == 0: frames.append(.finish(near))
                default: frames.append(.pad(Int(pick(9))))
                }
            }
            var p = plain(frames)
            if pick(4) == 0 { p[Int(pick(UInt64(p.count)))] ^= 1 << pick(8) }
            seq += pick(20) == 0 ? 5000 : 1 + pick(2)
            let from: AwayTunnel.Way = [.relay, .direct(address("9.9.9.9:4000")), .direct(address("8.8.8.8:3000"))][Int(pick(3))]
            t.received(now, from: from, AwayWire.seal(keys.v2h, seq, p.prefix(1175)))
            _ = t.write(Data(repeating: 1, count: Int(seq % 3000)))
            if pick(3) == 0 { _ = t.read(max: Int(pick(5000))) }
            tooLong = drain(t, now).contains { $0.1.count > AwayWire.maxPacket } || tooLong
            now = min(max(t.wake(now), now), now + pick(50) * awayMs)
        }
    }
    check(!tooLong, "tunnel: random frames")
}

/// One direction of a line: Mbit/s, delay, 100 ms of queue, loss, and up to `jitter` more delay for each packet.
private struct Line {
    var mbit: Double, delay: Us, loss = 0.0, jitter: Us = 0, up = true
    var freeAt = 0.0
    mutating func send(_ now: Us, _ size: Int, _ r: inout Random) -> Us? {
        guard up, freeAt - Double(now) < 100_000 else { return nil }
        freeAt = max(freeAt, Double(now)) + Double(size + 28) * 8 / mbit
        guard Double.random(in: 0..<1, using: &r) >= loss else { return nil }
        return Us(freeAt) + delay + (jitter > 0 ? Us.random(in: 0..<jitter, using: &r) : 0)
    }
}

/// Carries bytes from the viewer to the host through lines to the server and between the two.
private final class Net {
    var now: Us = 0, relay: [Line], direct: [Line]
    let e = ends(), total: Int
    var got = 0, wrong = false, usedDirect = false, standstill: Us = 0
    private var sent = 0, gotAt: Us = 0, r = Random(5)
    private var flying: [(at: Us, to: Int, from: AwayTunnel.Way, Data)] = []
    private let addresses = [address("10.0.0.1:50001"), address("10.0.0.2:50002")]

    init(_ l: Line, total: Int) {
        relay = [l, l]
        direct = [Line(mbit: 20, delay: 10_000, up: false), Line(mbit: 20, delay: 10_000, up: false)]
        self.total = total
    }
    static func byte(_ i: Int) -> UInt8 { UInt8(truncatingIfNeeded: i ^ i >> 8 ^ i >> 16) }

    func run(until: Us) {
        while now < until && got < total {
            while sent < total {
                let n = min(total - sent, 1024), took = e[0].write(Data((sent ..< sent + n).map(Self.byte)))
                sent += took
                if took < n { break }
            }
            for i in 0..<2 {
                if e[i].wantsAddresses() { e[i].setAddresses([addresses[i]]) }
                while let (way, p) = e[i].poll(now) {
                    if way == .relay {
                        if let t = relay[i].send(now, p.count, &r) { flying.append((t, 1 - i, .relay, p)) }
                    } else if let t = direct[i].send(now, p.count, &r) {
                        flying.append((t, 1 - i, .direct(addresses[i]), p))
                    }
                }
            }
            usedDirect = usedDirect || e[0].direct != nil
            now = max(min(until, e[0].wake(now), e[1].wake(now), flying.lazy.map(\.at).min() ?? .max), now + 1)
            for f in flying.filter({ $0.at <= now }).sorted(by: { $0.at < $1.at }) { e[f.to].received(now, from: f.from, f.3) }
            flying.removeAll { $0.at <= now }
            let d = e[1].read(max: .max)
            if !d.isEmpty {
                wrong = wrong || !zip(d, got...).allSatisfy { $0 == Self.byte($1) }
                got += d.count
                standstill = max(standstill, now - gotAt)
                gotAt = now
            }
        }
    }
    var mbit: Double { Double(got) * 8 / Double(now) }
}

private func networkTests() {
    func file(_ what: String, _ l: Line, atLeast: Double) {
        let n = Net(l, total: 2 << 20)
        n.run(until: 60 * awaySecond)
        check(n.got == n.total && !n.wrong && n.mbit > atLeast, "tunnel: \(what), \(String(format: "%.1f", n.mbit)) Mbit/s")
    }
    file("clean line of 20 Mbit/s", Line(mbit: 20, delay: 20_000), atLeast: 10)
    file("5 % loss and 200 ms", Line(mbit: 20, delay: 100_000, loss: 0.05), atLeast: 1.5)
    file("packets overtake each other", Line(mbit: 20, delay: 20_000, jitter: 20_000), atLeast: 6)

    let n = Net(Line(mbit: 10, delay: 40_000), total: 8 << 20)
    n.run(until: awaySecond)
    for i in 0..<2 { n.direct[i].up = true }
    n.run(until: 4 * awaySecond)
    let direct = n.usedDirect
    for i in 0..<2 { n.direct[i].up = false }
    n.run(until: 60 * awaySecond)
    check(direct && n.e[0].direct == nil && n.got == n.total && !n.wrong && n.standstill < 3500 * awayMs, "tunnel: a file survives path changes, standing still for \(n.standstill / awayMs) ms")
}
