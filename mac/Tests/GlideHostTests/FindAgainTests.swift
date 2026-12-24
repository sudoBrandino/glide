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
        // Another key than the pinned one: nothing.
        c.rememberPlace(target, key: Data(repeating: 1, count: 32), hostName: "X", dns: nil, peer: "192.168.1.99")
        #expect(c.pinnedHosts[target.pinKey] == p)
    }
}
