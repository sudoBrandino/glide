import Foundation
import GlideCore

/// The Mac Files table, in the browser's order. Row numbers only mean something in this list.
final class FilesListing {
    private var path: [FileBrowser.Step] = []
    private var search: Task<Void, Never>?
    private var restoring: Set<UInt32> = []
    private(set) var query = ""
    private(set) var matches: [FolderEntry] = []
    private(set) var ready = false
    /// A sheet or file promise may outlive a search, reload or even a connection that reused the same IDs.
    private(set) var revision = 0
    var onChange: (IndexSet) -> Void = { _ in }

    var filtering: Bool { search != nil }
    var hasQuery: Bool { !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    func entry(at row: Int) -> FolderEntry? {
        ready && matches.indices.contains(row) ? matches[row] : nil
    }

    func chosen(_ rows: IndexSet) -> [FolderEntry] { rows.compactMap(entry(at:)) }

    /// Only files and file links have a listed size. Never present a subtotal as the download size.
    func selectionText(_ rows: IndexSet) -> String? {
        guard !rows.isEmpty else { return nil }
        var bytes: UInt64? = 0
        var skipped = 0
        for row in rows {
            guard let e = entry(at: row) else { return nil }
            guard FileBrowser.canGet(e) else { skipped += 1; continue }
            guard let total = bytes, e.kind == .file || e.kind == .linkToFile else { bytes = nil; continue }
            let (sum, overflow) = total.addingReportingOverflow(e.size)
            bytes = overflow ? nil : sum
        }
        let selected = "\(rows.count) selected"
        if skipped == rows.count { return selected + " · Can’t download" }
        let size = bytes.map { $0 == 1 ? "1 byte" : FileOffers.byteText($0) } ?? "Size unknown"
        return selected + (skipped == 0 ? "" : " · \(skipped) skipped") + " · " + size
    }

    /// FileBrowser.get uses IDs against the full folder. Reject a stale or ambiguous ID, even if
    /// one of the entries with that number happens to be visible.
    func downloadIDs(_ entries: [FolderEntry], revision: Int, in browser: FileBrowser) -> [UInt32] {
        guard ready, self.revision == revision else { return [] }
        let wanted = entries.filter(FileBrowser.canGet)
        let ids = Set(wanted.map(\.id))
        guard !ids.isEmpty, ids.count == wanted.count,
              matches.lazy.filter({ ids.contains($0.id) }).elementsEqual(wanted),
              browser.entries.lazy.filter({ ids.contains($0.id) }).elementsEqual(wanted) else { return [] }
        return wanted.map(\.id)
    }

    func update(_ browser: FileBrowser, query text: String, selection: IndexSet) {
        let reset = path != browser.path || browser.problem != nil
        let next = reset ? "" : text
        // A reload initially leaves the old entries in place. Only sorting can carry a selection over.
        if reset || next != query || browser.loading {
            revision += 1
            restoring = []
        } else if !filtering {
            restoring = Set(chosen(selection).map(\.id))
        }
        search?.cancel()
        search = nil
        path = browser.path
        query = next
        let term = next.trimmingCharacters(in: .whitespacesAndNewlines)
        let entries = browser.entries, usable = !browser.loading && browser.folder != nil
        if term.isEmpty {
            show(entries, usable)
        } else if entries.count <= 4000 {
            show(entries.filter { $0.name.localizedStandardContains(term) }, usable)
        } else {
            // A host can list 100,000 names. Retire the previous rows immediately while matching off the main thread.
            ready = false
            matches = []
            search = Task { @MainActor [weak self] in
                let rows = await Self.matching(entries, term)
                guard !Task.isCancelled else { return }
                self?.show(rows, usable)
            }
            onChange([])
        }
    }

    private static func matching(_ entries: [FolderEntry], _ term: String) async -> [FolderEntry] {
        var rows: [FolderEntry] = []
        for entry in entries {
            if Task.isCancelled { return [] }
            if entry.name.localizedStandardContains(term) { rows.append(entry) }
        }
        return rows
    }

    private func show(_ rows: [FolderEntry], _ usable: Bool) {
        search = nil
        matches = rows
        ready = usable
        let selected = restoring.isEmpty || !usable ? IndexSet() : IndexSet(rows.indices.filter { restoring.contains(rows[$0].id) })
        restoring = []
        onChange(selected)
    }

    func made(_ id: UInt32) {
        if filtering { restoring = [id] }
        else if ready, let row = matches.firstIndex(where: { $0.id == id }) { onChange([row]) }
    }
}
