import Foundation
import GlideCore

/// Per-window filters. The caller supplies the current list, already in display order.
public struct ComputerSearch: Hashable, Sendable {
    public var query = ""
    public var favoritesOnly = false

    public init() {}

    public func results(in computers: [SavedConnection]) -> (matches: [SavedConnection], submission: SavedConnection?) {
        let words = query.components(separatedBy: .whitespacesAndNewlines).filter { !$0.isEmpty }
        let matches = computers.filter { c in
            (!favoritesOnly || c.favorite) && words.allSatisfy { word in
                c.name.localizedStandardContains(word) || c.address.localizedStandardContains(word)
            }
        }
        // Return must never guess between computers, even if one is an exact name match.
        return (matches, !words.isEmpty && matches.count == 1 ? matches.first : nil)
    }
}

extension SavedConnection {
    /// VoiceOver can skip the colon. Only announce a port that was explicitly saved.
    public var spokenAddress: String {
        guard let target, target.portGiven else { return address }
        return "\(target.host), port \(target.port)"
    }
}
