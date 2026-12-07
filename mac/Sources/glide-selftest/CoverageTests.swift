import Foundation
import GlideCore

// 0.5.0 coverage: cells of the managed-mode fail-closed matrix, Tailscale dial resolution and
// ConfigFile failure paths that the older suites didn't reach. Everything here is in-memory or in
// a temporary folder.

func coverageTests() throws {
    managedMatrixTests()
    tailscaleResolutionCoverageTests()
    try configFileFailureTests()
}

// MARK: Managed mode: fail closed (ENTERPRISE.md §6.7, §11.1)

private func managedMatrixTests() {
    print("managed mode: fail-closed matrix:")
    let k = ManagedConfig.keys
    let orgOn = OrgSettings(lanMode: true, allowLocalPairing: true)
    func lan(_ c: ManagedConfig, _ s: OrgSettings?) -> Bool { ManagedPolicy(settings: s, config: c, appVersion: "0.5.0").lanAllowed }

    // Unmanaged: nothing, unknown keys, enrollment values without a CloudURL, values a user wrote.
    let unmanaged: [(String, ManagedConfig)] = [
        ("empty domain", ManagedConfig.read(DictionarySource([:]))),
        ("unknown keys only", ManagedConfig.read(DictionarySource(["Bogus": "x", "CloudURLs": "https://g.example.com"]))),
        ("token, name and tags without a CloudURL", ManagedConfig.read(DictionarySource([k.enrollmentToken: "enr_x", k.deviceName: "d", k.tags: ["t"]]))),
        ("CloudURL and token in ordinary preferences", ManagedConfig.read(DictionarySource([k.cloudURL: "https://g.example.com", k.enrollmentToken: "enr_x"], forced: []))),
        ("DisableLANMode false", ManagedConfig.read(DictionarySource([k.disableLANMode: false]))),
    ]
    for (what, c) in unmanaged {
        check(!c.isManagedByPolicy && !c.lanForcedOff && lan(c, nil), "managed: \(what) -> unmanaged, LAN as before")
    }

    // A CloudURL a profile set but that can't be used: managed, LAN off whatever the org says.
    let broken: [(String, Any)] = [("a number", 42), ("empty", ""), ("blank", "   "), ("an array", ["https://g.example.com"]),
                                   ("a dictionary", ["url": "https://g.example.com"]), ("not an origin", "https://g.example.com/tenant"),
                                   ("no scheme", "g.example.com"), ("plain http to a network host", "http://g.example.com"), ("a newline", "\n")]
    for (what, v) in broken {
        let c = ManagedConfig.read(DictionarySource([k.cloudURL: v, k.enrollmentToken: "enr_x"]))
        check(c.cloudURL == nil && c.cloudURLInvalid && c.isManagedByPolicy && c.lanForcedOff && !c.isCloudConfigured
              && !lan(c, nil) && !lan(c, orgOn) && !ManagedPolicy(settings: orgOn, config: c, appVersion: "0.5.0").localPairingAllowed,
              "managed: CloudURL \(what) -> invalid, LAN and pairing off even if the org allows them")
    }

    // Partial: CloudURL without (a usable) token: can't enroll, but the device is managed and
    // LAN stays off until its org's settings are known.
    for (what, token) in [("no token", nil), ("token with spaces", "enr x"), ("empty token", ""), ("token of the wrong type", 7)] as [(String, Any?)] {
        var d: [String: Any] = [k.cloudURL: "https://g.example.com"]
        if let token { d[k.enrollmentToken] = token }
        let c = ManagedConfig.read(DictionarySource(d))
        check(c.isManagedByPolicy && !c.isCloudConfigured && c.enrollmentToken == nil && !c.lanForcedOff && !lan(c, nil) && lan(c, orgOn),
              "managed: CloudURL with \(what) -> managed, LAN off until the org's settings are known, then theirs")
    }
    // A CloudURL forced but the token only in ordinary preferences: the token isn't used.
    let halfForced = ManagedConfig.read(DictionarySource([k.cloudURL: "https://g.example.com", k.enrollmentToken: "enr_x"], forced: [k.cloudURL]))
    check(halfForced.isManagedByPolicy && halfForced.enrollmentToken == nil && !lan(halfForced, nil),
          "managed: a token a user wrote next to a profile's CloudURL is ignored; LAN off until settings")

    // DisableLANMode can only make things stricter; values it can't read don't turn LAN off (nor on).
    let off = ManagedConfig.read(DictionarySource([k.cloudURL: "https://g.example.com", k.enrollmentToken: "enr_x", k.disableLANMode: "true"]))
    check(off.lanForcedOff && !lan(off, orgOn), "managed: DisableLANMode (string) beats an org that allows LAN")
    check(!ManagedConfig.read(DictionarySource([k.disableLANMode: "maybe"])).disableLANMode
          && !ManagedConfig.read(DictionarySource([k.disableLANMode: ["x"]])).disableLANMode,
          "managed: an unreadable DisableLANMode is ignored (it can only add a restriction)")
    // Unknown keys next to a valid set change nothing.
    let extra = ManagedConfig.read(DictionarySource([k.cloudURL: "https://g.example.com", k.enrollmentToken: "enr_x", "LANMode": true, "lan_mode": true]))
    check(extra.isCloudConfigured && !lan(extra, nil), "managed: unknown keys (LANMode, lan_mode) never turn LAN on")
}

// MARK: Tailscale dial resolution (GlideCore Tailscale.resolveDial; mirrors windows/src/tailscale.rs)

private func tailscaleResolutionCoverageTests() {
    print("tailscale: dial resolution edge cases:")
    func status(backend: String = "Running", peers: String) -> TailscaleStatus? {
        Tailscale.parseStatusJSON(Data("""
        {"BackendState": "\(backend)", "MagicDNSSuffix": "tail1.ts.net",
         "Self": {"ID": "s", "HostName": "me", "DNSName": "me.tail1.ts.net.", "OS": "macOS", "TailscaleIPs": ["100.64.0.1"], "Online": true},
         "Peer": {\(peers)}}
        """.utf8))
    }
    let pc = #""p1": {"ID": "p1", "HostName": "pc", "DNSName": "pc.tail1.ts.net.", "OS": "windows", "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"], "Online": true}"#
    let v6only = #""p2": {"ID": "p2", "HostName": "v6pc", "DNSName": "v6pc.tail1.ts.net.", "OS": "windows", "TailscaleIPs": ["fd7a:115c:a1e0::3"], "Online": true}"#
    guard let st = status(peers: pc + "," + v6only) else { check(false, "tailscale: coverage fixture parses"); return }
    func t(_ h: String, _ p: UInt16 = 7421) -> ViewerTarget { ViewerTarget(host: h, port: p) }

    let custom = Tailscale.resolveDial(target: t("pc", 7500), status: st)
    check(custom.candidates == [t("100.64.0.2", 7500), t("pc", 7500)] && custom.canonicalTarget == t("pc", 7500),
          "tailscale: a non-default port is kept on the substitute; the target stays last and canonical")
    // The peer's Tailscale IPv6 names the peer too: its IPv4 goes first, the IPv6 target stays
    // last (same machine, same key; windows/src/tailscale.rs does the same).
    let v6 = Tailscale.resolveDial(target: t("fd7a:115c:a1e0::2"), status: st)
    check(v6.candidates == [t("100.64.0.2"), t("fd7a:115c:a1e0::2")] && v6.peer?.ipv4 == "100.64.0.2",
          "tailscale: the peer's Tailscale IPv6 -> its IPv4 first, the IPv6 target last")
    check(Tailscale.resolveDial(target: t("v6pc"), status: st).candidates == [t("v6pc")], "tailscale: a peer with only IPv6 -> target only")
    for backend in ["Stopped", "NeedsLogin", "Starting"] {
        let s = status(backend: backend, peers: pc)
        check(Tailscale.resolveDial(target: t("pc"), status: s).candidates == [t("pc")] && !Tailscale.resolveDial(target: t("pc"), status: s).usesTailscaleFirst,
              "tailscale: backend \(backend) -> target only")
    }
    let noSelf = Tailscale.parseStatusJSON(Data(#"{"BackendState": "Running", "MagicDNSSuffix": "tail1.ts.net", "Peer": {\#(pc)}}"#.utf8))
    check(Tailscale.resolveDial(target: t("pc"), status: noSelf).candidates == [t("pc")], "tailscale: running without a self node -> target only")
    for r in [Tailscale.resolveDial(target: t("pc"), status: st), custom, v6] {
        check(r.candidates.last == r.canonicalTarget && r.candidates.count <= 2, "tailscale: at most one substitute, the target always last (\(r.candidates.map(\.host)))")
    }
}

// MARK: ConfigFile failure paths (GlideCore ConfigFile)

private func configFileFailureTests() throws {
    print("config file: failure paths:")
    struct Cfg: Codable, Equatable { var a: Int?; var b: String? }
    let fm = FileManager.default
    let dir = fm.temporaryDirectory.appendingPathComponent("glide-cfgfail-\(getpid())-\(UInt32.random(in: 0...UInt32.max))", isDirectory: true)
    try fm.createDirectory(at: dir, withIntermediateDirectories: true)
    defer {
        chmod(dir.path, 0o700)
        try? fm.removeItem(at: dir)
    }
    func leftovers() -> [String] { ((try? fm.contentsOfDirectory(atPath: dir.path)) ?? []).filter { $0.hasPrefix(".") } }
    let original = Data(#"{"a": 1, "future": true}"#.utf8)

    // A change that throws writes nothing.
    let url = dir.appendingPathComponent("c.json")
    try original.write(to: url)
    struct Nope: Error {}
    var threw = false
    do { try ConfigFile.update(url, defaults: { Cfg() }) { $0.a = 2; throw Nope() } } catch is Nope { threw = true }
    check(threw && (try? Data(contentsOf: url)) == original && leftovers().isEmpty, "config: a change that throws leaves the file as it was, no temporary file")

    // A lock file that is a symlink is never followed: unwritable, nothing written anywhere.
    let elsewhere = dir.appendingPathComponent("elsewhere")
    try? fm.removeItem(atPath: url.path + ".lock")  // left by the update above
    try fm.createSymbolicLink(atPath: url.path + ".lock", withDestinationPath: elsewhere.path)
    var lockFailure: ConfigFile.Failure?
    do { try ConfigFile.update(url, defaults: { Cfg() }) { $0.a = 3 } } catch let f as ConfigFile.Failure { lockFailure = f }
    if case .unwritable? = lockFailure { check(true, "config: a symlinked lock file -> unwritable") } else { check(false, "config: a symlinked lock file -> unwritable (\(String(describing: lockFailure)))") }
    check((try? Data(contentsOf: url)) == original && !fm.fileExists(atPath: elsewhere.path), "config: …the file unchanged, nothing created through the link")
    try fm.removeItem(atPath: url.path + ".lock")

    guard getuid() != 0 else { return }  // root reads and writes anything
    // A file that exists but can't be read: unreadable, never replaced by defaults.
    chmod(url.path, 0o000)
    var readFailure: ConfigFile.Failure?
    do { try ConfigFile.update(url, defaults: { Cfg(a: 9) }) { $0.b = "x" } } catch let f as ConfigFile.Failure { readFailure = f }
    chmod(url.path, 0o600)
    if case .unreadable? = readFailure { check(true, "config: an unreadable file -> unreadable") } else { check(false, "config: an unreadable file -> unreadable (\(String(describing: readFailure)))") }
    check((try? Data(contentsOf: url)) == original, "config: …and never written over with defaults")

    // A folder that can't be written: unwritable, the old file intact, no temporary file left.
    chmod(dir.path, 0o500)
    var writeFailure: ConfigFile.Failure?
    do { try ConfigFile.update(url, defaults: { Cfg() }) { $0.a = 4 } } catch let f as ConfigFile.Failure { writeFailure = f }
    chmod(dir.path, 0o700)
    if case .unwritable? = writeFailure { check(true, "config: a read-only folder -> unwritable") } else { check(false, "config: a read-only folder -> unwritable (\(String(describing: writeFailure)))") }
    check((try? Data(contentsOf: url)) == original && leftovers().isEmpty, "config: …old file intact, no temporary file left")

    // And once writable again, the unknown key still survives a change.
    try ConfigFile.update(url, defaults: { Cfg() }) { $0.a = 5 }
    let obj = (try? JSONSerialization.jsonObject(with: Data(contentsOf: url))) as? [String: Any]
    check((obj?["a"] as? Int) == 5 && (obj?["future"] as? Bool) == true, "config: after the failures, a change keeps the unknown key")
}
