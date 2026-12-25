import CryptoKit
import Darwin
import Foundation
@_spi(Testing) import GlideCore

// UDP video transport (docs/PROTOCOL.md §9): every entry of docs/udp-vectors.json, then the
// host's sender in a scripted loopback against a fake viewer (simulated time), then the socket.

func udpTests(vectorsDir: URL) throws {
    print("udp video (PROTOCOL.md §9):")
    let raw = try Data(contentsOf: vectorsDir.appendingPathComponent("udp-vectors.json"))
    guard let v = try JSONSerialization.jsonObject(with: raw) as? [String: Any] else { check(false, "udp: vectors parse"); return }
    try udpVectorTests(v)
    try rateVectorTests(vectorsDir)
    rateTests()
    udpSenderTests()
    try udpSocketTests()
    udpConfigTests()
}

private func hx(_ any: Any?) -> Data { Data(hex: any as? String ?? "") ?? Data() }
private func num(_ any: Any?) -> Int { (any as? NSNumber)?.intValue ?? -1 }

private func udpVectorTests(_ v: [String: Any]) throws {
    let c = v["constants"] as? [String: Any] ?? [:]
    check(num(c["cap_bit"]) == 19 && CodecCaps.udpVideo.rawValue == 1 << 19, "udp: caps bit 19")
    check(num(c["version"]) == Int(UdpVideo.version) && num(c["marker"]) == Int(UdpVideo.marker)
          && num(c["header_len"]) == UdpVideo.headerLen && num(c["tag_len"]) == UdpVideo.tagLen
          && num(c["frag_header_len"]) == UdpVideo.fragmentHeaderLen && num(c["max_datagram"]) == Int(UdpVideo.defaultMaxDatagram)
          && num(c["frag_size"]) == UdpVideo.fragmentSize(maxDatagram: 1200)
          && num(c["min_max_datagram"]) == Int(UdpVideo.minMaxDatagram) && num(c["max_max_datagram"]) == Int(UdpVideo.maxMaxDatagram)
          && num(c["max_msg_len"]) == UdpVideo.maxMessageLen && num(c["replay_window"]) == Int(UdpVideo.replayWindow)
          && num(c["max_nack_ranges"]) == UdpVideo.maxNackRanges && num(c["whole_message"]) == Int(UdpVideo.wholeMessage),
          "udp: constants match the vectors")
    let limits = UdpVideoSender.Limits()
    check(UInt64(num(c["probe_setup_ms"])) * 1000 == limits.probeSetupUs && num(c["probe_setup_max"]) == limits.probeSetupMax
          && UInt64(num(c["probe_keepalive_ms"])) * 1000 == limits.probeKeepaliveUs && UInt64(num(c["setup_timeout_ms"])) * 1000 == limits.setupTimeoutUs
          && UInt64(num(c["dead_path_ms"])) * 1000 == limits.deadPathUs,
          "udp: sender timing constants match the vectors")
    check(num(c["no_resync"]) == Int(UdpVideo.noResync) && c["required_timeout_ms"] == nil, "udp: no_resync constant; no required messages any more")

    // TCP messages: decode, the offer's acceptability, re-encode.
    var msgs = 0
    for m in v["messages"] as? [[String: Any]] ?? [] {
        let b = hx(m["bytes"]), f = m["fields"] as? [String: Any] ?? [:]
        let name = m["name"] as? String ?? "?"
        guard let d = try? UdpPathMessage.decode(b) else { check(false, "udp: \(name) \(b.hex) decodes"); continue }
        var ok = d.encoded == b
        switch d {
        case let .offer(ver, port, conn, maxDg, k1, k2):
            ok = ok && name == "UdpOffer" && Int(ver) == num(f["version"]) && Int(port) == num(f["port"]) && Int(conn) == num(f["conn_id"])
                && Int(maxDg) == num(f["max_datagram"]) && k1 == hx(f["key_h2c"]) && k2 == hx(f["key_c2h"])
                && UdpPathMessage.offerAcceptable(d) == (m["acceptable"] as? Bool)
        case let .answer(st, port):
            ok = ok && name == "UdpAnswer" && Int(st) == num(f["status"]) && Int(port) == num(f["port"])
        case let .videoPath(path, epoch, first):
            ok = ok && name == "VideoPath" && Int(path) == num(f["path"]) && Int(epoch) == num(f["epoch"]) && Int(first) == num(f["first_seq"])
        case let .close(epoch, reason):
            ok = ok && name == "UdpClose" && Int(epoch) == num(f["epoch"]) && Int(reason) == num(f["reason"])
        }
        // The same bytes through the session decoders (the host gets UdpAnswer and UdpClose as ClientMessages).
        switch d {
        case .answer, .close: if case .udp(let x)? = try? ClientMessage.decode(b) { ok = ok && x == d } else { ok = false }
        default: if case .udp(let x)? = try? HostMessage.decode(b) { ok = ok && x == d } else { ok = false }
        }
        check(ok, "udp: \(name) \(b.hex.prefix(24))… decodes, re-encodes" + (m["acceptable"] != nil ? ", acceptable=\(m["acceptable"]!)" : ""))
        msgs += 1
    }
    check(msgs == 12, "udp: all 12 message vectors checked (\(msgs))")
    let endNoEpoch = UdpPathMessage.videoPath(path: UdpPathMessage.pathTCP, epoch: 0, firstSeq: 0)
    check((try? UdpPathMessage.decode(endNoEpoch.encoded)) == endNoEpoch && (try? UdpPathMessage.decode(Data(hex: "b201000000000000")!)) == nil,
          "udp: VideoPath(0, 0, 0) ends a path with no epoch; VideoPath(1) with epoch 0 is still invalid")
    for m in v["bad_messages"] as? [[String: Any]] ?? [] {
        check((try? UdpPathMessage.decode(hx(m["bytes"]))) == nil, "udp: bad \(m["name"] ?? "?") rejected: \(m["why"] ?? "?")")
    }

    // Fragmentation at frag_size 16.
    if let fr = v["fragmentation"] as? [String: Any] {
        let fs = num(fr["frag_size"]), msg = hx(fr["message"])
        let mine = UdpFragment.fragment(msg, fragSize: fs, flags: UInt8(num(fr["flags"])), epoch: UInt16(num(fr["epoch"])),
                                        msgSeq: UInt32(num(fr["msg_seq"])), sentUs: UInt32(num(fr["sent_us"])))
        let want = (fr["payloads"] as? [String] ?? []).map { Data(hex: $0) ?? Data() }
        check(mine == want, "udp: fragmentation matches (\(want.count) fragments)")
        var joined = Data()
        for p in want { if case let .fragment(f)? = try? UdpPayload.decode(p, fragSize: fs, fromHost: true) { joined.append(f.data) } }
        check(joined == msg, "udp: fragments reassemble")
    }

    // Payloads: decode and re-encode.
    let pay = v["payloads"] as? [String: Any] ?? [:]
    for (k, fromHost, fs) in [("fragment", true, 16), ("fragment_independent", true, 16), ("probe", true, 1151), ("probe_ack", false, 1151),
                              ("feedback", false, 1151), ("feedback_empty", false, 1151), ("feedback_resync", false, 1151)] {
        let b = hx(pay[k])
        let p = try? UdpPayload.decode(b, fragSize: fs, fromHost: fromHost)
        check(p?.encoded == b, "udp: payload \(k) round-trips")
    }
    if case let .feedback(f)? = try? UdpPayload.decode(hx(pay["feedback"]), fragSize: 1151, fromHost: false) {
        check(f.epoch == 1 && f.nextSeq == 3 && f.highestRx == 41 && f.rxPackets == 40 && f.rxBytes == 46000 && f.queueDelayUs == 1500
              && f.nacks == [UdpNack(msgSeq: 3, first: 1, count: 2), UdpNack(msgSeq: 4, first: 0, count: 1)], "udp: feedback fields")
    } else { check(false, "udp: feedback decodes") }
    if case let .feedback(f)? = try? UdpPayload.decode(hx(pay["feedback"]), fragSize: 1151, fromHost: false) {
        check(f.resyncAfter == UdpVideo.noResync, "udp: feedback without a resync request carries 0xFFFFFFFF")
    }
    if case let .feedback(f)? = try? UdpPayload.decode(hx(pay["feedback_resync"]), fragSize: 1151, fromHost: false) {
        check(f.epoch == 2 && f.nextSeq == 9 && f.resyncAfter == 7 && f.nacks.isEmpty, "udp: feedback resync_after fields (\(f.resyncAfter))")
    } else { check(false, "udp: feedback_resync decodes") }
    if case let .fragment(f)? = try? UdpPayload.decode(hx(pay["fragment_independent"]), fragSize: 16, fromHost: true) {
        check(f.flags == UdpFragment.retransmit | UdpFragment.independent, "udp: independent + retransmission flags")
    } else { check(false, "udp: fragment_independent decodes") }

    // Datagrams: seal to the same bytes, open back.
    for d in v["datagrams"] as? [[String: Any]] ?? [] {
        let key = SymmetricKey(data: hx(d["key"])), payload = hx(d["payload"]), bytes = hx(d["bytes"])
        let conn = UInt32(num(d["conn_id"])), seq = UInt64(num(d["seq"]))
        let sealed = UdpDatagram.seal(key: key, connId: conn, seq: seq, payload: payload)
        let opened = UdpDatagram.open(key: key, bytes)
        check(sealed == bytes && opened?.connId == conn && opened?.seq == seq && opened?.payload == payload,
              "udp: datagram \(d["dir"] ?? "?") seq \(seq) seals and opens")
    }
    for d in v["bad_datagrams"] as? [[String: Any]] ?? [] {
        check(UdpDatagram.open(key: SymmetricKey(data: hx(d["key"])), hx(d["bytes"])) == nil, "udp: bad datagram dropped: \(d["why"] ?? "?")")
    }
    for p in v["bad_payloads"] as? [[String: Any]] ?? [] {
        check((try? UdpPayload.decode(hx(p["bytes"]), fragSize: num(p["frag_size"]), fromHost: p["from_host"] as? Bool ?? true)) == nil,
              "udp: bad payload dropped: \(p["why"] ?? "?")")
    }

    // Replay window.
    if let r = v["replay"] as? [String: Any] {
        var w = UdpReplayWindow()
        var got: [Bool] = []
        for s in r["seqs"] as? [NSNumber] ?? [] {
            let ok = w.check(s.uint64Value)
            got.append(ok)
            if ok { w.update(s.uint64Value) }
        }
        check(got == (r["accepted"] as? [Bool] ?? []), "udp: replay window cases \(got)")
    }

    // The viewer's NACK rule and deadline (the fake viewer below uses the same code).
    for n in v["nack"] as? [[String: Any]] ?? [] {
        let arr = (n["arrivals"] as? [[NSNumber]] ?? []).map { a in (t: a[0].intValue, seq: a[1].uint32Value, idx: a[2].intValue, count: a[3].intValue) }
        let srtt = (n["srtt_ms"] as? NSNumber)?.intValue
        let want = (n["ranges"] as? [[NSNumber]] ?? []).map { UdpNack(msgSeq: $0[0].uint32Value, first: $0[1].uint16Value, count: $0[2].uint16Value) }
        check(FakeViewer.missingRanges(arr, nowMs: num(n["now_ms"]), srttMs: srtt) == want, "udp: NACK rule: \(n["name"] ?? "?")")
    }
    for a in v["abandon"] as? [[String: Any]] ?? [] {
        let arr = (a["arrivals"] as? [[NSNumber]] ?? []).map { x in
            (t: x[0].intValue, seq: x[1].uint32Value, idx: x[2].intValue, count: x[3].intValue, retransmit: x.count > 4 && x[4].intValue != 0)
        }
        let want = (a["abandoned"] as? [NSNumber] ?? []).map(\.uint32Value)
        check(FakeViewer.abandoned(arr, nowMs: num(a["now_ms"]), srttMs: (a["srtt_ms"] as? NSNumber)?.intValue) == want, "udp: abandon rule: \(a["name"] ?? "?")")
    }
    for d in v["deadline"] as? [[String: Any]] ?? [] {
        let s = (d["srtt_ms"] as? NSNumber)?.intValue
        check(FakeViewer.deadlineMs(s) == num(d["deadline_ms"]), "udp: deadline for srtt \(s.map(String.init) ?? "none")")
    }
}

/// A scripted viewer: opens the host's datagrams, keeps fragments per message, answers probes and
/// sends Feedback with the NACK rule of §9.4 (as tools/glide_udp.py `missing_ranges`).
private final class FakeViewer {
    typealias Arrival = (t: Int, seq: UInt32, idx: Int, count: Int)
    let connId: UInt32
    let keyH2C: SymmetricKey, keyC2H: SymmetricKey
    var txSeq: UInt64 = 0
    var replay = UdpReplayWindow()
    var highestRx: UInt64 = 0
    var rxPackets: UInt32 = 0, rxBytes: UInt32 = 0
    var epoch: UInt16 = 1
    var nextSeq: UInt32 = 0
    var frags: [UInt32: [Int: Data]] = [:]
    var counts: [UInt32: Int] = [:]
    var flags: [UInt32: UInt8] = [:]
    var delivered: [Data] = []
    var retransmitted: [(seq: UInt32, idx: Int)] = []
    var arrivals: [Arrival] = []
    var queueDelayUs: UInt32 = 0
    var resyncAfter = UdpVideo.noResync
    let peer = UdpPeer.make(ip: "192.0.2.10", port: 50000, family: AF_INET6)!

    init(connId: UInt32, keyH2C: Data, keyC2H: Data) {
        self.connId = connId
        self.keyH2C = SymmetricKey(data: keyH2C)
        self.keyC2H = SymmetricKey(data: keyC2H)
    }

    func seal(_ p: UdpPayload) -> Data {
        defer { txSeq += 1 }
        return UdpDatagram.seal(key: keyC2H, connId: connId, seq: txSeq, payload: p.encoded)
    }

    /// Returns replies (ProbeAcks).
    @discardableResult
    func receive(_ dg: Data, nowMs: Int) -> [Data] {
        guard let (_, seq, pt) = UdpDatagram.open(key: keyH2C, dg), replay.check(seq) else { return [] }
        replay.update(seq)
        highestRx = max(highestRx, seq)
        rxPackets &+= 1
        rxBytes &+= UInt32(dg.count)
        guard let p = try? UdpPayload.decode(pt, fragSize: UdpVideo.fragmentSize(maxDatagram: 1200), fromHost: true) else { return [] }
        switch p {
        case let .probe(id, t): return [seal(.probeAck(id: id, sentUs: t))]
        case let .fragment(f):
            guard f.epoch == epoch, f.msgSeq >= nextSeq else { return [] }
            if f.flags & UdpFragment.retransmit != 0 { retransmitted.append((f.msgSeq, Int(f.fragIndex))) }
            frags[f.msgSeq, default: [:]][Int(f.fragIndex)] = f.data
            counts[f.msgSeq] = Int(f.fragCount)
            flags[f.msgSeq] = f.flags & UdpFragment.consistentMask
            arrivals.append((nowMs, f.msgSeq, Int(f.fragIndex), Int(f.fragCount)))
            while let n = counts[nextSeq], let got = frags[nextSeq], got.count == n {
                delivered.append((0..<n).reduce(into: Data()) { $0.append(got[$1]!) })
                frags[nextSeq] = nil; counts[nextSeq] = nil
                nextSeq += 1
            }
            arrivals.removeAll { $0.seq < nextSeq }
            return []
        default: return []
        }
    }

    func feedback(nowMs: Int, srttMs: Int?, nacks: [UdpNack]? = nil, nextSeq ack: UInt32? = nil, highestRx hi: UInt64? = nil, rxPackets rp: UInt32? = nil) -> Data {
        let n = nacks ?? FakeViewer.missingRanges(arrivals, nowMs: nowMs, srttMs: srttMs, nextSeq: nextSeq)
        return seal(.feedback(UdpFeedback(epoch: epoch, nextSeq: ack ?? nextSeq, highestRx: hi ?? highestRx, rxPackets: rp ?? rxPackets, rxBytes: rxBytes,
                                          queueDelayUs: queueDelayUs, resyncAfter: resyncAfter, nacks: Array(n.prefix(UdpVideo.maxNackRanges)))))
    }

    static func srttOrDefault(_ s: Int?) -> Int { s ?? 40 }
    static func deadlineMs(_ s: Int?) -> Int { min(max(4 * srttOrDefault(s) + 20, 40), min(max(srttOrDefault(s) * 3 / 2 + 40, 250), 800)) }

    /// tools/glide_udp.py `missing_ranges`.
    static func missingRanges(_ arrivals: [Arrival], nowMs: Int, srttMs: Int?, nextSeq: UInt32 = 0) -> [UdpNack] {
        struct Key: Hashable { let s: UInt32; let i: Int? }
        var got: [UInt32: Set<Int>] = [:], counts: [UInt32: Int] = [:]
        var firstLater: [Key: Int] = [:]
        var lastArrival: Int?
        for a in arrivals {
            // A message whose first fragment arrives after a later message's: every hole of it,
            // its tail included, was revealed back then.
            if got[a.seq] == nil, let t = firstLater[Key(s: a.seq, i: nil)] {
                for i in 0..<a.count { firstLater[Key(s: a.seq, i: i)] = t }
            }
            counts[a.seq] = a.count
            got[a.seq, default: []].insert(a.idx)
            lastArrival = max(lastArrival ?? a.t, a.t)
            for s in got.keys {
                let hi = s == a.seq ? a.idx : (s < a.seq ? counts[s]! : 0)
                for i in 0..<max(hi, 0) where !got[s]!.contains(i) { if firstLater[Key(s: s, i: i)] == nil { firstLater[Key(s: s, i: i)] = a.t } }
            }
            if nextSeq < a.seq { for s in nextSeq..<a.seq where got[s] == nil { if firstLater[Key(s: s, i: nil)] == nil { firstLater[Key(s: s, i: nil)] = a.t } } }
        }
        let tail = max(srttOrDefault(srttMs), 5)
        var missing = Set<Key>(), whole = Set<UInt32>()
        for (k, t) in firstLater {
            if let i = k.i { if !got[k.s]!.contains(i) && nowMs - t >= 2 { missing.insert(k) } }
            else if got[k.s] == nil && nowMs - t >= 2 { whole.insert(k.s) }
        }
        if let last = lastArrival, nowMs - last >= tail {
            for (s, g) in got { for i in 0..<counts[s]! where !g.contains(i) { missing.insert(Key(s: s, i: i)) } }
        }
        var ranges: [UdpNack] = []
        for k in missing.sorted(by: { ($0.s, $0.i!) < ($1.s, $1.i!) }) {
            if let l = ranges.last, l.msgSeq == k.s, Int(l.first) + Int(l.count) == k.i! { ranges[ranges.count - 1].count += 1 }
            else { ranges.append(UdpNack(msgSeq: k.s, first: UInt16(k.i!), count: 1)) }
        }
        ranges += whole.map { UdpNack(msgSeq: $0, first: 0, count: UdpVideo.wholeMessage) }
        return Array(ranges.sorted { ($0.msgSeq, $0.first, $0.count) < ($1.msgSeq, $1.first, $1.count) }.prefix(UdpVideo.maxNackRanges))
    }

    /// tools/glide_udp.py `abandoned`: the deadline clock (§9.3). A clock started only by silence
    /// is withdrawn when a first-pass fragment arrives above every index seen for the message;
    /// abandoning is final.
    static func abandoned(_ arrivals: [(t: Int, seq: UInt32, idx: Int, count: Int, retransmit: Bool)], nowMs: Int, srttMs: Int?, nextSeq: UInt32 = 0) -> [UInt32] {
        let tail = max(srttOrDefault(srttMs), 5), dl = deadlineMs(srttMs)
        var got: [UInt32: Set<Int>] = [:], counts: [UInt32: Int] = [:]
        var hard: [UInt32: Int] = [:], quiet: [UInt32: Int] = [:], dead = Set<UInt32>()
        func complete(_ s: UInt32) -> Bool { got[s].map { $0.count == counts[s] } ?? false }
        func expire(_ t: Int) {
            for s in Set(hard.keys).union(quiet.keys) where !dead.contains(s) && !complete(s) {
                if let start = [hard[s], quiet[s]].compactMap({ $0 }).min(), start + dl <= t { dead.insert(s) }
            }
        }
        func silence(after last: Int) { for s in got.keys where quiet[s] == nil { quiet[s] = last + tail } }
        var last: Int?
        for a in arrivals {
            if let l = last, a.t - l > tail { silence(after: l) }
            expire(a.t)
            if dead.contains(a.seq) { last = a.t; continue }
            if !a.retransmit, let g = got[a.seq], let top = g.max(), a.idx > top { quiet[a.seq] = nil }  // first pass still arriving
            counts[a.seq] = a.count
            got[a.seq, default: []].insert(a.idx)
            if a.idx == a.count - 1 { hard[a.seq] = min(hard[a.seq] ?? a.t, a.t) }
            if nextSeq < a.seq { for s in nextSeq..<a.seq { hard[s] = min(hard[s] ?? a.t, a.t) } }
            last = a.t
        }
        if let l = last, nowMs - l >= tail { silence(after: l) }
        expire(nowMs)
        guard let newest = arrivals.map(\.seq).max(), newest >= nextSeq else { return [] }
        return (nextSeq...newest).filter { dead.contains($0) }
    }
}

/// The datagrams' fragments (opened with the viewer's H2C key).
private func fragments(_ dgs: [(data: Data, to: UdpPeer)], _ v: FakeViewer) -> [UdpFragment] {
    dgs.compactMap { UdpDatagram.open(key: v.keyH2C, $0.data) }.compactMap { o -> UdpFragment? in
        if case let .fragment(f)? = try? UdpPayload.decode(o.payload, fragSize: 1151, fromHost: true) { return f }
        return nil
    }
}

/// A sender and fake viewer with the path up and streaming epoch 1, at `t` µs (srtt 2 ms).
private func streamingPair(ceiling: Int = 50_000_000, limits: UdpVideoSender.Limits = .init(), at t: inout UInt64) -> (UdpVideoSender, FakeViewer) {
    let k1 = UdpVideoSender.randomKey(), k2 = UdpVideoSender.randomKey()
    let dest = UdpPeer.make(ip: "192.0.2.10", port: 50000, family: AF_INET6)!
    let s = UdpVideoSender(connId: 0x1234_5678, keyH2C: k1, keyC2H: k2, destination: dest, ceilingBps: ceiling, nowUs: t, limits: limits)
    let v = FakeViewer(connId: 0x1234_5678, keyH2C: k1, keyC2H: k2)
    for d in s.poll(nowUs: t).datagrams { for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t + 2000) } }
    t += 2000
    _ = s.poll(nowUs: t)
    s.startRate(ceiling: ceiling, known: nil)
    s.beginEpoch(1, nowUs: t)
    return (s, v)
}

/// `ms` in which what the sender lets out arrives at once, or `perMs` bytes of it, with a Feedback every 10 ms that asks for
/// nothing again. `each` runs before every poll, with the ms and `t`. What left, and what the sender said.
private func run(_ s: UdpVideoSender, _ v: FakeViewer, at t: inout UInt64, ms: Int, nextSeq: UInt32? = nil, perMs: Int = .max,
                 each: (Int, UInt64) -> Bool = { _, _ in true }) -> (bytes: Int, events: [UdpSenderEvent]) {
    var bytes = 0, events: [UdpSenderEvent] = [], line: [Data] = []
    for i in 0 ..< ms where each(i, t) {
        if i % 10 == 9 { s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: [], nextSeq: nextSeq), from: v.peer, nowUs: t) }
        let o = s.poll(nowUs: t)
        events += o.events
        bytes += o.datagrams.reduce(0) { $0 + $1.data.count }
        line += o.datagrams.map(\.data)
        var left = perMs
        while left > 0, !line.isEmpty {
            let d = line.removeFirst()
            left -= d.count
            for r in v.receive(d, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t) }
        }
        t += 1000
    }
    return (bytes, events)
}

private func failure(_ ev: [UdpSenderEvent]) -> String? {
    for e in ev { if case let .failed(w) = e { return w } }
    return nil
}

/// docs/rate-vectors.json: every row is one look at a line, and what the host has to do then. The Windows
/// and Linux host made them (windows/src/udp/rate.rs).
private func rateVectorTests(_ dir: URL) throws {
    let raw = try Data(contentsOf: dir.appendingPathComponent("rate-vectors.json"))
    let cases = (try JSONSerialization.jsonObject(with: raw) as? [String: Any])?["cases"] as? [[String: Any]] ?? []
    check(cases.count >= 6, "udp rate: vectors parse")
    for c in cases {
        let ceiling = num(c["ceiling"])
        let known = (c["known"] as? [String: Any]).map {
            LineKnown(bitrate: num($0["bitrate"]), capacity: ($0["capacity"] as? NSNumber)?.doubleValue, rtt: ($0["rtt"] as? NSNumber)?.uint64Value)
        }
        let tcp = c["tcp"] as? Bool ?? false
        var udp = LineRate.udp(ceiling: ceiling, known: known), line = TcpLine(ceiling: ceiling, known: known, written: 0)
        udp.roundTrip(UInt64(num(c["rtt"])))
        line.rate.roundTrip(UInt64(num(c["rtt"])))
        var wrong: String?, n = 0
        for case let row as [NSNumber] in c["rows"] as? [Any] ?? [] where wrong == nil {
            let v = row.map(\.uint64Value)
            if tcp {
                line.look(nowUs: v[0], written: v[1], unacked: v[2])
            } else {
                udp.seen(nowUs: v[0], LineSeen(sent: v[1], passed: v[2], arrived: v[3], rtt: v[4], delay: UInt32(v[5]), datagrams: (v[6], UInt32(v[7]))))
            }
            let r = tcp ? line.rate : udp, want = Array(v.suffix(2))
            if UInt64(r.bitrate) != want[0] || r.maxUnderWay != want[1] { wrong = "row \(n): \(r.bitrate), \(r.maxUnderWay), not \(want)" }
            n += 1
        }
        let r = tcp ? line.rate : udp, end = c["end"] as? [String: Any] ?? [:]
        check(wrong == nil && n > 0 && r.pace == num(end["pace"]) && r.limited == end["limited"] as? Bool && r.lossyAtFloor == end["lossy"] as? Bool,
              "udp rate: \(c["name"] ?? "?"): \(wrong ?? "\(n) looks, as the Windows host")")
    }
}

private func rateTests() {
    // What is known of a line, for the viewer's next session.
    var all = KnownLines()
    let slow = KnownLines.Learned(known: LineKnown(bitrate: 4_000_000, capacity: 5e6, rtt: 150_000), failures: 1)
    func line(_ viewer: UInt8, _ there: String) -> KnownLines.Line { .init(viewer: Data([viewer]), here: "192.0.2.1", there: there) }
    all.remember(line(1, "198.51.100.1"), slow, nowUs: 1)
    check(all.recall(line(1, "198.51.100.1"), rtt: 170_000, nowUs: 1) == slow, "known lines: the same line again")
    check(all.recall(line(1, "198.51.100.1"), rtt: 3_000, nowUs: 1) == nil && all.recall(line(1, "192.0.2.7"), rtt: 170_000, nowUs: 1) == nil
          && all.recall(line(2, "198.51.100.1"), rtt: 170_000, nowUs: 1) == nil, "known lines: not by another way, over another network or for another viewer")
    check(all.recall(line(1, "198.51.100.1"), rtt: 170_000, nowUs: 600_000_001) == nil, "known lines: forgotten after 10 minutes")

    // An idle path that loses half of a few keepalives keeps its bitrate.
    var idle = LineRate.udp(ceiling: 50_000_000, known: LineKnown(bitrate: 50_000_000, capacity: nil, rtt: 1_000))
    let start = idle.bitrate
    for i in UInt64(1) ..< 40 {
        idle.seen(nowUs: i * 250_000, LineSeen(sent: i * 100, passed: i * 100, arrived: i * 50, datagrams: (i * 2, UInt32(i))))
    }
    check(idle.bitrate == start && !idle.lossyAtFloor, "udp rate: an idle path proves nothing")
    check(LineRate.congested(lost: 10, sent: 100) && !LineRate.congested(lost: 9, sent: 100) && LineRate.congested(lost: 64, sent: 1000)
          && !LineRate.congested(lost: 63, sent: 1000), "udp rate: loss is congestion from 10 of 100 and 64 of 1000 datagrams")
    // Wi-Fi that stands still for 150 ms isn't slow, also right when the shortest round trip is forgotten.
    var still = LineRate.udp(ceiling: 142_000_000, known: LineKnown(bitrate: 142_000_000, capacity: nil, rtt: 4_000))
    for i in UInt64(0) ... 1000 { still.seen(nowUs: i * 10_000, LineSeen(sent: i * 200_000, passed: i * 200_000, arrived: i * 200_000, rtt: 4_000)) }
    for i in UInt64(0) ..< 10 {
        let passed = 200_000_000 + i * 80_000
        still.seen(nowUs: 10_150_000 + i * 2_000, LineSeen(sent: 200_800_000, passed: passed, arrived: passed, rtt: 154_000))
    }
    check(still.bitrate == 142_000_000 && !still.limited, "udp rate: a standstill isn't a slow line")
    var small = LineRate.udp(ceiling: 500_000, known: nil)
    check(small.bitrate == 500_000 && small.floor == 500_000, "udp rate: a ceiling below 1 Mbps is its own floor")
    small.setCeiling(20_000_000)
    check(small.bitrate > 3_000_000, "udp rate: a higher ceiling counts at once while the line isn't known to be slow")
}

private func udpSenderTests() {
    let k1 = UdpVideoSender.randomKey(), k2 = UdpVideoSender.randomKey()
    let dest = UdpPeer.make(ip: "192.0.2.10", port: 50000, family: AF_INET6)!

    // Path setup: probes every 20 ms; up with a ProbeAck of our own probe.
    do {
        let s = UdpVideoSender(connId: 7, keyH2C: k1, keyC2H: k2, destination: dest, ceilingBps: 20_000_000, nowUs: 1_000_000)
        let v = FakeViewer(connId: 7, keyH2C: k1, keyC2H: k2)
        let first = s.poll(nowUs: 1_000_000)
        check(first.datagrams.count == 1 && s.poll(nowUs: 1_010_000).datagrams.isEmpty && s.poll(nowUs: 1_020_000).datagrams.count == 1,
              "udp sender: probes every 20 ms while setting up")
        check(UdpDatagram.header(first.datagrams[0].data)?.seq == 0, "udp sender: datagrams numbered from 0")
        check(!s.beginEpoch(1, nowUs: 1_020_000), "udp sender: no epoch before the path is up")
        let acks = v.receive(first.datagrams[0].data, nowMs: 1000)
        // A forged ProbeAck (another key) is dropped, and doesn't bring the path up.
        let forged = UdpDatagram.seal(key: SymmetricKey(data: UdpVideoSender.randomKey()), connId: 7, seq: 0, payload: UdpPayload.probeAck(id: 1, sentUs: 0).encoded)
        s.receive(forged, from: v.peer, nowUs: 1_021_000)
        check(s.poll(nowUs: 1_021_000).events.isEmpty && s.phase == .probing && s.stats.rxDropped == 1, "udp sender: a forged ProbeAck is dropped")
        // The answer comes back from another port (NAT): that address is only a candidate, probed,
        // and the path comes up once it answers a probe sent there.
        let nat = UdpPeer.make(ip: "198.51.100.7", port: 61000, family: AF_INET6)!
        s.receive(acks[0], from: nat, nowUs: 1_025_000)
        let natOut = s.poll(nowUs: 1_025_000)
        check(natOut.events.isEmpty && s.phase == .probing && s.destination == dest && s.candidate == nat,
              "udp sender: a ProbeAck from an address the probe didn't go to brings nothing up; that address is a candidate")
        let natProbe = natOut.datagrams.first { $0.to == nat }
        check(natProbe != nil, "udp sender: the candidate is probed")
        if let natProbe, let ack = v.receive(natProbe.data, nowMs: 1025).first {
            s.receive(ack, from: nat, nowUs: 1_050_000)
            let up = s.poll(nowUs: 1_050_000)
            check(up.events == [.pathUp] && s.phase == .up && s.destination == nat && s.candidate == nil,
                  "udp sender: the candidate answers its probe -> path up, sending there")
            check(s.srttUs == 25_000, "udp sender: srtt from the ProbeAck (\(s.srttUs ?? -1))")
        }
        s.receive(acks[0], from: dest, nowUs: 1_051_000)
        check(s.stats.rxDropped == 2 && s.destination == nat && s.candidate == nil, "udp sender: a replayed datagram is dropped and moves nothing")
        // The viewer's probe is answered at once, to its source.
        s.receive(v.seal(.probe(id: 9, sentUs: 5)), from: nat, nowUs: 1_027_000)
        let ans = s.poll(nowUs: 1_027_000).datagrams
        let opened = ans.first.flatMap { UdpDatagram.open(key: SymmetricKey(data: k1), $0.data) }
        check(ans.count == 1 && ans[0].to == nat && opened.map { (try? UdpPayload.decode($0.payload, fragSize: 1151, fromHost: true)) == .probeAck(id: 9, sentUs: 5) } == true,
              "udp sender: answers the viewer's Probe with a ProbeAck")
        check(s.enqueue(Data([0x40, 1]), resync: true, independent: false, nowUs: 1_027_000) == nil, "udp sender: nothing is queued before VideoPath (no epoch)")
    }
    // Setup timeout: nothing back for 3 s.
    do {
        let s = UdpVideoSender(connId: 7, keyH2C: k1, keyC2H: k2, destination: dest, ceilingBps: 20_000_000, nowUs: 0)
        var probes = 0, events: [UdpSenderEvent] = []
        var t: UInt64 = 0
        while t <= 3_000_000 { let o = s.poll(nowUs: t); probes += o.datagrams.count; events += o.events; t += 1000 }
        check(probes == 150, "udp sender: at most 150 setup probes (\(probes))")
        if case .setupFailed? = events.last { check(s.phase == .dead, "udp sender: no path within 3 s -> setup failed, path dead") }
        else { check(false, "udp sender: no path within 3 s -> setup failed (\(events))") }
    }

    // Roaming (§9.2): a new source gets only probes until a ProbeAck comes back from it.
    do {
        var t: UInt64 = 5_000_000
        let (s, v) = streamingPair(at: &t)
        let b = UdpPeer.make(ip: "198.51.100.20", port: 40000, family: AF_INET6)!
        let c = UdpPeer.make(ip: "203.0.113.66", port: 666, family: AF_INET6)!
        s.receive(v.seal(.probe(id: 70, sentUs: 0)), from: b, nowUs: t)
        check(s.candidate == b && s.destination == v.peer, "udp roaming: a new source is only a candidate")
        _ = s.enqueue(Data(repeating: 4, count: 3000), resync: true, independent: false, nowUs: t)
        let out = s.poll(nowUs: t).datagrams
        let toB = out.filter { $0.to == b }, toOld = out.filter { $0.to == v.peer }
        check(toOld.count == 3 && toB.count == 1 && toB.allSatisfy { $0.data.count < 100 },
              "udp roaming: video still goes to the old address; the candidate gets only a probe, its own Probe unanswered (\(toOld.count)/\(toB.count))")
        // The viewer's answer to that probe, relayed from a third address first, moves nothing.
        let probeToB = toB.compactMap { d -> Data? in
            guard let o = UdpDatagram.open(key: v.keyH2C, d.data), case .probe? = try? UdpPayload.decode(o.payload, fragSize: 1151, fromHost: true) else { return nil }
            return d.data
        }
        let reply = probeToB.first.flatMap { v.receive($0, nowMs: 0).first }
        if let reply {
            s.receive(reply, from: c, nowUs: t + 1000)
            check(s.destination == v.peer && s.candidate == c && s.stats.roams == 0 && s.srttUs == 2000,
                  "udp roaming: a ProbeAck relayed from another address moves nothing")
            s.receive(reply, from: b, nowUs: t + 1100)
            check(s.destination == v.peer, "udp roaming: ... and the original is then a replay")
        } else { check(false, "udp roaming: the candidate was probed") }
        // The real move: B answers a probe sent to B.
        s.receive(v.seal(.probe(id: 71, sentUs: 0)), from: b, nowUs: t + 30_000)
        let probes = s.poll(nowUs: t + 30_000).datagrams.filter { $0.to == b }.compactMap { d -> Data? in
            guard let o = UdpDatagram.open(key: v.keyH2C, d.data), case .probe? = try? UdpPayload.decode(o.payload, fragSize: 1151, fromHost: true) else { return nil }
            return d.data
        }
        if let p = probes.first, let ack = v.receive(p, nowMs: 0).first {
            s.receive(ack, from: b, nowUs: t + 31_000)
            check(s.destination == b && s.candidate == nil && s.stats.roams == 1, "udp roaming: a ProbeAck from the candidate moves the destination")
            _ = s.enqueue(Data(repeating: 5, count: 100), resync: false, independent: false, nowUs: t + 32_000)
            check(s.poll(nowUs: t + 32_000).datagrams.contains { $0.to == b && $0.data.count > 100 }, "udp roaming: video follows to the new address")
        } else { check(false, "udp roaming: the candidate is probed again (\(probes.count))") }
    }

    // Alternating sources cannot reset either the probe spacing or the fast budget.
    do {
        var t: UInt64 = 7_000_000
        let (s, v) = streamingPair(at: &t)
        let b = UdpPeer.make(ip: "198.51.100.20", port: 40000, family: AF_INET6)!
        let c = UdpPeer.make(ip: "203.0.113.66", port: 666, family: AF_INET6)!
        var sent: [Int] = []
        for ms in 0...1480 {
            let now = t + UInt64(ms) * 1000
            let peer = ms.isMultiple(of: 2) ? b : c
            s.receive(v.seal(.probe(id: UInt64(ms), sentUs: now)), from: peer, nowUs: now)
            for d in s.poll(nowUs: now).datagrams where d.to == b || d.to == c {
                sent.append(ms)
                if ms == 1480, let ack = v.receive(d.data, nowMs: ms).first {
                    s.receive(ack, from: b, nowUs: now + 1)
                }
            }
        }
        check(sent == (0..<50).map { $0 * 20 } + [1230, 1480],
              "udp roaming: alternating sources share 50 fast probes and the slow interval (sent \(sent.count))")
        t += 1_481_000
        s.receive(v.seal(.probe(id: 1500, sentUs: t)), from: c, nowUs: t)
        check(s.destination == b && s.poll(nowUs: t).datagrams.contains { $0.to == c },
              "udp roaming: validation restores an immediate challenge for the next move")
    }

    // A candidate keeps being probed every 250 ms after its first 50 probes.
    do {
        var t: UInt64 = 8_000_000
        let (s, v) = streamingPair(at: &t)
        let b = UdpPeer.make(ip: "198.51.100.30", port: 40001, family: AF_INET6)!
        s.receive(v.seal(.probe(id: 80, sentUs: 0)), from: b, nowUs: t)
        var toB = 0
        let start = t
        while t < start + 2_600_000 {
            for d in s.poll(nowUs: t).datagrams {
                if d.to == b { toB += 1 }
                else { for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t) } }
            }
            t += 1000
        }
        check(toB >= 55 && toB <= 57 && s.candidate == b, "udp roaming: 50 fast probes to a candidate, then one every 250 ms (\(toB) datagrams to it)")
        // It keeps being probed only while it keeps sending: renewed by a datagram, then forgotten.
        s.receive(v.seal(.probe(id: 81, sentUs: 0)), from: b, nowUs: t)
        let renewed = t
        var late = 0
        while t < renewed + 6_000_000 {
            for d in s.poll(nowUs: t).datagrams {
                if d.to == b { if t > renewed + 3_000_000 { late += 1 } }
                else { for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t) } }
            }
            t += 1000
        }
        check(s.candidate == nil && late == 0 && s.destination == v.peer,
              "udp roaming: a candidate silent for 3 s is forgotten, no more probes to it (\(late) late)")
        s.receive(v.seal(.probe(id: 82, sentUs: t)), from: b, nowUs: t)
        let first = s.poll(nowUs: t).datagrams.contains { $0.to == b }
        check(first && s.poll(nowUs: t + 20_000).datagrams.contains { $0.to == b },
              "udp roaming: candidate silence restores the fast schedule")
    }

    // A new path dark for its first second or more (after a roam): the candidate keeps being probed
    // every 250 ms past its 50 fast probes, so the move follows soon after the path lights up.
    for darkUs in [1_200_000, 2_500_000] as [UInt64] {
        var t: UInt64 = 8_500_000
        let (s, v) = streamingPair(at: &t)
        let b = UdpPeer.make(ip: "198.51.100.31", port: 40003, family: AF_INET6)!
        let start = t
        var moved: UInt64?, id: UInt64 = 500
        while t < start + 3_500_000, moved == nil {
            if (t - start) % 10_000 == 0 { s.receive(v.seal(.probe(id: id, sentUs: t)), from: b, nowUs: t); id += 1 }  // the viewer, now at B
            for d in s.poll(nowUs: t).datagrams where d.to == b && t >= start + darkUs {
                for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: b, nowUs: t) }
            }
            if s.destination == b { moved = t - start }
            t += 1000
        }
        check(moved.map { $0 <= darkUs + 300_000 } == true && s.phase != .dead,
              "udp roaming: a path dark for \(darkUs / 1000) ms after the roam moves soon after (+\(moved.map { "\($0 / 1000)" } ?? "never") ms)")
    }
    // A candidate's own traffic is ignored until it is validated, and only the answer to a probe
    // sent to it since it became the candidate, echoing that probe's sent_us, validates it.
    do {
        var t: UInt64 = 9_000_000
        let (s, v) = streamingPair(at: &t)
        let a = v.peer
        let b = UdpPeer.make(ip: "198.51.100.40", port: 40002, family: AF_INET6)!
        func probes(_ dgs: [(data: Data, to: UdpPeer)], to peer: UdpPeer) -> [(data: Data, id: UInt64, sent: UInt64)] {
            dgs.filter { $0.to == peer }.compactMap { d in
                guard let o = UdpDatagram.open(key: v.keyH2C, d.data),
                      case let .probe(id, sent)? = try? UdpPayload.decode(o.payload, fragSize: 1151, fromHost: true) else { return nil }
                return (d.data, id, sent)
            }
        }
        // A keepalive probe to A, whose answer is held back.
        t += 1_000_000
        let keep = probes(s.poll(nowUs: t).datagrams, to: a)
        let heldAck = keep.first.flatMap { v.receive($0.data, nowMs: Int(t / 1000)).first }
        check(heldAck != nil, "udp roaming: a keepalive probe to the destination")
        // A Feedback and a Probe from candidate B: neither counts, and B gets only probes.
        let feedbacks = s.stats.feedbacks
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: []), from: b, nowUs: t + 100)
        s.receive(v.seal(.probe(id: 90, sentUs: 0)), from: b, nowUs: t + 200)
        let outB = s.poll(nowUs: t + 200).datagrams.filter { $0.to == b }
        let toB = probes(outB, to: b)
        check(s.candidate == b && s.stats.feedbacks == feedbacks && outB.count == 1 && toB.count == 1,
              "udp roaming: a candidate's Feedback and Probes are ignored; it only gets probes (\(outB.count))")
        if let p = toB.first {
            s.receive(v.seal(.probeAck(id: p.id, sentUs: p.sent &+ 1)), from: b, nowUs: t + 300)
            check(s.destination == a && s.candidate == b, "udp roaming: a ProbeAck with the wrong sent_us moves nothing")
            s.receive(v.seal(.probeAck(id: p.id, sentUs: p.sent)), from: b, nowUs: t + 400)
            check(s.destination == b && s.stats.roams == 1, "udp roaming: the right echo from the candidate moves the destination")
        } else { check(false, "udp roaming: the candidate was probed") }
        // A comes back as a candidate; the held answer to the probe sent to A before moves nothing.
        s.receive(v.seal(.probe(id: 91, sentUs: 0)), from: a, nowUs: t + 500)
        if let heldAck { s.receive(heldAck, from: a, nowUs: t + 600) }
        check(s.destination == b && s.candidate == a && s.stats.roams == 1,
              "udp roaming: an old ProbeAck from a former destination doesn't move the path back")
    }
    // A Feedback reporting messages never sent (next_seq or resync_after past them) is no Feedback.
    do {
        var t: UInt64 = 9_500_000
        let (s, v) = streamingPair(at: &t)
        _ = s.enqueue(Data(repeating: 1, count: 300), resync: true, independent: false, nowUs: t)
        for d in s.poll(nowUs: t).datagrams { v.receive(d.data, nowMs: 0) }
        let n = s.stats.feedbacks, r = s.stats.resyncRequests
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 2), from: v.peer, nowUs: t + 1000)
        check(s.stats.feedbacks == n && s.heldMessages == 1, "udp sender: a Feedback with next_seq past the messages sent is rejected")
        v.resyncAfter = 1
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t + 2000)
        check(s.stats.feedbacks == n && s.stats.resyncRequests == r, "udp sender: a Feedback with resync_after past the messages sent is rejected")
        v.resyncAfter = UdpVideo.noResync
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 1), from: v.peer, nowUs: t + 3000)
        check(s.stats.feedbacks == n + 1 && s.heldMessages == 0, "udp sender: next_seq up to the next msg_seq is accepted")
    }

    // Loss -> NACK -> retransmission.
    do {
        var t: UInt64 = 10_000_000
        let (s, v) = streamingPair(at: &t)
        let frame = Data((0..<(1151 * 9 + 100)).map { UInt8(truncatingIfNeeded: $0 &* 7) })
        let sharp = Data(repeating: 0x5A, count: 500)
        check(s.enqueue(frame, resync: true, independent: false, tag: 42, nowUs: t) == 0 && s.enqueue(sharp, resync: false, independent: true, tag: 43, nowUs: t) == 1,
              "udp sender: msg_seq counts from 0 in the epoch")
        let out = s.poll(nowUs: t)
        check(out.datagrams.count == 11 && out.sent.map(\.tag) == [42, 43], "udp sender: a 10-fragment frame and a sharp frame leave in one burst; tags reported sent")
        let fl = fragments(out.datagrams, v)
        check(fl.count == 11 && fl[0].flags == UdpFragment.resync && fl[0].fragCount == 10 && fl[0].epoch == 1 && fl[10].flags == UdpFragment.independent,
              "udp sender: resync and independent flags, consistent across fragments")
        for (i, d) in out.datagrams.enumerated() where i != 3 { v.receive(d.data, nowMs: Int(t / 1000)) }  // fragment 3 of the frame lost
        t += 5000
        s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 2), from: v.peer, nowUs: t)
        let re = s.poll(nowUs: t).datagrams
        check(re.count == 1, "udp sender: one NACKed fragment resent (\(re.count))")
        v.receive(re[0].data, nowMs: Int(t / 1000))
        check(v.retransmitted.count == 1 && v.retransmitted[0] == (0, 3), "udp sender: the resend is fragment 3 with the retransmission bit")
        check(v.delivered == [frame, sharp], "udp sender: the viewer delivers both frames in order")
        // A NACK for the same fragment again right away is rate-limited (max(srtt, 2 ms)).
        s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 3, count: 1)], nextSeq: 0), from: v.peer, nowUs: t + 500)
        check(s.poll(nowUs: t + 500).datagrams.isEmpty, "udp sender: the same fragment isn't resent twice within max(srtt, 2 ms)")
        // An older Feedback (lower seq) arriving late is ignored.
        let older = v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 0, count: 2)], nextSeq: 0)
        let newer = v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0)
        s.receive(newer, from: v.peer, nowUs: t + 20_000)
        s.receive(older, from: v.peer, nowUs: t + 20_001)
        check(!fragments(s.poll(nowUs: t + 20_001).datagrams, v).contains { $0.msgSeq == 0 }, "udp sender: a Feedback with a stale seq is ignored")
        // Whole-message NACK: every fragment of it.
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 0, count: UdpVideo.wholeMessage)], nextSeq: 0), from: v.peer, nowUs: t + 30_000)
        check(fragments(s.poll(nowUs: t + 30_000).datagrams, v).filter { $0.msgSeq == 0 }.count == 10, "udp sender: a whole-message NACK resends all 10 fragments")
        // A NACK past frag_count is clamped.
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 1, first: 0, count: 500)], nextSeq: 0), from: v.peer, nowUs: t + 60_000)
        check(fragments(s.poll(nowUs: t + 60_000).datagrams, v).filter { $0.msgSeq == 1 }.count == 1, "udp sender: a NACK range is clamped to frag_count")
        // Acknowledged: nothing held any more; a NACK for it is ignored.
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: []), from: v.peer, nowUs: t + 70_000)
        check(s.heldMessages == 0, "udp sender: Feedback next_seq releases acknowledged messages")
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 0, count: 2)]), from: v.peer, nowUs: t + 80_000)
        check(fragments(s.poll(nowUs: t + 80_000).datagrams, v).isEmpty, "udp sender: a NACK for a message no longer held is ignored")
        // Feedback for another epoch changes nothing.
        _ = s.enqueue(Data(repeating: 1, count: 3000), resync: false, independent: false, nowUs: t + 90_000)
        _ = s.poll(nowUs: t + 90_000)
        v.epoch = 2
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 5), from: v.peer, nowUs: t + 91_000)
        check(s.heldMessages == 1, "udp sender: Feedback of another epoch is ignored")
        // A new epoch starts msg_seq at 0 and drops what the old one held.
        check(s.beginEpoch(2, nowUs: t + 92_000) && s.heldMessages == 0 && s.epoch == 2
              && s.enqueue(Data([1]), resync: true, independent: false, nowUs: t + 92_000) == 0, "udp sender: a new epoch restarts msg_seq at 0")
    }
    // NACKs for fragments never sent are ignored.
    do {
        var t: UInt64 = 15_000_000
        let (s, v) = streamingPair(ceiling: 2_000_000, at: &t)
        _ = s.enqueue(Data(repeating: 1, count: 1151 * 60), resync: false, independent: false, nowUs: t)
        _ = s.poll(nowUs: t)
        let before = s.backlogBytes
        s.receive(v.feedback(nowMs: 0, srttMs: 1, nacks: [UdpNack(msgSeq: 0, first: 59, count: 1)]), from: v.peer, nowUs: t)
        check(before > 0 && s.backlogBytes == before, "udp sender: a NACK for a fragment never sent is ignored")
    }

    // Resync requests (§9.4): resync_after asks for a resync point, coalesced.
    do {
        var t: UInt64 = 17_000_000
        let (s, v) = streamingPair(at: &t)
        for i in 0..<3 { _ = s.enqueue(Data(repeating: UInt8(i), count: 200), resync: i == 0, independent: false, nowUs: t) }
        _ = s.poll(nowUs: t)
        v.resyncAfter = 1
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t + 1000)
        check(s.poll(nowUs: t + 1000).events == [.resyncNeeded], "udp resync: resync_after -> the next frame is a resync point")
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t + 12_000)
        check(!s.poll(nowUs: t + 12_000).events.contains(.resyncNeeded), "udp resync: repeated requests are coalesced")
        _ = s.enqueue(Data([9]), resync: true, independent: false, nowUs: t + 13_000)  // msg 3
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t + 24_000)
        check(!s.poll(nowUs: t + 24_000).events.contains(.resyncNeeded), "udp resync: a resync point above resync_after answers it")
        v.resyncAfter = 3
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t + 35_000)
        check(s.poll(nowUs: t + 35_000).events.contains(.resyncNeeded), "udp resync: a request after the newest resync point is new")
    }
    // Retention: dropping an unacknowledged dependent message makes the next frame a resync point,
    // unless one was already queued after it (no keyframe storm when Feedback stops).
    do {
        var t: UInt64 = 18_500_000
        var lim = UdpVideoSender.Limits()
        lim.retainUs = 100_000
        let (s, _) = streamingPair(limits: lim, at: &t)
        _ = s.enqueue(Data(repeating: 1, count: 500), resync: false, independent: false, nowUs: t)
        var ev = s.poll(nowUs: t).events
        _ = s.enqueue(Data(repeating: 2, count: 500), resync: true, independent: false, nowUs: t + 20_000)
        var tt = t + 20_000
        while tt <= t + 110_000 { ev += s.poll(nowUs: tt).events; tt += 5000 }
        check(s.heldMessages == 1 && !ev.contains(.resyncNeeded), "udp retention: no resync request when a resync point already followed the dropped message")
        _ = s.enqueue(Data(repeating: 3, count: 500), resync: false, independent: false, nowUs: tt)
        while tt <= t + 300_000 { ev += s.poll(nowUs: tt).events; tt += 5000 }
        check(s.heldMessages == 0 && ev.filter { $0 == .resyncNeeded }.count == 1, "udp retention: a dependent message after the last resync point asks once")
    }
    // Retention counts from the last fragment's first send: a large message paced out slowly
    // isn't expired while it's still going out; the byte cap applies whatever the age.
    do {
        var t: UInt64 = 19_000_000
        let (s, v) = streamingPair(ceiling: 2_000_000, at: &t)  // 8 Mbps pace: 1 MB a second
        _ = s.enqueue(Data(repeating: 1, count: 2_500_000), resync: true, independent: false, nowUs: t)
        var ev: [UdpSenderEvent] = []
        let start = t
        var sentAt: UInt64?
        // The viewer says what arrives but never acknowledges the message.
        ev += run(s, v, at: &t, ms: 4500, nextSeq: 0) { ms, now in
            if sentAt == nil, !s.keyframeUnsent { sentAt = now }
            if ms == 2000 { check(s.heldMessages == 1 && s.keyframeUnsent, "udp retention: a message still being paced after 2 s is kept") }
            return true
        }.events
        check(sentAt.map { $0 > start + 2_000_000 } == true && s.heldMessages == 0 && ev.contains(.resyncNeeded),
              "udp retention: ... and expires 1 s after its last fragment went out")
        var lim = UdpVideoSender.Limits()
        lim.retainBytes = 100_000
        var t2: UInt64 = 19_500_000
        let (c, _) = streamingPair(ceiling: 2_000_000, limits: lim, at: &t2)
        for _ in 0..<3 { _ = c.enqueue(Data(repeating: 2, count: 60_000), resync: false, independent: false, nowUs: t2) }
        _ = c.poll(nowUs: t2)
        check(c.heldMessages == 1, "udp retention: the byte cap drops the oldest messages, sent or not (\(c.heldMessages) held)")
    }
    for independent in [false, true] {
        var t: UInt64 = 18_000_000
        var lim = UdpVideoSender.Limits()
        lim.retainUs = 100_000
        let (s, _) = streamingPair(limits: lim, at: &t)
        _ = s.enqueue(Data(repeating: 1, count: 500), resync: false, independent: independent, nowUs: t)
        var ev: [UdpSenderEvent] = []
        var tt = t
        while tt <= t + 150_000 { ev += s.poll(nowUs: tt).events; tt += 5000 }
        check(s.heldMessages == 0 && ev.contains(.resyncNeeded) == !independent,
              "udp retention: an unacknowledged \(independent ? "independent" : "dependent") message dropped after retain_us -> \(independent ? "no resync" : "resync")")
    }

    // Tail probe: the last fragment of the newest message goes again with backoff while unacknowledged.
    do {
        var t: UInt64 = 20_000_000
        let (s, v) = streamingPair(at: &t)
        let m = Data(repeating: 9, count: 1151 * 2 + 10)
        _ = s.enqueue(m, resync: true, independent: false, nowUs: t)
        let out = s.poll(nowUs: t)
        for d in out.datagrams.prefix(2) { v.receive(d.data, nowMs: Int(t / 1000)) }
        let first = UInt64(max(2 * (s.srttUs ?? 0), 20_000))
        check(first == 20_000, "udp tail: srtt 2 ms -> first tail probe after 20 ms")
        var at: [UInt64] = []
        var tt = t + 1000
        while tt <= t + 900_000 {
            let resent = s.poll(nowUs: tt).datagrams.filter { !fragments([$0], v).isEmpty }
            if !resent.isEmpty {
                at.append((tt - t) / 1000)
                if at.count == 1 { v.receive(resent[0].data, nowMs: Int(tt / 1000)) }
            }
            tt += 1000
        }
        check(v.delivered == [m] && v.retransmitted.first.map { $0 == (0, 2) } == true, "udp tail: the tail probe resends the last fragment, completing the message")
        check(at == [20, 60, 140, 300, 550, 800], "udp tail: backoff from max(2·srtt, 20 ms), doubling up to 250 ms (\(at))")
    }

    // A tail probe doesn't resend a fragment a NACK just had resent (max(srtt, 2 ms)).
    do {
        var t: UInt64 = 21_000_000
        let (s, v) = streamingPair(at: &t)
        _ = s.enqueue(Data(repeating: 3, count: 200), resync: true, independent: false, nowUs: t)
        _ = s.poll(nowUs: t)  // lost
        _ = s.poll(nowUs: t + 1000)  // its tail probe is due at t + 20 ms
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 0, count: 1)]), from: v.peer, nowUs: t + 19_500)
        let nacked = fragments(s.poll(nowUs: t + 19_500).datagrams, v).count
        let early = fragments(s.poll(nowUs: t + 20_500).datagrams, v).count
        let wake = s.nextWakeUs(nowUs: t + 20_500)
        let later = fragments(s.poll(nowUs: t + 21_600).datagrams, v).count
        check(nacked == 1 && early == 0 && later == 1, "udp tail: no tail probe within max(srtt, 2 ms) of a NACK resend (\(nacked)/\(early)/\(later))")
        check(wake == t + 21_500, "udp tail: ... and the sender sleeps until then, no spinning (wakes +\(Int(wake) - Int(t + 20_500)) µs)")
    }

    // A tail probe due while the last fragment is still queued for resend behind the pacer doesn't
    // make the sender poll every 200 µs: a whole-message NACK of a 400 KB keyframe at the floor
    // wakes about once per fragment the pacer lets out (#158).
    do {
        var t: UInt64 = 22_000_000
        let (s, v) = streamingPair(ceiling: 2_000_000, at: &t)
        _ = s.enqueue(Data(repeating: 5, count: 400_000), resync: true, independent: true, nowUs: t)
        let start = t
        // Delivered (so the Feedback below is a plausible one), but the NACK asks for all of it again.
        var said = t
        func say() {
            guard t >= said + 10_000 else { return }
            said = t
            s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [], nextSeq: 0), from: v.peer, nowUs: t)
        }
        while s.backlogBytes > 0 && t < start + 2_000_000 {
            say()
            for d in s.poll(nowUs: t).datagrams { v.receive(d.data, nowMs: Int(t / 1000)) }
            t = min(s.nextWakeUs(nowUs: t), said + 10_000)
        }
        s.receive(v.feedback(nowMs: 0, srttMs: 2, nacks: [UdpNack(msgSeq: 0, first: 0, count: UdpVideo.wholeMessage)], nextSeq: 0),
                  from: v.peer, nowUs: t)
        let nackAt = t
        var polls = 0, resent = 0
        while s.backlogBytes > 0 && t < nackAt + 2_000_000 {
            say()
            let out = s.poll(nowUs: t).datagrams
            resent += fragments(out, v).filter { $0.flags & UdpFragment.retransmit != 0 }.count
            for d in out { v.receive(d.data, nowMs: Int(t / 1000)) }
            polls += 1
            t = min(s.nextWakeUs(nowUs: t), said + 10_000)
        }
        let frags = (400_000 + 1150) / 1151
        check(resent >= frags && polls < 2 * frags,
              "udp tail: a whole-message NACK at the floor drains in \(polls) polls for \(resent) fragments over \((t - nackAt) / 1000) ms, no 200 µs spin")
    }

    // A candidate that keeps sending for a long time holds at most as many probe ids as are
    // outstanding (256), not one more every 250 ms (#158).
    do {
        var t: UInt64 = 23_000_000
        let (s, v) = streamingPair(at: &t)
        let b = UdpPeer.make(ip: "198.51.100.40", port: 40002, family: AF_INET6)!
        let start = t
        var nextRx = t, id: UInt64 = 1000, peak = 0
        while t < start + 80_000_000 {
            if t >= nextRx { s.receive(v.seal(.probe(id: id, sentUs: 0)), from: b, nowUs: t); id += 1; nextRx = t + 200_000 }
            for d in s.poll(nowUs: t).datagrams where d.to != b {
                for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t) }
            }
            peak = max(peak, s.candidateProbesHeld)
            t = min(s.nextWakeUs(nowUs: t), nextRx)
        }
        check(s.candidate == b && peak <= 256 && s.candidateProbesHeld > 200,
              "udp roaming: a candidate probed for 80 s holds at most 256 probe ids (peak \(peak), now \(s.candidateProbesHeld))")
    }

    // Pacing: pace = clamp(4 × bitrate, 8 Mbps, 1 Gbps), burst 64 KiB, retransmissions first.
    do {
        check(UdpPacer.paceBps(bitrate: 1_000_000) == 8_000_000 && UdpPacer.paceBps(bitrate: 10_000_000) == 40_000_000
              && UdpPacer.paceBps(bitrate: 500_000_000) == 1_000_000_000, "udp pacer: 1 -> 8 (floor), 10 -> 40, 500 -> 1000 Mbps (cap)")
        var t: UInt64 = 30_000_000
        let (s, v) = streamingPair(ceiling: 10_000_000, at: &t)
        check(s.pacer.rateBps == 40_000_000, "udp pacer: 10 Mbps -> 40 Mbps pace")
        let big = Data(repeating: 3, count: 3_000_000)
        _ = s.enqueue(big, resync: true, independent: false, nowUs: t)
        check(s.backedUp && s.keyframeUnsent, "udp pacer: a 3 MB keyframe backs the pacer up (skip encoding)")
        let unheard = s.poll(nowUs: t).datagrams
        check((32_000 ..< 34_000).contains(unheard.reduce(0) { $0 + $1.data.count }) && s.poll(nowUs: t + 9000).datagrams.isEmpty,
              "udp pacer: without word of what arrives, no more than 32 KiB is under way")
        for d in unheard { v.receive(d.data, nowMs: Int(t / 1000)) }
        t += 10_000
        s.receive(v.feedback(nowMs: 0, srttMs: 1, nacks: []), from: v.peer, nowUs: t)
        _ = run(s, v, at: &t, ms: 50)
        let bytes = run(s, v, at: &t, ms: 200).bytes, want = 40_000_000 / 8 * 0.2
        check(abs(Double(bytes) - want) / want < 0.05, "udp pacer: \(bytes) bytes in 200 ms at 40 Mbps (want ≈ \(Int(want)))")
        _ = run(s, v, at: &t, ms: 2000) { _, _ in s.keyframeUnsent }
        check(!s.backedUp && s.backlogBytes == 0, "udp pacer: drained, no longer backed up")
    }
    do {
        var t: UInt64 = 40_000_000
        let (s, v) = streamingPair(ceiling: 2_000_000, at: &t)
        check(s.pacer.rateBps == UdpPacer.minPaceBps, "udp pacer: 2 Mbps -> the 8 Mbps floor")
        _ = s.enqueue(Data(repeating: 1, count: 1151 * 60), resync: false, independent: false, nowUs: t)
        let first = s.poll(nowUs: t).datagrams
        check(first.count == 28, "udp sender: at first, 32 KiB leave at once (\(first.count) of 60 fragments)")
        for d in first { v.receive(d.data, nowMs: 0) }
        s.receive(v.feedback(nowMs: 0, srttMs: 1, nacks: [UdpNack(msgSeq: 0, first: 0, count: 1)]), from: v.peer, nowUs: t + 3000)
        let next = fragments(s.poll(nowUs: t + 6000).datagrams, v)
        check(next.first.map { $0.flags & UdpFragment.retransmit != 0 && $0.fragIndex == 0 } == true, "udp pacer: retransmissions go ahead of new fragments")
    }

    // The sender applies the controller and reports a new bitrate.
    do {
        var t: UInt64 = 50_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        func video(_ ms: Int, _ now: UInt64) -> Bool {
            if ms % 8 == 0 { _ = s.enqueue(Data(repeating: 7, count: s.rate.bitrate / 1000), resync: false, independent: false, nowUs: now) }
            return true
        }
        let up = run(s, v, at: &t, ms: 200, each: video).events
        check(up.last == .bitrate(50_000_000) && s.pacer.rateBps == 200_000_000, "udp sender: a good line reaches the ceiling within 200 ms, and the pace follows (\(up))")
        // A keyframe that fills the line, and its queue grows.
        _ = s.enqueue(Data(repeating: 7, count: 6_000_000), resync: true, independent: false, nowUs: t)
        v.queueDelayUs = 40_000
        let down = run(s, v, at: &t, ms: 200, perMs: 3000).events  // 24 Mbps
        check(down.contains(.bitrate(s.rate.bitrate)) && (15_000_000 ..< 25_000_000).contains(s.rate.bitrate) && s.pacer.rateBps < 35_000_000,
              "udp sender: a queue -> bitrate event, and the pace is that of the line (\(down), \(s.pacer.rateBps))")
        check(s.newCeiling(5_000_000) == 5_000_000 && s.pacer.rateBps < 35_000_000, "udp sender: a new ceiling caps the bitrate")
        // A Feedback claiming datagrams never sent is ignored.
        let before = s.stats.feedbacks
        s.receive(v.feedback(nowMs: 0, srttMs: 1, nacks: [], highestRx: s.nextSendSeq), from: v.peer, nowUs: t + 10_000)
        check(s.stats.feedbacks == before, "udp sender: a Feedback with highest_rx at or past the next send seq is ignored")
    }

    // Fallback triggers (§9.7).
    do {
        var t: UInt64 = 60_000_000
        let (s, _) = streamingPair(at: &t)
        var ev: [UdpSenderEvent] = []
        var at: UInt64 = 0
        while ev.isEmpty && t < 70_000_000 { t += 10_000; ev = s.poll(nowUs: t).events; at = t }
        if case .failed? = ev.first { check(at >= 62_990_000 && at <= 63_020_000 && s.phase == .dead, "udp sender: 3 s of silence -> fall back (at +\((at - 60_000_000) / 1000) ms)") }
        else { check(false, "udp sender: 3 s of silence -> fall back (\(ev))") }
        check(s.enqueue(Data([1]), resync: true, independent: false, nowUs: t) == nil && !s.beginEpoch(9, nowUs: t), "udp sender: a dead path takes nothing more")
    }
    do {
        var t: UInt64 = 80_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        var failed: String?
        var step = 0
        while failed == nil && step < 300 {
            t += 10_000; step += 1
            _ = s.enqueue(Data(repeating: 5, count: 1151), resync: false, independent: false, nowUs: t)
            if step % 10 == 0 { s.receive(v.feedback(nowMs: 0, srttMs: 1, nacks: []), from: v.peer, nowUs: t) }  // highest_rx never moves
            failed = failure(s.poll(nowUs: t).events)
        }
        check(failed?.contains("none of the last 20") == true && step >= 45 && step <= 60,
              "udp sender: none of the last 20 settled datagrams arrived -> fall back at +\(step * 10) ms (\(failed ?? "none"))")
    }
    // At about 29 Mbps (3 datagrams a ms), a blackhole with Feedback still arriving falls back
    // within 0.4 s...
    do {
        var t: UInt64 = 82_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        var failed: String?
        let start = t
        while failed == nil && t < start + 3_000_000 {
            t += 1000
            for _ in 0..<3 { _ = s.enqueue(Data(repeating: 5, count: 1151), resync: false, independent: false, nowUs: t) }
            _ = s.poll(nowUs: t)  // nothing arrives
            if (t - start) % 10_000 == 0 {
                s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: []), from: v.peer, nowUs: t)
                failed = failure(s.poll(nowUs: t).events)
            }
        }
        check(failed?.contains("none of the last 20") == true && t - start >= 300_000 && t - start <= 400_000,
              "udp sender: 29 Mbps into a blackhole -> fall back at +\((t - start) / 1000) ms (\(failed ?? "none"))")
    }
    // ...within 1.1 s if the viewer had a picture on it before (a line may stand still for a moment): then
    // no frames meanwhile, and one resync point.
    do {
        var t: UInt64 = 83_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        _ = s.enqueue(Data(repeating: 5, count: 1151), resync: true, independent: false, nowUs: t)
        for d in s.poll(nowUs: t + 1000).datagrams { for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t + 2000) } }
        t += 3000
        s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: [], nextSeq: 1), from: v.peer, nowUs: t)
        var failed: String?, asked: [UInt64] = []
        let start = t
        while failed == nil && t < start + 3_000_000 {
            t += 1000
            for _ in 0..<3 where !s.backedUp { _ = s.enqueue(Data(repeating: 5, count: 1151), resync: false, independent: false, nowUs: t) }
            if (t - start) % 10_000 == 0 { s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: [], nextSeq: 1), from: v.peer, nowUs: t) }
            let ev = s.poll(nowUs: t).events  // nothing arrives
            failed = failure(ev)
            for e in ev { if case .resyncNeeded = e { asked.append((t - start) / 1000) } }
        }
        check(failed?.contains("none of the last 20") == true && t - start >= 1_000_000 && t - start <= 1_100_000,
              "udp sender: a path that worked gets more time -> fall back at +\((t - start) / 1000) ms (\(failed ?? "none"))")
        check(asked.count == 1 && (300...320).contains(asked[0]), "udp sender: a line that stands still gets one resync point (at \(asked) ms)")
    }
    // A single lost datagram is no reason to wait, 25 are; word of one that was given up ends it.
    do {
        var t: UInt64 = 84_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        _ = s.enqueue(Data(repeating: 5, count: 100), resync: true, independent: false, nowUs: t)
        var waited = false
        for _ in 0..<500 { _ = s.poll(nowUs: t); waited = waited || s.backedUp; t += 1000 }
        for _ in 0..<30 { _ = s.enqueue(Data(repeating: 5, count: 1100), resync: false, independent: false, nowUs: t) }
        for d in s.poll(nowUs: t).datagrams { _ = v.receive(d.data, nowMs: Int(t / 1000)) }
        let newest = v.highestRx
        func hear(_ highest: UInt64) { s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: [], nextSeq: 1, highestRx: highest, rxPackets: 1), from: v.peer, nowUs: t) }
        hear(newest - 25)
        t += 290_000
        _ = s.poll(nowUs: t)
        let early = s.backedUp
        t += 30_000
        _ = s.poll(nowUs: t)
        let still = s.backedUp
        hear(newest - 24)
        check(!waited && !early && still && !s.backedUp && s.stats.stills == 1 && s.stats.longestStillUs == 320_000,
              "udp sender: no new frames while the line stands still (\(waited) \(early) \(still) \(s.backedUp))")
    }
    // What a pause lost neither lowers the bitrate nor is repaired; meanwhile the tail probe asks every 100 ms.
    do {
        var t: UInt64 = 84_800_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        var resyncs = 0, probes: [UInt64] = [], newest: Data?, least = Int.max
        /// For `ms`: 5 datagrams a ms, which arrive or don't, and a Feedback every 10 ms.
        func go(_ ms: Int, arrive: Bool, key: Bool) {
            for i in 0..<ms {
                t += 1000
                for k in 0..<5 where !s.backedUp { _ = s.enqueue(Data(repeating: 5, count: 1151), resync: key && i == 0 && k == 0, independent: false, nowUs: t) }
                let before = s.stats.tailProbes
                let o = s.poll(nowUs: t)
                for e in o.events { if case .resyncNeeded = e { resyncs += 1 } }
                if arrive { for d in o.datagrams { _ = v.receive(d.data, nowMs: Int(t / 1000)) } }
                if s.backedUp, s.stats.tailProbes > before { probes.append(t); newest = o.datagrams.last?.data }
                if i % 10 == 9 { s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: []), from: v.peer, nowUs: t) }
                least = min(least, s.rate.bitrate)
            }
        }
        go(500, arrive: true, key: true)
        go(700, arrive: false, key: false)
        let gaps = zip(probes.dropFirst(), probes).map { $0 - $1 }
        check(gaps.count >= 2 && gaps.allSatisfy { $0 <= 101_000 }, "udp sender: the tail probe goes on every 100 ms in a pause (\(gaps))")
        // The last one arrives, and nothing before it.
        let bitrate = s.rate.bitrate, resent = s.stats.retransmits, missing = v.nextSeq
        if let d = newest { _ = v.receive(d, nowMs: Int(t / 1000)) }
        s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: (0..<20).map { UdpNack(msgSeq: missing + $0, first: 0, count: 1) }), from: v.peer, nowUs: t)
        _ = s.poll(nowUs: t + 500)
        check(newest != nil && !s.backedUp && s.stats.retransmits == resent && resyncs == 1, "udp sender: one keyframe instead of repairs after a pause (\(resyncs))")
        least = .max
        go(400, arrive: true, key: true)
        check(least >= bitrate, "udp sender: the loss in a pause isn't the line's (at least \(least) after \(bitrate))")
    }
    // ...and a lossless path at that rate whose Feedback runs 250 ms behind never does.
    do {
        var t: UInt64 = 85_000_000
        let (s, v) = streamingPair(ceiling: 50_000_000, at: &t)
        var history: [(t: UInt64, hi: UInt64, rx: UInt32)] = []
        var failed: String?
        let start = t
        while failed == nil && t < start + 3_000_000 {
            t += 1000
            for _ in 0..<3 { _ = s.enqueue(Data(repeating: 5, count: 1151), resync: false, independent: false, nowUs: t) }
            let o = s.poll(nowUs: t)
            failed = failure(o.events)
            for d in o.datagrams { for r in v.receive(d.data, nowMs: Int(t / 1000)) { s.receive(r, from: v.peer, nowUs: t) } }
            history.append((t, v.highestRx, v.rxPackets))
            if (t - start) % 10_000 == 0, let old = history.last(where: { $0.t + 250_000 <= t }) {
                s.receive(v.feedback(nowMs: Int(t / 1000), srttMs: 1, nacks: [], highestRx: old.hi, rxPackets: old.rx), from: v.peer, nowUs: t)
            }
        }
        check(failed == nil && s.phase != .dead && s.stats.datagrams > 500, "udp sender: a lossless path with Feedback 250 ms late keeps going (\(failed ?? "no fallback"), \(s.stats.datagrams) sent)")
    }
    do {
        var t: UInt64 = 90_000_000
        let (s, _) = streamingPair(at: &t)
        s.testSetNextSendSeq(UInt64.max - 1)
        _ = s.enqueue(Data(repeating: 1, count: 3000), resync: true, independent: false, nowUs: t)
        let out = s.poll(nowUs: t)
        check(out.datagrams.count == 1 && failure(out.events)?.contains("wrap") == true && s.phase == .dead, "udp sender: the send seq would wrap -> fall back")
    }
    do {
        var t: UInt64 = 95_000_000
        let (s, _) = streamingPair(at: &t)
        s.testSetNextMsgSeq(UInt32.max - 1)
        check(s.enqueue(Data([1]), resync: true, independent: false, nowUs: t) == UInt32.max - 1 && s.epochExhausted
              && s.enqueue(Data([2]), resync: true, independent: false, nowUs: t) == nil, "udp sender: msg_seq never wraps; the epoch is used up")
        check(s.beginEpoch(2, nowUs: t) && !s.epochExhausted && s.enqueue(Data([3]), resync: true, independent: false, nowUs: t) == 0,
              "udp sender: a new epoch (same config) continues the stream")
    }
    // UdpAnswers to timed-out offers (§9.1, §9.7).
    do {
        var late = UdpLateAnswers()
        check(late.mayOffer && late.answer(status: UdpPathMessage.accept) == .current, "udp offer: with no timed-out offer, an answer is the current offer's")
        late.timedOut()
        check(!late.mayOffer, "udp offer: no new offer while a timed-out one's answer may still come")
        check(late.answer(status: UdpPathMessage.accept) == .late(reply: .videoPath(path: UdpPathMessage.pathTCP, epoch: 0, firstSeq: 0)) && late.mayOffer,
              "udp offer: a late accepting UdpAnswer gets VideoPath(0, 0, 0)")
        late.timedOut()
        check(late.answer(status: UdpPathMessage.decline) == .late(reply: nil), "udp offer: a late declining UdpAnswer gets nothing")
    }
    do {
        var sched = UdpRetrySchedule()
        check([sched.next(), sched.next(), sched.next(), sched.next()] == [10, 30, 90, nil], "udp retry: a new offer after 10, 30, 90 s, then never")
    }
}

private func udpSocketTests() throws {
    // Real sockets on loopback, ephemeral ports (never 7420: a live host may be using it).
    let host = try UdpSocket(ip: "127.0.0.1", port: 0)
    let viewer = try UdpSocket(ip: "127.0.0.1", port: 0)
    defer { host.close(); viewer.close() }
    check(host.port != 0 && host.port != 7420 && host.family == AF_INET, "udp socket: bound to an ephemeral loopback port (\(host.port))")
    let key = SymmetricKey(data: UdpVideoSender.randomKey())
    let got = DispatchSemaphore(value: 0)
    let box = NSLock()
    var received: [(Data, UdpPeer)] = []
    let conn = host.newConnId()
    host.register(connId: conn) { d, from in box.withLock { received.append((d, from)) }; got.signal() }
    check(host.registeredCount == 1 && host.isRegistered(conn), "udp socket: one path registered")
    let to = UdpPeer.make(ip: "127.0.0.1", port: host.port, family: AF_INET)!
    let other = UdpDatagram.seal(key: key, connId: conn &+ 1, seq: 0, payload: Data([2] + [UInt8](repeating: 0, count: 16)))
    let good = UdpDatagram.seal(key: key, connId: conn, seq: 0, payload: Data([2] + [UInt8](repeating: 0, count: 16)))
    check(viewer.send(other, to: to) && viewer.send(Data([0xC1, 1, 2]), to: to) && viewer.send(good, to: to), "udp socket: sends")
    let ok = got.wait(timeout: .now() + 2) == .success
    Thread.sleep(forTimeInterval: 0.05)
    let r = box.withLock { received }
    check(ok && r.count == 1 && r[0].0 == good && r[0].1.port == viewer.port, "udp socket: demuxes by conn_id, from the viewer's port")
    check(host.droppedUnknown == 2, "udp socket: unknown conn_id and short datagrams dropped before crypto (\(host.droppedUnknown))")
    // Dual-stack default socket: an IPv4 peer is reached through its mapped address.
    let dual = try UdpSocket(port: 0)
    defer { dual.close() }
    let mapped = UdpPeer.make(ip: "127.0.0.1", port: viewer.port, family: dual.family)
    check(dual.family == AF_INET6 && mapped?.family == AF_INET6 && mapped?.ip == "127.0.0.1" && mapped?.isLoopback == true,
          "udp socket: dual-stack socket, IPv4 peers as mapped addresses")
    check(UdpPeer.make(ip: "fe80::1%lo0", port: 9, family: AF_INET)?.ip == nil && UdpPeer.make(ip: "::ffff:10.0.0.2", port: 9, family: AF_INET)?.ip == "10.0.0.2",
          "udp socket: an IPv4 socket reaches IPv4 (and mapped) addresses only")
    // A taken port falls back to an ephemeral one.
    let second = try UdpSocket(ip: "127.0.0.1", port: host.port)
    defer { second.close() }
    check(second.port != host.port && second.port != 0, "udp socket: a taken port falls back to an ephemeral port")
    check((try? UdpSocket(ip: "127.0.0.1", port: host.port, fallbackEphemeral: false)) == nil, "udp socket: ... unless told not to")
    // Closed, then the same port bound again at once, 50 times: the fd is gone when close returns.
    let probe = try UdpSocket(ip: "127.0.0.1", port: 0, fallbackEphemeral: false)
    let rebind = probe.port
    probe.close()
    var same = 0
    for _ in 0..<50 {
        guard let u = try? UdpSocket(ip: "127.0.0.1", port: rebind, fallbackEphemeral: false) else { continue }
        if u.port == rebind { same += 1 }
        u.close()
    }
    check(rebind != 0 && rebind != 7420 && same == 50, "udp socket: closed and bound again on the same port, 50 times (\(same))")
    // Failed sends are reported for the log, rate-limited.
    var reports: [String] = []
    host.onSendError = { reports.append($0) }
    let tooBig = Data(repeating: 0, count: 70_000)
    check(!host.send(tooBig, to: to) && !host.send(tooBig, to: to) && host.sendErrors == 2 && reports.count == 1,
          "udp socket: failed sends counted, reported once per 10 s (\(reports.first ?? "none"))")
    // UdpClose with a reason this host doesn't know still reaches the session (not a fatal decode).
    let close9 = Data(hex: "b3010009")!
    if case .udp(.close(1, 9))? = try? ClientMessage.decode(close9) {
        check((try? UdpPathMessage.decode(close9)) == nil, "udp: the host takes UdpClose with any reason; the strict codec still rejects it")
    } else { check(false, "udp: the host takes UdpClose with any reason") }
}

private func udpConfigTests() {
    check(HostConfig.knownKeys.contains("udp"), "udp config: host.json key known")
    check(HostConfig().offersUdpVideo(env: [:]), "udp config: on by default")
    check(!HostConfig().offersUdpVideo(env: ["GLIDE_UDP": "0"]), "udp config: GLIDE_UDP=0 turns it off")
    check(!HostConfig(udp: UdpSettings(enabled: false)).offersUdpVideo(env: [:]), "udp config: udp.enabled false turns it off")
    if let d = try? JSONEncoder().encode(HostConfig(udp: UdpSettings(enabled: false))), let c = try? JSONDecoder().decode(HostConfig.self, from: d) {
        check(c.udp?.enabled == false, "udp config: round-trips through host.json")
    } else { check(false, "udp config: round-trips through host.json") }
}
