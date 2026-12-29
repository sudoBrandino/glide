import Foundation
import GlideCore

/// Per-window filters. The caller supplies the current list, already in display order.
public struct ComputerSearch: Hashable, Sendable {
    public var query = ""
    public var favoritesOnly = false

    public init() {}

    public func results(in computers: [SavedConnection]) -> (matches: [SavedConnection], submission: SavedConnection?) {
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let matches = computers.filter { c in
            (!favoritesOnly || c.favorite) && (text.isEmpty || c.name.localizedStandardContains(text) || c.address.localizedStandardContains(text))
        }
        // Return must never guess between computers, even if one is an exact name match.
        return (matches, !text.isEmpty && matches.count == 1 ? matches.first : nil)
    }
}
