import GlideCore
import XCTest
@testable import GlideKit

final class ComputerSearchTests: XCTestCase {
    private let desk = SavedConnection(name: "Café", address: "desk.example:7420", favorite: true)
    private let twin = SavedConnection(name: "Café", address: "[2001:db8::1]:7421", lastConnected: "2026-01-01T10:00:00Z")
    private let laptop = SavedConnection(name: "Laptop", address: "192.0.2.10", favorite: true)

    func testFiltersKeepListOrder() {
        let list = ViewerConfig(connections: [laptop, desk, twin]).listed
        var search = ComputerSearch()
        XCTAssertEqual(search.results(in: list).matches, [twin, laptop, desk])
        search.query = "  CAFE\n"
        XCTAssertEqual(search.results(in: list).matches, [twin, desk])
        XCTAssertNil(search.results(in: list).submission)
        search.favoritesOnly = true
        XCTAssertEqual(search.results(in: list).matches, [desk])
        XCTAssertEqual(search.results(in: list).submission, desk)
        search.query = ""
        XCTAssertEqual(search.results(in: list).matches, [laptop, desk])
    }

    func testPartialAddressesAndPorts() {
        var search = ComputerSearch()
        let list = [desk, twin, laptop]
        for (query, match) in [("SK.EXA", desk), ("db8::1", twin), (":7421", twin), ("192.0.2", laptop)] {
            search.query = query
            XCTAssertEqual(search.results(in: list).submission, match)
        }
    }

    func testAllWordsMustMatchTheSameComputerInAnyOrder() {
        var search = ComputerSearch()
        let studio = SavedConnection(name: "Café Studio", address: "münchen.local:7420")
        let list = [desk, studio, twin, laptop]
        for query in ["  MUNCHEN\t cafe  ", "studio\nCAFÉ", ":7420 stu", "local mun"] {
            search.query = query
            XCTAssertEqual(search.results(in: list).submission, studio, query)
        }
        search.query = "cafe 192.0.2"
        XCTAssertTrue(search.results(in: list).matches.isEmpty)
    }

    func testMultipleWordsStillNeedOneVisibleMatchForReturn() {
        var search = ComputerSearch()
        search.query = "CAFE :742"
        let list = [twin, laptop, desk]
        XCTAssertEqual(search.results(in: list).matches, [twin, desk])
        XCTAssertNil(search.results(in: list).submission)
        search.favoritesOnly = true
        XCTAssertEqual(search.results(in: list).submission, desk)
    }

    func testSpokenAddressOnlyAnnouncesExplicitPorts() {
        XCTAssertEqual(desk.spokenAddress, "desk.example, port 7420")
        XCTAssertEqual(twin.spokenAddress, "2001:db8::1, port 7421")
        XCTAssertEqual(laptop.spokenAddress, laptop.address)
        let ipv6 = SavedConnection(name: "Café", address: "2001:db8::7421")
        XCTAssertEqual(ipv6.spokenAddress, ipv6.address)
    }

    func testReturnNeedsUnambiguousText() {
        var search = ComputerSearch()
        search.favoritesOnly = true
        for query in ["", " \n", "\t\u{00a0} "] {
            search.query = query
            XCTAssertEqual(search.results(in: [desk, twin]).matches, [desk])
            XCTAssertNil(search.results(in: [desk, twin]).submission)
        }
        search.query = "unknown"
        XCTAssertNil(search.results(in: [desk, twin]).submission)
        search.query = "Café"
        XCTAssertNil(search.results(in: [desk, SavedConnection(name: "Café upstairs", address: "192.0.2.11", favorite: true)]).submission)
    }

    func testChangesWhileSearching() {
        var search = ComputerSearch()
        search.query = "desk"
        var edited = desk
        edited.address = "new.example"
        XCTAssertEqual(search.results(in: [desk]).submission, desk)
        XCTAssertNil(search.results(in: [edited]).submission)
        XCTAssertTrue(search.results(in: []).matches.isEmpty)
        search.favoritesOnly = true
        edited = desk
        edited.favorite = false
        XCTAssertTrue(search.results(in: [edited]).matches.isEmpty)
    }
}
