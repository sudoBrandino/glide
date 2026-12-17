import Foundation
import GlideCore

// The host's per-request agent log lines (AgentRequestTracker, SECURITY_KEYS.md §3.3): matching
// replies to requests, the line format, and that nothing secret reaches a line.

private func u32(_ v: Int) -> [UInt8] { [UInt8(v >> 24 & 0xFF), UInt8(v >> 16 & 0xFF), UInt8(v >> 8 & 0xFF), UInt8(v & 0xFF)] }
private func str(_ b: [UInt8]) -> [UInt8] { u32(b.count) + b }
private func str(_ s: String) -> [UInt8] { str(Array(s.utf8)) }
/// One agent message: uint32 length, type, body.
private func frame(_ type: UInt8, _ body: [UInt8] = []) -> Data { Data(u32(body.count + 1) + [type] + body) }

func agentRequestLogTests() {
    typealias T = AgentRequestTracker

    // An ed25519 public key from `ssh-keygen -t ed25519`; `ssh-keygen -lf` printed this fingerprint.
    let pub = "AAAAC3NzaC1lZDI1NTE5AAAAIO14BwK135UCjPQFIQ+KTaIvpJCchkL9mvht1YbzRTQJ"
    let blob = [UInt8](Data(base64Encoded: pub)!)
    let fp = "SHA256:4y6ymj1HGov0uO2fHTyGbWSaxIuZ5+iq2fRFhiaAI48"
    check(T.fingerprint(keyBlob: Data(blob)) == fp, "agent log: fingerprint matches ssh-keygen -l")

    // Secrets with markers that must never show up in a line.
    let toSign = Array("SSHSIG-SECRET-DATA-TO-SIGN".utf8) + [0x00, 0x0A, 0xFF]
    let signature = str("ssh-ed25519") + str(Array("SECRET-SIGNATURE-BYTES".utf8))
    let bindPayload = str(blob) + str(Array("SECRET-SESSION-ID".utf8)) + str(Array("SECRET-BIND-SIG".utf8)) + [0]
    let sign = frame(T.signRequest, str(blob) + str(toSign) + u32(0))
    let bind = frame(T.extensionRequest, str("session-bind@openssh.com") + bindPayload)

    // A typical `ssh-keygen -Y sign` exchange, fed one byte at a time both ways.
    let t = T()
    var lines: [String] = []
    var started = 0
    func client(_ d: Data, _ now: TimeInterval) { for b in d { started += t.clientBytes(Data([b]), now: now).started.count } }
    func viewer(_ d: Data, _ now: TimeInterval) { for b in d { lines += t.viewerBytes(Data([b]), now: now).map(T.line) } }
    client(frame(T.requestIdentities), 10)
    viewer(frame(12, u32(1) + str(blob) + str("SECRET-COMMENT")), 10.038)
    client(bind, 11)
    viewer(frame(T.success), 11.012)
    client(sign, 12)
    check(started == 3 && t.waiting == 1 && lines.count == 2, "agent log: requests start when complete, end with their reply")
    viewer(frame(14, str(signature)), 16.2104)
    check(lines == [
        "REQUEST_IDENTITIES: success (IDENTITIES_ANSWER), 38 ms",
        "EXTENSION session-bind@openssh.com: success (SUCCESS), 12 ms",
        "SIGN_REQUEST ssh-ed25519 \(fp) flags 0: success (SIGN_RESPONSE), 4.21 s",
    ], "agent log: lines for identities, session-bind and a signature (\(lines))")

    // Redaction: no key blob, data, signature, comment or bind payload, in any encoding.
    let all = lines.joined(separator: "\n")
    let secrets = ["SECRET", pub, Data(blob).base64EncodedString(), Data(toSign).base64EncodedString(), Data(blob).hex, Data(toSign).hex,
                   Data(bindPayload).hex, String(decoding: toSign, as: UTF8.self)]
    check(!secrets.contains { all.contains($0) } && !lines.contains { $0.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) } },
          "agent log: no key material, signed data, signature or session-bind payload in a line")
    // And none of it is kept: a request holds only the fields the line shows.
    let req = T().clientBytes(sign, now: 0).started.first
    check(req?.type == T.signRequest && req?.extensionName == nil && req?.keyType == "ssh-ed25519" && req?.fingerprint == fp && req?.flags == 0,
          "agent log: a sign request keeps its key type, fingerprint and flags only")

    // Outcomes: agent failure, extension failure, channel closed, timeout (and a late reply).
    let f = T()
    _ = f.clientBytes(sign + frame(T.extensionRequest, str("query")) + bind + frame(T.requestIdentities), now: 0)
    let failed = f.viewerBytes(frame(T.failure) + frame(T.extensionFailure) + frame(T.failure) + frame(T.failure), now: 60).map(T.line)
    check(failed == [
        "SIGN_REQUEST ssh-ed25519 \(fp) flags 0: agent failure (declined, timed out or busy in the PC's dialog, or its agent refused), 60.00 s",
        "EXTENSION query: agent failure (EXTENSION_FAILURE), 60.00 s",
        "EXTENSION session-bind@openssh.com: agent failure (refused by the PC or its agent), 60.00 s",
        "REQUEST_IDENTITIES: agent failure (refused by the PC or its agent), 60.00 s",
    ], "agent log: agent failures, worded by request type (\(failed))")

    let c = T()
    _ = c.clientBytes(frame(T.requestIdentities) + sign, now: 1)
    let closed = c.viewerBytes(frame(12, u32(0)), now: 1.5).map(T.line) + c.close("by the viewer: rate limited", now: 2.25).map(T.line)
    check(closed == [
        "REQUEST_IDENTITIES: success (IDENTITIES_ANSWER), 500 ms",
        "SIGN_REQUEST ssh-ed25519 \(fp) flags 0: channel closed (by the viewer: rate limited), 1.25 s",
    ] && c.waiting == 0 && c.close("again", now: 3).isEmpty, "agent log: a close ends what is waiting, once (\(closed))")

    let o = T()
    check(o.nextDeadline == nil, "agent log: no deadline with nothing waiting")
    _ = o.clientBytes(sign, now: 0)
    check(o.nextDeadline == T.timeout, "agent log: deadline is the request's start + timeout")
    check(o.expire(now: T.timeout - 1).isEmpty, "agent log: no timeout before \(Int(T.timeout)) s")
    let timedOut = o.expire(now: T.timeout).map(T.line)
    check(timedOut == ["SIGN_REQUEST ssh-ed25519 \(fp) flags 0: timeout (no reply after 120 s), 120.00 s"] && o.expire(now: 500).isEmpty,
          "agent log: timeout logged once (\(timedOut))")
    let late = o.viewerBytes(frame(14, str(signature)), now: 130).map(T.line)
    check(late == ["SIGN_REQUEST ssh-ed25519 \(fp) flags 0: success (SIGN_RESPONSE), 130.00 s (late: after its timeout line)"]
          && o.close("by the client", now: 131).isEmpty, "agent log: a late reply says so (\(late))")
    let o2 = T()
    _ = o2.clientBytes(sign, now: 0)
    _ = o2.expire(now: 200)
    check(o2.close("by the client", now: 201).isEmpty, "agent log: a close doesn't log a timed-out request again")

    // nextDeadline: the earliest request not timed out yet; one timer per connection follows it.
    let d = T()
    _ = d.clientBytes(frame(T.requestIdentities), now: 5)
    _ = d.clientBytes(sign, now: 7)
    _ = d.clientBytes(bind, now: 50)
    check(d.nextDeadline == 5 + T.timeout, "agent log: deadline of the oldest request")
    _ = d.viewerBytes(frame(12, u32(0)), now: 6)
    check(d.nextDeadline == 7 + T.timeout, "agent log: a reply moves the deadline to the next request")
    check(d.expire(now: 7 + T.timeout).count == 1 && d.nextDeadline == 50 + T.timeout,
          "agent log: a timed-out request no longer sets the deadline")
    check(d.expire(now: 50 + T.timeout).count == 1 && d.nextDeadline == nil && d.waiting == 2,
          "agent log: no deadline once everything waiting has timed out")
    _ = d.close("by the client", now: 400)
    check(d.nextDeadline == nil, "agent log: no deadline after a close")

    // Rate cap: 20 lines a second per channel, then one line for the rest.
    var lim = LineLimiter()
    let burst = (0..<25).map { "line \($0)" }
    let first = lim.admit(burst, now: 100)
    let more = lim.admit(["x"], now: 100.5)
    let next = lim.admit(["line 25"], now: 101)
    check(first == Array(burst.prefix(LineLimiter.perSecond)) && more.isEmpty
          && next == ["6 more request lines not logged (over 20 a second)", "line 25"], "agent log: lines capped at 20 a second (\(next))")
    _ = lim.admit(burst, now: 102)
    check(lim.flush() == ["5 more request lines not logged (over 20 a second)"] && lim.flush().isEmpty,
          "agent log: a channel's end reports what was left out, once")
    check(LineLimiter.suppressedLine(1) == "1 more request line not logged (over 20 a second)", "agent log: suppressed note, singular")
    // Two channels each under their own limit still meet the session's (SSHAgentForwarding).
    var a = LineLimiter(), b = LineLimiter(), session = LineLimiter(noun: "ignored UsbAttach line")
    let fifteen = (0..<15).map { "r\($0)" }
    let both = a.admit(fifteen, now: 50) + b.admit(fifteen, now: 50)
    let kept = session.admit(both, now: 50)
    check(both.count == 30 && kept.count == LineLimiter.perSecond && session.flush() == ["10 more ignored UsbAttach lines not logged (over 20 a second)"],
          "line limiter: per-channel limits stacked under a session limit; the note names what was left out")
    // A channel's note counts as the lines it left out: past the session's window, they join its note.
    var ch = LineLimiter(), s2 = LineLimiter()
    _ = ch.admitCounted((0..<50).map { ("q\($0)", 1) }, now: 10)
    let full = s2.admitCounted((0..<19).map { ("s\($0)", 1) }, now: 10)
    let note = ch.flushCounted()
    let passed = s2.admitCounted(note, now: 10.5)
    let lateLine = s2.admitCounted([("t", 1)], now: 10.6)
    check(full.count == 19 && note.first?.count == 30 && passed.count == 1 && lateLine.isEmpty
          && s2.flushCounted().first.map { $0.count == 1 && $0.line.hasPrefix("1 more") } == true,
          "line limiter: a note for 30 lines takes the session window's last slot and fills it")
    var s3 = LineLimiter()
    _ = s3.admit((0..<20).map { "u\($0)" }, now: 20)
    _ = s3.admitCounted(note, now: 20.5)
    check(s3.flush() == ["30 more request lines not logged (over 20 a second)"],
          "line limiter: a note left out by a full window adds the 30 lines it stands for")

    // Flags, names, odd requests.
    check(T.flagsText(0) == "flags 0" && T.flagsText(2) == "flags 0x2 (rsa-sha2-256)" && T.flagsText(6) == "flags 0x6 (rsa-sha2-256, rsa-sha2-512)"
          && T.flagsText(0x9) == "flags 0x9 (other bits)", "agent log: signature flags")
    check(T.elapsed(0) == "0 ms" && T.elapsed(0.9994) == "999 ms" && T.elapsed(0.9996) == "1.00 s" && T.elapsed(1) == "1.00 s"
          && T.elapsed(-1) == "0 ms",
          "agent log: elapsed time")
    let odd = T()
    let hostile = frame(T.extensionRequest, str("evil\nFAKE LINE\u{1B}[31m@x") + [1, 2, 3])
    let rsa = frame(T.signRequest, str(str("ssh-rsa\n") + [1, 2]) + str([9]) + u32(4))
    let started2 = odd.clientBytes(hostile + rsa + frame(T.signRequest, [0, 0]) + Data(u32(0)) + frame(17, str("ssh-ed25519") + str("PRIVATE-KEY")), now: 0).started
    let oddLines = started2.map(T.describe)
    check(oddLines == [
        "EXTENSION evilFAKELINE31m@x…",
        "SIGN_REQUEST ssh-rsa… \(T.fingerprint(keyBlob: Data(str("ssh-rsa\n") + [1, 2]))) flags 0x4 (rsa-sha2-512)",
        "SIGN_REQUEST (too large or malformed to read)",
        "empty message",
        "ADD_IDENTITY",
    ], "agent log: client-chosen names filtered, malformed and empty requests named, other bodies unread (\(oddLines))")
    let anyReq = T().clientBytes(frame(T.requestIdentities), now: 0).started[0]
    check(T.describe(.reply(nil), of: anyReq) == "empty reply" && T.describe(.reply(99), of: anyReq) == "success (type 99)"
          && T.requestName(200) == "type 200",
          "agent log: unknown types named by number")

    // A sign request over the viewer's 64 KiB limit is named, not buffered whole; one at it is read.
    let big = T()
    let bigSign = frame(T.signRequest, str(blob) + str([UInt8](repeating: 0x41, count: T.frameMax)) + u32(0))
    let bigReq = big.clientBytes(bigSign, now: 0).started
    check(bigReq.map(T.describe) == ["SIGN_REQUEST (too large or malformed to read)"], "agent log: an oversized sign request")
    let atMax = frame(T.signRequest, str(blob) + str([UInt8](repeating: 0x41, count: T.frameMax - 1 - (4 + blob.count) - 4 - 4)) + u32(2))
    check(atMax.count == 4 + T.frameMax && T().clientBytes(atMax, now: 0).started.first?.flags == 2,
          "agent log: a sign request of exactly frameMax is read")

    // A reply nobody asked for is ignored; too many requests in flight: gives up on the channel, once.
    let g = T()
    check(g.viewerBytes(frame(T.success), now: 0).isEmpty, "agent log: unsolicited reply ignored")
    var gaveUp = 0
    for i in 0...T.maxPending { if g.clientBytes(frame(T.requestIdentities), now: Double(i)).gaveUp { gaveUp += 1 } }
    check(gaveUp == 1 && g.gaveUp && g.waiting == 0 && g.unexpiredWaiting == 0 && g.viewerBytes(frame(12, u32(0)), now: 99).isEmpty
          && !g.clientBytes(frame(T.requestIdentities), now: 100).gaveUp, "agent log: gives up past \(T.maxPending) waiting requests")

    // unexpiredWaiting drops once a request times out, while waiting keeps counting it for a late reply.
    let exp = T(timeout: 10)
    _ = exp.clientBytes(frame(T.requestIdentities), now: 1)
    check(exp.waiting == 1 && exp.unexpiredWaiting == 1 && exp.nextDeadline == 11, "agent log: custom timeout before expiry")
    check(exp.expire(now: 11).count == 1 && exp.waiting == 1 && exp.unexpiredWaiting == 0 && exp.nextDeadline == nil,
          "agent log: unexpiredWaiting drops to 0 after timeout")
}
