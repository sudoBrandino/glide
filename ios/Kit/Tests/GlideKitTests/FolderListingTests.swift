import Foundation
import GlideCore
@testable import GlideKit
import XCTest

final class FolderListingTests: XCTestCase {
    private let browser = FileBrowser(peer: "Test host")
    private var listing = FolderListing()
    private var sent: [FolderMessage] = []

    private func entry(_ id: UInt32, _ name: String, _ kind: FolderEntry.Kind = .file, size: UInt64 = 0) -> FolderEntry {
        FolderEntry(id: id, kind: kind, size: size, mtimeMs: 0, name: name)
    }

    private func reply(_ entries: [FolderEntry], more: Bool = false, status: UInt8 = FileStatus.ok) {
        guard case let .open(request, _, _)? = sent.last else { return XCTFail("Expected a listing request") }
        browser.handle(.listing(request: request, status: status, detail: "", more: more, entries: entries))
    }

    override func setUp() {
        browser.onChange = { [weak self] in
            guard let self else { return }
            self.listing.update(self.browser)
        }
        browser.connected { [weak self] in self?.sent.append($0) }
        reply([entry(1, "Home", .start)])
    }

    func testOnlyDownloadableMatchesAreRequested() {
        reply([entry(2, "Photo", .folder), entry(3, "Photo.jpg"), entry(4, "Notes"),
               entry(5, "Photo socket", .other), entry(6, "My photos", .linkToFolder), entry(7, "Old photo", .linkToFile)])
        listing.query = "  PHOTO "
        XCTAssertEqual(listing.matches, browser.entries.filter { $0.id != 4 })
        listing.toggle(4)
        listing.toggle(5)
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggleAll()
        XCTAssertEqual(listing.selected, [2, 3, 6, 7])
        XCTAssertTrue(listing.allSelected)
        listing.toggleAll()
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggleAll()
        listing.toggle(6)
        XCTAssertFalse(listing.allSelected)
        XCTAssertEqual(sent.count, 2, "Search and selection must not send anything")

        browser.get(Array(listing.selected), into: FileManager.default.temporaryDirectory)
        guard case let .get(_, ids)? = sent.last else { return XCTFail("Expected a download") }
        XCTAssertEqual(Set(ids), [2, 3, 7])
        XCTAssertEqual(ids.count, listing.selected.count)
    }

    func testHiddenDuplicateIDCannotExpandADownload() {
        reply([entry(2, "map.jpg"), entry(2, "other", .folder), entry(3, "map.txt")])
        XCTAssertTrue(listing.omittedDuplicates)
        listing.query = "map"
        listing.toggleAll()
        XCTAssertEqual(listing.matches.map(\.name), ["map.txt"])
        XCTAssertEqual(listing.selected, [3])
        browser.get(Array(listing.selected), into: FileManager.default.temporaryDirectory)
        guard case let .get(_, ids)? = sent.last else { return XCTFail("Expected a download") }
        XCTAssertEqual(ids, [3])

        browser.reload()
        reply([entry(2, "map.jpg")])
        XCTAssertFalse(listing.omittedDuplicates)
        listing.toggleAll()
        XCTAssertEqual(listing.selected, [2])
    }

    func testFilterChangesClearEvenWhenBroadeningAndSortKeepsTheSelection() {
        reply([entry(2, "one.txt"), entry(3, "two.txt"), entry(4, "other", .other)])
        listing.toggleAll()
        listing.query = "one"
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggle(2)
        listing.query = ""
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggle(2)
        browser.sort(by: .name, ascending: false)
        XCTAssertEqual(listing.matches, browser.entries)
        XCTAssertEqual(listing.selected, [2])
        listing.query = "other"
        XCTAssertFalse(listing.canSelect)
        listing.query = "missing"
        listing.toggleAll()
        XCTAssertTrue(listing.matches.isEmpty)
        XCTAssertFalse(listing.allSelected)
        XCTAssertTrue(listing.selected.isEmpty)
    }

    func testSortingSearchResultsKeepsFoldersFirstAndSelectionByID() throws {
        reply([entry(2, "Trip 10", .folder), entry(3, "Trip 2", .linkToFolder),
               entry(4, "Trip.jpg", size: 10), entry(5, "Trip.jpg", size: 30),
               entry(6, "Trip.png", size: 20), entry(7, "Other", size: 100)])
        listing.query = "trip"
        listing.toggle(5)
        XCTAssertEqual(listing.matches.map(\.id), [3, 2, 4, 5, 6])
        browser.sort(by: .name, ascending: false)
        XCTAssertEqual(listing.matches.map(\.id), [2, 3, 6, 5, 4])
        browser.sort(by: .size, ascending: false)
        XCTAssertEqual(listing.matches.map(\.id), [3, 2, 5, 6, 4])
        browser.sort(by: .size, ascending: true)
        XCTAssertEqual(listing.matches.map(\.id), [3, 2, 4, 6, 5])
        XCTAssertEqual(listing.selected, [5])
        XCTAssertEqual(sent.count, 2)

        browser.get(Array(listing.selected), into: FileManager.default.temporaryDirectory)
        guard case let .get(_, ids)? = sent.last else { return XCTFail("Expected a download") }
        XCTAssertEqual(ids, [5])
        browser.open(try XCTUnwrap(listing.matches.first))
        guard case let .open(_, folder, _)? = sent.last else { return XCTFail("Expected a folder request") }
        XCTAssertEqual(folder, 3)
        XCTAssertTrue(listing.selected.isEmpty)
        XCTAssertEqual(listing.query, "")
    }

    func testSortingDuringRefreshCannotReselectOldOrAmbiguousIDs() {
        reply([entry(2, "Old.txt")])
        listing.query = ".txt"
        listing.toggleAll()
        browser.reload()
        browser.sort(by: .size, ascending: false)
        listing.toggleAll()
        XCTAssertTrue(listing.selected.isEmpty)
        reply([entry(2, "New.txt"), entry(3, "Small.txt", size: 1)], more: true)
        browser.sort(by: .size, ascending: true)
        listing.toggle(2)
        XCTAssertTrue(listing.selected.isEmpty)
        reply([entry(3, "Hidden.jpg"), entry(4, "Large.txt", size: 20)])
        XCTAssertEqual(listing.matches.map(\.id), [2, 4])
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggleAll()
        XCTAssertEqual(listing.selected, [2, 4])
    }

    func testRefreshClearsBeforeReplacementAndPartialListsCannotSelectAll() {
        reply([entry(2, "one.txt")])
        listing.query = ".txt"
        listing.toggleAll()
        browser.reload()
        XCTAssertTrue(listing.selected.isEmpty)
        XCTAssertFalse(listing.canSelect)
        reply([entry(2, "new.txt")], more: true)
        listing.toggleAll()
        XCTAssertTrue(listing.selected.isEmpty)
        reply([entry(3, "more.txt"), entry(4, "note.md")], status: FileStatus.tooLarge)
        XCTAssertTrue(browser.cutShort)
        XCTAssertEqual(listing.query, ".txt")
        XCTAssertTrue(listing.selected.isEmpty)
        listing.toggleAll()
        XCTAssertEqual(listing.selected, [2, 3])
        browser.showsHidden = true
        XCTAssertTrue(listing.selected.isEmpty)
        reply([], status: FileStatus.noAccess)
        XCTAssertTrue(listing.matches.isEmpty)
        XCTAssertFalse(listing.canSelect)
    }

    func testFolderAndConnectionChangesForgetQueryAndNumbers() {
        let folder = entry(2, "Pictures", .folder)
        reply([folder])
        listing.query = "pic"
        listing.toggleAll()
        browser.open(folder)
        XCTAssertEqual(listing.query, "")
        XCTAssertTrue(listing.selected.isEmpty)
        reply([entry(3, "one.png")])
        listing.query = "png"
        listing.toggleAll()
        browser.disconnected("Offline")
        XCTAssertEqual(listing.query, "")
        XCTAssertTrue(listing.selected.isEmpty)
        XCTAssertFalse(listing.canSelect)
    }

    func testReceivedSearchKeepsRowIdentityAndIgnoresParentDirectories() {
        let items = ["Notes.txt", "Café.jpg", "Cafe plans"].map {
            ReceivedFiles.Item(url: URL(fileURLWithPath: "/Received/\($0)"), isFolder: $0 == "Cafe plans", bytes: 0, date: .distantPast)
        }
        let matches = FileSearch.matching(items, by: \.name, query: "cafe")
        XCTAssertEqual(matches, [items[1], items[2]])
        XCTAssertTrue(FileSearch.matching(items, by: \.name, query: "Received").isEmpty)
        XCTAssertEqual(FileSearch.matching(items, by: \.name, query: " \n"), items)
    }
}
