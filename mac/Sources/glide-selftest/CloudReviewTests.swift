import CoreFoundation
import CryptoKit
import Foundation
import GlideCore
import Network

// ENTERPRISE.md §6.7 client behaviour (the review fixes): managed configuration source, CloudURL
// as an origin, loopback by IP, the exact relay URL, revocation keeping the last settings, view
// only, busy hosts, tolerant decoding, grant lifetime, enrollment and device-code retries, audit
// drops, the viewer's LAN gate, client.error, GET /v1/device per hub connection, the approval
// text, idempotent /end, and the display-string sanitizer.

/// HTTP transport answering from a script; `nil` = a network error.
final class ScriptTransport: CloudHTTPTransport, @unchecked Sendable {
    let lock = NSLock()
    private(set) var requests: [URLRequest] = []
    var handler: (URLRequest) -> (Int, String)?

    init(_ handler: @escaping (URLRequest) -> (Int, String)?) { self.handler = handler }

    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let r = lock.withLock { () -> (Int, String)? in
            requests.append(request)
            return handler(request)
        }
        guard let (status, body) = r else { throw CloudError.transport("offline") }
        return (Data(body.utf8), HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: nil)!)
    }

    var all: [URLRequest] { lock.withLock { requests } }
    func count(_ method: String, _ path: String) -> Int { all.filter { $0.httpMethod == method && $0.url?.path == path }.count }
}

func cloudReviewTests() throws {
    cloudTextTests()
    managedSourceTests()
    originTests()
    try tolerantDecodingTests()
    offerReviewTests()
    viewOnlyTests()
    grantLifetimeTests()
    enrollRetryTests()
    devicePollTests()
    signInCancelTests()
    auditDropTests()
    viewerLANGateTests()
    relayFailureTests()
    approvalTextTests()
    endSessionTests()
    try revocationTests()
    try deviceRefreshTests()
    enrollmentFileFailureTests()
    try enrollmentProofTests()
}

// MARK: Display strings (Windows parity)

func cloudTextTests() {
    let nasty = "A\u{7}d\u{200E}a\u{200F} \u{061C}L\u{202A}o\u{202E}v\u{2066}e\u{2069}\u{2028}l\u{2029}a\u{FEFF}c\u{200B}e\u{E0041}\u{E007F}\u{FE0F}\u{E0100}\u{180B}"
    check(CloudText.strip(nasty) == "Ada Lovelace", "text: controls, bidi marks and overrides, separators, Cf, tags, variation selectors removed (\(CloudText.strip(nasty).unicodeScalars.map { String($0.value, radix: 16) }))")
    check(CloudText.strip("  Ada \t\n  Lovelace  ") == "Ada Lovelace", "text: whitespace runs collapse, trimmed")
    check(CloudText.strip("x\u{00AD}y\u{2060}z") == "xyz", "text: every Cf format character removed (soft hyphen, word joiner)")
    let long = CloudText.clean(String(repeating: "n", count: 80))
    check(long.count == 64 && long.hasSuffix("…"), "text: names capped at 64 with an ellipsis")
    check(CloudText.clean(String(repeating: "n", count: 64)) == String(repeating: "n", count: 64), "text: 64 characters is not truncated")
    check(CloudText.name("\u{202E}\u{200B}", fallback: "the computer") == "the computer", "text: nothing left -> fallback")
    // Emails keep their real domain.
    check(CloudText.email("it@yourcompany.com.evil.example") == "it@yourcompany.com.evil.example", "email: a short address is shown whole (.evil.example visible)")
    let spoof = CloudText.email(String(repeating: "i", count: 50) + "@yourcompany.com.evil.example")
    check(spoof.count == 64 && spoof.hasSuffix("…@yourcompany.com.evil.example") && spoof.hasPrefix("iii"),
          "email: over 64 -> the local part is shortened, never the domain (\(spoof))")
    check(!CloudText.email(String(repeating: "i", count: 50) + "@yourcompany.com.evil.example").hasSuffix("yourcompany.com.e…"), "email: never cut at the end")
    let hugeDomain = CloudText.email("it@" + String(repeating: "sub.", count: 20) + "yourcompany.com.evil.example")
    check(hugeDomain.count == 64 && hugeDomain.hasPrefix("…") && hugeDomain.hasSuffix(".evil.example") && !hugeDomain.contains("@"),
          "email: a domain over 64 alone keeps its end behind a leading ellipsis (\(hugeDomain))")
    check(CloudText.email("it@yourcompany.com\u{202E}elpmaxe.live") == "it@yourcompany.comelpmaxe.live", "email: bidi override removed")
    let u = CloudUser(id: "u", email: String(repeating: "a", count: 70) + "@evil.example", name: String(repeating: "N", count: 70) + "\u{202E}")
    check(u.label.hasPrefix(String(repeating: "N", count: 63) + "… (") && u.label.hasSuffix("…@evil.example)") && !u.label.unicodeScalars.contains("\u{202E}"),
          "text: user label = name (≤ 64) and email (≤ 64, domain kept), cleaned")
    check(PairedViewer.displayName("PC\u{202E}gpj.exe\u{200B}") == "PCgpj.exe", "text: paired viewer names use the same rules")
    check(CloudText.name("\u{3164}\u{115F}\u{2800}\u{FFA0}\u{034F}\u{FFFC}", fallback: "unnamed") == "unnamed",
          "text: invisible letters (Hangul fillers, braille blank, CGJ, U+FFFC) removed, like Windows")
    check(CloudText.strip("e" + String(repeating: "\u{0301}", count: 40)).unicodeScalars.count == 1 + CloudText.maxMarks,
          "text: at most 4 combining marks per character")
    check(!CloudID.isValid("ses-1") && CloudID.isValid("ses_1A"), "ids: [A-Za-z0-9_] only, like Windows")
    let env = try? JSONDecoder().decode(CloudErrorEnvelope.self, from: Data(#"{"error":{"code":"x","message":"\#(String(repeating: "m", count: 300))\u202E"}}"#.utf8))
    check(env.map { $0.error.message.count == 200 && !$0.error.message.unicodeScalars.contains("\u{202E}") } == true, "text: cloud error messages cleaned, at most 200")
}

// MARK: 1. Managed configuration source (§6.7)

func managedSourceTests() {
    let k = ManagedConfig.keys
    let all: [String: Any] = [k.cloudURL: "https://g.example.com", k.enrollmentToken: "enr_x", k.deviceName: "Desk", k.tags: ["owner:mallory@example.com"], k.disableLANMode: true]
    let user = ManagedConfig.read(DictionarySource(all, forced: []))
    check(user.cloudURL == nil && user.enrollmentToken == nil && !user.isCloudConfigured, "config: CloudURL and EnrollmentToken in ordinary preferences are ignored")
    check(user.deviceName == nil && user.tags.isEmpty, "config: DeviceName and Tags (enrollment input) need a profile too")
    check(user.disableLANMode, "config: DisableLANMode is read from anywhere (it can only be stricter)")
    check(user.problems.contains { $0.contains("CloudURL") && $0.contains("configuration profile") }, "config: the ignored value is reported")
    let partial = ManagedConfig.read(DictionarySource(all, forced: [k.cloudURL]))
    check(partial.cloudURL != nil && partial.enrollmentToken == nil && !partial.isCloudConfigured, "config: each key needs its own profile value")
    let forced = ManagedConfig.read(DictionarySource(all, forced: [k.cloudURL, k.enrollmentToken, k.deviceName, k.tags]))
    check(forced.isCloudConfigured && forced.deviceName == "Desk", "config: forced values are honoured")
    // The real CFPreferences path: a value written to the user's preferences is not forced.
    let domain = "dev.brandino.glide.selftest.\(getpid())" as CFString
    CFPreferencesSetAppValue(k.cloudURL as CFString, "https://g.example.com" as CFString, domain)
    CFPreferencesSetAppValue(k.enrollmentToken as CFString, "enr_x" as CFString, domain)
    CFPreferencesSetAppValue(k.disableLANMode as CFString, kCFBooleanTrue, domain)
    CFPreferencesAppSynchronize(domain)
    let src = PreferencesSource(domain: domain as String)
    let real = ManagedConfig.read(src)
    check(src.value(forKey: k.cloudURL) != nil && !src.isForced(k.cloudURL) && real.cloudURL == nil && real.disableLANMode,
          "config: CFPreferences user value -> not forced (CFPreferencesAppValueIsForced), ignored; DisableLANMode still applies")
    for key in [k.cloudURL, k.enrollmentToken, k.disableLANMode] { CFPreferencesSetAppValue(key as CFString, nil, domain) }
    CFPreferencesAppSynchronize(domain)
}

// MARK: 2. CloudURL origin, loopback by IP, exact relay URL

func originTests() {
    func parse(_ s: String) -> String? { try? ManagedConfig.parseCloudURL(s).get().absoluteString }
    check(parse("https://g.example.com/") == "https://g.example.com" && parse("https://g.example.com") == "https://g.example.com"
          && parse("https://g.example.com:8443") == "https://g.example.com:8443", "origin: https://host[:port], a lone / allowed")
    for bad in ["https://g.example.com/base", "https://g.example.com/v1/", "https://g.example.com//", "https://g.example.com/#f",
                "https://g.example.com?", "https://g.example.com/?a=1", "https://u@g.example.com"] {
        check(parse(bad) == nil, "origin: \(bad) refused")
    }
    for lo in ["127.0.0.1", "127.5.6.7", "127.255.255.255", "::1", "[::1]", "0:0:0:0:0:0:0:1"] { check(ManagedConfig.isLoopback(lo), "loopback: \(lo)") }
    for not in ["127.example.com", "localhost", "128.0.0.1", "127.1", "::2", "::ffff:127.0.0.1", "127.0.0.1.nip.io", ""] {
        check(!ManagedConfig.isLoopback(not), "loopback: \(not) is not a loopback IP")
    }
    check(parse("http://127.example.com") == nil && parse("http://localhost:8787") == nil && parse("http://127.0.0.1:8787") == "http://127.0.0.1:8787"
          && parse("http://[::1]:8787") != nil, "origin: plain http only for a loopback IP")
    let cloud = URL(string: "https://g.example.com")!
    func relay(_ u: String, _ c: URL = cloud) -> Bool { RelayEndpoint.url(u, ticket: "t", sessionId: "ses_1", cloudURL: c) != nil }
    check(relay("wss://g.example.com/v1/relay/ses_1") && relay("wss://G.example.com:443/v1/relay/ses_1"), "relay: wss://<CloudURL host:port>/v1/relay/<sid>")
    for bad in ["wss://g.example.com/v1/relay/ses_1/x", "wss://g.example.com/x/v1/relay/ses_1", "wss://g.example.com/v1/relay/ses_12",
                "wss://g.example.com/v1/relay/ses_1?a=b", "wss://g.example.com/v1/relay/ses_1#f", "wss://g.example.com:8443/v1/relay/ses_1",
                "wss://g.example.com/v1/relay/%73es_1", "wss://g.example.com.evil.example/v1/relay/ses_1", "ws://g.example.com/v1/relay/ses_1"] {
        check(!relay(bad), "relay: \(bad) refused")
    }
    check(relay("ws://127.0.0.1:8787/v1/relay/ses_1", URL(string: "http://127.0.0.1:8787")!), "relay: ws for a loopback development cloud")
}

// MARK: 6. Tolerant decoding

func tolerantDecodingTests() throws {
    let key = String(repeating: "07", count: 32)
    check(try HubServerFrame.decode(#"{"type":"hello"}"#) == .hello(deviceId: "", settings: OrgSettingsUpdate(), serverTime: nil),
          "decode: hello without device_id or settings -> defaults, settings unchanged")
    let bare = #"{"type":"session_offer","session_id":"ses_1","viewer":{"public_key":"\#(key)"},"relay_url":"wss://g.example.com/v1/relay/ses_1","ticket":"t"}"#
    if case let .sessionOffer(o) = try HubServerFrame.decode(bare) {
        check(o.user.label == "an organization user" && o.approval == .required && o.permissions == .none && o.viewer.name.isEmpty,
              "decode: offer without user/approval/permissions -> an organization user, required, most restrictive")
    } else { check(false, "decode: minimal offer accepted") }
    for (missing, json) in [
        ("ticket", #"{"type":"session_offer","session_id":"ses_1","viewer":{"public_key":"\#(key)"},"relay_url":"wss://g.example.com/v1/relay/ses_1"}"#),
        ("relay_url", #"{"type":"session_offer","session_id":"ses_1","viewer":{"public_key":"\#(key)"},"ticket":"t"}"#),
        ("viewer key", #"{"type":"session_offer","session_id":"ses_1","viewer":{"name":"V"},"relay_url":"wss://g.example.com/v1/relay/ses_1","ticket":"t"}"#),
    ] {
        if case .invalidOffer(sessionId: "ses_1", _) = try HubServerFrame.decode(json) { check(true, "decode: offer missing \(missing) -> rejected, session id known") }
        else { check(false, "decode: offer missing \(missing)") }
    }
    if case .invalidOffer(sessionId: nil, _) = try HubServerFrame.decode(#"{"type":"session_offer","ticket":"t"}"#) { check(true, "decode: offer without session_id -> rejected, nothing to answer") }
    else { check(false, "decode: offer without session_id") }
    let longReason = String(repeating: "x", count: 300)
    if case let .revoked(r) = try HubServerFrame.decode(#"{"type":"revoked","reason":"bad\u202e\u0007 \#(longReason)"}"#) {
        check(!r.unicodeScalars.contains { $0.value == 0x202E || $0.value == 0x07 } && r.count <= CloudText.maxName,
              "decode: a revoked reason is cleaned and capped like other cloud display text")
    } else { check(false, "decode: revoked frame") }
    let dec = JSONDecoder()
    let er = try dec.decode(EnrollResponse.self, from: Data(#"{"device_id":"dev_1","device_token":"gd_x"}"#.utf8))
    check(er.settings == OrgSettingsUpdate() && er.org.id.isEmpty, "decode: enrollment without settings or org -> defaults")
    // Missing or partial settings with nothing known: LAN mode and LAN pairing stay off (§6.7).
    let fresh = try er.settings.applied(to: nil)
    check(!fresh.lanMode && !fresh.allowLocalPairing && fresh.ownerAccess && fresh.userSessionHours == 12
          && !ManagedPolicy(settings: fresh, disableLANMode: false, appVersion: "1", managed: true).lanAllowed,
          "decode: enrollment without settings -> LAN off, other keys the §7 defaults")
    let partialEnroll = try dec.decode(EnrollResponse.self, from: Data(#"{"device_id":"dev_1","device_token":"gd_x","settings":{"lan_mode":true}}"#.utf8))
    check(try partialEnroll.settings.applied(to: nil) == OrgSettings(lanMode: true), "decode: enrollment with only lan_mode -> pairing stays off")
    if case let .hello(_, u, _) = try HubServerFrame.decode(#"{"type":"hello","settings":{"owner_access":false}}"#) {
        let known = OrgSettings(lanMode: true, allowLocalPairing: true)
        check(try u.applied(to: nil) == OrgSettings(ownerAccess: false) && (try u.applied(to: known)) == OrgSettings(lanMode: true, allowLocalPairing: true, ownerAccess: false)
              && (try OrgSettingsUpdate().applied(to: OrgSettings(minAppVersion: "9"))) == OrgSettings(minAppVersion: "9"),
              "decode: a partial or empty hello merges over the known settings (LAN off when nothing is known)")
    } else { check(false, "decode: partial hello") }
    check((try? dec.decode(EnrollResponse.self, from: Data(#"{"device_id":"dev_1","org":{"id":"o"}}"#.utf8))) == nil, "decode: enrollment without device_token rejected")
    let di = try dec.decode(DeviceInfo.self, from: Data(#"{"settings":{"lan_mode":false}}"#.utf8))
    check(di.name.isEmpty && di.tags.isEmpty, "decode: GET /v1/device with only settings (not read: the hub's are the source)")
    let sr = try dec.decode(SessionResponse.self, from: Data(#"{"session_id":"ses_1","relay_url":"wss://g.example.com/v1/relay/ses_1","ticket":"t","host":{"public_key":"\#(key)"}}"#.utf8))
    check(RelayPin(sr)?.hostName == "the computer" && sr.permissions == .none, "decode: session without host.name/permissions -> defaults")
    check((try? dec.decode(SessionResponse.self, from: Data(#"{"session_id":"ses_1","relay_url":"wss://g.example.com/v1/relay/ses_1","host":{"public_key":"\#(key)"}}"#.utf8))) == nil,
          "decode: session without ticket rejected")
    let hosts = try dec.decode(HostsResponse.self, from: Data(#"{"hosts":[{"id":"dev_h","name":"Evil‮ Mac","tags":["a​b"]}]}"#.utf8))
    check(hosts.hosts[0].name == "Evil Mac" && hosts.hosts[0].tags == ["ab"], "decode: host names and tags cleaned for display")

    // The hub client turns a rejected offer into an event; the host answers policy.
    let lock = NSLock()
    var events: [HubEvent] = []
    var sockets: [FakeSocket] = []
    let hub = HubClient(request: { URLRequest(url: URL(string: "wss://g.example.com/v1/hub")!) },
                        factory: { r in let s = FakeSocket(request: r); lock.withLock { sockets.append(s) }; return s },
                        queue: DispatchQueue(label: "test.hub2"), schedule: { _, _ in }, random: { 0.5 })
    hub.onEvent = { e in lock.withLock { events.append(e) } }
    hub.start()
    _ = waitUntil { lock.withLock { sockets.count == 1 } }
    lock.withLock { sockets[0] }.pushText(#"{"type":"session_offer","session_id":"ses_9","viewer":{"name":"V"},"ticket":"t"}"#)
    check(waitUntil { lock.withLock { events.contains { if case .invalidOffer("ses_9", _) = $0 { return true }; return false } } },
          "hub: an offer missing a security field -> invalidOffer(session id) for a policy decline")
    hub.stop()

    // A session answer missing a security field: rejected, and the viewer ends the session.
    let t = ScriptTransport { r in
        switch (r.httpMethod ?? "", r.url?.path ?? "") {
        case ("POST", "/v1/sessions"): return (201, #"{"session_id":"ses_5","relay_url":"wss://g.example.com/v1/relay/ses_5","host":{"public_key":"\#(key)"}}"#)
        case ("POST", "/v1/sessions/ses_5/end"): return (204, "")
        default: return (404, "")
        }
    }
    let c = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd", userToken: "gu", transport: t)
    if case .failure = blocking({ try await c.createSession(hostId: "dev_h") }) {
        check(t.count("POST", "/v1/sessions/ses_5/end") == 1, "client: an invalid session answer is rejected and ended (/end)")
    } else { check(false, "client: invalid session answer rejected") }
}

// MARK: 5, 7. Offers: busy, prompt outcome, grant lifetime

func offerReviewTests() {
    let now = Date()
    check(OfferDecision.afterPrompt(accepted: true, reason: "", expiresAt: CloudTime.format(now.addingTimeInterval(30)), busy: false, now: now) == .accept,
          "prompt: accepted in time -> accept")
    check(OfferDecision.afterPrompt(accepted: true, reason: "", expiresAt: CloudTime.format(now.addingTimeInterval(-1)), busy: false, now: now) == .decline("timeout"),
          "prompt: accepted after expires_at -> timeout")
    check(OfferDecision.afterPrompt(accepted: true, reason: "", expiresAt: nil, busy: true, now: now) == .decline("busy"),
          "prompt: a session started meanwhile -> busy")
    check(OfferDecision.afterPrompt(accepted: false, reason: "declined", expiresAt: nil, busy: false) == .decline("declined")
          && OfferDecision.afterPrompt(accepted: false, reason: "timeout", expiresAt: nil, busy: false) == .decline("timeout"),
          "prompt: Decline -> declined, no answer in 50 s -> timeout")
    check(OfferDecision.afterPrompt(accepted: true, reason: "", expiresAt: nil, busy: false, paused: true, now: now) == .decline("declined")
          && OfferDecision.afterPrompt(accepted: true, reason: "", expiresAt: nil, busy: false, updateRequired: true, now: now) == .decline("policy"),
          "prompt: paused or the org minimum raised while asking -> declined / policy")
}

func grantLifetimeTests() {
    let key = String(repeating: "07", count: 32)
    func offer(expires: Date) -> SessionOffer {
        try! JSONDecoder().decode(SessionOffer.self, from: Data(#"{"session_id":"ses_1","viewer":{"public_key":"\#(key)"},"relay_url":"wss://g.example.com/v1/relay/ses_1","ticket":"t","expires_at":"\#(CloudTime.format(expires))"}"#.utf8))
    }
    let received = Date(timeIntervalSince1970: 1_800_000_000)
    let accepted = received.addingTimeInterval(40)  // after a 40 s prompt
    let g1 = SessionGrant(offer: offer(expires: received.addingTimeInterval(3600)), now: accepted)
    check(g1.map { abs($0.expiresAt.timeIntervalSince(accepted) - 120) < 1 } == true, "grant: lifetime starts at acceptance (accept + 120 s)")
    let g2 = SessionGrant(offer: offer(expires: received.addingTimeInterval(60)), now: accepted)
    check(g2.map { abs($0.expiresAt.timeIntervalSince(received.addingTimeInterval(60))) < 1 } == true, "grant: …capped at expires_at when that is earlier")
    let o = offer(expires: received.addingTimeInterval(60))
    check(OfferDecision.decide(o, cloudURL: URL(string: "https://g.example.com")!, busy: false, paused: false, updateRequired: false, now: received.addingTimeInterval(61)) == .decline("timeout"),
          "offer: expired -> timeout")
}

// MARK: 4. View only

func viewOnlyTests() {
    let viewOnly = CloudPermissions(control: false, clipboard: .both, files: .both, audio: true)
    check(!ManagedPermissions.hostAdaptsDisplay(viewOnly) && ManagedPermissions.hostAdaptsDisplay(.full) && ManagedPermissions.hostAdaptsDisplay(nil),
          "view only: the viewer's size never changes this Mac's display mode (LAN and control sessions do)")
    check(ManagedPermissions.hostAccepts(.viewSize(w: 1920, h: 1080), viewOnly), "view only: ViewSize still accepted (scaling)")
    check(!ManagedPermissions.hostAccepts(.setDisplayPreference(mode: 1), viewOnly) && !ManagedPermissions.viewerMaySend(.setDisplayPreference(mode: 1), viewOnly),
          "view only: no SetDisplayPreference either way")
}

// MARK: 8. Enrollment retries

func enrollRetryTests() {
    check(EnrollRetry.isFinal(.http(status: 401, code: "invalid_enrollment_token", message: "")) && EnrollRetry.isFinal(.http(status: 409, code: "device_revoked", message: ""))
          && EnrollRetry.isFinal(.http(status: 401, code: "proof_required", message: "")),
          "enroll: final on 401 invalid_enrollment_token, 401 proof_required and 409 device_revoked")
    check(!EnrollRetry.isFinal(.http(status: 401, code: "invalid_proof", message: "")), "enroll: 401 invalid_proof is retried")
    for e: CloudError in [.http(status: 401, code: "unauthorized", message: ""), .http(status: 403, code: "token_expired", message: ""),
                          .http(status: 400, code: "invalid_request", message: ""), .http(status: 429, code: "rate_limited", message: ""),
                          .http(status: 500, code: "http_500", message: ""), .http(status: 409, code: "conflict", message: ""), .transport("offline")] {
        check(!EnrollRetry.isFinal(e), "enroll: \(e) is retried")
    }
    var b = EnrollRetry.backoff()
    let seq = (0..<10).map { _ in b.next(random: 0.5) }
    check(seq == [5, 10, 20, 40, 80, 160, 320, 600, 600, 600], "enroll: backoff 5 s doubling to 10 min (\(seq))")
    var j = EnrollRetry.backoff()
    check(abs(j.next(random: 0) - 4) < 1e-9 && abs(j.next(random: 0.999999) - 12) < 1e-3, "enroll: ±20 % jitter")
    // Through CloudDevice: a 500 keeps retrying; an old guessed code is no longer final.
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-enrollretry-\(getpid())")
    defer { try? FileManager.default.removeItem(at: dir) }
    let cfg = ManagedConfig.read(DictionarySource(["CloudURL": "https://g.example.com", "EnrollmentToken": "enr_x"]))
    func run(_ status: Int, _ code: String) -> CloudDevice.State {
        let t = ScriptTransport { _ in (status, #"{"error":{"code":"\#(code)","message":""}}"#) }
        let d = CloudDevice(kind: .host, identity: testIdentity(1), store: EnrollmentStore.file(for: .host, in: dir), config: cfg,
                            transport: t, wsFactory: { _ in FakeSocket() })
        d.start()
        _ = waitUntil { d.queue.sync { if case .failed = d.status.state { return true }; return false } }
        let st = d.queue.sync { d.status.state }
        d.stop()
        return st
    }
    if case .failed(_, final: true) = run(401, "invalid_enrollment_token") { check(true, "enroll: invalid_enrollment_token stops for good") } else { check(false, "enroll: 401 final") }
    if case .failed(_, final: false) = run(401, "token_expired") { check(true, "enroll: a guessed code (token_expired) is retried") } else { check(false, "enroll: token_expired retried") }
    if case .failed(_, final: false) = run(503, "unavailable") { check(true, "enroll: 503 is retried") } else { check(false, "enroll: 503 retried") }
}

// MARK: 9. Device-code polling

func devicePollTests() {
    check(DeviceAuthPoll.next(after: .http(status: 503, code: "http_503", message: ""), interval: 5) == .retry(after: 10)
          && DeviceAuthPoll.next(after: .http(status: 429, code: "rate_limited", message: ""), interval: 5, failures: 1) == .retry(after: 20)
          && DeviceAuthPoll.next(after: .http(status: 500, code: "x", message: ""), interval: 5, failures: 9) == .retry(after: 60)
          && DeviceAuthPoll.next(after: .transport("x"), interval: 90, failures: 3) == .retry(after: 90),
          "poll: network, 429 and 5xx retry at least interval apart, backing off")
    for e: CloudError in [.http(status: 401, code: "unauthorized", message: ""), .http(status: 404, code: "not_found", message: ""),
                          .http(status: 400, code: "invalid_request", message: ""), .decoding("x")] {
        if case .failed = DeviceAuthPoll.next(after: e, interval: 5) { check(true, "poll: \(e) stops polling") } else { check(false, "poll: \(e) stops") }
    }
    let start = try! JSONDecoder().decode(DeviceAuthStart.self, from: Data(#"{"device_code":"dc","user_code":"U","verification_uri":"https://g.example.com/auth/device","interval":5,"expires_in":600}"#.utf8))
    func poll(_ script: [(Int, String)?]) -> (Result<DeviceTokenResponse, CloudError>, [TimeInterval], Int) {
        var i = 0
        let t = ScriptTransport { _ in defer { i += 1 }; return i < script.count ? script[i] : (503, "") }
        let c = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd", transport: t)
        let lock = NSLock()
        var clock = Date(timeIntervalSince1970: 1_800_000_000)
        var sleeps: [TimeInterval] = []
        let r = blocking { await DeviceAuthPoll.run(client: c, start: start, isCancelled: { false }, now: { lock.withLock { clock } },
                                                     sleep: { d in lock.withLock { sleeps.append(d); clock = clock.addingTimeInterval(d) } }) }
        return ((try? r.get()) ?? .failure(.invalid("threw")), lock.withLock { sleeps }, t.all.count)
    }
    let ok = #"{"user_token":"gu_x","expires_in":3600,"user":{"id":"u","email":"e@x.com","name":"E"}}"#
    let (r1, s1, n1) = poll([(503, ""), (429, ""), nil, (400, #"{"error":{"code":"authorization_pending","message":""}}"#), (200, ok)])
    check((try? r1.get())?.userToken == "gu_x" && n1 == 5 && s1 == [5, 10, 20, 40, 5], "poll: 503, 429, offline retried with backoff, then approved (\(s1))")
    let (r2, _, n2) = poll([(404, "")])
    if case .failure = r2, n2 == 1 { check(true, "poll: a 404 stops at once") } else { check(false, "poll: 404 stops") }
    let (r3, _, _) = poll([(401, "")])
    if case let .failure(e) = r3, e.isUnauthorized { check(true, "poll: a 401 comes back as is (the device was revoked)") } else { check(false, "poll: 401 as is") }
    // RFC 8628 codes only on HTTP 400: a 401 carrying expired_token is the HTTP error itself, and a
    // 503 carrying authorization_pending is retried as a server error (backing off).
    let (r5, _, n5) = poll([(401, #"{"error":{"code":"expired_token","message":"revoked"}}"#)])
    if case let .failure(e) = r5, e.isUnauthorized, n5 == 1 { check(true, "poll: a 401 expired_token comes back as the HTTP error") }
    else { check(false, "poll: 401 expired_token as is (\(r5))") }
    let (r6, s6, n6) = poll([(503, #"{"error":{"code":"authorization_pending","message":""}}"#), (200, ok)])
    check((try? r6.get())?.userToken == "gu_x" && n6 == 2 && s6 == [5, 10], "poll: a 503 authorization_pending backs off like any 5xx (\(s6))")
    let (r4, s4, n4) = poll([])
    if case .failure = r4, s4.allSatisfy({ $0 >= 5 }), s4.reduce(0, +) >= 600, n4 < 30 { check(true, "poll: retries stop at expires_in (\(n4) attempts)") }
    else { check(false, "poll: expires_in (\(s4))") }
}

// MARK: 9b. Sign-in Cancel against the poll (SignInGate)

func signInCancelTests() {
    // The gate settles once: the first of Cancel and commit wins; repeats agree.
    let g1 = SignInGate()
    check(g1.commit() && !g1.cancel() && g1.commit() && !g1.isCancelled, "sign-in gate: a Cancel after the commit loses")
    let g2 = SignInGate()
    check(g2.cancel() && !g2.commit() && g2.cancel() && g2.isCancelled, "sign-in gate: a token after a Cancel is not installed")
    // Racing threads: exactly one side wins, every time.
    var oneWinner = true
    for _ in 0..<200 {
        let g = SignInGate()
        let lock = NSLock()
        var wins = [false, false]
        DispatchQueue.concurrentPerform(iterations: 2) { i in
            let w = i == 0 ? g.cancel() : g.commit()
            lock.withLock { wins[i] = w }
        }
        if wins[0] == wins[1] { oneWinner = false }
    }
    check(oneWinner, "sign-in gate: Cancel and commit racing, exactly one wins")

    let start = try! JSONDecoder().decode(DeviceAuthStart.self, from: Data(#"{"device_code":"dc","user_code":"U","verification_uri":"https://g.example.com/auth/device","interval":1,"expires_in":600}"#.utf8))
    let issued = #"{"user_token":"gu_late","expires_in":3600,"user":{"id":"u","email":"e@x.com","name":"E"}}"#
    func signOuts(_ t: ScriptTransport) -> [URLRequest] { t.all.filter { $0.httpMethod == "POST" && $0.url?.path == "/v1/auth/signout" } }

    // Cancel while the final poll is in flight (the cloud approves it anyway): Cancel wins, and
    // the token is revoked with that very token before finish returns.
    let gate = SignInGate()
    let t = ScriptTransport { r in
        switch r.url?.path {
        case "/v1/auth/device/token":
            _ = gate.cancel()  // the user presses Cancel while this answer is on its way
            return (200, issued)
        case "/v1/auth/signout": return (204, "")
        default: return (404, "")
        }
    }
    let c = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd_dev", transport: t)
    let r1 = blocking { await DeviceAuthPoll.finish(client: c, start: start, gate: gate, sleep: { _ in }) }
    var cancelledOutcome = false
    if case .success(.cancelled) = r1 { cancelledOutcome = true }
    let revoked = signOuts(t)
    check(cancelledOutcome && revoked.count == 1 && revoked.first?.value(forHTTPHeaderField: "X-Glide-User") == "gu_late"
          && !gate.commit() && c.userToken == nil,
          "sign-in: Cancel during the final poll revokes the issued token and installs nothing")

    // Cancel during the commit (after the poll returned the token): the commit won, so Cancel
    // loses and the sign-in completes; nothing is revoked.
    let gate2 = SignInGate()
    let t2 = ScriptTransport { r in r.url?.path == "/v1/auth/device/token" ? (200, issued) : (404, "") }
    let c2 = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd_dev", transport: t2)
    let r2 = blocking { await DeviceAuthPoll.finish(client: c2, start: start, gate: gate2, sleep: { _ in }) }
    var token: String?
    if case let .success(.signedIn(tok)) = r2 { token = tok.userToken }
    check(token == "gu_late" && !gate2.cancel() && !gate2.isCancelled && signOuts(t2).isEmpty,
          "sign-in: Cancel during the credential commit loses; the sign-in completes")

    // Cancel before any poll: nothing is asked for.
    let gate3 = SignInGate()
    gate3.cancel()
    let t3 = ScriptTransport { _ in (200, issued) }
    let c3 = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd_dev", transport: t3)
    let r3 = blocking { await DeviceAuthPoll.finish(client: c3, start: start, gate: gate3, sleep: { _ in }) }
    var early = false
    if case .success(.cancelled) = r3 { early = true }
    check(early && t3.count("POST", "/v1/auth/device/token") == 0, "sign-in: Cancel before the first poll asks for nothing")

    // A failure after a Cancel is just a Cancel (no error shown); without one it is reported.
    let gate4 = SignInGate()
    let t4 = ScriptTransport { _ in _ = gate4.cancel(); return (400, #"{"error":{"code":"access_denied","message":""}}"#) }
    let c4 = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd_dev", transport: t4)
    let r4 = blocking { await DeviceAuthPoll.finish(client: c4, start: start, gate: gate4, sleep: { _ in }) }
    var quiet = false
    if case .success(.cancelled) = r4 { quiet = true }
    let t5 = ScriptTransport { _ in (400, #"{"error":{"code":"access_denied","message":""}}"#) }
    let c5 = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd_dev", transport: t5)
    let r5 = blocking { await DeviceAuthPoll.finish(client: c5, start: start, gate: SignInGate(), sleep: { _ in }) }
    var failed = false
    if case .success(.failed) = r5 { failed = true }
    check(quiet && failed, "sign-in: a failure after Cancel stays quiet; otherwise it is reported")
}

// MARK: 10. Audit drops

func auditDropTests() {
    check(AuditReporter.isRejected(.http(status: 400, code: "invalid_request", message: "")) && AuditReporter.isRejected(.http(status: 403, code: "x", message: ""))
          && !AuditReporter.isRejected(.http(status: 401, code: "unauthorized", message: "")) && !AuditReporter.isRejected(.http(status: 429, code: "x", message: ""))
          && !AuditReporter.isRejected(.http(status: 503, code: "x", message: "")) && !AuditReporter.isRejected(.transport("x")),
          "audit: 4xx other than 401/429 = rejected for good")
    func run(_ e: CloudError) -> (queued: Int, sends: Int, logged: Bool) {
        let lock = NSLock()
        var sends = 0, logged = false
        // The scheduled flush (60 s) never fires during the test: one attempt, driven by flush(),
        // whose completion runs after the outcome (dropped and logged, or kept) is applied.
        let r = AuditReporter(delay: 60) { _ in lock.withLock { sends += 1 }; throw e }
        r.log = { _ in lock.withLock { logged = true } }
        r.error(code: "relay_failed", message: "x", sessionId: "ses_1")
        let attempted = DispatchSemaphore(value: 0)
        r.flush { attempted.signal() }
        check(attempted.wait(timeout: .now() + 15) == .success, "audit: \(e): one send attempt completes")
        return (r.queuedCount, lock.withLock { sends }, lock.withLock { logged })
    }
    let bad = run(.http(status: 400, code: "invalid_request", message: ""))
    check(bad.queued == 0 && bad.sends == 1 && bad.logged, "audit: a batch rejected with 400 is dropped, logged, not retried")
    for e: CloudError in [.http(status: 401, code: "unauthorized", message: ""), .http(status: 429, code: "x", message: ""), .http(status: 502, code: "x", message: ""), .transport("x")] {
        let r = run(e)
        check(r.queued == 1 && r.sends == 1 && !r.logged, "audit: \(e) keeps the batch for a retry")
    }
}

// MARK: 11. Viewer LAN gate

func viewerLANGateTests() {
    let on = ManagedPolicy(settings: OrgSettings(lanMode: true, allowLocalPairing: true), disableLANMode: false, appVersion: "1")
    let noPair = ManagedPolicy(settings: OrgSettings(lanMode: true, allowLocalPairing: false), disableLANMode: false, appVersion: "1")
    let noLAN = ManagedPolicy(settings: OrgSettings(lanMode: false), disableLANMode: false, appVersion: "1")
    check(ViewerLANGate.mayPair(managedSession: false, policy: on) && !ViewerLANGate.mayPair(managedSession: false, policy: noPair)
          && !ViewerLANGate.mayPair(managedSession: false, policy: noLAN) && !ViewerLANGate.mayPair(managedSession: true, policy: on),
          "viewer: pairing only while allow_local_pairing and lan_mode allow it (never managed)")
    check(ViewerLANGate.mustEnd(managedSession: false, pairing: false, policy: noLAN) && !ViewerLANGate.mustEnd(managedSession: true, pairing: false, policy: noLAN),
          "viewer: lan_mode false ends a running LAN session at once, not a managed one")
    check(ViewerLANGate.mustEnd(managedSession: false, pairing: true, policy: noPair) && !ViewerLANGate.mustEnd(managedSession: false, pairing: false, policy: noPair)
          && !ViewerLANGate.mustEnd(managedSession: false, pairing: true, policy: on),
          "viewer: allow_local_pairing false ends a pairing in progress; paired sessions continue")
    check(ViewerLANGate.mustEnd(managedSession: false, pairing: false, policy: ManagedPolicy(settings: nil, disableLANMode: true, appVersion: "1")),
          "viewer: DisableLANMode ends LAN sessions too")
}

// MARK: 12. client.error for relay failures

func relayFailureTests() {
    let sq = DispatchQueue(label: "test.relayfail")
    func closeWith(_ act: (FakeSocket, RelayBridge) -> Void) -> (failed: Bool, why: String?) {
        let lock = NSLock()
        let s = FakeSocket()
        let b = RelayBridge(socket: s)
        var result: (Bool, String)?
        b.onClosed = { [weak b] w in let f = b?.failed ?? false; lock.withLock { result = (f, w) } }
        b.start(sessionQueue: sq) { _ in }
        _ = waitUntil { s.started }
        act(s, b)
        _ = waitUntil { lock.withLock { result != nil } }
        return lock.withLock { (result?.0 ?? false, result?.1) }
    }
    check(closeWith { s, _ in s.fail(code: 4004) }.failed && closeWith { s, _ in s.fail(code: 4001) }.failed
          && closeWith { s, _ in s.fail(status: 401) }.failed && closeWith { s, _ in s.fail() }.failed,
          "relay: peer never joined, bad ticket, refused upgrade, lost connection = failures (client.error)")
    check(!closeWith { s, _ in s.fail(code: 1000) }.failed && !closeWith { s, _ in s.fail(code: 4003) }.failed
          && !closeWith { s, _ in s.fail(code: 4005) }.failed && !closeWith { _, b in b.close("ended by the viewer") }.failed,
          "relay: normal end, admin end, time limit and a local close are not failures")
    check(closeWith { s, _ in s.push(.success(.binary(Data([1])))) }.failed, "relay: a protocol violation is a failure")
    let lock = NSLock()
    var sent: [AuditEvent] = []
    let r = AuditReporter(delay: 0.01) { b in lock.withLock { sent += b.events } }
    r.error(code: "handshake_failed", message: "bad key", sessionId: "ses_1")
    check(waitUntil { lock.withLock { sent.first?.type == "client.error" && sent.first?.detail["code"] == .string("handshake_failed") && sent.first?.sessionId == "ses_1" } },
          "audit: client.error {code, message} with the session id")

    // The cap evicting the batch in flight must not make its success remove other events.
    var released = false  // the first send may finish (under `lock`)
    var calls = 0
    var firstBatch = 0
    var got: [String] = []
    let q = AuditReporter(delay: 0.01) { b in
        let first = lock.withLock { calls += 1; if calls == 1 { firstBatch = b.events.count }; return calls == 1 }
        if first { while !lock.withLock({ released }) { try? await Task.sleep(nanoseconds: 5_000_000) } }
        lock.withLock { got += b.events.compactMap { if case let .string(m)? = $0.detail["message"] { return m } else { return nil } } }
    }
    for i in 0..<100 { q.error(code: "c", message: "a\(i)") }
    _ = waitUntil { lock.withLock { calls == 1 } }
    for i in 0..<AuditReporter.maxQueued { q.error(code: "c", message: "b\(i)") }
    _ = waitUntil { q.queuedCount == AuditReporter.maxQueued }
    lock.withLock { released = true }
    // Everything sent: the in-flight batch, then all of the b events (the cap evicted only what
    // was in flight or older), and nothing lost to a double removal.
    check(waitUntil { lock.withLock { got.count == firstBatch + AuditReporter.maxQueued } } && lock.withLock { got.suffix(AuditReporter.maxQueued) == (0..<AuditReporter.maxQueued).map { "b\($0)" } },
          "audit: a batch evicted by the cap while in flight removes nothing else when it succeeds")
}

// MARK: 14. Approval prompt text

func approvalTextTests() {
    let key = String(repeating: "07", count: 32)
    func offer(control: Bool) -> SessionOffer {
        try! JSONDecoder().decode(SessionOffer.self, from: Data(#"{"session_id":"ses_1","viewer":{"name":"Help‮desk\u0007","public_key":"\#(key)"},"user":{"name":"Ada⁦ L","email":"ada@example.com"},"permissions":{"control":\#(control)},"relay_url":"wss://g.example.com/v1/relay/ses_1","ticket":"t"}"#.utf8))
    }
    let full = ApprovalText.body(offer(control: true), orgName: "Example\u{202E} Corp")
    let view = ApprovalText.body(offer(control: false), orgName: nil)
    check(full.contains("asked to see and control this Mac") && view.contains("asked to see this Mac (view only)") && !view.contains("control this Mac")
          && ApprovalText.title(offer(control: false)).contains("see this Mac (view only)"),
          "prompt: \"see and control\" or \"see (view only)\" by permissions.control")
    let all = full + view + ApprovalText.title(offer(control: true))
    check(!all.unicodeScalars.contains { $0 != "\n" && CloudText.isRemoved($0) } && full.contains("“Helpdesk”") && full.contains("Example Corp's")
          && full.contains("Name: Ada L\nEmail: ada@example.com\nFrom: “Helpdesk”")
          && ApprovalText.title(offer(control: true)) == "Someone from your organization asks to see and control this Mac. Allow?",
          "prompt: user, viewer and org names are cleaned; name and email on their own labelled lines")
    check(view.contains("your organization's Glide Cloud"), "prompt: no org name -> your organization")
}

// MARK: 15. /end is idempotent

func endSessionTests() {
    let t = ScriptTransport { r in r.url?.path == "/v1/sessions/ses_gone/end" ? (404, #"{"error":{"code":"not_found","message":""}}"#) : (r.url?.path == "/v1/sessions/ses_err/end" ? (500, "") : (204, "")) }
    let c = CloudClient(baseURL: URL(string: "https://g.example.com")!, deviceToken: "gd", userToken: "gu", transport: t)
    if case .success = blocking({ try await c.endSession("ses_gone", as: .user) }), case .success = blocking({ try await c.endSession("ses_ok", as: .user) }) {
        check(true, "end: 204 and 404 both count as ended")
    } else { check(false, "end: 404 is fine") }
    if case .failure = blocking({ try await c.endSession("ses_err", as: .user) }) { check(true, "end: a 500 is still an error") } else { check(false, "end: 500") }
}

// MARK: 3. Revocation keeps the last settings

func revocationTests() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-revoke-\(getpid())-\(UInt32.random(in: 0...UInt32.max))")
    defer { try? FileManager.default.removeItem(at: dir) }
    let ident = testIdentity(0xcd)
    let t = ScriptTransport { r in
        switch (r.httpMethod ?? "", r.url?.path ?? "") {
        case ("POST", "/v1/enroll/challenge"): return popChallengeReply
        case ("POST", "/v1/enroll"): return (201, #"{"device_id":"dev_v1","device_token":"gd_tok","org":{"id":"org_1","slug":"ex","name":"Example"},"settings":{"lan_mode":false,"allow_local_pairing":false}}"#)
        case ("GET", "/v1/device"): return (200, #"{"device_id":"dev_v1","name":"V","settings":{"lan_mode":false,"allow_local_pairing":false}}"#)
        case ("POST", "/v1/device/heartbeat"): return (204, "")
        default: return (404, "")
        }
    }
    let lock = NSLock()
    var socks: [FakeSocket] = []
    let cfg = ManagedConfig.read(DictionarySource(["CloudURL": "https://g.example.com", "EnrollmentToken": "enr_x"]))
    let store = EnrollmentStore.file(for: .viewer, in: dir)
    let dev = CloudDevice(kind: .viewer, identity: ident, store: store, config: cfg, appVersion: "0.4.0", transport: t,
                          wsFactory: { r in let s = FakeSocket(request: r); lock.withLock { socks.append(s) }; return s })
    var revoked = false
    dev.onRevoked = { _ in lock.withLock { revoked = true } }
    dev.start()
    _ = waitUntil { lock.withLock { socks.count == 1 } }
    lock.withLock { socks[0] }.pushText(#"{"type":"revoked","reason":"device revoked"}"#)
    check(waitUntil { lock.withLock { revoked } }, "revoke: viewer told")
    let rec = store.loadRevoked()
    let raw = (try? JSONSerialization.jsonObject(with: Data(contentsOf: store.url))) as? [String: Any] ?? [:]
    check(rec?.revoked == true && rec?.cloudURL == "https://g.example.com" && rec?.settings?.lanMode == false && raw["device_token"] == nil
          && raw["revoked"] as? Bool == true, "revoke: {cloud_url, revoked: true, settings} kept, no credentials")
    check(dev.queue.sync { !dev.status.policy.lanAllowed && !dev.status.policy.localPairingAllowed }, "revoke: the last settings still apply (no setLANAllowed(true))")
    // A restart with the same CloudURL: still revoked, still LAN off, no enrollment attempt.
    let before = t.count("POST", "/v1/enroll")
    let again = CloudDevice(kind: .viewer, identity: ident, store: store, config: cfg, transport: t, wsFactory: { _ in FakeSocket() })
    check(!again.status.policy.lanAllowed && { if case .revoked = again.status.state { return true }; return false }(), "revoke: applies across restarts from launch")
    again.start()
    usleep(200_000)
    check(t.count("POST", "/v1/enroll") == before && again.queue.sync { !again.status.policy.lanAllowed }, "revoke: no new enrollment while CloudURL is unchanged")
    // CloudURL changes: the record no longer applies; the device enrolls with the new cloud.
    let other = ManagedConfig.read(DictionarySource(["CloudURL": "https://other.example.com", "EnrollmentToken": "enr_y"]))
    let moved = CloudDevice(kind: .viewer, identity: ident, store: store, config: other, transport: t, wsFactory: { _ in FakeSocket() })
    check(moved.status.settings == nil && moved.status.state != .revoked("removed by an administrator") && !moved.status.policy.lanAllowed,
          "revoke: another CloudURL -> the old record no longer applies (the new org's settings are unknown: LAN off)")
    moved.start()
    check(waitUntil { t.count("POST", "/v1/enroll") == before + 1 }, "revoke: another CloudURL enrolls again")
    moved.stop()
    // Removed CloudURL: unmanaged, LAN allowed.
    let gone = CloudDevice(kind: .viewer, identity: ident, store: EnrollmentStore.file(for: .viewer, in: dir), config: ManagedConfig(), transport: t, wsFactory: { _ in FakeSocket() })
    check(gone.status.policy.lanAllowed, "revoke: CloudURL removed -> unmanaged, LAN allowed")
    dev.stop(); again.stop()
}

// MARK: 13. GET /v1/device on each hub connection

/// A damaged enrollment file is replaced by a new enrollment; one that can't be read right now
/// is never enrolled over (its token may still be good). Either way LAN stays off (§6.7).
func enrollmentFileFailureTests() {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-enrfile-\(getpid())-\(UInt32.random(in: 0...UInt32.max))")
    defer { try? FileManager.default.removeItem(at: dir) }
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let t = ScriptTransport { r in
        switch r.url?.path {
        case "/v1/enroll/challenge": return popChallengeReply
        case "/v1/enroll": return (201, #"{"device_id":"dev_e1","device_token":"gd_tok","org":{"id":"org_1","name":"Example"},"settings":{}}"#)
        default: return (404, "")
        }
    }
    let cfg = ManagedConfig.read(DictionarySource(["CloudURL": "https://g.example.com", "EnrollmentToken": "enr_x"]))
    let store = EnrollmentStore.file(for: .host, in: dir)
    let file = dir.appendingPathComponent("cloud-host.json")
    // Damaged: enrolled again.
    try? Data("{not json".utf8).write(to: file)
    do { _ = try store.load(); check(false, "store: undecodable file = damaged") } catch EnrollmentStore.Failure.damaged {
        check(true, "store: undecodable file = damaged")
    } catch { check(false, "store: undecodable file = damaged (\(error))") }
    let d1 = CloudDevice(kind: .host, identity: testIdentity(3), store: store, config: cfg, transport: t, wsFactory: { _ in FakeSocket() })
    check(!d1.status.policy.lanAllowed, "enrollment file: damaged -> LAN off from launch")
    d1.start()
    check(waitUntil { t.count("POST", "/v1/enroll") == 1 } && waitUntil { (try? store.load())??.deviceId == "dev_e1" },
          "enrollment file: damaged -> enrolled again")
    d1.stop()
    // Unreadable (no permission): retried later, never enrolled over.
    guard getuid() != 0 else { return }  // root reads anything
    chmod(file.path, 0o000)
    defer { chmod(file.path, 0o600) }
    let d2 = CloudDevice(kind: .host, identity: testIdentity(3), store: store, config: cfg, transport: t, wsFactory: { _ in FakeSocket() })
    d2.start()
    check(waitUntil { d2.queue.sync { if case .failed(_, false) = d2.status.state { return true }; return false } }
          && t.count("POST", "/v1/enroll") == 1 && d2.queue.sync { !d2.status.policy.lanAllowed },
          "enrollment file: unreadable -> not enrolled over, retried, LAN off")
    d2.stop()
}

func deviceRefreshTests() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-refresh-\(getpid())-\(UInt32.random(in: 0...UInt32.max))")
    defer { try? FileManager.default.removeItem(at: dir) }
    let lock = NSLock()
    var gets = 0
    var unauthorized = false
    var revokedCode = "unauthorized"
    let t = ScriptTransport { r in
        switch (r.httpMethod ?? "", r.url?.path ?? "") {
        case ("POST", "/v1/enroll/challenge"): return popChallengeReply
        case ("POST", "/v1/enroll"): return (201, #"{"device_id":"dev_h1","device_token":"gd_tok","org":{"id":"org_1","name":"Example"},"settings":{}}"#)
        case ("GET", "/v1/device"):
            return lock.withLock {
                if unauthorized { return (401, #"{"error":{"code":"\#(revokedCode)","message":""}}"#) }
                gets += 1
                return (200, #"{"device_id":"dev_h1","name":"Desk \#(gets)","tags":["t\#(gets)","‮owner"],"org":{"id":"org_1","name":"Example Corp \#(gets)"},"settings":{"lan_mode":false}}"#)
            }
        case ("POST", "/v1/device/heartbeat"): return (204, "")
        default: return (404, "")
        }
    }
    var socks: [FakeSocket] = []
    let cfg = ManagedConfig.read(DictionarySource(["CloudURL": "https://g.example.com", "EnrollmentToken": "enr_x"]))
    let store = EnrollmentStore.file(for: .host, in: dir)
    let dev = CloudDevice(kind: .host, identity: testIdentity(2), store: store, config: cfg, transport: t,
                          wsFactory: { r in let s = FakeSocket(request: r); lock.withLock { socks.append(s) }; return s })
    dev.start()
    _ = waitUntil { lock.withLock { socks.count == 1 } }
    lock.withLock { socks[0] }.pushText(#"{"type":"hello","device_id":"dev_h1","settings":{"lan_mode":false}}"#)
    check(waitUntil { dev.queue.sync { dev.status.tags == ["t1", "owner"] && dev.status.deviceName == "Desk 1" && dev.status.orgName == "Example Corp 1" } },
          "refresh: GET /v1/device on connecting -> name, tags (cleaned) and org name")
    check((try? store.load())?.tags == ["t1", "owner"], "refresh: tags kept in the enrollment")
    lock.withLock { socks[0] }.fail(code: 1006)
    check(waitUntil(15) { lock.withLock { socks.count == 2 } }, "refresh: hub reconnects")
    lock.withLock { socks[1] }.pushText(#"{"type":"hello","device_id":"dev_h1","settings":{"lan_mode":false}}"#)
    check(waitUntil { dev.queue.sync { dev.status.tags.first == "t2" && dev.status.orgName == "Example Corp 2" } } && lock.withLock { gets } == 2,
          "refresh: …and again on each hub connection")
    // A bare 401 on GET /v1/device (a proxy, a cloud bug): not a revocation.
    lock.withLock { unauthorized = true }
    lock.withLock { socks[1] }.fail(code: 1006)
    _ = waitUntil(15) { lock.withLock { socks.count == 3 } }
    lock.withLock { socks.last }?.pushText(#"{"type":"hello","device_id":"dev_h1","settings":{"lan_mode":false}}"#)
    check(waitUntil { t.count("GET", "/v1/device") == 3 }, "refresh: GET /v1/device on the third hub connection")
    check(dev.queue.sync { dev.status.isEnrolled } && (try? store.load()) != nil, "refresh: a bare 401 on GET /v1/device keeps the enrollment")
    // Confirmed non-revocation 401s in a row: "credentials refused" after the third (§6.2).
    for _ in 0..<(CloudDevice.refusedAfter - 1) { dev.confirmRevocation() }
    check(waitUntil { t.count("GET", "/v1/device") == 3 + CloudDevice.refusedAfter - 1 }, "refused: each confirmation asks GET /v1/device")
    check(dev.queue.sync { !dev.status.credentialsRefused }, "refused: not before \(CloudDevice.refusedAfter) confirmed 401s")
    dev.confirmRevocation()
    check(waitUntil(15) { dev.queue.sync { dev.status.credentialsRefused && dev.status.isEnrolled } },
          "refused: \(CloudDevice.refusedAfter) confirmed non-revocation 401s -> credentials refused, still enrolled")
    var offline = dev.queue.sync { dev.status }
    offline.state = .enrolled(connected: false)
    check(offline.summary.hasSuffix("(credentials refused, retrying)"), "refused: shown in the summary")
    lock.withLock { unauthorized = false }
    dev.confirmRevocation()
    check(waitUntil(15) { dev.queue.sync { !dev.status.credentialsRefused } }, "refused: cleared when the cloud answers")
    lock.withLock { unauthorized = true }
    // 401 device_revoked: revoked, last settings kept.
    lock.withLock { revokedCode = "device_revoked" }
    dev.deviceCallFailed(.http(status: 401, code: "unauthorized", message: ""))  // confirmed with GET /v1/device
    check(waitUntil(15) { dev.queue.sync { if case .revoked = dev.status.state { return true }; return false } }
          && dev.queue.sync { !dev.status.policy.lanAllowed } && store.loadRevoked()?.settings?.lanMode == false,
          "refresh: 401 device_revoked on GET /v1/device = revoked, last settings kept")
    dev.stop()
}

// MARK: Enrollment key proof (§5.1, glide-cloud issue #2)

/// glide-cloud's reference values (its own src/lib/pop.ts, checked against an independent
/// implementation): device private key 01..20, server private key a0..bf. The Windows tests use
/// the same ones (windows/src/cloud/enroll.rs).
let popVectorDevicePublic = "07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c"
let popVectorServerPublic = "605a725d2a4adfeeb1a29e17edd621c1b7593ee8cdbc44ac6c4ab6e2f805d23c"
let popVectorChallenge = "chl_ABCDEFGHIJKLMNOPQRSTUVWXYZ"
let popChallengeReply = popChallenge(popVectorChallenge)

func popChallenge(_ id: String, serverKey: String = popVectorServerPublic) -> (Int, String) {
    (201, #"{"challenge_id":"\#(id)","server_public_key":"\#(serverKey)","expires_at":"2026-12-13T00:02:00.000Z"}"#)
}

func testIdentity(_ byte: UInt8) -> Curve25519.KeyAgreement.PrivateKey {
    try! Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data(repeating: byte, count: 32))
}

func enrollmentProofTests() throws {
    // The proof itself, against the reference values.
    let vec = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Data((1...32).map { UInt8($0) }))
    check(vec.publicKey.rawRepresentation.hex == popVectorDevicePublic, "proof: reference device key")
    let mac = try EnrollmentProof.mac(identity: vec, origin: "https://glide.example.com", challengeId: popVectorChallenge, kind: "host",
                                      serverPublicKey: popVectorServerPublic)
    check(mac == "8fde813f80db111d76b78cb448a57e6046974cb94b978b34a16ac0ca769932da", "proof: matches glide-cloud's MAC (\(mac))")
    let mac2 = try EnrollmentProof.mac(identity: vec, origin: "https://glide.example.com:8443", challengeId: popVectorChallenge, kind: "viewer",
                                       serverPublicKey: popVectorServerPublic.uppercased())
    check(mac2 == "a767ab356057dfa9cc32d91dd405af6010da92e010d4baabbb98b3510a88cd7e", "proof: bound to origin (port) and kind; server key in any case")
    func refused(_ id: String, _ key: String) -> Bool {
        (try? EnrollmentProof.mac(identity: vec, origin: "https://glide.example.com", challengeId: id, kind: "host", serverPublicKey: key)) == nil
    }
    check(refused(popVectorChallenge, String(repeating: "00", count: 32)), "proof: a low-order server key (all-zero secret) is refused")
    check(refused(popVectorChallenge, String(repeating: "0", count: 63)) && refused(popVectorChallenge, String(repeating: "zz", count: 32)),
          "proof: a server key that isn't 64 hex is refused")
    for bad in ["", "chl_x\nhost", "chl-1", String(repeating: "c", count: 65), "chl_é"] {
        check(refused(bad, popVectorServerPublic), "proof: challenge id \(bad.debugDescription) refused")
    }
    // The origin the cloud computes (URL.origin) from a CloudURL.
    for (url, origin) in [("https://G.Example.com", "https://g.example.com"), ("https://g.example.com:443", "https://g.example.com"),
                          ("https://g.example.com:8443", "https://g.example.com:8443"), ("http://127.0.0.1:8787", "http://127.0.0.1:8787"),
                          ("http://[::1]:8787", "http://[::1]:8787")] {
        let u = try ManagedConfig.parseCloudURL(url).get()
        check(EnrollmentProof.origin(of: u) == origin, "proof: origin of \(url) is \(origin) (got \(EnrollmentProof.origin(of: u)))")
    }

    // Wire shapes.
    let enc = JSONEncoder.cloud
    let req = EnrollRequest(enrollmentToken: "enr_tok", kind: .host, publicKey: "ab", name: "Mac", osVersion: "15", appVersion: "0.8.2", tags: nil,
                            proof: EnrollProof(challengeId: "chl_1", mac: "cd"))
    check(String(decoding: try enc.encode(req), as: UTF8.self).contains(#""proof":{"challenge_id":"chl_1","mac":"cd"}"#), "wire: enroll proof")
    check(String(decoding: try enc.encode(EnrollChallengeRequest(enrollmentToken: "enr_tok", kind: .viewer, publicKey: "ab")), as: UTF8.self)
          == #"{"enrollment_token":"enr_tok","kind":"viewer","public_key":"ab"}"#, "wire: POST /v1/enroll/challenge body")
    let ch = try JSONDecoder().decode(EnrollChallenge.self, from: Data(popChallengeReply.1.utf8))
    check(ch.challengeId == popVectorChallenge && ch.serverPublicKey == popVectorServerPublic, "wire: challenge 201")

    // Through CloudDevice.
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-enrollproof-\(getpid())-\(UInt32.random(in: 0...UInt32.max))")
    defer { try? FileManager.default.removeItem(at: dir) }
    let cfg = ManagedConfig.read(DictionarySource(["CloudURL": "https://G.example.com:443", "EnrollmentToken": "enr_x"]))
    let ok = (201, #"{"device_id":"dev_p1","device_token":"gd_tok","org":{"id":"org_1","name":"Example"},"settings":{}}"#)
    let invalid = (401, #"{"error":{"code":"invalid_proof","message":"The key proof is unknown, expired, already used or does not match this device key."}}"#)
    func proofs(_ t: ScriptTransport) -> [[String: String]] {
        t.all.filter { $0.url?.path == "/v1/enroll" }.compactMap {
            ((try? JSONSerialization.jsonObject(with: $0.httpBody ?? Data())) as? [String: Any])?["proof"] as? [String: String]
        }
    }
    func device(_ t: ScriptTransport, _ n: Int) -> CloudDevice {
        CloudDevice(kind: .host, identity: vec, store: EnrollmentStore.file(for: .host, in: dir.appendingPathComponent("\(n)")), config: cfg,
                    transport: t, wsFactory: { _ in FakeSocket() })
    }
    func failed(_ d: CloudDevice) -> (String, Bool)? {
        let done = waitUntil { d.queue.sync { if case .failed = d.status.state { return true }; return false } }
        guard done else { return nil }
        return d.queue.sync { if case let .failed(why, fin) = d.status.state { return (why, fin) }; return nil }
    }

    // Happy path: a challenge, then /v1/enroll with the proof for this origin (normalized) and key.
    let lock = NSLock()
    var challengeIds = ["chl_first", "chl_second"]
    var enrollAnswers = [invalid, ok]
    let t1 = ScriptTransport { r in
        switch r.url?.path {
        case "/v1/enroll/challenge": return lock.withLock { popChallenge(challengeIds.count > 1 ? challengeIds.removeFirst() : challengeIds[0]) }
        case "/v1/enroll": return lock.withLock { enrollAnswers.count > 1 ? enrollAnswers.removeFirst() : enrollAnswers[0] }
        default: return (404, "")
        }
    }
    lock.withLock { challengeIds = [popVectorChallenge]; enrollAnswers = [ok] }
    let d1 = device(t1, 1)
    d1.start()
    check(waitUntil { (try? d1.store.load())?.deviceId == "dev_p1" }, "proof: enrolled")
    let expected = try EnrollmentProof.mac(identity: vec, origin: "https://g.example.com", challengeId: popVectorChallenge, kind: "host",
                                           serverPublicKey: popVectorServerPublic)
    check(proofs(t1) == [["challenge_id": popVectorChallenge, "mac": expected]], "proof: sent on /v1/enroll for the CloudURL's origin")
    let chReq = t1.all.first { $0.url?.path == "/v1/enroll/challenge" }
    check(chReq?.value(forHTTPHeaderField: "Authorization") == nil
          && String(decoding: chReq?.httpBody ?? Data(), as: UTF8.self) == #"{"enrollment_token":"enr_x","kind":"host","public_key":"\#(popVectorDevicePublic)"}"#,
          "proof: challenge request (no bearer; token, kind, key)")
    check(t1.all.map { $0.url?.path ?? "" }.prefix(2) == ["/v1/enroll/challenge", "/v1/enroll"], "proof: challenge first")
    d1.stop()

    // Refused once (expired, used meanwhile): one fresh challenge, then enrolled.
    lock.withLock { challengeIds = ["chl_first", "chl_second"]; enrollAnswers = [invalid, ok] }
    let t2 = ScriptTransport(t1.handler)
    let d2 = device(t2, 2)
    d2.start()
    check(waitUntil { (try? d2.store.load())?.deviceId == "dev_p1" } && proofs(t2).map { $0["challenge_id"] ?? "" } == ["chl_first", "chl_second"],
          "proof: invalid_proof -> a fresh challenge, enrolled")
    d2.stop()

    // Refused twice: retried later (not final), nothing stored.
    lock.withLock { challengeIds = [popVectorChallenge]; enrollAnswers = [invalid] }
    let t3 = ScriptTransport(t1.handler)
    let d3 = device(t3, 3)
    d3.start()
    let f3 = failed(d3)
    check(f3?.1 == false && t3.count("POST", "/v1/enroll") == 2 && t3.count("POST", "/v1/enroll/challenge") == 2 && (try? d3.store.load())?.deviceId == nil,
          "proof: invalid_proof twice -> retried with backoff (\(String(describing: f3)))")
    d3.stop()

    // proof_required: final, and the user is told to update Glide.
    lock.withLock { challengeIds = [popVectorChallenge]; enrollAnswers = [(401, #"{"error":{"code":"proof_required","message":"This device is already enrolled."}}"#)] }
    let t4 = ScriptTransport(t1.handler)
    let d4 = device(t4, 4)
    d4.start()
    let f4 = failed(d4)
    check(f4?.1 == true && f4?.0 == EnrollRetry.updateRequiredText && f4?.0.contains("update Glide") == true && t4.count("POST", "/v1/enroll") == 1,
          "proof: proof_required is final with an update message (\(String(describing: f4)))")
    d4.stop()

    // A challenge that can't be answered: no /v1/enroll, retried.
    let t5 = ScriptTransport { r in r.url?.path == "/v1/enroll/challenge" ? popChallenge("chl_1", serverKey: String(repeating: "00", count: 32)) : ok }
    let d5 = device(t5, 5)
    d5.start()
    let f5 = failed(d5)
    check(f5?.1 == false && t5.count("POST", "/v1/enroll") == 0, "proof: unusable challenge -> no enrollment, retried (\(String(describing: f5)))")
    d5.stop()
}
