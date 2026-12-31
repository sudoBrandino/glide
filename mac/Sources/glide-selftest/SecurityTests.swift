import CryptoKit
import Foundation
import GlideCore
import Network

// Security v2 (docs/PROTOCOL.md §1–2):
// - Noise XX against the official vectors (docs/noise-vectors.json),
// - the Glide handshake + pairing + records against the Python reference transcript
//   (docs/test-vectors.json) and the Rust-generated one (docs/test-vectors-rust.json),
// - the I/O path (SecureChannel) over loopback TCP, incl. v1-viewer and rate-limit answers,
// - pairing window / vote / rate limiter / control socket logic.

private func key(_ hex: String) throws -> Curve25519.KeyAgreement.PrivateKey {
    try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data(hex: hex)!)
}

private func json(_ path: String) throws -> [String: Any] {
    try JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: path))) as! [String: Any]
}

func noiseVectorTests(_ path: String) throws {
    print("noise vectors (\(URL(fileURLWithPath: path).lastPathComponent)):")
    let doc = try json(path)
    let vectors = doc["vectors"] as! [[String: Any]]
    var n = 0
    for v in vectors {
        guard v["protocol_name"] as? String == "Noise_XX_25519_ChaChaPoly_SHA256" else { continue }
        let s = { (k: String) in v[k] as! String }
        let src = (s("source").split(separator: " ").first).map(String.init) ?? "?"
        let ini = Noise.HandshakeXX(initiator: true, s: try key(s("init_static")), prologue: Data(hex: s("init_prologue"))!, ephemeral: try key(s("init_ephemeral")))
        let res = Noise.HandshakeXX(initiator: false, s: try key(s("resp_static")), prologue: Data(hex: s("resp_prologue"))!, ephemeral: try key(s("resp_ephemeral")))
        var ti: (send: Noise.CipherState, recv: Noise.CipherState)?
        var tr: (send: Noise.CipherState, recv: Noise.CipherState)?
        var ok = true
        for (i, m) in (v["messages"] as! [[String: String]]).enumerated() {
            let pt = Data(hex: m["payload"]!)!, ct = Data(hex: m["ciphertext"]!)!
            let initSends = i % 2 == 0
            if i < 3 {
                let (a, b) = initSends ? (ini, res) : (res, ini)
                let out = try a.writeMessage(pt)
                ok = ok && out == ct
                let back = try b.readMessage(out); ok = ok && back == pt
                if i == 2 {
                    ok = ok && ini.isFinished && res.isFinished && ini.handshakeHash == res.handshakeHash
                    if let h = v["handshake_hash"] as? String { ok = ok && ini.handshakeHash.hex == h }
                    let rsExpected = try key(s("resp_static")).publicKey.rawRepresentation; ok = ok && ini.rs == rsExpected
                    ti = try ini.split(); tr = try res.split()
                }
            } else if initSends {
                let out = ti!.send.encrypt(ad: Data(), pt)
                let back = try tr!.recv.decrypt(ad: Data(), out); ok = ok && out == ct && back == pt
            } else {
                let out = tr!.send.encrypt(ad: Data(), pt)
                let back = try ti!.recv.decrypt(ad: Data(), out); ok = ok && out == ct && back == pt
            }
        }
        check(ok, "official vector \(src): \((v["messages"] as! [Any]).count) messages, both roles")
        n += 1
    }
    check(n >= 3, "cacophony + noise-c + snow vectors present (\(n))")

    // Tampering, order, prologue binding, low-order keys.
    let a = Noise.HandshakeXX(initiator: true, s: .init(), prologue: Data("p".utf8))
    let b = Noise.HandshakeXX(initiator: false, s: .init(), prologue: Data("p".utf8))
    let early = Noise.HandshakeXX(initiator: true, s: .init(), prologue: Data())
    check((try? early.readMessage(Data(count: 64))) == nil && (try? early.writeMessage()) == nil, "read out of turn ends the exchange")
    _ = try b.readMessage(try a.writeMessage())
    var m2 = try b.writeMessage(Data("hi".utf8))
    m2[40] ^= 1
    check((try? a.readMessage(m2)) == nil, "tampered msg2 rejected")
    let c = Noise.HandshakeXX(initiator: true, s: .init(), prologue: Data("p1".utf8))
    let d = Noise.HandshakeXX(initiator: false, s: .init(), prologue: Data("p2".utf8))
    _ = try d.readMessage(try c.writeMessage())
    check((try? c.readMessage(try d.writeMessage())) == nil, "prologue mismatch breaks msg2")
    let e = Noise.HandshakeXX(initiator: false, s: .init(), prologue: Data())
    _ = try e.readMessage(Data(count: 32))
    check((try? e.writeMessage()) == nil, "low-order (all-zero) ephemeral rejected")
}

/// Replays a transcript (Python reference or Rust-generated) with the Swift engines.
func transcriptTests(_ path: String) throws {
    let label = URL(fileURLWithPath: path).lastPathComponent
    print("handshake transcript (\(label)):")
    let doc = try json(path)
    let vs = try key(doc["viewer_static"] as! String), hs = try key(doc["host_static"] as! String)
    check(vs.publicKey.rawRepresentation.hex == doc["viewer_static_pub"] as! String && hs.publicKey.rawRepresentation.hex == doc["host_static_pub"] as! String, "\(label): static public keys")
    check(GlideHandshake.fingerprint(vs.publicKey.rawRepresentation) == doc["viewer_fingerprint"] as! String
          && GlideHandshake.fingerprint(hs.publicKey.rawRepresentation) == doc["host_fingerprint"] as! String, "\(label): fingerprints")
    for sess in doc["sessions"] as! [[String: Any]] {
        let s = { (k: String) in sess[k] as! String }
        let kind = s("kind")
        let tag = "\(label) \(kind)"
        let flights = (sess["flights"] as! [[String: String]]).map { Data(hex: $0["bytes"]!)! }

        // Host engine (what glide-host runs) fed the viewer's bytes.
        let f0 = flights[0]
        let host = try GlideHandshake.Host(identity: hs, preamble: f0.prefix(24), msg1: f0.dropFirst(26),
                                           ephemeral: try key(s("host_ephemeral")), nonce: Data(hex: s("host_nonce"))!)
        let out2 = try host.writeMsg2(flags: UInt8(sess["host_flags"] as! Int))
        check(out2 == flights[1], "\(tag): host writes HostPreamble + msg2 byte for byte")
        let msg3 = Data(hex: s("msg3"))!
        let (vk, vinfo) = try host.readMsg3(msg3)
        check(vk == vs.publicKey.rawRepresentation && vinfo.name == s("viewer_name") && vinfo.nonce.hex == s("viewer_nonce")
              && vinfo.flags == UInt8(sess["viewer_flags"] as! Int), "\(tag): host reads the viewer's key, name, nonce, flags")
        let he = try host.finish()
        check(he.handshakeHash.hex == s("handshake_hash"), "\(tag): handshake hash")
        check(he.recvKey.withUnsafeBytes { Data($0) }.hex == s("c2s_key") && he.sendKey.withUnsafeBytes { Data($0) }.hex == s("s2c_key"), "\(tag): transport keys (host)")

        // Viewer engine (glide-probe) produces the viewer's bytes.
        let viewer = GlideHandshake.Viewer(.legacySession, identity: vs, name: s("viewer_name"), ephemeral: try key(s("viewer_ephemeral")), nonce: Data(hex: s("viewer_nonce"))!)
        check(viewer.firstFlight() == flights[0], "\(tag): viewer writes ClientPreamble + msg1 byte for byte")
        let ver = try GlideHandshake.parseHostPreamble(flights[1].prefix(8), suite: .legacySession)
        check(try viewer.readSelection(flights[1].prefix(8)) == nil, "\(tag): legacy viewer needs no extra write")
        let (hk, hinfo) = try viewer.readMsg2(flights[1].dropFirst(10), preambleVersion: ver)
        check(hk == hs.publicKey.rawRepresentation && hinfo.commitment.hex == s("commitment") && hinfo.flags == UInt8(sess["host_flags"] as! Int), "\(tag): viewer reads the host key + commitment")
        let f3 = try viewer.writeMsg3(flags: UInt8(sess["viewer_flags"] as! Int))
        check(f3 == GlideHandshake.frame(msg3) && flights[2].prefix(f3.count) == f3, "\(tag): viewer writes msg3 byte for byte")
        let ve = try viewer.finish()
        check(ve.sendKey.withUnsafeBytes { Data($0) } == he.recvKey.withUnsafeBytes { Data($0) } && ve.recvKey.withUnsafeBytes { Data($0) } == he.sendKey.withUnsafeBytes { Data($0) } && ve.handshakeHash == he.handshakeHash, "\(tag): both sides agree")
        let sas = GlideHandshake.sasCode(handshakeHash: he.handshakeHash, viewerNonce: vinfo.nonce, hostNonce: host.nonce)
        check(GlideHandshake.sasText(sas) == s("sas") && GlideHandshake.commitment(host.nonce).hex == s("commitment"), "\(tag): SAS \(s("sas")) + commitment")

        // Records in order, per direction; every plaintext decodes and re-encodes.
        let c2s = RecordCipher(key: ve.sendKey), s2c = RecordCipher(key: he.sendKey)
        let c2sOpen = RecordCipher(key: he.recvKey), s2cOpen = RecordCipher(key: ve.recvKey)
        var recOK = true, msgOK = true
        for r in sess["records"] as! [[String: String]] {
            let pt = Data(hex: r["plaintext"]!)!, rec = Data(hex: r["record"]!)!
            let up = r["dir"] == "c2s"
            let sealed = (up ? c2s : s2c).seal(pt)
            let opened = try (up ? c2sOpen : s2cOpen).open(rec.dropFirst(4)); recOK = recOK && sealed == rec && opened == pt
            if up {
                let m = try ClientMessage.decode(pt)
                msgOK = msgOK && m.encoded == pt
            } else {
                let m = try HostMessage.decode(pt)
                msgOK = msgOK && m.encoded == pt
                if case .pairReveal(let n) = m { msgOK = msgOK && n == host.nonce }
            }
        }
        check(recOK, "\(tag): \((sess["records"] as! [Any]).count) records seal/open byte for byte")
        check(msgOK, "\(tag): auth-phase + hello messages decode/re-encode")
        let wrong = RecordCipher(key: SymmetricKey(size: .bits256))
        check((try? wrong.open(Data(hex: (sess["records"] as! [[String: String]])[0]["record"]!)!.dropFirst(4))) == nil, "\(tag): wrong key rejected")
    }
}

func wireUnitTests() throws {
    try hybridHandshakeTests()
    print("handshake framing:")
    // sealParts (header + body sent as two writes) is byte for byte the same record as seal().
    let partsKey = SymmetricKey(data: Data((0 ..< 32).map { UInt8($0) }))
    let whole = RecordCipher(key: partsKey), split = RecordCipher(key: partsKey)
    let sameRecords = [0, 1, 17, 4096, 300_000].allSatisfy { n in
        let pt = Data((0 ..< n).map { UInt8(truncatingIfNeeded: $0 &* 7) })
        let (h, b) = split.sealParts(pt)
        return whole.seal(pt) == h + b
    }
    check(sameRecords && whole.counter == split.counter, "sealParts header + body == seal() (5 sizes, same counters)")
    let cp = GlideHandshake.clientPreamble()
    check(cp.hex == "474c443203000200" + String(repeating: "00", count: 16), "ClientPreamble bytes")
    check(cp.count + 2 + 32 >= GlideHandshake.v1ClientSize, "first flight ≥ 54 bytes (a v1 host fails fast on the magic)")
    check((try GlideHandshake.parseHostPreamble(GlideHandshake.hostPreamble(status: 0))) == 3, "HostPreamble ok")
    do { _ = try GlideHandshake.parseHostPreamble(GlideHandshake.hostPreamble(status: 3)); check(false, "status 3 must throw") }
    catch GlideHandshake.HandshakeError.status(_, let st) { check(st == 3, "HostPreamble status 3 = rate limited") }
    let v1 = GlideHandshake.v1Rejection()
    check(v1.count == 70 && v1.prefix(6).hex == "474c44310200", "v1 rejection: GLD1 + version 2, 70 bytes")
    do { _ = try GlideHandshake.parseClientPreamble(Data("GLD1".utf8) + Data(count: 20)); check(false, "v1 preamble must throw") }
    catch GlideHandshake.HandshakeError.badMagic(let isV1) { check(isV1, "ClientPreamble with GLD1 → badMagic(v1)") }
    // Version range negotiation: a viewer that only speaks v4+ is refused with status 1.
    var w = ByteWriter(); w.bytes(GlideHandshake.magic); w.u16(4); w.u16(4); w.bytes(Data(count: 16))
    do { _ = try GlideHandshake.Host(identity: .init(), preamble: w.data, msg1: Data(count: 32)); check(false, "v4-only viewer must be refused") }
    catch GlideHandshake.HandshakeError.status(_, let st) { check(st == 1, "no common version → status 1") }
    let long = GlideHandshake.ViewerInfo(flags: 1, nonce: Data(count: 32), name: String(repeating: "é", count: 200))
    let back = try GlideHandshake.ViewerInfo.decode(long.encoded)
    check(back.name.utf8.count == 254 && back.name.allSatisfy { $0 == "é" }, "viewer name truncated to 255 bytes on a character boundary")
    // Truncation is per Unicode scalar (as in Rust and glide_noise.py), not per grapheme: a
    // combining mark may be cut off its base letter, and the byte count still matches.
    let combining = GlideHandshake.ViewerInfo(flags: 0, nonce: Data(count: 32), name: "ab" + String(repeating: "e\u{301}", count: 90))
    check(combining.encoded.count == 1 + 32 + 2 + 255, "viewer name truncated per scalar (255 bytes)")
    check(GlideHandshake.sasText(7) == "000 007" && GlideHandshake.sasText(123_456) == "123 456", "SAS formatting")
    check(HostMessage.authResult(.unknownViewer).encoded.hex == "0801" && ClientMessage.pairConfirm(true).encoded.hex == "0a01", "AuthResult / PairConfirm bytes")
    for hex in ["0a", "0a02", "0aff", "0a0100"] {
        check((try? ClientMessage.decode(Data(hex: hex)!)) == nil, "invalid PairConfirm rejected: \(hex)")
    }
    for hex in ["08", "0806", "08ff", "080000", "09" + String(repeating: "00", count: 31), "09" + String(repeating: "00", count: 33)] {
        check((try? HostMessage.decode(Data(hex: hex)!)) == nil, "invalid pairing reply rejected: \(hex)")
    }
}

func pairingLogicTests() {
    print("pairing logic:")
    var v = PairingVote()
    check(v.outcome == .pending, "vote: pending")
    v.viewer = true
    check(v.outcome == .pending, "vote: viewer yes alone is not enough")
    v.local = true
    check(v.outcome == .paired, "vote: both yes → paired")
    v = PairingVote(); v.local = true; v.viewer = false
    check(v.outcome == .declinedByViewer, "vote: viewer no")
    v = PairingVote(); v.local = false
    check(v.outcome == .declinedHere, "vote: Mac no")

    var an = PairingAnnouncementState()
    check(an.step(open: false, port: 7420, tailscaleOnly: false) == nil, "announcement: silent while the window is closed")
    check(an.step(open: true, port: nil, tailscaleOnly: false) == nil, "announcement: silent while not listening")
    check(an.step(open: true, port: 7420, tailscaleOnly: true) == nil, "announcement: silent on Tailscale only")
    check(an.step(open: true, port: 7420, tailscaleOnly: false) == .start(port: 7420)
        && an.step(open: true, port: 7420, tailscaleOnly: false) == nil, "announcement: starts once")
    check(an.step(open: true, port: 7430, tailscaleOnly: false) == .start(port: 7430), "announcement: follows the port")
    check(an.step(open: false, port: 7430, tailscaleOnly: false) == .stop && an.port == nil
        && an.step(open: false, port: 7430, tailscaleOnly: false) == nil, "announcement: ends with the window")

    let t0 = Date(timeIntervalSince1970: 1_000_000)
    let w = PairingWindow()
    check(w.claim(1, now: t0) == .closed, "window: closed by default")
    w.open(now: t0)
    check(w.isOpen(now: t0.addingTimeInterval(119)) && !w.isOpen(now: t0.addingTimeInterval(121)), "window: 2 minutes")
    check(w.claim(1, now: t0) == .granted && w.holds(1), "window: claim holds the slot")
    w.release(1, paired: false)
    check(w.isOpen(now: t0) && !w.holds(1) && w.claim(2, now: t0) == .granted, "window: failed pairing leaves it open")
    w.release(2, paired: true)
    check(!w.isOpen(now: t0) && w.claim(3, now: t0) == .closed, "window: success closes it")
    w.open(now: t0)
    check(w.claim(4, now: t0.addingTimeInterval(130)) == .closed, "window: expired")
    check(w.claim(1, now: t0) == .granted && w.claim(2, now: t0) == .busy, "window: one pairing at a time")
    let wk = PairingWindow()
    wk.open(now: t0)
    let pk1 = Data(repeating: 1, count: 32), pk2 = Data(repeating: 2, count: 32)
    check(wk.claim(1, key: pk1, now: t0) == .granted && wk.claim(2, key: pk1, now: t0) == .replaced(1)
          && wk.holds(2) && !wk.holds(1) && wk.wasReplaced(1) && wk.isOpen(now: t0),
          "window: the same viewer key retrying replaces its stale claim (no contention)")
    check(wk.claim(4, key: pk1, now: t0) == .replaced(2) && wk.wasReplaced(1) && wk.wasReplaced(2), "window: every replaced session is remembered, not just the last")
    for _ in 0..<PairingWindow.failuresPerWindow { wk.release(1, paired: false) }
    check(wk.holds(4) && wk.isOpen(now: t0), "window: the replaced session's release is not a failed pairing")
    check(wk.claim(3, key: pk2, now: t0) == .busy && !wk.isOpen(now: t0) && !wk.holds(4), "window: another key still contests")
    wk.open(now: t0)
    _ = wk.claim(10, key: pk1, now: t0)
    let reps = (11..<(11 + PairingWindow.failuresPerWindow)).map { wk.claim($0, key: pk1, now: t0) }
    check(reps.allSatisfy { if case .replaced = $0 { return true } else { return false } } && wk.claim(99, key: pk1, now: t0) == .busy && !wk.isOpen(now: t0),
          "window: replacements are capped per opening (one key can't re-raise the prompt forever)")
    check(!w.isOpen(now: t0) && !w.holds(1) && w.claim(2, now: t0) == .closed, "window: a second device stops both pairings and closes the window")
    w.release(1, paired: false)
    w.open(now: t0, duration: 1)
    check(w.claim(5, now: t0) == .granted && w.holds(5) && !w.isOpen(now: t0.addingTimeInterval(2)), "window: expiry doesn't stop a started pairing")
    w.close()
    check(!w.holds(5), "window: closing stops a started pairing (even after the Mac user confirmed)")
    w.release(5, paired: false)
    w.open(now: t0)
    for id in 10..<(10 + PairingWindow.failuresPerWindow) {
        _ = w.claim(id, now: t0); w.release(id, paired: false)
    }
    check(!w.isOpen(now: t0), "window: closes after \(PairingWindow.failuresPerWindow) failed pairings")
    w.open(now: t0)
    check(w.isOpen(now: t0), "window: re-opening resets the failure budget")
    // A stopped pairing's session may still be connected: it must not contest the next opening.
    let w2 = PairingWindow()
    w2.open(now: t0)
    _ = w2.claim(1, now: t0)
    w2.close()
    w2.open(now: t0)
    check(w2.claim(2, now: t0) == .granted && w2.holds(2) && w2.isOpen(now: t0), "window: a stale holder is not a rival (open, claim, close, open, claim)")
    w2.release(1, paired: false)
    check(w2.holds(2), "window: a stale release has no effect")
    _ = w2.claim(3, now: t0)  // contested: closes
    w2.open(now: t0)
    check(w2.claim(4, now: t0) == .granted, "window: after contention the next opening is free")
    for id in [1, 2, 3] { w2.release(id, paired: false) }
    check(w2.isOpen(now: t0) && w2.holds(4), "window: stale releases don't spend the new opening's budget")
    // Re-opening an open (or expired) window keeps a pairing in progress.
    w2.open(now: t0.addingTimeInterval(5))
    check(w2.holds(4) && w2.claim(5, now: t0.addingTimeInterval(6)) == .busy, "window: re-opening doesn't stop the pairing in progress")
    w2.open(now: t0, duration: 1)
    _ = w2.claim(7, now: t0)
    w2.open(now: t0.addingTimeInterval(2))
    check(w2.holds(7), "window: re-opening after expiry keeps the pairing")

    // commit: holder check + close in one step, before the key is pinned.
    let wc = PairingWindow()
    wc.open(now: t0)
    _ = wc.claim(1, key: pk1, now: t0)
    check(!wc.commit(2), "commit: a non-holder can't commit")
    check(wc.commit(1) && !wc.isOpen(now: t0) && !wc.holds(1), "commit: the holder commits; the window closes and the slot is given up")
    check(!wc.commit(1), "commit: only once")
    check(wc.claim(2, key: pk1, now: t0) == .closed && wc.claim(3, key: pk2, now: t0) == .closed, "commit: a retry or a rival after the commit finds the window closed")
    wc.release(1, paired: false)
    check(!wc.isOpen(now: t0), "commit: a release after a failed save doesn't re-open the window")
    wc.open(now: t0)
    _ = wc.claim(5, key: pk1, now: t0)
    wc.close()
    check(!wc.commit(5), "commit: a cancelled pairing can't commit")
    wc.open(now: t0)
    _ = wc.claim(6, key: pk1, now: t0)
    _ = wc.claim(7, key: pk1, now: t0)  // replaced
    check(!wc.commit(6) && wc.commit(7), "commit: a replaced session can't commit; its retry can")
    wc.open(now: t0)
    _ = wc.claim(8, key: pk1, now: t0)
    _ = wc.claim(9, key: pk2, now: t0)  // contested
    check(!wc.commit(8) && !wc.commit(9), "commit: nobody commits after contention")
    // Racing commit against close from many threads: exactly one outcome, never both.
    var raceOK = true
    for _ in 0..<200 {
        let wr = PairingWindow()
        wr.open(now: t0)
        _ = wr.claim(1, key: pk1, now: t0)
        var committed = false
        let g = DispatchGroup()
        DispatchQueue.global().async(group: g) { committed = wr.commit(1) }
        DispatchQueue.global().async(group: g) { wr.close() }
        g.wait()
        if committed && wr.holds(1) { raceOK = false }
        if wr.commit(1) || wr.isOpen(now: t0) { raceOK = false }
    }
    check(raceOK, "commit: commit racing close is atomic")

    let b = HandshakeBackoff()
    check(b.blocked("192.168.10.9", now: t0) == nil, "backoff: clean")
    let ds = (0..<9).map { _ in Int(b.failed("192.168.10.9", now: t0)) }
    check(ds == [1, 2, 4, 8, 16, 32, 60, 60, 60], "backoff: 1 s doubling to 60 s \(ds)")
    check(b.blocked("::ffff:192.168.10.9", now: t0.addingTimeInterval(59)) != nil, "backoff: v4-mapped shares the bucket")
    check(b.blocked("192.168.10.10", now: t0) == nil, "backoff: per IPv4 address")
    b.failed("2001:db8:1:2::1", now: t0)
    check(b.blocked("2001:db8:1:2::1", now: t0) != nil && b.blocked("2001:db8:1:2:ffff::9", now: t0) == nil,
          "backoff: IPv6 per address (a neighbour in the same /64 is not blocked)")
    for i in 2..<HandshakeBackoff.prefixDistinctFailures { b.failed("2001:db8:1:2::\(String(i, radix: 16))", now: t0) }
    check(b.blocked("2001:db8:1:2::abcd", now: t0) == nil, "backoff: /64 not blocked below the distinct-address threshold")
    b.failed("2001:db8:1:2::99", now: t0)
    check(b.blocked("2001:db8:1:2::abcd", now: t0) != nil && b.blocked("2001:db8:1:3::1", now: t0) == nil, "backoff: rotating inside a /64 blocks the /64")
    b.succeeded("2001:db8:1:2::abcd", now: t0)
    check(b.blocked("2001:db8:1:2::1", now: t0) != nil && b.blocked("2001:db8:1:2::abce", now: t0) != nil,
          "backoff: a neighbour's success clears neither the attacker nor the /64 block")
    check(b.blocked("2001:db8:1:2::abcd", now: t0) == nil, "backoff: a recently authenticated address is exempt from the /64 tier")
    check(b.blocked("2001:db8:1:2::abce", now: t0.addingTimeInterval(60)) == nil, "backoff: the /64 block expires")
    b.failed("2001:db8:1:2::1234", now: t0.addingTimeInterval(61))
    check(b.blocked("2001:db8:1:2::abce", now: t0.addingTimeInterval(61)) != nil, "backoff: rotating after the block expired re-trips it at once")
    b.reset()
    for i in 0..<HandshakeBackoff.prefixDistinctFailures { b.failed("2001:db8:1:2::5:\(i)", now: t0.addingTimeInterval(61)) }
    check(b.blocked("2001:db8:1:2::abcd", now: t0.addingTimeInterval(61)) == nil && b.blocked("2001:db8:1:2::abce", now: t0.addingTimeInterval(61)) != nil,
          "backoff: the exemption survives reset (pairing window opened)")
    check(b.blocked("2001:db8:1:2::abcd", now: t0.addingTimeInterval(HandshakeBackoff.trustedFor + 1)) == nil, "backoff: exemption expiry")
    for i in 1...(2 * HandshakeBackoff.prefixDistinctFailures) { b.failed("fe80::\(String(i, radix: 16))%en0", now: t0) }
    check(b.blocked("fe80::abcd%en0", now: t0) == nil && b.blocked("fe80::1%en0", now: t0) != nil, "backoff: link-local is limited per address only")
    b.reset()
    for i in 1...(2 * HandshakeBackoff.prefixDistinctFailures) { b.failed("fd7a:115c:a1e0::\(String(i, radix: 16))", now: t0) }
    check(b.blocked("fd7a:115c:a1e0::abcd", now: t0) == nil && b.blocked("fd7a:115c:a1e0::1", now: t0) != nil,
          "backoff: Tailscale IPv6 (fd7a:115c:a1e0::/48) is limited per address only")
    check(HandshakeBackoff.key("fd7a:115c:a1e0::1234") == "fd7a:115c:a1e0::1234" && HandshakeBackoff.key("fd7a:115c:a1e1::1") == "fd7a:115c:a1e1::/64",
          "backoff key: Tailscale IPv6 per address (slots too); outside the /48 a normal /64")
    check(HandshakeBackoff.key("fe80::1%en0") == "fe80::1" && HandshakeBackoff.key("2001:db8::1") == "2001:db8::/64" && HandshakeBackoff.addressKey("[fe80::1%en0]") == "fe80::1"
          && HandshakeBackoff.addressKey("::ffff:10.0.0.9") == "10.0.0.9", "backoff: zone stripped, v4-mapped as IPv4")
    b.succeeded("192.168.10.9")
    check(b.blocked("192.168.10.9", now: t0) == nil, "backoff: success clears")
    b.reset()
    check(b.blocked("2001:db8:1:2::1", now: t0) == nil, "backoff: reset (pairing window opened)")

    let k1 = Data(repeating: 1, count: 32), k2 = Data(repeating: 2, count: 32)
    var list = PairedViewers.adding([], name: "PC\u{7}\n", key: k1, at: t0)
    list = PairedViewers.adding(list, name: "Laptop", key: k2, at: t0)
    list = PairedViewers.adding(list, name: "PC renamed", key: k1, at: t0)
    check(list.count == 2 && list.last?.name == "PC renamed" && PairedViewers.contains(list, key: k1), "paired list: re-pairing refreshes the entry")
    check(PairedViewer.displayName("PC\u{7}\n") == "PC" && PairedViewer.displayName(String(repeating: "x", count: 60)).count == 40, "paired list: display names sanitized")
    check(!PairedViewers.contains(PairedViewers.removing(list, key: k2.hex.uppercased()), key: k2), "paired list: remove by key")
    let decoded = try? JSONDecoder().decode([PairedViewer].self, from: JSONEncoder().encode(list))
    check(decoded == list && list[0].paired == "1970-01-12T13:46:40Z", "paired list: JSON round trip, ISO 8601 dates")
}

/// SecureChannel over loopback TCP: v3 host ↔ v3 viewer, a v1 viewer, a rate-limited viewer.
func channelTests() throws {
    print("secure channel (loopback):")
    let q = DispatchQueue(label: "selftest.channel")
    let listener = try NWListener(using: SecureChannel.tcpParameters(), on: .any)
    let ready = DispatchSemaphore(value: 0)
    listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
    var hostResult: Result<SecureChannel.HostAccepted, Error>?
    var hostChannel: SecureChannel?
    var admission: (UInt16, UInt8) = (0, GlideHandshake.hostFlagPairingOpen)
    let hostDone = DispatchSemaphore(value: 0)
    let hostKey = Curve25519.KeyAgreement.PrivateKey()
    listener.newConnectionHandler = { conn in
        let ch = SecureChannel(connection: conn, queue: q)
        hostChannel = ch
        conn.stateUpdateHandler = { st in
            if case .ready = st {
                ch.acceptHandshake(identity: hostKey, admission: { admission }) { r in hostResult = r; hostDone.signal() }
            }
        }
        conn.start(queue: q)
    }
    listener.start(queue: q)
    _ = ready.wait(timeout: .now() + 15)
    let port = listener.port!

    // 1. v3 viewer (SecureChannel client side) ↔ host: pairing request, then records both ways.
    let viewerKey = Curve25519.KeyAgreement.PrivateKey()
    var viewerResult: Result<SecureChannel.ViewerConnected, Error>?
    let viewerDone = DispatchSemaphore(value: 0)
    func pairingViewer() -> SecureChannel {
        hostResult = nil
        viewerResult = nil
        let conn = NWConnection(host: "127.0.0.1", port: port, using: SecureChannel.tcpParameters())
        let ch = SecureChannel(connection: conn, queue: DispatchQueue(label: "selftest.viewer"))
        conn.stateUpdateHandler = { st in
            if case .ready = st {
                ch.performHandshake(identity: viewerKey, name: "loopback-viewer", pinned: nil) { r in viewerResult = r; viewerDone.signal() }
            }
        }
        conn.start(queue: ch.queue)
        _ = viewerDone.wait(timeout: .now() + 15)
        _ = hostDone.wait(timeout: .now() + 15)
        return ch
    }
    let vch = pairingViewer()
    if case .success(let acc)? = hostResult, case .success(let vc)? = viewerResult {
        check(acc.viewerKey == viewerKey.publicKey.rawRepresentation && acc.info.name == "loopback-viewer" && acc.info.pairRequest, "host learns the viewer's key + pair request")
        check(vc.hostInfo.version == 3 && vc.hostKey == hostKey.publicKey.rawRepresentation && vc.hostInfo.pairingOpen && vc.pairing, "viewer learns the host key + pairing-open flag")
        check(acc.handshakeHash == vc.handshakeHash && GlideHandshake.commitment(acc.hostNonce) == vc.hostInfo.commitment, "same handshake hash; commitment opens")
        // records
        let got = DispatchSemaphore(value: 0)
        var hostGot: Data?, viewerGot: Data?
        hostChannel?.onMessage = { hostGot = $0; got.signal() }
        vch.onMessage = { viewerGot = $0; got.signal() }
        hostChannel?.startReceiving(); vch.startReceiving()
        let reveal = HostMessage.pairReveal(nonce: acc.hostNonce).encoded
        hostChannel?.send(reveal)
        _ = got.wait(timeout: .now() + 15)
        check(viewerGot == reveal, "viewer accepts the exact PairReveal record")
        vch.send(ClientMessage.pairConfirm(true).encoded)
        _ = got.wait(timeout: .now() + 15)
        hostChannel?.send(HostMessage.authResult(.ok).encoded)
        _ = got.wait(timeout: .now() + 15)
        check(hostGot == ClientMessage.pairConfirm(true).encoded && viewerGot == HostMessage.authResult(.ok).encoded, "records flow both ways after the handshake")
        // Concurrent senders (video, audio, cursor, pong share one channel): every record must
        // open in order on the other side, i.e. nonce order == wire order, and arrive intact.
        let threads = 4, perThread = 40
        let burstDone = DispatchSemaphore(value: 0)
        let burstLock = NSLock()
        var burst: [[Int]] = Array(repeating: [], count: threads)
        var burstIntact = true, burstCount = 0
        hostChannel?.maxRecordBytes = RecordCipher.maxRecord
        var burstClosed: Error?
        hostChannel?.onClose = { e in burstClosed = e; burstDone.signal() }
        hostChannel?.onMessage = { d in
            let b = [UInt8](d)
            burstLock.lock()
            if b.count >= 3 {
                let t = Int(b[0]), i = Int(b[1]) | Int(b[2]) << 8
                if t < threads { burst[t].append(i) }
                if b.dropFirst(3).enumerated().contains(where: { $0.element != UInt8(truncatingIfNeeded: $0.offset &+ t &+ i) }) { burstIntact = false }
            } else { burstIntact = false }
            burstCount += 1
            let finished = burstCount == threads * perThread
            burstLock.unlock()
            if finished { burstDone.signal() }
        }
        DispatchQueue.concurrentPerform(iterations: threads) { t in
            for i in 0 ..< perThread {
                let size = (i % 5 == 0) ? 200_000 + i * 997 : 16 + (i * 131) % 4000
                var p = [UInt8(t), UInt8(i & 0xFF), UInt8(i >> 8)]
                p.reserveCapacity(size + 3)
                for k in 0 ..< size { p.append(UInt8(truncatingIfNeeded: k &+ t &+ i)) }
                vch.send(Data(p))
            }
        }
        _ = burstDone.wait(timeout: .now() + 10)
        burstLock.lock()
        let inOrder = burst.allSatisfy { $0 == Array(0 ..< perThread) }
        check(burstClosed == nil && burstIntact && inOrder && burstCount == threads * perThread,
              "concurrent senders: \(burstCount) records (some 200 KB) open in order, intact")
        burstLock.unlock()
        hostChannel?.onClose = nil
        // Pre-auth record cap: the host drops a peer that sends a record over its limit.
        var hostClosedWith: Error?
        hostChannel?.maxRecordBytes = 64
        hostChannel?.onClose = { e in hostClosedWith = e; got.signal() }
        vch.send(Data(count: 200))
        _ = got.wait(timeout: .now() + 15)
        if case WireError.recordTooLarge(let n)? = hostClosedWith { check(n == 216, "oversized pre-auth record closes the connection (\(n) > 64)") }
        else { check(false, "record cap: \(String(describing: hostClosedWith))") }
    } else {
        check(false, "loopback handshake: host \(String(describing: hostResult)), viewer \(String(describing: viewerResult))")
    }
    vch.close(); hostChannel?.close()

    // Check the exact failure and which replies reached the viewer before the close.
    func pairingFailure(_ test: String, afterReveal: Bool, reply: Data, tooLarge: Int? = nil) {
        let viewer = pairingViewer()
        defer { viewer.close(); hostChannel?.close() }
        guard case .success(let acc)? = hostResult, case .success? = viewerResult else { check(false, test); return }
        let closed = DispatchSemaphore(value: 0)
        var failure: Error?, delivered: [Data] = []
        viewer.onClose = { failure = $0; closed.signal() }
        viewer.onMessage = { delivered.append($0) }
        viewer.startReceiving()
        let reveal = HostMessage.pairReveal(nonce: acc.hostNonce).encoded
        if afterReveal { hostChannel?.send(reveal) }
        hostChannel?.send(reply)
        guard closed.wait(timeout: .now() + 5) == .success else { check(false, test); return }
        let expected = afterReveal ? [reveal] : []
        let declined = reply == HostMessage.authResult(.declined).encoded
        switch failure {
        case WireError.malformed?: check(!declined && tooLarge == nil && delivered == expected, test)
        case WireError.recordTooLarge(let n)?: check(n == tooLarge && delivered == expected, test)
        case nil: check(declined && delivered == expected + [reply], test)
        default: check(false, test)
        }
    }
    let success = HostMessage.authResult(.ok).encoded
    pairingFailure("success before reveal", afterReveal: false, reply: success)
    pairingFailure("success before confirmation", afterReveal: true, reply: success)
    pairingFailure("oversized reveal", afterReveal: false, reply: Data([0x09]) + Data(count: 33), tooLarge: 50)
    pairingFailure("oversized result", afterReveal: true, reply: success + Data([0]), tooLarge: 19)
    pairingFailure("host declines while waiting", afterReveal: true, reply: HostMessage.authResult(.declined).encoded)

    // 2. A pinned viewer that sees a different host key aborts before msg3.
    hostResult = nil
    let v2 = NWConnection(host: "127.0.0.1", port: port, using: SecureChannel.tcpParameters())
    let v2ch = SecureChannel(connection: v2, queue: DispatchQueue(label: "selftest.viewer2"))
    v2.stateUpdateHandler = { st in
        if case .ready = st {
            v2ch.performHandshake(identity: viewerKey, name: "x", pinned: Data(repeating: 9, count: 32)) { r in viewerResult = r; viewerDone.signal(); v2ch.close() }
        }
    }
    v2.start(queue: DispatchQueue(label: "selftest.viewer2"))
    _ = viewerDone.wait(timeout: .now() + 15)
    _ = hostDone.wait(timeout: .now() + 15)
    if case .failure(SecureChannel.ViewerFailure.hostKeyChanged)? = viewerResult, case .failure? = hostResult {
        check(true, "pinned viewer aborts on a different host key; host never gets msg3")
    } else { check(false, "key mismatch: viewer \(String(describing: viewerResult)), host \(String(describing: hostResult))") }

    // 3. Rate-limited: HostPreamble status 3, no DH.
    admission = (GlideHandshake.statusRateLimited, 0)
    let v3 = NWConnection(host: "127.0.0.1", port: port, using: SecureChannel.tcpParameters())
    let v3ch = SecureChannel(connection: v3, queue: DispatchQueue(label: "selftest.viewer3"))
    v3.stateUpdateHandler = { st in
        if case .ready = st {
            v3ch.performHandshake(identity: viewerKey, name: "x", pinned: nil) { r in viewerResult = r; viewerDone.signal(); v3ch.close() }
        }
    }
    v3.start(queue: DispatchQueue(label: "selftest.viewer3"))
    _ = viewerDone.wait(timeout: .now() + 15)
    _ = hostDone.wait(timeout: .now() + 15)
    if case .failure(GlideHandshake.HandshakeError.status(_, 3))? = viewerResult, case .failure(SecureChannel.HandshakeFailure.refused(3))? = hostResult {
        check(true, "rate-limited viewer gets HostPreamble status 3")
    } else { check(false, "rate limit: viewer \(String(describing: viewerResult)), host \(String(describing: hostResult))") }
    admission = (0, 0)

    // 4. A v1 viewer (54-byte GLD1 ClientHandshake) gets 70 bytes "GLD1" + version 2.
    let v1 = NWConnection(host: "127.0.0.1", port: port, using: .tcp)
    var v1Reply: Data?
    let v1Done = DispatchSemaphore(value: 0)
    v1.stateUpdateHandler = { st in
        if case .ready = st {
            var hs = Data("GLD1".utf8); hs.append(contentsOf: [1, 0]); hs.append(Data(count: 48))
            v1.send(content: hs, completion: .contentProcessed { _ in })
            v1.receive(minimumIncompleteLength: 70, maximumLength: 70) { d, _, _, _ in v1Reply = d; v1Done.signal() }
        }
    }
    v1.start(queue: DispatchQueue(label: "selftest.v1"))
    _ = v1Done.wait(timeout: .now() + 15)
    _ = hostDone.wait(timeout: .now() + 15)
    var hostSaysV1 = false
    if case .failure(SecureChannel.HandshakeFailure.v1Viewer)? = hostResult { hostSaysV1 = true }
    check(v1Reply?.count == 70 && v1Reply?.prefix(6).hex == "474c44310200" && hostSaysV1, "v1 viewer is told “version 2” and logged as v1")
    v1.cancel()
    listener.cancel()
}

func controlSocketTests() throws {
    print("control socket:")
    let path = NSTemporaryDirectory() + "glide-selftest-\(getpid()).sock"
    let fdsBefore = openFDCount()
    let oldMask = umask(0o022)
    let server = ControlServer(path: path) { line, c in
        if line == "ping" { c.send("pong") } else if line == "multi" { c.send("a"); c.send("b\nc"); c.send("end") }
    }
    try server.start()
    let maskAfter = umask(oldMask)
    check(maskAfter == 0o022, "start() leaves the process umask alone")
    var st = stat()
    stat(path, &st)
    check(st.st_mode & 0o777 == 0o600, "socket is 0600")
    var lst = stat()
    check(stat(server.lockPath, &lst) == 0 && lst.st_mode & 0o777 == 0o600, "lockfile is held, 0600")
    let c = try ControlClient(path: path)
    c.send("ping")
    check(c.readLine() == "pong", "same-user client passes getpeereid; request/reply")
    c.send("multi")
    check([c.readLine(), c.readLine(), c.readLine()] == ["a", "b c", "end"], "multi-line reply, newlines escaped")
    c.close()

    // Peer credentials: a same-user socket passes, anything getpeereid can't vouch for fails.
    var sp: [Int32] = [-1, -1]
    socketpair(AF_UNIX, SOCK_STREAM, 0, &sp)
    var pp: [Int32] = [-1, -1]
    pipe(&pp)
    check(ControlServer.peerIsSameUser(sp[0]) && !ControlServer.peerIsSameUser(pp[0]) && !ControlServer.peerIsSameUser(-1),
          "getpeereid: same-user peer accepted, non-socket / failed lookup refused")
    for f in sp + pp { close(f) }

    // A second server (even several racing) can't take or unlink the live socket.
    stat(path, &st)
    let second = ControlServer(path: path) { _, _ in }
    var inUse = false
    do { try second.start() } catch ControlError.inUse { inUse = true }
    var st2 = stat()
    check(inUse && stat(path, &st2) == 0 && st2.st_ino == st.st_ino, "a second server is refused (lock) and leaves the live socket in place")
    let racers = (0..<8).map { _ in ControlServer(path: path) { _, _ in } }
    let wins = Counter()
    DispatchQueue.concurrentPerform(iterations: racers.count) { i in if (try? racers[i].start()) != nil { wins.bump() } }
    stat(path, &st2)
    let c2 = try ControlClient(path: path)
    c2.send("ping")
    check(wins.value == 0 && st2.st_ino == st.st_ino && c2.readLine() == "pong", "8 concurrent starts all refused; the first server still serves")
    c2.close()
    second.stop()  // never started: a no-op that mustn't unlink anything
    check(FileManager.default.fileExists(atPath: path), "stop() on a refused server doesn't remove the live socket")

    // ControlClient: close is idempotent and can't close a reused fd number.
    let dc = try ControlClient(path: path)
    dc.close()
    var reuse: [Int32] = [-1, -1]
    pipe(&reuse)
    dc.close()
    check(fcntl(reuse[0], F_GETFD) != -1 && fcntl(reuse[1], F_GETFD) != -1 && !dc.send("ping") && dc.readLine() == nil,
          "ControlClient double close is safe; send/read after close fail cleanly")
    close(reuse[0]); close(reuse[1])

    server.stop()
    server.stop()
    check(!FileManager.default.fileExists(atPath: path) && FileManager.default.fileExists(atPath: server.lockPath),
          "stop (twice) removes the socket and keeps the (persistent, advisory) lockfile")
    check((try? ControlClient(path: path)) == nil, "nothing answers after stop")
    try second.start()  // refused above: Glide tries again until the one before it has quit
    check((try? ControlClient(path: path)) != nil, "a server that was refused takes the path at a later try")
    second.stop()
    let again = ControlServer(path: path) { line, c in if line == "ping" { c.send("pong") } }
    try again.start()
    let c3 = try ControlClient(path: path)
    c3.send("ping")
    check(c3.readLine() == "pong", "a new server takes the path after stop")
    c3.close()
    again.stop()
    do {
        let scoped = ControlServer(path: path) { _, _ in }
        try scoped.start()
    }
    check(!FileManager.default.fileExists(atPath: path), "deinit stops the server and removes the socket")
    check(abs(openFDCount() - fdsBefore) <= 2, "no fds left behind by start/stop (\(fdsBefore) → \(openFDCount()))")

    try controlSocketFDLeakTest(path)
    try controlSocketStalledWatcherTest(path)
    try controlSocketWatcherDedupTest(path)
    try controlSocketClientCapTest(path)
    try controlSocketColdRaceTest(path)
    try controlSocketLockfileTest(path)
    try controlSocketReplacedFolderTest()
    try controlSocketProbeTest(path)
    controlSocketTimeoutTest()
    try controlClientCloseDuringSendTest(path)
    unlink(path + ".lock")
}

/// Racing starts on a path nobody serves yet (a stale socket file is left there): exactly one
/// wins each round, and the losers' stale-socket handling never removes the winner's socket.
private func controlSocketColdRaceTest(_ base: String) throws {
    let path = base + "-race"
    defer { unlink(path); unlink(path + ".lock") }
    var ok = true
    for round in 0..<5 {
        unlink(path)
        let stale = bindRaw(path)
        close(stale)  // a socket file nobody listens on
        let racers = (0..<8).map { _ in ControlServer(path: path) { line, c in if line == "ping" { c.send("pong") } } }
        let wins = Counter()
        DispatchQueue.concurrentPerform(iterations: racers.count) { i in if (try? racers[i].start()) != nil { wins.bump() } }
        let c = try? ControlClient(path: path)
        c?.send("ping")
        let pong = c.map { readLine($0, within: 3) == "pong" } ?? false
        c?.close()
        if wins.value != 1 || !pong { ok = false; check(false, "cold race round \(round): \(wins.value) winners, served: \(pong)") }
        for r in racers { r.stop() }
    }
    check(ok, "8 concurrent cold starts over a stale socket: exactly one wins and serves (5 rounds)")
}

/// The lockfile is never unlinked: a pre-existing one (even without owner write) is used as it
/// is and left alone on stop; one we create is 0600 whatever the umask; a symlink is refused.
private func controlSocketLockfileTest(_ base: String) throws {
    let path = base + "-lk"
    let lock = path + ".lock"
    unlink(path); unlink(lock)
    defer { unlink(path); unlink(lock) }
    let content = "operator's file\n"
    FileManager.default.createFile(atPath: lock, contents: Data(content.utf8), attributes: [.posixPermissions: 0o400])
    var before = stat()
    lstat(lock, &before)
    let s = ControlServer(path: path) { _, _ in }
    var started = true
    do { try s.start() } catch { started = false; check(false, "start over a 0400 lockfile: \(error)") }
    check(started, "a pre-existing lockfile without owner write doesn't block start")
    let second = ControlServer(path: path) { _, _ in }
    var inUse = false
    do { try second.start() } catch ControlError.inUse { inUse = true } catch {}
    check(inUse, "the pre-existing lockfile still excludes a second server")
    s.stop()
    var after = stat()
    check(lstat(lock, &after) == 0 && after.st_ino == before.st_ino && after.st_mode & 0o777 == 0o400
          && (try? String(contentsOfFile: lock, encoding: .utf8)) == content,
          "stop leaves a pre-existing lockfile alone (same inode, mode and contents)")
    let again = ControlServer(path: path) { _, _ in }
    started = true
    do { try again.start() } catch { started = false }
    check(started, "a restart reuses the leftover lockfile")
    again.stop()

    unlink(lock)
    let oldMask = umask(0o277)
    let u = ControlServer(path: path) { _, _ in }
    do { try u.start() } catch { check(false, "start under umask 0277: \(error)") }
    umask(oldMask)
    var st = stat()
    check(stat(lock, &st) == 0 && st.st_mode & 0o777 == 0o600, "a lockfile created under umask 0277 is still 0600")
    u.stop()

    unlink(lock)
    symlink(NSTemporaryDirectory() + "glide-selftest-\(getpid())-nowhere", lock)
    let sym = ControlServer(path: path) { _, _ in }
    var refused = false
    do { try sym.start() } catch { refused = true }
    var ls = stat()
    check(refused && lstat(lock, &ls) == 0 && ls.st_mode & S_IFMT == S_IFLNK && !FileManager.default.fileExists(atPath: path),
          "a symlinked lockfile is refused and left in place")
}

/// The runtime folder replaced under a running server: the old server's stop must not remove the
/// new server's socket or lockfile.
private func controlSocketReplacedFolderTest() throws {
    let dir = NSTemporaryDirectory() + "glide-selftest-\(getpid())-dir"
    let old = dir + ".old"
    try? FileManager.default.removeItem(atPath: dir)
    try? FileManager.default.removeItem(atPath: old)
    defer { try? FileManager.default.removeItem(atPath: dir); try? FileManager.default.removeItem(atPath: old) }
    let path = dir + "/c.sock"
    mkdir(dir, 0o700)
    let first = ControlServer(path: path) { _, _ in }
    try first.start()
    rename(dir, old)
    let second = ControlServer(path: path) { line, c in if line == "ping" { c.send("pong") } }
    try second.start()
    first.stop()
    let c = try? ControlClient(path: path)
    c?.send("ping")
    let pong = c.map { readLine($0, within: 3) == "pong" } ?? false
    c?.close()
    check(pong && FileManager.default.fileExists(atPath: second.lockPath),
          "after the folder is replaced, the old server's stop leaves the new server's socket and lockfile")
    second.stop()
}

/// Only "nothing there" / "nothing listening" counts as stale. Any other probe error fails
/// startup and leaves the existing socket alone.
private func controlSocketProbeTest(_ base: String) throws {
    let path = base + "-pr"
    unlink(path); unlink(path + ".lock")
    defer { unlink(path); unlink(path + ".lock") }
    check(ControlServer.probe(path) == .stale, "probe: a missing path is stale")
    close(bindRaw(path))
    check(ControlServer.probe(path) == .stale, "probe: a socket nobody listens on is stale")

    var st0 = stat(), st1 = stat()
    lstat(path, &st0)
    for e in [EMFILE, ENFILE, EACCES] {
        let s = ControlServer(path: path, probe: { _ in .failed(e) }) { _, _ in }
        var threw = false
        do { try s.start() } catch ControlError.sys { threw = true } catch {}
        check(threw && lstat(path, &st1) == 0 && st1.st_ino == st0.st_ino,
              "a probe failing with \(String(cString: strerror(e))) fails start and keeps the socket file")
    }
    let live = ControlServer(path: path, probe: { _ in .live }) { _, _ in }
    var inUse = false
    do { try live.start() } catch ControlError.inUse { inUse = true } catch {}
    check(inUse && lstat(path, &st1) == 0 && st1.st_ino == st0.st_ino, "a live probe answer refuses start and keeps the socket file")

    // Real: a listening socket we may not connect to (mode 000 → EACCES) must not be unlinked.
    if geteuid() != 0 {
        unlink(path)
        let l = bindRaw(path)
        listen(l, 4)
        chmod(path, 0)
        lstat(path, &st0)
        check(ControlServer.probe(path) == .failed(EACCES), "probe: a socket we can't connect to is an error, not stale")
        let s = ControlServer(path: path) { _, _ in }
        var failed = false
        do { try s.start() } catch { failed = true }
        check(failed && lstat(path, &st1) == 0 && st1.st_ino == st0.st_ino, "an EACCES probe fails start without unlinking the live socket")
        close(l)
    }

    unlink(path)
    close(bindRaw(path))
    let fresh = ControlServer(path: path) { line, c in if line == "ping" { c.send("pong") } }
    try fresh.start()
    let c = try ControlClient(path: path)
    c.send("ping")
    check(readLine(c, within: 3) == "pong", "a stale socket file is replaced")
    c.close()
    fresh.stop()
}

/// SO_SNDTIMEO: any positive timeout is a nonzero timeval (zero means "block forever"), and a
/// socket the option can't be set on is reported.
private func controlSocketTimeoutTest() {
    let tiny = ControlServer.sendTimeval(1e-7)
    check(tiny != nil && tiny!.tv_sec == 0 && tiny!.tv_usec >= 1, "a sub-µs send timeout clamps to a nonzero timeval")
    let t = ControlServer.sendTimeval(2.5)
    check(t?.tv_sec == 2 && t?.tv_usec == 500_000, "2.5 s → 2 s 500000 µs")
    check(ControlServer.sendTimeval(0) == nil && ControlServer.sendTimeval(-1) == nil && ControlServer.sendTimeval(.nan) == nil,
          "zero / negative / NaN mean no timeout")
    let huge = ControlServer.sendTimeval(.infinity)
    check(huge != nil && huge!.tv_sec > 0 && huge!.tv_usec >= 0 && huge!.tv_usec < 1_000_000, "an infinite timeout is capped, not overflowed")
    var sp: [Int32] = [-1, -1]
    socketpair(AF_UNIX, SOCK_STREAM, 0, &sp)
    var got = timeval(), len = socklen_t(MemoryLayout<timeval>.size)
    let set = ControlServer.configureClientSocket(sp[0], sendTimeout: 1e-7)
    getsockopt(sp[0], SOL_SOCKET, SO_SNDTIMEO, &got, &len)
    check(set && (got.tv_sec != 0 || got.tv_usec != 0), "a sub-µs timeout is applied as nonzero (\(got.tv_sec) s \(got.tv_usec) µs)")
    for f in sp { close(f) }
    var pp: [Int32] = [-1, -1]
    pipe(&pp)
    check(!ControlServer.configureClientSocket(pp[0], sendTimeout: 1), "configureClientSocket reports a failed setsockopt")
    for f in pp { close(f) }
}

/// `close()` while another thread is blocked mid-`send` (after a partial write): the send fails at
/// once and its retry can't write into a descriptor number reused after the close.
private func controlClientCloseDuringSendTest(_ base: String) throws {
    let path = base + "-cs"
    let hold = DispatchSemaphore(value: 0)
    let server = ControlServer(path: path) { line, _ in if line == "hold" { _ = hold.wait(timeout: .now() + 10) } }
    try server.start()
    defer { hold.signal(); server.stop(); unlink(path + ".lock") }
    let c = try ControlClient(path: path)
    c.send("hold")
    usleep(100_000)  // the server sits in the handler and stops reading
    let result = Box<Bool?>(nil)
    let done = DispatchSemaphore(value: 0)
    let big = String(repeating: "z", count: 4 << 20)
    Thread.detachNewThread { result.value = c.send(big); done.signal() }
    usleep(300_000)  // the write fills the socket buffer and blocks
    let t0 = Date()
    c.close()
    var sp: [Int32] = [-1, -1]
    socketpair(AF_UNIX, SOCK_STREAM, 0, &sp)  // likely takes the number close() would have freed
    defer { for f in sp { close(f) } }
    let finished = done.wait(timeout: .now() + 3) == .success
    let took = Date().timeIntervalSince(t0)
    _ = fcntl(sp[1], F_SETFL, fcntl(sp[1], F_GETFL) | O_NONBLOCK)
    var b = [UInt8](repeating: 0, count: 16)
    let n = read(sp[1], &b, b.count)
    check(finished && result.value == false && took < 2, "close() during a blocked send fails it at once (\(String(format: "%.2f", took)) s)")
    check(n < 0, "a send interrupted by close() never writes into a reused descriptor (\(n) stray bytes)")
}

/// 150 clients that ask for a long reply (or watch) and hang up without reading: every failed
/// write must free the client's fd (it used to leak one per client).
private func controlSocketFDLeakTest(_ path: String) throws {
    let watchers = ControlWatchers()
    let server = ControlServer(path: path) { line, c in
        if line == "spam" { for _ in 0..<64 { if !c.send(String(repeating: "x", count: 1024)) { break } } }
        if line == "wait" { watchers.add(c); c.send("ok") }
    }
    try server.start()
    defer { server.stop() }
    let before = openFDCount()
    for i in 0..<150 {
        let fd = rawConnect(path)
        guard fd >= 0 else { check(false, "connect #\(i)"); return }
        let msg = i % 2 == 0 ? "spam\n" : "wait\n"
        _ = msg.withCString { write(fd, $0, strlen($0)) }
        if i % 2 == 1 { usleep(2_000) }  // let the server register the watcher before the hang-up
        close(fd)
        if i % 10 == 9 { for _ in 0..<4 { watchers.broadcast(String(repeating: "e", count: 4096)) } }
    }
    for _ in 0..<4 { watchers.broadcast("event") }
    check(waitUntil(5) { server.activeClients == 0 }, "every dropped client's thread ends (\(server.activeClients) left)")
    let after = openFDCount()
    check(after - before <= 4, "150 dropped clients leak no fds (\(before) → \(after))")
    check(watchers.count == 0, "dropped watchers are pruned")
}

/// A `wait` watcher that never reads costs one send timeout, then is dropped; a healthy watcher
/// keeps getting every event.
private func controlSocketStalledWatcherTest(_ path: String) throws {
    let watchers = ControlWatchers()
    let server = ControlServer(path: path, sendTimeout: 0.3) { line, c in
        if line == "wait" { watchers.add(c); c.send("ok") }
    }
    try server.start()
    defer { server.stop() }
    let stalled = rawConnect(path, rcvbuf: 1024)
    _ = "wait\n".withCString { write(stalled, $0, strlen($0)) }
    defer { close(stalled) }
    let healthy = try ControlClient(path: path)
    defer { healthy.close() }  // also wakes a reader thread left blocked by a failed check
    healthy.send("wait")
    check(readLine(healthy, within: 3) == "ok", "healthy watcher registered")
    check(waitUntil(2) { watchers.count == 2 }, "both watchers registered")
    let got = Counter()
    let readerDone = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
        while let l = healthy.readLine() { if l.hasPrefix("event ") { got.bump() }; if l == "event last" { break } }
        readerDone.signal()
    }
    let payload = String(repeating: "p", count: 512)
    let t0 = Date()
    // On its own thread with a deadline, so a regression fails fast instead of hanging CI (the
    // deferred close of the stalled socket then unblocks the broadcast).
    let sent = finishes(within: 5) {
        for i in 0..<200 { watchers.broadcast("event \(i) \(payload)") }
        watchers.broadcast("event last")
    }
    let took = Date().timeIntervalSince(t0)
    check(sent && took < 3, "200 broadcasts past a stalled watcher return in bounded time (\(String(format: "%.2f", took)) s)")
    guard sent else { return }
    check(readerDone.wait(timeout: .now() + 5) == .success && got.value == 201, "the healthy watcher got all 201 events (\(got.value))")
    check(watchers.count == 1, "the stalled watcher was dropped")
}

/// `wait` twice from one client: one watcher entry, one line per event.
private func controlSocketWatcherDedupTest(_ path: String) throws {
    let watchers = ControlWatchers()
    let server = ControlServer(path: path) { line, c in
        if line == "wait" { c.send("watching \(watchers.add(c))") }
        if line == "ping" { c.send("pong") }
    }
    try server.start()
    defer { server.stop() }
    let c = try ControlClient(path: path)
    c.send("wait")
    c.send("wait")
    check(c.readLine() == "watching true" && c.readLine() == "watching false" && watchers.count == 1, "a repeated wait doesn't add a second watcher")
    watchers.broadcast("event 1")
    c.send("ping")
    check([c.readLine(), c.readLine()] == ["event 1", "pong"], "one broadcast line per event, not two")
    c.close()
}

/// Past `maxClients` connections are closed unread instead of getting a thread each.
private func controlSocketClientCapTest(_ path: String) throws {
    let server = ControlServer(path: path) { line, c in if line == "ping" { c.send("pong") } }
    try server.start()
    defer { server.stop() }
    var held: [Int32] = []
    defer { for f in held { close(f) } }
    for _ in 0..<ControlServer.maxClients {
        let n = server.activeClients
        held.append(rawConnect(path, rcvTimeout: 2))
        _ = waitUntil(2) { server.activeClients == n + 1 }
    }
    check(server.activeClients == ControlServer.maxClients, "\(ControlServer.maxClients) clients served")
    var refused = 0
    for _ in 0..<8 {
        let f = rawConnect(path, rcvTimeout: 2)
        if f < 0 { refused += 1; continue }  // a full backlog refusing outright is fine too
        var b: UInt8 = 0
        if read(f, &b, 1) == 0 { refused += 1 }
        close(f)
    }
    check(refused == 8 && server.activeClients == ControlServer.maxClients, "connections past the cap are closed unread (\(refused)/8)")
    for f in held { close(f) }
    held = []
    check(waitUntil(3) { server.activeClients == 0 }, "slots free up when clients hang up")
    let c = try ControlClient(path: path)
    c.send("ping")
    check(c.readLine() == "pong", "a new client is served after the flood")
    c.close()
}

private final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    func bump() { lock.lock(); n += 1; lock.unlock() }
    var value: Int { lock.lock(); defer { lock.unlock() }; return n }
}

private final class Box<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var v: T
    init(_ v: T) { self.v = v }
    var value: T {
        get { lock.lock(); defer { lock.unlock() }; return v }
        set { lock.lock(); v = newValue; lock.unlock() }
    }
}

/// Runs `body` on its own thread; false if it didn't finish within `seconds` (it's left running).
private func finishes(within seconds: TimeInterval, _ body: @escaping () -> Void) -> Bool {
    let done = DispatchSemaphore(value: 0)
    Thread.detachNewThread { body(); done.signal() }
    return done.wait(timeout: .now() + seconds) == .success
}

/// `c.readLine()` with a deadline: on timeout the client is closed (which wakes the read) and nil
/// is returned, so a missing reply fails the check instead of hanging the run.
private func readLine(_ c: ControlClient, within seconds: TimeInterval) -> String? {
    let line = Box<String?>(nil)
    if finishes(within: seconds, { line.value = c.readLine() }) { return line.value }
    c.close()
    return nil
}

/// A bound (not listening) Unix socket at `path`; the caller closes it.
private func bindRaw(_ path: String) -> Int32 {
    let s = socket(AF_UNIX, SOCK_STREAM, 0)
    guard s >= 0 else { return -1 }
    var a = sockaddr_un()
    a.sun_family = sa_family_t(AF_UNIX)
    let bytes = Array(path.utf8)
    withUnsafeMutableBytes(of: &a.sun_path) { p in for (i, b) in bytes.enumerated() { p[i] = b }; p[bytes.count] = 0 }
    _ = withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(s, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
    return s
}

private func openFDCount() -> Int { (try? FileManager.default.contentsOfDirectory(atPath: "/dev/fd").count) ?? -1 }

/// A raw client socket (the tests need to shape its buffers and hang up without reading).
private func rawConnect(_ path: String, rcvbuf: Int32 = 0, rcvTimeout: Int = 0) -> Int32 {
    let s = socket(AF_UNIX, SOCK_STREAM, 0)
    guard s >= 0 else { return -1 }
    var one: Int32 = 1
    setsockopt(s, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
    if rcvbuf > 0 { var b = rcvbuf; setsockopt(s, SOL_SOCKET, SO_RCVBUF, &b, socklen_t(MemoryLayout<Int32>.size)) }
    if rcvTimeout > 0 { var tv = timeval(tv_sec: rcvTimeout, tv_usec: 0); setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size)) }
    var a = sockaddr_un()
    a.sun_family = sa_family_t(AF_UNIX)
    let bytes = Array(path.utf8)
    withUnsafeMutableBytes(of: &a.sun_path) { p in for (i, b) in bytes.enumerated() { p[i] = b }; p[bytes.count] = 0 }
    let rc = withUnsafePointer(to: &a) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(s, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
    if rc != 0 { close(s); return -1 }
    return s
}
