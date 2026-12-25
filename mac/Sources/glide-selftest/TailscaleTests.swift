import Foundation
import GlideCore

private let sampleTailscaleStatusJSON = """
{
  "Version": "1.78.1",
  "BackendState": "Running",
  "MagicDNSSuffix": "tail9876.ts.net",
  "CurrentTailnet": {
    "Name": "example.com",
    "MagicDNSSuffix": "tail9876.ts.net",
    "MagicDNSEnabled": true
  },
  "Self": {
    "ID": "nSelf",
    "HostName": "studio-mac",
    "DNSName": "studio-mac.tail9876.ts.net.",
    "OS": "macOS",
    "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::10"],
    "Online": true,
    "Active": true
  },
  "Peer": {
    "pkWinDirect": {
      "ID": "nWin1",
      "HostName": "gaming-pc\\u0007",
      "DNSName": "gaming-pc.tail9876.ts.net.",
      "OS": "windows",
      "TailscaleIPs": ["100.64.0.20", "fd7a:115c:a1e0::20"],
      "Online": true,
      "Active": true,
      "CurAddr": "192.168.1.20:41641",
      "Relay": "sfo",
      "Tags": ["tag:workstation"]
    },
    "pkWinRelayActive": {
      "ID": "nWin2",
      "HostName": "office-pc",
      "DNSName": "office-pc.tail9876.ts.net.",
      "OS": "windows",
      "TailscaleIPs": ["100.64.0.21"],
      "Online": true,
      "Active": true,
      "CurAddr": "",
      "Relay": "ord"
    },
    "pkWinRelayIdle": {
      "ID": "nWin3",
      "HostName": "alpha-pc",
      "DNSName": "alpha-pc.tail9876.ts.net.",
      "OS": "windows",
      "TailscaleIPs": ["100.64.0.22"],
      "Online": true,
      "Active": false,
      "CurAddr": "",
      "Relay": "sfo"
    },
    "pkWinOffline": {
      "ID": "nWin4",
      "HostName": "old-pc",
      "DNSName": "old-pc.tail9876.ts.net.",
      "OS": "windows",
      "TailscaleIPs": ["100.64.0.23"],
      "Online": false,
      "Active": false,
      "LastSeen": "2026-12-05T12:00:00Z"
    },
    "pkMacPeer": {
      "ID": "nMac2",
      "HostName": "laptop-mac",
      "DNSName": "laptop-mac.tail9876.ts.net.",
      "OS": "macOS",
      "TailscaleIPs": ["100.64.0.30"],
      "Online": true,
      "Active": false,
      "LastSeen": "0001-01-01T00:00:00Z"
    },
    "pkSharedIn": {
      "ID": "nShared",
      "HostName": "old-pc",
      "DNSName": "nas.other7777.ts.net.",
      "OS": "linux",
      "TailscaleIPs": ["100.64.0.50"],
      "Online": true,
      "Active": true,
      "CurAddr": "203.0.113.5:41641"
    },
    "pkLinux": {
      "ID": "nLin1",
      "HostName": "build-box",
      "DNSName": "build-box.tail9876.ts.net.",
      "OS": "linux",
      "TailscaleIPs": ["100.64.0.40"],
      "Online": true
    }
  }
}
"""

func tailscaleTests() throws {
    print("tailscale:")

    // 1. JSON parsing (running, sanitization, trailing dots, direct vs relay).
    guard let st = Tailscale.parseStatusJSON(Data(sampleTailscaleStatusJSON.utf8)) else {
        check(false, "tailscale: parse running status JSON")
        return
    }
    check(st.isRunning && st.magicDNSEnabled && st.tailnetName == "example.com", "tailscale: running status + tailnet")
    check(st.selfNode?.ipv4 == "100.64.0.10" && st.selfNode?.ipv6 == "fd7a:115c:a1e0::10", "tailscale: self IPv4 + IPv6")
    check(st.selfPreferredAddress == "studio-mac.tail9876.ts.net", "tailscale: self preferred MagicDNS (trailing dot stripped)")
    check(st.peers.count == 7, "tailscale: parsed all 7 peers")

    let gaming = st.findPeer(matching: "gaming-pc")
    check(gaming?.displayName == "gaming-pc", "tailscale: control chars stripped from HostName")
    check(gaming?.connectionKind == .direct(endpoint: "192.168.1.20:41641"), "tailscale: direct CurAddr classification")

    // Only tailnet-assigned names match (review H1): the shared-in node claims HostName "old-pc"
    // and sits behind a NAT address; neither, nor mDNS names, nor its foreign label match.
    check(st.findPeer(matching: "old-pc")?.id == "nWin4", "tailscale: HostName can't impersonate a tailnet label")
    check(st.findPeer(matching: "gaming-pc.local") == nil, "tailscale: .local never matches")
    check(st.findPeer(matching: "nas") == nil, "tailscale: bare label of another tailnet's node doesn't match")
    check(st.findPeer(matching: "nas.other7777.ts.net")?.id == "nShared", "tailscale: full MagicDNS name of a shared-in node matches")
    check(st.findPeer(matching: "203.0.113.5") == nil && st.findPeer(matching: "192.168.1.20") == nil, "tailscale: CurAddr never matches")
    check(st.findPeer(matching: "GAMING-PC.tail9876.ts.net.")?.id == "nWin1" && st.findPeer(matching: "100.64.0.20")?.id == "nWin1", "tailscale: full name (any case, trailing dot) and Tailscale IP match")
    check(st.findPeer(matching: "100.64.0.50")?.displayName == "nas", "tailscale: lists show the DNS label, not HostName")

    let office = st.findPeer(matching: "office-pc")
    check(office?.connectionKind == .relay(derp: "ord"), "tailscale: DERP relay classification")

    let laptop = st.findPeer(matching: "laptop-mac")
    check(laptop?.lastSeen == nil, "tailscale: zero Go timestamp ignored")

    // Bidi sanitization
    check(Tailscale.cleanDisplay("bad\u{202E}name\u{0007}\n") == "badname", "tailscale: bidi + control sanitization")

    // MagicDNS disabled prefers IPv4
    let noMagicJSON = sampleTailscaleStatusJSON.replacingOccurrences(of: "\"MagicDNSEnabled\": true", with: "\"MagicDNSEnabled\": false")
    let noMagic = Tailscale.parseStatusJSON(Data(noMagicJSON.utf8))
    check(noMagic?.magicDNSEnabled == false && noMagic?.selfPreferredAddress == "100.64.0.10", "tailscale: MagicDNS disabled prefers IPv4")

    // Logged-out / malformed JSON degrade cleanly
    let loggedOut = Tailscale.parseStatusJSON(Data("{\"BackendState\":\"NeedsLogin\",\"Self\":null,\"Peer\":null}".utf8))
    check(loggedOut != nil && loggedOut?.isRunning == false && loggedOut?.backendState == .needsLogin, "tailscale: NeedsLogin handled cleanly")
    check(Tailscale.parseStatusJSON(Data("not json".utf8)) == nil, "tailscale: malformed JSON returns nil")

    // 2. IP & address classification
    check(Tailscale.isTailscaleIPv4("100.64.0.1") && Tailscale.isTailscaleIPv4("100.127.255.254"), "tailscale: CGNAT IPv4 bounds")
    check(!Tailscale.isTailscaleIPv4("100.63.255.255") && !Tailscale.isTailscaleIPv4("100.128.0.0") && !Tailscale.isTailscaleIPv4("192.168.1.1"), "tailscale: non-CGNAT IPv4 rejected")
    check(!Tailscale.isTailscaleIPv4("100.064.0.1") && !Tailscale.isTailscaleIPv4("+100.64.0.1") && !Tailscale.isTailscaleIPv4("100.64.1"), "tailscale: strict dotted-quad parse (as Rust)")
    check(Tailscale.isTailscaleIPv6("fd7a:115c:a1e0::1") && Tailscale.isTailscaleIPv6("[fd7a:115c:a1e0::20%utun4]"), "tailscale: ULA IPv6 accepted")
    check(!Tailscale.isTailscaleIPv6("fe80::1") && !Tailscale.isTailscaleIPv6("2001:db8::1"), "tailscale: non-Tailscale IPv6 rejected")
    check(Tailscale.isTailscaleAddress("gaming-pc.tail9876.ts.net.") && Tailscale.isTailscaleAddress("100.100.1.2"), "tailscale: address classifier")
    check(!Tailscale.isTailscaleAddress(".ts.net") && !Tailscale.isTailscaleAddress("mac.local"), "tailscale: non-Tailscale addresses rejected")
    check(Tailscale.isTailscalePeerIP("100.64.0.20") && Tailscale.isTailscalePeerIP("::ffff:100.64.0.20") && Tailscale.isTailscalePeerIP("fd7a:115c:a1e0::20"), "tailscale: peer IP check (including IPv4-mapped IPv6)")
    check(Tailscale.isTailscalePeerIP("::ffff:6440:1") && Tailscale.isTailscalePeerIP("[fd7a:115c:a1e0::20%utun4]"), "tailscale: hex IPv4-mapped and bracketed zone forms (as Rust)")
    check(!Tailscale.isTailscalePeerIP("192.168.1.20") && !Tailscale.isTailscalePeerIP("::ffff:192.168.1.20"), "tailscale: non-Tailscale peer IP rejected")

    // 3. Peer ranking & filtering
    let winPeers = st.rankedPeers(os: .windows, includeOffline: true)
    check(winPeers.map(\.id) == ["nWin1", "nWin2", "nWin3", "nWin4"], "tailscale: peer ranking (direct > active relay > idle relay > offline)")
    check(st.rankedPeers(os: .windows, includeOffline: false).count == 3, "tailscale: exclude offline filter")
    check(st.rankedPeers(os: .windows, filter: "workstation").map(\.id) == ["nWin1"], "tailscale: search matches tag")
    check(st.rankedPeers(os: .windows, filter: "100.64.0.21").map(\.id) == ["nWin2"], "tailscale: search matches IP")
    check(st.rankedPeers(os: .macOS).map(\.id) == ["nMac2"], "tailscale: OS filter macOS")

    let all = st.computers()
    check([.windows, .macOS, .linux].allSatisfy { os in all.contains { $0.os == os } } && all.count == 7 && st.computers(includeOffline: false).count == 6
          && st.computers(filter: "nas").map(\.id) == ["nShared"], "tailscale: every system that Glide can control \(all.map(\.id))")
    // The same pin as for the address saved without a port, whatever runs there.
    check(all.allSatisfy { p in
        let t = p.hostTarget(magicDNSEnabled: true)
        return t?.portGiven == false && t?.pinKey == SavedConnection(name: "x", address: p.preferredAddress(magicDNSEnabled: true)!).target?.pinKey
    }, "tailscale: a peer and its saved address are one computer")

    // 4. CLI path discovery: system paths only unless user paths are allowed (review M4)
    let app = "/Applications/Tailscale.app/Contents/MacOS/Tailscale"
    let env: [String: String] = ["PATH": "/usr/bin:/custom/bin", "GLIDE_TAILSCALE_CLI": "/opt/ts/tailscale"]
    check(Tailscale.candidateCLIPaths(env: env, allowUserPaths: false) == Tailscale.macStandardPaths, "tailscale: release builds look only in system paths")
    let userPaths = Tailscale.candidateCLIPaths(env: env, allowUserPaths: true)
    check(userPaths.first == "/opt/ts/tailscale" && userPaths.contains("/opt/homebrew/bin/tailscale") && userPaths.contains("/custom/bin/tailscale"), "tailscale: override, Homebrew and PATH with user paths allowed")
    check(Tailscale.findCLI(env: env, allowUserPaths: false, isExecutable: { _ in true }, trusted: { $0 == app ? nil : "/real/tailscale" }) == "/real/tailscale", "tailscale: untrusted binary skipped, trusted one run by its real path")
    check(Tailscale.trustedRealPath("/bin/ls") == "/bin/ls" && Tailscale.trustedRealPath(NSTemporaryDirectory()) == nil, "tailscale: root-owned chain trusted, user temp folder not")
    check(Tailscale.findCLI(env: env, allowUserPaths: false, isExecutable: { $0 == "/opt/ts/tailscale" }) == nil, "tailscale: GLIDE_TAILSCALE_CLI ignored without user paths")
    check(Tailscale.findCLI(env: env, allowUserPaths: true, isExecutable: { $0 == "/opt/ts/tailscale" }) == "/opt/ts/tailscale", "tailscale: GLIDE_TAILSCALE_CLI honored with user paths")
    check(Tailscale.findCLI(env: env, allowUserPaths: true, isExecutable: { _ in false }) == nil, "tailscale: absent CLI returns nil")

    // The app binary only acts as the CLI with a CLI environment (launchd gives it none)
    let cliEnv = Tailscale.cliEnvironment(["PATH": "/usr/bin:/bin"])
    check(cliEnv["TAILSCALE_BE_CLI"] == "1" && cliEnv["PATH"] == "/usr/bin:/bin", "tailscale: CLI runs force CLI mode and keep the environment")
    // CLI output interpretation (mirrored in Rust): exit 0 + garbage = not started; long errors capped
    if case .notRunning(.noState, _) = Tailscale.interpret(code: 0, stdout: Data("garbage".utf8), stderr: Data()) {
        check(true, "tailscale: unparseable output with exit 0 = not started")
    } else { check(false, "tailscale: unparseable output with exit 0 = not started") }
    if case let .notRunning(.needsLogin, d) = Tailscale.interpret(code: 1, stdout: Data(), stderr: Data(("Logged out." + String(repeating: "x", count: 500)).utf8)) {
        check(d?.count == 200, "tailscale: logged out detected, detail capped at 200")
    } else { check(false, "tailscale: logged out detected, detail capped at 200") }

    // 5. Local address ordering (Tailscale first + utun dedup + LAN secondary)
    let lan = [("192.168.1.10", "en0"), ("100.64.0.10", "utun4")]
    let ordered = Tailscale.orderedLocalAddresses(tailscale: st, lan: lan, preferTailscale: true)
    check(ordered.map(\.address) == ["studio-mac.tail9876.ts.net", "100.64.0.10", "192.168.1.10"], "tailscale: orderedLocalAddresses puts Tailscale first and deduplicates utun")
    let lanFirst = Tailscale.orderedLocalAddresses(tailscale: st, lan: lan, preferTailscale: false)
    check(lanFirst.first?.address == "192.168.1.10" && lanFirst.contains(where: { $0.address == "studio-mac.tail9876.ts.net" }), "tailscale: preferTailscale false keeps LAN first")
    let fallbackOnly = Tailscale.orderedLocalAddresses(tailscale: nil, lan: [("192.168.1.10", "en0")], preferTailscale: true)
    check(fallbackOnly.map(\.address) == ["192.168.1.10"], "tailscale: nil status falls back to LAN")

    // 6. Tailscale-first dial resolution: only the peer's Tailscale IPv4 ahead of the target,
    // which stays last (the address the user gave and the pin key)
    func dial(_ host: String, _ status: TailscaleStatus? = st, prefer: Bool = true) -> [ViewerTarget] {
        Tailscale.resolveDial(target: ViewerTarget(host: host, port: 7421), status: status, preferTailscale: prefer).candidates
    }
    func t(_ h: String) -> ViewerTarget { ViewerTarget(host: h, port: 7421) }
    check(dial("gaming-pc") == [t("100.64.0.20"), t("gaming-pc")], "tailscale: bare label of this tailnet: Tailscale IPv4 first, then the label")
    check(dial("gaming-pc.tail9876.ts.net") == [t("100.64.0.20"), t("gaming-pc.tail9876.ts.net")], "tailscale: MagicDNS name: Tailscale IPv4 first")
    let open = Tailscale.resolveDial(target: ViewerTarget.parse("gaming-pc")!, status: st).candidates
    check(open.count == 2 && open.allSatisfy { !$0.portGiven }, "tailscale: an open port stays open")
    check(Tailscale.resolveDial(target: t("gaming-pc"), status: st).usesTailscaleFirst, "tailscale: usesTailscaleFirst set")
    check(dial("gaming-pc.local") == [t("gaming-pc.local")], "tailscale: .local target never redirected")
    check(dial("192.168.1.20") == [t("192.168.1.20")] && dial("203.0.113.5") == [t("203.0.113.5")], "tailscale: LAN/NAT address never redirected")
    check(dial("nas") == [t("nas")], "tailscale: other tailnet's label never redirected")
    check(dial("old-pc") == [t("old-pc")], "tailscale: offline peer: target only")
    check(dial("100.64.0.20") == [t("100.64.0.20")], "tailscale: Tailscale IP target unchanged")
    check(dial("gaming-pc", prefer: false) == [t("gaming-pc")] && dial("gaming-pc", nil) == [t("gaming-pc")], "tailscale: preference off / no Tailscale: target only")

    func hint(_ host: String, paired: Bool = false, allowed: Bool = true, type: HostType = .windows) -> String {
        ViewerStatusText.setupHint(target: t(host), status: st, paired: paired, mayPair: allowed, type: type)
    }
    check(hint("old-pc").contains("Offline"), "PC setup: offline peer")
    check(hint("100.64.0.20").contains("Pair a computer") && hint("100.64.0.20", type: .mac).contains("Pair New Viewer")
          && hint("100.64.0.20", type: .linux).contains("glide host pair"), "PC setup: unpaired Tailscale IP")
    check(hint("100.64.0.20").hasSuffix("type the code there.") && hint("100.64.0.20", type: .linux).hasSuffix("type the code there.")
          && hint("100.64.0.20", type: .mac).hasSuffix("compare the codes.") && hint("100.64.0.20", type: .unknown).hasSuffix("type or compare the code."),
          "PC setup: only a Mac shows the code")
    check(hint("gaming-pc", paired: true).contains("Paired."), "PC setup: previously paired")
    check(!hint("gaming-pc", allowed: false).contains("Pair a computer"), "PC setup: managed pairing restriction")
    check(HostType.allCases.allSatisfy { ViewerStatusText.portHint(7531, type: $0).contains("7531") }, "PC setup: custom listener port")

    // 7. HostConfig tailscale settings roundtrip & reset
    var hc = HostConfig()
    check(hc.prefersTailscale && !hc.tailscaleBindOnly, "tailscale: HostConfig defaults")
    hc.tailscale = TailscaleSettings(preferTailscale: false, bindOnly: true)
    let hcData = try JSONEncoder().encode(hc)
    let hcBack = try JSONDecoder().decode(HostConfig.self, from: hcData)
    check(!hcBack.prefersTailscale && hcBack.tailscaleBindOnly, "tailscale: HostConfig roundtrip")
    let hcReset = hcBack.resettingPreferences()
    check(hcReset.tailscale == nil && hcReset.prefersTailscale && !hcReset.tailscaleBindOnly, "tailscale: HostConfig reset clears tailscale settings")

    // 8. ViewerConfig preferTailscale & peer resolution
    let oldViewer = try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8))
    check(oldViewer.preferTailscale, "tailscale: ViewerConfig preferTailscale defaults true on older JSON")
    var vc = ViewerConfig()
    vc.preferTailscale = false
    let vcBack = try JSONDecoder().decode(ViewerConfig.self, from: try JSONEncoder().encode(vc))
    check(!vcBack.preferTailscale, "tailscale: ViewerConfig preferTailscale roundtrip")

    // CLI arguments are never rewritten to Tailscale addresses (review M1): pins stay keyed by
    // what the user typed.
    check(ViewerConfig().resolve("gaming-pc")?.target == ViewerTarget(host: "gaming-pc", port: 7421), "tailscale: ViewerConfig.resolve keeps the typed address")

    // 9. Status report formatting
    let report = Tailscale.formatStatusReport(
        probe: .running(st),
        pinnedCheck: { $0.host == "gaming-pc.tail9876.ts.net" }
    )
    check(report.contains("studio-mac.tail9876.ts.net (100.64.0.10)"), "tailscale: report contains self MagicDNS + IP")
    check(report.contains("Computers ("), "tailscale: report lists the computers")
    check(report.contains("direct, paired") && report.contains("relay (ord)"), "tailscale: report shows direct/paired/relay")
    check(Tailscale.formatStatusReport(probe: .notInstalled).contains("not installed"), "tailscale: notInstalled report")
    check(Tailscale.formatStatusReport(probe: .notRunning(state: .needsLogin, detail: nil)).contains("Logged out"), "tailscale: notRunning report")
}
