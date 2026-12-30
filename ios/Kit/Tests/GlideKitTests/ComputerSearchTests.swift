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

    func testReturnNeedsUnambiguousText() {
        var search = ComputerSearch()
        search.favoritesOnly = true
        for query in ["", " \n", "unknown"] {
            search.query = query
            XCTAssertNil(search.results(in: [desk, twin]).submission)
        }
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
