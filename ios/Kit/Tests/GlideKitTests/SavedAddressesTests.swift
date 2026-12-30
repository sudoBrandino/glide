import GlideCore
import GlideKit
import XCTest

final class SavedAddressesTests: XCTestCase {
    private let studio = SavedConnection(id: "desk", name: "Studio", address: "Studio.LOCAL.")
    private let key = Data(repeating: 1, count: 32)
    private let date = Date(timeIntervalSince1970: 0)

    private func paired(_ computer: SavedConnection, port: UInt16? = nil) -> ViewerConfig {
        var config = ViewerConfig(connections: [computer])
        config.pin(computer.target!, key: key, name: computer.name, at: date, port: port)
        return config
    }

    private func details(_ config: ViewerConfig, _ computer: SavedConnection) -> SavedAddresses? {
        SavedAddresses(for: computer, draft: ComputerDraft(computer), in: config)
    }

    func testLearnedNamesAndPrivateIPsUseTheAnsweredPortOnce() throws {
        var config = paired(studio, port: 7422)
        let target = try XCTUnwrap(studio.target)
        config.rememberPlace(target, key: key, hostName: "Studio", dns: "Studio.example.org.", peer: "10.0.1.4")
        config.setWakeCards(["10.0.1.4", "10.0.1.5"].map { PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4($0)!) }, for: target)
        let addresses = try XCTUnwrap(details(config, studio))
        XCTAssertEqual(addresses.alternatives.map(\.display), ["studio.example.org:7422", "10.0.1.4:7422", "10.0.1.5:7422"])
        XCTAssertFalse(addresses.localOnly)
    }

    func testLocalNamesAndAGuessedShortNameStillNeedGuidance() throws {
        var config = paired(studio)
        let target = try XCTUnwrap(studio.target)
        let empty = try XCTUnwrap(details(config, studio))
        XCTAssertTrue(empty.alternatives.isEmpty)
        XCTAssertTrue(empty.localOnly)
        config.rememberPlace(target, key: key, hostName: "Other", dns: nil, peer: nil)
        let local = try XCTUnwrap(details(config, studio))
        XCTAssertEqual(local.alternatives.map(\.display), ["other.local:7421"])
        XCTAssertTrue(local.localOnly)

        // This time the short name has a pin of its own.
        config.pin(ViewerTarget(host: "studio", port: 7421), key: key, name: "Studio", at: date)
        let named = try XCTUnwrap(details(config, studio))
        XCTAssertEqual(named.alternatives.map(\.display), ["studio:7421", "other.local:7421"])
        XCTAssertFalse(named.localOnly)
    }

    func testOnlyTheSameComputerAndDistinctEndpoints() throws {
        var config = paired(studio, port: 7420)
        let target = try XCTUnwrap(studio.target)
        config.rememberPlace(target, key: key, hostName: "Studio", dns: "desk.example.org", peer: nil)
        for address in ["studio.local:7420", "desk.example.org.:7420", "desk.example.org:8000", "[fd00::1]:8000"] {
            config.pin(try XCTUnwrap(ViewerTarget.parse(address)), key: key, name: "Studio", at: date)
        }
        config.pin(ViewerTarget(host: "unrelated", port: 7420), key: Data(repeating: 2, count: 32), name: "Studio", at: date)
        let addresses = try XCTUnwrap(details(config, studio))
        XCTAssertEqual(addresses.alternatives.map(\.display), ["[fd00::1]:8000", "desk.example.org:7420", "desk.example.org:8000"])
    }

    func testAnotherPairedAddressUsesItsOwnAnsweredPort() throws {
        let computer = SavedConnection(name: "Studio", address: "desk.example.org")
        var config = paired(computer, port: 7420)
        let other = try XCTUnwrap(ViewerTarget.parse("studio.local"))
        config.recognize(other, key: key, port: 7422)
        let addresses = try XCTUnwrap(details(config, computer))
        XCTAssertEqual(addresses.alternatives.map(\.display), ["studio.local:7422"])
        XCTAssertFalse(addresses.localOnly)
    }

    func testPrivateAddressKeepsExplicitPortAndLastKnownIP() throws {
        let computer = SavedConnection(name: "Studio", address: "192.168.1.50:8020")
        var config = paired(computer, port: 7421)
        XCTAssertNil(details(config, computer))
        let target = try XCTUnwrap(computer.target)
        config.rememberPlace(target, key: key, hostName: "Studio", dns: nil, peer: "192.168.1.51")
        config.setWakeCards([PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("192.168.1.52")!)], for: target)
        let addresses = try XCTUnwrap(details(config, computer))
        XCTAssertEqual(addresses.alternatives.map(\.display), ["192.168.1.51:8020", "studio.local:8020", "192.168.1.52:8020"])
        XCTAssertFalse(addresses.localOnly)
    }

    func testAddressEditsAndStaleSheetsNeverFollowAnOldPin() throws {
        var config = paired(studio)
        var draft = ComputerDraft(studio)
        draft.name = "New name"
        XCTAssertNotNil(SavedAddresses(for: studio, draft: draft, in: config))
        draft.address = "other.local"
        XCTAssertNil(SavedAddresses(for: studio, draft: draft, in: config))
        let edited = try XCTUnwrap(draft.saved(studio))
        config.change(0) { $0 = edited }
        XCTAssertNotNil(config.connections[0].movedFrom)
        XCTAssertNil(details(config, studio))
        XCTAssertNil(details(config, config.connections[0]))
        config.remove(id: studio.id)
        XCTAssertNil(details(config, studio))
    }

    func testUnpairedOrInvalidPinHasNoDetails() throws {
        var config = paired(studio)
        let target = try XCTUnwrap(studio.target)
        config.pinnedHosts[target.pinKey]?.key = "incomplete"
        XCTAssertNil(details(config, studio))
        config.forget(target)
        XCTAssertNil(details(config, studio))
    }

    func testUnusableCardsAndMalformedAddressesDoNotRevealSecretsOrHideGuidance() throws {
        var config = paired(studio)
        let target = try XCTUnwrap(studio.target)
        let link = "https://meet.example.org/#example"
        config.setAway(target, key: key, link)
        config.pinnedHosts[target.pinKey]?.networkNames = [link, "user@example.org", "desk?token=value", key.hex]
        config.pinnedHosts[target.pinKey]?.foundAt = "192.168.1.50%private"
        config.setWakeCards([PowerCard(mac: [], ip: IPv4("192.168.1.51")!)], for: target)
        config.pin(ViewerTarget(host: link, port: 7420), key: key, name: "Studio", at: date)
        let addresses = try XCTUnwrap(details(config, studio))
        XCTAssertTrue(addresses.alternatives.isEmpty)
        XCTAssertTrue(addresses.localOnly)
    }
}
