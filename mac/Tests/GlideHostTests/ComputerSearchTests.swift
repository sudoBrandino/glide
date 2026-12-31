import Foundation
import GlideCore
import Testing
@testable import glide_host

@Suite struct ComputerSearchTests {
    @Test func wordsMatchOneSavedComputerInAnyOrder() {
        let desk = SavedConnection(name: "Café Desk", address: "192.0.2.10:8001", group: "Home Office")
        let other = SavedConnection(name: "Studio", address: "192.0.2.11", group: "Home Office", favorite: true)
        let config = ViewerConfig(connections: [desk, other])
        func names(_ query: String) -> [String] { config.connectionRows(filter: query).map(\.name) }

        #expect(names("  OFFICE\t:8001  cafe\nDesk ") == [desk.name])
        #expect(names("desk café 2.10 home") == [desk.name])
        #expect(names("home 192.0.2") == [other.name, desk.name])
        #expect(names("desk 2.11").isEmpty)
        #expect(names(" \n\t") == [other.name, desk.name])
    }

    @Test func aliasesStayWithOnePeerAndTheExactSavedTarget() throws {
        let desk = SavedConnection(name: "Editing", address: "DESK.example.ts.net:7421", group: "Home", favorite: true)
        let copy = SavedConnection(name: "Spare", address: desk.address)
        let other = SavedConnection(name: "Other", address: "desk.example.ts.net:8001")
        var config = ViewerConfig(connections: [other, copy, desk])
        let target = try #require(desk.target)
        config.pin(target, key: Data(repeating: 7, count: 32), name: "Desk", at: Date())
        let me = TailscaleNode(id: "me", hostName: "Mac", dnsName: nil, os: .macOS, tailscaleIPs: ["100.64.0.20"], online: true)
        let peer = TailscaleNode(id: "desk", hostName: "Atlas", dnsName: "desk.example.ts.net", os: .windows,
                                 tailscaleIPs: ["100.64.0.22"], online: true)
        let box = TailscaleNode(id: "box", hostName: "Box", dnsName: nil, os: .windows, tailscaleIPs: ["100.64.0.23"], online: true)
        let status = TailscaleStatus(backendState: .running, magicDNSEnabled: true, selfNode: me, peers: [box, peer])
        func results(_ query: String) -> PickerContents { PickerContents(config: config, status: status, filter: query) }

        let match = results("100.64.0.22 home EDIT atlas example")
        #expect(match.saved.map(\.id) == [desk.id])
        #expect(match.savedRows(favoritesOnly: true).first?.paired == true)
        #expect(match.presence[desk.id] == true)
        #expect(match.discovered.isEmpty)
        let spare = results("spare atlas")
        #expect(spare.saved.map(\.id) == [copy.id])
        #expect(spare.savedRows(favoritesOnly: true).isEmpty)
        #expect(spare.discovered.isEmpty)
        #expect(results("other atlas").saved.isEmpty)
        #expect(results("editing 100.64.0.23").saved.isEmpty)
        #expect(results("box 100.64.0.23").discovered == [box])
        #expect(results("box 100.64.0.22").discovered.isEmpty)
        #expect(PickerContents(config: config, status: nil, filter: "editing atlas").saved.isEmpty)

        var duplicate = status
        duplicate.peers.append(TailscaleNode(id: "old", hostName: "Retired", dnsName: peer.dnsName, os: .windows,
                                             tailscaleIPs: ["100.64.0.24"], online: false))
        let mixed = PickerContents(config: config, status: duplicate, filter: "editing retired 100.64.0.22")
        #expect(mixed.saved.isEmpty)
        #expect(mixed.presence[desk.id] == true)
    }
}
