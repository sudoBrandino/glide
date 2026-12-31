import Foundation
@testable import GlideKit
import XCTest

final class ReceivedListingTests: XCTestCase {
    func testOrderAndNameTiebreaks() {
        let two = ReceivedFiles.Item(url: URL(fileURLWithPath: "/Received/Map 2"), isFolder: true, bytes: 50, date: .distantPast)
        let ten = ReceivedFiles.Item(url: URL(fileURLWithPath: "/Received/Map 10"), isFolder: false, bytes: 80, date: .distantPast)
        let note = ReceivedFiles.Item(url: URL(fileURLWithPath: "/Received/Note"), isFolder: false, bytes: 50, date: .distantFuture)
        var listing = ReceivedListing()
        XCTAssertNil(listing.items)
        listing.update(newestFirst: [note, two, ten])
        XCTAssertEqual(listing.order, .newest)
        XCTAssertEqual(listing.items, [note, two, ten])
        listing.order = .reverseName
        XCTAssertEqual(listing.items, [note, ten, two])
        listing.order = .name
        XCTAssertEqual(listing.items, [two, ten, note])
        listing.order = .largest
        XCTAssertEqual(listing.items, [ten, two, note])
        listing.order = .smallest
        XCTAssertEqual(listing.items, [two, note, ten])
        listing.order = .oldest
        XCTAssertEqual(listing.items, [two, ten, note])
        listing.order = .newest
        XCTAssertEqual(listing.items, [note, two, ten])
    }

    func testDeleteVisibleMatchAndReloadInChosenOrder() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let received = ReceivedFiles(directory: root)
        try FileManager.default.createDirectory(at: received.folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        for (size, name) in ["map-red", "map-blue", "map-sky", "note"].enumerated() {
            try Data(repeating: 0, count: size + 1).write(to: received.folder.appendingPathComponent(name))
        }
        var listing = ReceivedListing()
        listing.update(newestFirst: received.all())
        listing.order = .largest
        let matches = FileSearch.matching(try XCTUnwrap(listing.items), by: \.name, query: " MAP ")
        XCTAssertEqual(matches.map(\.name), ["map-sky", "map-blue", "map-red"])
        try received.delete(XCTUnwrap(matches.first))
        listing.update(newestFirst: received.all())
        XCTAssertEqual(listing.items?.map(\.name), ["note", "map-blue", "map-red"])
    }
}
