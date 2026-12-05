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
    check(st.peers.count == 6, "tailscale: parsed all 6 peers")

    let gaming = st.findPeer(matching: "gaming-pc")
    check(gaming?.displayName == "gaming-pc", "tailscale: control chars stripped from HostName")
    check(gaming?.connectionKind == .direct(endpoint: "192.168.1.20:41641"), "tailscale: direct CurAddr classification")
    check(gaming?.currentEndpointIP == "192.168.1.20", "tailscale: currentEndpointIP extraction")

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
    check(Tailscale.isTailscaleIPv6("fd7a:115c:a1e0::1") && Tailscale.isTailscaleIPv6("[fd7a:115c:a1e0::20%utun4]"), "tailscale: ULA IPv6 accepted")
    check(!Tailscale.isTailscaleIPv6("fe80::1") && !Tailscale.isTailscaleIPv6("2001:db8::1"), "tailscale: non-Tailscale IPv6 rejected")
    check(Tailscale.isTailscaleAddress("gaming-pc.tail9876.ts.net.") && Tailscale.isTailscaleAddress("100.100.1.2"), "tailscale: address classifier")
    check(!Tailscale.isTailscaleAddress(".ts.net") && !Tailscale.isTailscaleAddress("mac.local"), "tailscale: non-Tailscale addresses rejected")
    check(Tailscale.isTailscalePeerIP("100.64.0.20") && Tailscale.isTailscalePeerIP("::ffff:100.64.0.20") && Tailscale.isTailscalePeerIP("fd7a:115c:a1e0::20"), "tailscale: peer IP check (including IPv4-mapped IPv6)")
    check(!Tailscale.isTailscalePeerIP("192.168.1.20") && !Tailscale.isTailscalePeerIP("::ffff:192.168.1.20"), "tailscale: non-Tailscale peer IP rejected")

    // 3. Peer ranking & filtering
    let winPeers = st.rankedPeers(os: .windows, includeOffline: true)
    check(winPeers.map(\.id) == ["nWin1", "nWin2", "nWin3", "nWin4"], "tailscale: peer ranking (direct > active relay > idle relay > offline)")
    check(st.rankedPeers(os: .windows, includeOffline: false).count == 3, "tailscale: exclude offline filter")
    check(st.rankedPeers(os: .windows, filter: "workstation").map(\.id) == ["nWin1"], "tailscale: search matches tag")
    check(st.rankedPeers(os: .windows, filter: "100.64.0.21").map(\.id) == ["nWin2"], "tailscale: search matches IP")
    check(st.rankedPeers(os: .macOS).map(\.id) == ["nMac2"], "tailscale: OS filter macOS")

    // 4. CLI path discovery
    let env: [String: String] = ["PATH": "/usr/bin:/custom/bin"]
    let paths = Tailscale.candidateCLIPaths(env: env)
    check(paths.first == "/Applications/Tailscale.app/Contents/MacOS/Tailscale", "tailscale: .app CLI checked first")
    check(paths.contains("/opt/homebrew/bin/tailscale") && paths.contains("/usr/local/bin/tailscale") && paths.contains("/custom/bin/tailscale"), "tailscale: standard + PATH candidates")
    let customEnv = ["GLIDE_TAILSCALE_CLI": "/opt/ts/tailscale", "PATH": "/usr/bin"]
    check(Tailscale.findCLI(env: customEnv, isExecutable: { $0 == "/opt/ts/tailscale" }) == "/opt/ts/tailscale", "tailscale: GLIDE_TAILSCALE_CLI override")
    check(Tailscale.findCLI(env: env, isExecutable: { _ in false }) == nil, "tailscale: absent CLI returns nil")

    // 5. Local address ordering (Tailscale first + utun dedup + LAN secondary)
    let lan = [("192.168.1.10", "en0"), ("100.64.0.10", "utun4")]
    let ordered = Tailscale.orderedLocalAddresses(tailscale: st, lan: lan, preferTailscale: true)
    check(ordered.map(\.address) == ["studio-mac.tail9876.ts.net", "100.64.0.10", "192.168.1.10"], "tailscale: orderedLocalAddresses puts Tailscale first and deduplicates utun")
    let lanFirst = Tailscale.orderedLocalAddresses(tailscale: st, lan: lan, preferTailscale: false)
    check(lanFirst.first?.address == "192.168.1.10" && lanFirst.contains(where: { $0.address == "studio-mac.tail9876.ts.net" }), "tailscale: preferTailscale false keeps LAN first")
    let fallbackOnly = Tailscale.orderedLocalAddresses(tailscale: nil, lan: [("192.168.1.10", "en0")], preferTailscale: true)
    check(fallbackOnly.map(\.address) == ["192.168.1.10"], "tailscale: nil status falls back to LAN")

    // 6. Tailscale-first dial resolution & fallback
    let rShort = Tailscale.resolveDial(target: ViewerTarget(host: "gaming-pc", port: 7421), status: st, preferTailscale: true)
    check(rShort.usesTailscaleFirst && rShort.candidates.first == ViewerTarget(host: "100.64.0.20", port: 7421), "tailscale: short name resolves IPv4 first")
    check(rShort.candidates.contains(ViewerTarget(host: "gaming-pc.tail9876.ts.net", port: 7421)), "tailscale: MagicDNS included in candidates")

    let rLocal = Tailscale.resolveDial(target: ViewerTarget(host: "gaming-pc.local", port: 7421), status: st, preferTailscale: true)
    check(rLocal.usesTailscaleFirst && rLocal.candidates.first == ViewerTarget(host: "100.64.0.20", port: 7421) && rLocal.candidates.last == ViewerTarget(host: "gaming-pc.local", port: 7421), "tailscale: online .local prefers Tailscale with LAN fallback")

    let rLanIP = Tailscale.resolveDial(target: ViewerTarget(host: "192.168.1.20", port: 7421), status: st, preferTailscale: true)
    check(rLanIP.usesTailscaleFirst && rLanIP.candidates.first == ViewerTarget(host: "100.64.0.20", port: 7421) && rLanIP.candidates.last == ViewerTarget(host: "192.168.1.20", port: 7421), "tailscale: LAN IP matching CurAddr upgrades to Tailscale-first with fallback")

    let rOffline = Tailscale.resolveDial(target: ViewerTarget(host: "old-pc.local", port: 7421), status: st, preferTailscale: true)
    check(!rOffline.usesTailscaleFirst && rOffline.candidates.first == ViewerTarget(host: "old-pc.local", port: 7421) && rOffline.candidates.contains(ViewerTarget(host: "100.64.0.23", port: 7421)), "tailscale: offline peer tries LAN first then Tailscale")

    let rDisabled = Tailscale.resolveDial(target: ViewerTarget(host: "gaming-pc.local", port: 7421), status: st, preferTailscale: false)
    check(!rDisabled.usesTailscaleFirst && rDisabled.candidates == [ViewerTarget(host: "gaming-pc.local", port: 7421)], "tailscale: preferTailscale false leaves target untouched")

    let rNoTS = Tailscale.resolveDial(target: ViewerTarget(host: "192.168.1.20", port: 7421), status: nil, preferTailscale: true)
    check(!rNoTS.usesTailscaleFirst && rNoTS.candidates == [ViewerTarget(host: "192.168.1.20", port: 7421)], "tailscale: absent status leaves target untouched")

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

    let vcDefault = ViewerConfig()
    let resolvedWin = vcDefault.resolve("gaming-pc", tailscale: st, preferTailscale: true)
    check(resolvedWin?.target == ViewerTarget(host: "gaming-pc.tail9876.ts.net", port: 7421), "tailscale: ViewerConfig resolves Windows peer short name with port 7421")
    let resolvedMac = vcDefault.resolve("laptop-mac", tailscale: st, preferTailscale: true)
    check(resolvedMac?.target == ViewerTarget(host: "laptop-mac.tail9876.ts.net", port: 7420), "tailscale: ViewerConfig resolves Mac peer short name with port 7420")
    let resolvedCustomPort = vcDefault.resolve("gaming-pc:7500", tailscale: st, preferTailscale: true)
    check(resolvedCustomPort?.target == ViewerTarget(host: "gaming-pc.tail9876.ts.net", port: 7500), "tailscale: ViewerConfig preserves explicit port")
    let resolvedOff = vcDefault.resolve("gaming-pc", tailscale: st, preferTailscale: false)
    check(resolvedOff?.target == ViewerTarget(host: "gaming-pc", port: 7421), "tailscale: ViewerConfig skips Tailscale when disabled")

    // 9. Status report formatting
    let report = Tailscale.formatStatusReport(
        probe: .running(st),
        preferOS: .windows,
        pinnedCheck: { $0.host == "gaming-pc.tail9876.ts.net" }
    )
    check(report.contains("studio-mac.tail9876.ts.net (100.64.0.10)"), "tailscale: report contains self MagicDNS + IP")
    check(report.contains("Windows peers (3 online / 4 total)"), "tailscale: report counts Windows peers")
    check(report.contains("direct, paired") && report.contains("relay (ord)"), "tailscale: report shows direct/paired/relay")
    check(Tailscale.formatStatusReport(probe: .notInstalled).contains("not installed"), "tailscale: notInstalled report")
    check(Tailscale.formatStatusReport(probe: .notRunning(state: .needsLogin, detail: nil)).contains("Logged out"), "tailscale: notRunning report")
}
