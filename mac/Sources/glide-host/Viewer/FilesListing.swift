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

    /// Quote the entire search to keep the words together, including any spaces between them.
    private struct NameFilter {
        let terms: [String]

        init(_ text: String) {
            let term = text.trimmingCharacters(in: .whitespacesAndNewlines)
            if term.count > 2, (term.first == "\"" && term.last == "\"") || (term.first == "“" && term.last == "”") {
                terms = [String(term.dropFirst().dropLast())]
            } else {
                terms = term.split(whereSeparator: \.isWhitespace).map(String.init)
            }
        }

        func matches(_ entry: FolderEntry) -> Bool {
            terms.allSatisfy { entry.name.localizedStandardContains($0) }
        }
    }

    func entry(at row: Int) -> FolderEntry? {
        ready && matches.indices.contains(row) ? matches[row] : nil
    }

    func chosen(_ rows: IndexSet) -> [FolderEntry] { rows.compactMap(entry(at:)) }

    func countText(_ rows: IndexSet, total: Int, downloads: Bool) -> String {
        let selection = selectionText(rows)
        guard hasQuery else { return selection ?? "" }
        if filtering { return "Searching…" }
        let shown = "\(matches.count) of \(total) shown"
        if let selection { return selection + " · " + shown }
        guard ready, downloads, matches.contains(where: FileBrowser.canGet) else { return shown }
        return shown + " · Select items to download"
    }

    /// Only files and file links have a listed size. Never present a subtotal as the download size.
    func selectionText(_ rows: IndexSet) -> String? {
        guard !rows.isEmpty else { return nil }
        var bytes: UInt64? = 0
        var skipped = 0, includesFolder = false
        for row in rows {
            guard let e = entry(at: row) else { return nil }
            guard FileBrowser.canGet(e) else { skipped += 1; continue }
            if FileBrowser.canOpen(e) { includesFolder = true }
            guard let total = bytes, e.kind == .file || e.kind == .linkToFile else { bytes = nil; continue }
            let (sum, overflow) = total.addingReportingOverflow(e.size)
            bytes = overflow ? nil : sum
        }
        let selected = "\(rows.count) selected"
        if skipped == rows.count { return selected + " · Can’t download" }
        let size = bytes.map { $0 == 1 ? "1 byte" : FileOffers.byteText($0) } ?? "Size unknown"
        let scope = includesFolder && hasQuery ? " · Includes folder contents" : ""
        return selected + (skipped == 0 ? "" : " · \(skipped) skipped") + scope + " · " + size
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
            restoring = unambiguous(Set(chosen(selection).map(\.id)), in: browser)
        }
        search?.cancel()
        search = nil
        path = browser.path
        query = next
        let filter = NameFilter(next)
        let entries = browser.entries, usable = !browser.loading && browser.folder != nil
        if filter.terms.isEmpty {
            show(entries, usable)
        } else if entries.count <= 4000 {
            show(entries.filter(filter.matches), usable)
        } else {
            // A host can list 100,000 names. Retire the previous rows immediately while matching off the main thread.
            ready = false
            matches = []
            search = Task { @MainActor [weak self] in
                let rows = await Self.matching(entries, filter)
                guard !Task.isCancelled else { return }
                self?.show(rows, usable)
            }
            onChange([])
        }
    }

    private static func matching(_ entries: [FolderEntry], _ filter: NameFilter) async -> [FolderEntry] {
        var rows: [FolderEntry] = []
        for entry in entries {
            if Task.isCancelled { return [] }
            if filter.matches(entry) { rows.append(entry) }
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

    /// One selected row must never turn into two on sort. A duplicate can be outside the search results.
    private func unambiguous(_ ids: Set<UInt32>, in browser: FileBrowser) -> Set<UInt32> {
        guard !ids.isEmpty else { return [] }
        var seen = Set<UInt32>(), unique = ids
        for entry in browser.entries where unique.contains(entry.id) {
            if !seen.insert(entry.id).inserted { unique.remove(entry.id) }
        }
        return unique
    }

    func made(_ id: UInt32, in browser: FileBrowser) {
        guard !unambiguous([id], in: browser).isEmpty else { return }
        if filtering { restoring = [id] }
        else if ready, let row = matches.firstIndex(where: { $0.id == id }) { onChange([row]) }
    }
}
