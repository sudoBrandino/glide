import Foundation
import GlideCore
import Testing

/// Mirrors the Windows viewer's tests (`find_again.rs`).
@Suite struct FindAgainTests {
    let key = Data(repeating: 0xAB, count: 32)
    let target = ViewerTarget(host: "192.168.1.20", port: 7421)

    @Test func onlyAddressesARouterGivesOut() {
        for a in ["192.168.1.20", "10.0.0.4", "172.16.3.1", "169.254.7.7", "fd12:3456::1", "::ffff:10.0.0.4"] { #expect(FindAgain.applies(a), "\(a)") }
        for a in ["100.100.1.2", "fd7a:115c:a1e0::1", "8.8.8.8", "127.0.0.1", "172.32.0.1", "2001:db8::1", "studio.local", "mac.example.com", ""] {
            #expect(!FindAgain.applies(a), "\(a)")
        }
    }

    @Test func aComputersNameBecomesItsNetworkName() {
        #expect(FindAgain.localName("Dino's MacBook Pro") == "dinos-macbook-pro.local")
        #expect(FindAgain.localName("Dino\u{2019}s Mac (2)") == "dinos-mac-2.local")
        #expect(FindAgain.localName("DESKTOP-7AB12") == "desktop-7ab12.local")
        for bad in ["", "  ", "---", "12345", "Jürgens Mac", "スタジオ", "a/b", String(repeating: "x", count: 64)] { #expect(FindAgain.localName(bad) == nil, "\(bad)") }
    }

    @Test func onlyFullHostNamesAreKeptFromDNS() {
        #expect(FindAgain.dnsName("Studio.Lan.") == "studio.lan")
        for bad in ["studio", "", ".", "192.168.1.20", "4.3.2.1.in-addr.arpa", "a b.lan", "-x.lan", "x\u{1b}.lan", "x..lan"] { #expect(FindAgain.dnsName(bad) == nil, "\(bad)") }
        #expect(FindAgain.names(hostName: "Studio", dns: "studio.lan.") == ["studio.lan", "studio.local"])
        #expect(FindAgain.names(hostName: "Studio", dns: "studio.local") == ["studio.local"])
        #expect(FindAgain.names(hostName: "スタジオ", dns: nil).isEmpty)
    }

    @Test func namesComeAfterTheSavedAddressAndOnlyWithAPin() {
        var pin = PinnedHostEntry(key: key.hex, name: "Studio", paired: "")
        pin.networkNames = ["studio.lan", "studio.local"]
        pin.foundAt = "192.168.1.35:7421"
        let ts = ViewerTarget(host: "100.100.1.2", port: 7421)
        let (all, saved) = FindAgain.candidates([ts, target], target: target, pin: pin, skipBefore: false)
        #expect(all.map(\.host) == ["100.100.1.2", "192.168.1.35", "192.168.1.20", "studio.lan", "studio.local"] && saved == 2)
        #expect(all.allSatisfy { $0.port == 7421 })
        // Also paired under other addresses: after its names, each once.
        let vpn = ViewerTarget(host: "10.8.0.2", port: 7421), named = ViewerTarget(host: "studio.lan", port: 7421)
        let more = FindAgain.candidates([ts, target], target: target, pin: pin, others: [vpn, named], skipBefore: false)
        #expect(more.all == all + [vpn] && more.saved == 2)
        // An earlier one led to another computer: not again.
        let again = FindAgain.candidates([ts, target], target: target, pin: pin, skipBefore: true)
        #expect(again.all.map(\.host) == ["192.168.1.20", "studio.lan", "studio.local"] && again.saved == 0)
        // Not paired, a broken pin, or an address that can't change: as before.
        for p in [nil, PinnedHostEntry(key: "zz", name: "", paired: "")] {
            #expect(FindAgain.candidates([], target: target, pin: p, skipBefore: false).all == [target])
        }
        let name = ViewerTarget(host: "studio.lan", port: 7421)
        #expect(FindAgain.candidates([ts, name], target: name, pin: pin, skipBefore: false).all == [ts, name])
    }

    @Test func aPairedComputersPortIsKnown() throws {
        let open = try #require(ViewerTarget.parse("192.168.1.20")), ts = ViewerTarget(host: "100.100.1.2", assumedPort: 7421)
        var c = ViewerConfig()
        c.pin(open, key: key, name: "Desk", at: Date(timeIntervalSince1970: 0), port: 7422)
        c.rememberPlace(open, key: key, hostName: "Desk", dns: nil, peer: "192.168.1.35")
        let pin = try #require(try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c)).pinnedHosts["192.168.1.20:7421"])
        #expect(pin.port == 7422 && pin.foundAt == "192.168.1.35:7422")
        let all = FindAgain.candidates([ts, open], target: open, pin: pin, skipBefore: false).all
        #expect(all.map(\.display) == ["100.100.1.2:7422", "192.168.1.35:7422", "192.168.1.20:7422", "desk.local:7422"] && all.allSatisfy(\.portGiven))
        // A typed port stays; without a pin the port stays open; a pin without one means what it always did.
        #expect(FindAgain.candidates([], target: target, pin: pin, skipBefore: true).all.first?.port == 7421)
        #expect(FindAgain.candidates([ts, open], target: open, pin: nil, skipBefore: false).all.map(\.portGiven) == [false, false])
        let old = PinnedHostEntry(key: key.hex, name: "Desk", paired: "")
        #expect(FindAgain.candidates([], target: open, pin: old, skipBefore: false).all.map(\.display) == ["192.168.1.20:7421"])
        let name = try #require(ViewerTarget.parse("desk.lan"))
        #expect(FindAgain.candidates([name], target: name, pin: pin, skipBefore: false).all.map(\.display) == ["desk.lan:7422"])
    }

    @Test func theFirstPortInOrderCounts() {
        #expect(PortRace.ports == [7421, 7422, 7420])
        func race(_ heard: [(UInt16, Bool)]) -> [PortRace.Result] {
            var r = PortRace()
            return heard.map { r.heard($0.0, answers: $0.1) }
        }
        #expect(race([(7421, true)]) == [.found(7421)])
        #expect(race([(7420, true), (7422, false), (7421, false)]) == [.wait, .wait, .found(7420)])
        #expect(race([(7420, true), (7422, true), (7421, false)]) == [.wait, .wait, .found(7422)])
        #expect(race([(7420, true), (7421, true)]) == [.wait, .found(7421)])
        #expect(race([(7422, false), (7421, false), (7420, false)]) == [.wait, .wait, .nobody])
        var r = PortRace()
        #expect(r.settled == .nobody)
        _ = r.heard(7420, answers: true)
        #expect(r.settled == .found(7420), "the others stay silent: a firewall")
    }

    @Test func whereItIsFoundIsKeptWithItsPin() throws {
        var c = ViewerConfig()
        c.pin(target, key: key, name: "Studio", at: Date(timeIntervalSince1970: 0))
        #expect(!String(decoding: try JSONEncoder().encode(c), as: UTF8.self).contains("networkNames"))
        // Found under its name, at a new address.
        c.rememberPlace(target, key: key, hostName: "Studio", dns: "studio.lan", peer: "192.168.1.35")
        var p = try #require(c.pinnedHosts[target.pinKey])
        #expect(p.networkNames == ["studio.lan", "studio.local"] && p.foundAt == "192.168.1.35:7421")
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c)) == c)
        // Through Tailscale: says nothing about the local network.
        c.rememberPlace(target, key: key, hostName: "Studio", dns: nil, peer: "100.100.1.2")
        #expect(c.pinnedHosts[target.pinKey] == p)
        // Back at the saved address, with a new name.
        c.rememberPlace(target, key: key, hostName: "Den", dns: nil, peer: "192.168.1.20")
        p = try #require(c.pinnedHosts[target.pinKey])
        #expect(p.networkNames == ["studio.lan", "den.local"] && p.foundAt == nil)
        // Found at another address that it is paired under: that one is known anyway.
        c.pin(ViewerTarget(host: "192.168.1.50", port: 7421), key: key, name: "Studio", at: Date(timeIntervalSince1970: 0))
        c.rememberPlace(target, key: key, hostName: "Den", dns: nil, peer: "192.168.1.50")
        #expect(c.pinnedHosts[target.pinKey] == p)
        // Another key than the pinned one: nothing.
        c.rememberPlace(target, key: Data(repeating: 1, count: 32), hostName: "X", dns: nil, peer: "192.168.1.99")
        #expect(c.pinnedHosts[target.pinKey] == p)
    }

    @Test func localNameUsesTheNewDHCPAddressBackHomeWithTheVPNStillOn() {
        let local = ViewerTarget(host: "studio.local", port: 17443)
        var c = ViewerConfig()
        c.pin(local, key: key, name: "Studio", at: Date(timeIntervalSince1970: 0))
        let home = WakeNetwork(ip: IPv4("192.168.1.9")!, prefix: 24, name: "en0")
        let away = WakeNetwork(ip: IPv4("172.16.0.9")!, prefix: 24, name: "en0")
        // The tunnel covers both the old and the new address, even when Wi-Fi doesn't.
        let tunnel = WakeNetwork(ip: IPv4("192.168.0.2")!, prefix: 16, name: "utun3", isTunnel: true)

        func check(_ networks: [WakeNetwork], direct: [DirectWay.Way], delay: TimeInterval) {
            let ways = DirectWay.ways(to: local, in: c, networks: networks)
            #expect(ways == direct)
            #expect(DirectWay.othersDelay(for: local, networks: networks, hasDirect: !ways.isEmpty) == delay)
        }
        func candidates() -> [String] {
            let result = FindAgain.candidates([], target: local, pin: c.pinnedHosts[local.pinKey], skipBefore: false)
            #expect(result.saved == 0)
            return result.all.map(\.display)
        }

        // No wake cards or unicast DNS record. Only the short name can help until a peer is known.
        #expect(candidates() == ["studio.local:17443", "studio:17443"])
        check([tunnel, home], direct: [], delay: 0)

        c.rememberPlace(local, key: key, hostName: "Studio", dns: nil, peer: "192.168.1.20")
        check([home], direct: [.init(ViewerTarget(host: "192.168.1.20", port: 17443), interface: "en0")], delay: DirectWay.othersAfter)
        check([tunnel, away], direct: [], delay: 0)
        #expect(candidates() == ["studio.local:17443", "192.168.1.20:17443", "studio:17443"])

        // A fallback reached the new DHCP address. Only Wi-Fi is direct even with the tunnel listed first.
        c.rememberPlace(local, key: key, hostName: "Studio", dns: nil, peer: "::ffff:192.168.1.35")
        #expect(candidates() == ["studio.local:17443", "192.168.1.35:17443", "studio:17443"])
        check([tunnel, home], direct: [.init(ViewerTarget(host: "192.168.1.35", port: 17443), interface: "en0")], delay: DirectWay.othersAfter)
    }

    @Test func localFallbacksCountDistinctRoutesAndKeepOtherPairedPorts() {
        let local = ViewerTarget(host: "studio.local", port: 7422)
        var pin = PinnedHostEntry(key: key.hex, name: "Studio", paired: "")
        pin.foundAt = "10.0.1.4:7420"
        let cards = [4, 4, 5, 5, 6, 7, 8, 9].map { PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("10.0.1.\($0)")!) }
        let others = [ViewerTarget(host: "STUDIO.local.", port: 7422), ViewerTarget(host: "studio.local", port: 7421)]
        let res = FindAgain.candidates([], target: local, pin: pin, others: others, wakeCards: cards, skipBefore: false)
        #expect(res.all.map(\.display) == [
            "studio.local:7422", "10.0.1.4:7422", "10.0.1.5:7422", "10.0.1.6:7422", "10.0.1.7:7422", "10.0.1.8:7422",
            "studio:7422", "studio.local:7421",
        ])
    }

    @Test func localMdnsNamesFallBackToUnicastDNSLastIPAndWakeCards() throws {
        for ok in ["studio.local", "Studio-Mac.LOCAL.", "a.local"] { #expect(FindAgain.isLocalName(ok), "\(ok)") }
        for no in [".local", "local", "studio.lan", "10.0.1.4", "a b.local", ""] { #expect(!FindAgain.isLocalName(no), "\(no)") }

        let local = ViewerTarget(host: "studio.local", port: 7420)
        var c = ViewerConfig()
        c.pin(local, key: key, name: "Studio", at: Date(timeIntervalSince1970: 0), port: 7420)
        c.rememberPlace(local, key: key, hostName: "Studio", dns: "studio.example.lan", peer: "10.0.1.4")
        let p = try #require(c.pinnedHosts[local.pinKey])
        #expect(p.foundAt == "10.0.1.4:7420")
        #expect(p.networkNames == ["studio.example.lan", "studio.local"])
        // Tailscale peer never overwrites remembered LAN IP.
        c.rememberPlace(local, key: key, hostName: "Studio", dns: nil, peer: "100.100.1.2")
        #expect(c.pinnedHosts[local.pinKey]?.foundAt == "10.0.1.4:7420")

        let cards = [
            PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("10.0.1.4")!),
            PowerCard(mac: [2, 0, 0, 0, 0, 2], ip: IPv4("10.0.1.5")!),
            PowerCard(mac: [2, 0, 0, 0, 0, 3], ip: IPv4("100.100.1.2")!), // Tailscale: ignored
            PowerCard(mac: [2, 0, 0, 0, 0, 4], ip: IPv4("8.8.8.8")!),     // public: ignored
        ]
        var pin = p
        pin.networkNames = ["studio.example.lan", "studio.local", "renamed.local"]
        let other = ViewerTarget(host: "10.8.0.2", port: 7420)
        // `.local` stays first (`saved == 0`) so LAN mDNS is unaffected; fallbacks follow in priority order.
        let res = FindAgain.candidates([], target: local, pin: pin, others: [other], wakeCards: cards, skipBefore: false)
        #expect(res.saved == 0)
        #expect(res.all.map(\.display) == [
            "studio.local:7420",
            "studio.example.lan:7420",
            "10.0.1.4:7420",
            "10.0.1.5:7420",
            "studio:7420",
            "renamed.local:7420",
            "10.8.0.2:7420",
        ])

        // Existing `.local` pairing with only PowerCaps wake cards (no foundAt / DNS yet) gets the LAN IP and bare hostname.
        let legacyPin = PinnedHostEntry(key: key.hex, name: "Studio", paired: "")
        let legacy = FindAgain.candidates([], target: local, pin: legacyPin, wakeCards: [cards[0]], skipBefore: true)
        #expect(legacy.all.map(\.display) == ["studio.local:7420", "10.0.1.4:7420", "studio:7420"])

        // Bare hostname extraction rejects multi-label, invalid, or numeric-only labels.
        #expect(FindAgain.bareLocalName("Studio-Mac.LOCAL.") == "studio-mac")
        for bad in ["sub.studio.local", "12345.local", "-bad.local", ".local", "studio.lan"] {
            #expect(FindAgain.bareLocalName(bad) == nil, "\(bad)")
        }

        // VPN tunnel without a direct LAN way starts `.local` fallbacks with zero delay; LAN stays .local-first.
        let vpnOnly = [WakeNetwork(ip: IPv4("10.8.0.2")!, prefix: 24, name: "utun3", isTunnel: true)]
        let lanOnly = [WakeNetwork(ip: IPv4("10.0.1.9")!, prefix: 24, name: "en0", isTunnel: false)]
        #expect(DirectWay.othersDelay(for: local, networks: vpnOnly, hasDirect: false) == 0)
        #expect(DirectWay.othersDelay(for: local, networks: vpnOnly + lanOnly, hasDirect: true) == DirectWay.othersAfter)
        #expect(DirectWay.othersDelay(for: local, networks: lanOnly, hasDirect: false) == DirectWay.othersAfter)
        #expect(DirectWay.othersDelay(for: ViewerTarget(host: "studio.example.lan", port: 7420), networks: vpnOnly, hasDirect: false) == DirectWay.othersAfter)

        // Unpaired `.local` never dials fallback IPs.
        #expect(FindAgain.candidates([], target: local, pin: nil, wakeCards: cards, skipBefore: false).all == [local])
    }
}
