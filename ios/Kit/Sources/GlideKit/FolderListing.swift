import Foundation
import GlideCore

/// Search only the names already on screen, in their current order.
public enum FileSearch {
    public static func matching<Item>(_ items: [Item], by name: KeyPath<Item, String>, query: String) -> [Item] {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return term.isEmpty ? items : items.filter { $0[keyPath: name].localizedStandardContains(term) }
    }
}

/// The part of the remote listing shown on iPhone and iPad, and the downloads picked from it.
public struct FolderListing {
    private var path: [FileBrowser.Step] = []
    private var entries: [FolderEntry] = []
    private var ready = false
    private var eligible: Set<UInt32> = []
    public private(set) var omittedDuplicates = false
    public private(set) var matches: [FolderEntry] = []
    public private(set) var selected: Set<UInt32> = []
    public var query = "" {
        didSet {
            guard query != oldValue else { return }
            selected = []
            filter()
        }
    }

    public init() {}

    /// Called on every browser change. A reload keeps the old rows on screen at first.
    /// Forget their numbers immediately, even if the new answer arrives before the next frame.
    public mutating func update(_ browser: FileBrowser) {
        // FileBrowser.get resolves each number against the entire folder, including filtered-out rows.
        // Drop both rows of an ambiguous pair before search, even if just one name would match.
        var seen: Set<UInt32> = [], repeated: Set<UInt32> = []
        for entry in browser.entries where !seen.insert(entry.id).inserted { repeated.insert(entry.id) }
        omittedDuplicates = !repeated.isEmpty
        entries = omittedDuplicates ? browser.entries.filter { !repeated.contains($0.id) } : browser.entries
        ready = !browser.loading && browser.problem == nil
        if path != browser.path || browser.problem != nil {
            path = browser.path
            selected = []
            if !query.isEmpty { query = ""; return }
        }
        filter()
    }

    private mutating func filter() {
        matches = FileSearch.matching(entries, by: \.name, query: query)
        eligible = ready ? Set(matches.lazy.filter(FileBrowser.canGet).map(\.id)) : []
        selected.formIntersection(eligible)
    }

    public var canSelect: Bool { !eligible.isEmpty }
    public var allSelected: Bool { canSelect && selected.count == eligible.count }
    public static let downloadLimit = Int(UInt16.max)
    public var tooMany: Bool { selected.count > Self.downloadLimit }

    public mutating func toggle(_ id: UInt32) {
        guard eligible.contains(id) else { return }
        if selected.remove(id) == nil { selected.insert(id) }
    }

    public mutating func toggleAll() { selected = allSelected ? [] : eligible }
    public mutating func clear() { selected = [] }
}
