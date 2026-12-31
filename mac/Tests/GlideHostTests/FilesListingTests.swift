import Foundation
import GlideCore
import Testing
@testable import glide_host

@MainActor
@Suite struct FilesListingTests {
    private func entry(_ id: UInt32, _ name: String, _ kind: FolderEntry.Kind = .file) -> FolderEntry {
        FolderEntry(id: id, kind: kind, size: UInt64(id), mtimeMs: 0, name: name)
    }

    /// A table and a host that can reuse the same numbers after a reload or reconnect.
    private final class Folder {
        let browser = FileBrowser(peer: "Test")
        let list = FilesListing()
        var selected = IndexSet()
        var requests: [FolderMessage] = []

        init() {
            browser.onChange = { [weak self] in
                guard let self else { return }
                self.search(self.list.query)
            }
            list.onChange = { [weak self] in self?.selected = $0 }
            connect()
        }

        func connect() {
            browser.connected { [weak self] in self?.requests.append($0) }
            reply([FolderEntry(id: 1, kind: .start, size: 0, mtimeMs: 0, name: "Home")])
        }

        func reply(_ entries: [FolderEntry], more: Bool = false) {
            guard case let .open(r, _, _)? = requests.last else { Issue.record("Expected a folder request"); return }
            browser.handle(.listing(request: r, status: FileStatus.ok, detail: "", more: more, entries: entries))
        }

        func search(_ text: String) { list.update(browser, query: text, selection: selected) }

        @MainActor func waitUntilReady() async {
            guard !list.ready else { return }
            await withCheckedContinuation { continuation in
                let changed = list.onChange
                list.onChange = { [weak self] rows in
                    changed(rows)
                    guard let self, self.list.ready else { return }
                    self.list.onChange = changed
                    continuation.resume()
                }
            }
        }
    }

    @Test func selectionTotalsUseVisibleDownloadableFilesOnly() {
        let f = Folder()
        f.reply([entry(9, "hidden"), entry(400, "a.txt"), entry(600, "b.txt", .linkToFile), entry(7, "c.txt", .other)])
        f.search(".txt")
        #expect(f.list.selectionText([]) == nil)
        #expect(f.list.selectionText([0, 1]) == "2 selected · 1.0 KB")
        #expect(f.list.selectionText([0, 1, 2]) == "3 selected · 1 skipped · 1.0 KB")
        #expect(f.list.selectionText([2]) == "1 selected · Can’t download")
        #expect(f.list.selectionText([0, 3]) == nil)
        #expect(f.requests.count == 2)
    }

    @Test func foldersNeverGiveAPartialSize() {
        let f = Folder()
        f.reply([entry(2, "a", .folder), entry(3, "b", .linkToFolder), entry(4, "c")])
        #expect(f.list.selectionText([0]) == "1 selected · Size unknown")
        #expect(f.list.selectionText([1, 2]) == "2 selected · Size unknown")
        #expect(f.requests.count == 2)
    }

    @Test func emptyFilesAndOverflowAreDistinct() {
        let f = Folder()
        var empty = entry(2, "a"), huge = entry(3, "b"), one = entry(4, "c")
        empty.size = 0
        huge.size = .max
        one.size = 1
        f.reply([empty, huge, one, entry(5, "d")])
        #expect(f.list.selectionText([0]) == "1 selected · 0 bytes")
        #expect(f.list.selectionText([2]) == "1 selected · 1 byte")
        #expect(f.list.selectionText([1]) == "1 selected · " + FileOffers.byteText(.max))
        #expect(f.list.selectionText([1, 2, 3]) == "3 selected · Size unknown")
    }

    @Test func matchesOnlyNamesAndUsesVisibleRowsForTransfers() throws {
        let f = Folder(), photo = entry(40, "Café", .folder), file = entry(8, "cafe.jpg")
        f.reply([entry(2, "Archive", .folder), entry(3, "a.txt"), photo, file, entry(9, "Cafe socket", .other)])
        f.browser.sort(by: .size, ascending: false)
        f.search("  CAFE\n")
        #expect(f.list.matches.map(\.id) == [40, 9, 8])
        #expect(f.list.entry(at: -1) == nil && f.list.entry(at: 3) == nil)
        #expect(f.requests.count == 2)
        let folder = try #require(f.list.entry(at: 0))
        let put = try #require(f.browser.putting(into: folder))
        put(5)
        guard case let .put(_, id, _)? = f.requests.last else { Issue.record("Missing put"); return }
        #expect(id == photo.id)
        let picked = f.list.chosen([0, 1, 2, 3])
        let ids = f.list.downloadIDs(picked, revision: f.list.revision, in: f.browser)
        f.browser.get(ids, into: FileManager.default.temporaryDirectory)
        guard case let .get(_, sent)? = f.requests.last else { Issue.record("Missing get"); return }
        #expect(sent == [photo.id, file.id])
        f.search("Home")
        #expect(f.list.hasQuery && f.list.matches.isEmpty)
        f.search(" \n")
        #expect(!f.list.hasQuery && f.list.matches == f.browser.entries)
    }

    @Test func allWordsMatchOneNameAndOnlySelectedMatchesDownload() {
        let f = Folder(), picked = entry(5, "Café trip.jpg")
        f.reply([entry(2, "trip.jpg"), entry(3, "cafe.txt"), picked, entry(8, "trip-to-cafe.png")])
        f.browser.sort(by: .size, ascending: false)
        f.selected = [0, 1, 2, 3]
        f.search("  TRIP\t  cafe\n")
        #expect(f.list.matches.map(\.id) == [8, 5])
        #expect(f.selected.isEmpty)
        #expect(f.requests.count == 2)
        let revision = f.list.revision
        f.selected = [1]
        let ids = f.list.downloadIDs(f.list.chosen(f.selected), revision: revision, in: f.browser)
        f.browser.get(ids, into: FileManager.default.temporaryDirectory)
        guard case let .get(_, sent)? = f.requests.last else { Issue.record("Missing get"); return }
        #expect(sent == [picked.id])
        f.search("trip png")
        #expect(f.selected.isEmpty)
        #expect(f.list.downloadIDs([picked], revision: f.list.revision, in: f.browser).isEmpty)
        f.search("cafe trip")
        #expect(f.list.downloadIDs([picked], revision: revision, in: f.browser).isEmpty)
    }

    @Test func quotesKeepSpacesInAPhrase() {
        let f = Folder()
        f.reply([entry(2, "New York.pdf"), entry(3, "New  York.pdf"), entry(4, "York-New.pdf")])
        f.search("  \"new york\"  ")
        #expect(f.list.matches.map(\.id) == [2])
        f.search("“New  York”")
        #expect(f.list.matches.map(\.id) == [3])
    }

    @Test func resultsDistinguishShownItemsFromSelectedDownloads() {
        let f = Folder()
        f.reply([entry(2, "trip photos", .folder), entry(3, "trip notes"), entry(4, "socket", .other)])
        f.search("trip")
        #expect(f.list.countText([], total: 3, downloads: true) == "2 of 3 shown · Select items to download")
        #expect(f.list.countText([], total: 3, downloads: false) == "2 of 3 shown")
        #expect(f.list.countText([0], total: 3, downloads: true) == "1 selected · Includes folder contents · Size unknown · 2 of 3 shown")
        f.search("socket")
        #expect(f.list.countText([], total: 3, downloads: true) == "1 of 3 shown")
    }

    @Test func sortingDoesNotExpandAnAmbiguousSelection() {
        let f = Folder()
        f.reply([entry(2, "a"), entry(2, "b"), entry(3, "c")])
        f.selected = [0, 2]
        f.browser.sort(by: .name, ascending: false)
        #expect(f.list.chosen(f.selected).map(\.id) == [3])
    }

    @Test func editsClearEvenWhenRowsStayTheSameButSortingKeepsIDs() {
        let f = Folder(), first = entry(4, "a.txt")
        f.reply([first, entry(6, "b.txt"), entry(2, "a.jpg")])
        f.selected = [0]
        f.search(".txt")
        #expect(f.selected.isEmpty)
        let revision = f.list.revision
        f.selected = [0]
        f.browser.sort(by: .size, ascending: false)
        #expect(f.list.matches.map(\.id) == [6, 4])
        #expect(f.selected == [1])
        #expect(f.list.selectionText(f.selected) == "1 selected · 4 bytes")
        #expect(f.list.downloadIDs([first], revision: revision, in: f.browser) == [4])
        f.search("txt")
        #expect(f.selected.isEmpty)
        f.selected = [1]
        f.search("")
        #expect(f.selected.isEmpty)
        #expect(f.list.downloadIDs([first], revision: revision, in: f.browser).isEmpty)
    }

    @Test func refreshAndPartialResultsCannotReuseSelectionOrPromises() {
        let f = Folder(), file = entry(7, "notes.txt")
        f.reply([file])
        f.search("notes")
        let revision = f.list.revision
        f.selected = [0]
        f.browser.reload()
        #expect(f.selected.isEmpty && f.list.entry(at: 0) == nil)
        #expect(f.list.selectionText([0]) == nil)
        f.reply([file], more: true)
        #expect(f.list.chosen([0]).isEmpty)
        f.reply([entry(9, "other")])
        #expect(f.list.query == "notes" && f.selected.isEmpty)
        #expect(f.list.downloadIDs([file], revision: revision, in: f.browser).isEmpty)
        f.list.made(9, in: f.browser)
        #expect(f.selected.isEmpty)
    }

    @Test func navigationAndReconnectForgetQueryAndInvalidateOldIDs() {
        let f = Folder(), folder = entry(2, "Music", .folder)
        f.reply([folder])
        f.search("music")
        f.selected = [0]
        f.browser.open(folder)
        #expect(f.list.query.isEmpty && f.selected.isEmpty)
        f.browser.goBack()
        f.reply([folder])
        f.search("music")
        f.selected = [0]
        let revision = f.list.revision
        f.browser.disconnected("Offline")
        #expect(f.list.query.isEmpty && f.selected.isEmpty && !f.list.ready)
        f.connect()
        f.reply([folder])
        #expect(f.list.downloadIDs([folder], revision: revision, in: f.browser).isEmpty)
    }

    @Test func hiddenAndAmbiguousIDsCannotBeDownloaded() {
        let f = Folder(), hidden = entry(5, "other"), visible = entry(7, "show")
        f.reply([hidden, visible, entry(7, "different")])
        f.search("show")
        f.list.made(visible.id, in: f.browser)
        #expect(f.selected.isEmpty)
        #expect(f.list.downloadIDs([hidden], revision: f.list.revision, in: f.browser).isEmpty)
        #expect(f.list.downloadIDs([visible], revision: f.list.revision, in: f.browser).isEmpty)
    }

    @Test func onlyTheLatestLargeSearchCanRestoreRows() async {
        let f = Folder()
        f.reply((2...4002).map { entry(UInt32($0), "item-\($0).txt") })
        await f.waitUntilReady()
        f.selected = [0]
        f.search("item-2")
        #expect(f.list.filtering && f.selected.isEmpty && f.list.entry(at: 0) == nil)
        f.search(".txt item-4002")
        await f.waitUntilReady()
        #expect(f.list.matches.map(\.id) == [4002])
        #expect(f.selected.isEmpty)
        #expect(f.requests.count == 2)
    }
}
