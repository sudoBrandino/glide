import GlideCore

/// Only a choice from the current host's list can become a key on the row.
public struct ShortcutFavorites {
    public static let limit = 3
    public static func storageKey(_ host: HostType) -> String { "shortcutFavorites.\(host.rawValue)" }

    public let choices: [NamedKeys]
    public private(set) var pinned: [NamedKeys] = []
    private let host: HostType

    public init(_ host: HostType, saved: String) {
        self.host = host
        choices = KeyNames.shortcuts(host)
        for id in saved.split(separator: ",") {
            guard let key = choices.first(where: { $0.favoriteID == id }), !pinned.contains(key) else { continue }
            pinned.append(key)
            if pinned.count == Self.limit { break }
        }
    }

    public var saved: String { pinned.map(\.favoriteID).joined(separator: ",") }

    /// Show the row in send order, then the remaining choices in catalog order.
    public var editingChoices: [NamedKeys] { pinned + choices.filter { !pinned.contains($0) } }

    public mutating func toggle(_ key: NamedKeys) {
        if let i = pinned.firstIndex(of: key) { pinned.remove(at: i) }
        else if pinned.count < Self.limit, choices.contains(key) { pinned.append(key) }
    }

    public enum Move { case earlier, later }

    /// Resolve the pin again in case the list changed since its move action appeared.
    public mutating func move(_ key: NamedKeys, _ direction: Move) {
        guard let index = pinned.firstIndex(of: key) else { return }
        let neighbor = direction == .earlier ? index - 1 : index + 1
        guard pinned.indices.contains(neighbor) else { return }
        pinned.swapAt(index, neighbor)
    }

    /// Check again at the tap. Input or the host can change while the keyboard stays up.
    public func strokes(for key: NamedKeys, state: LinkState, latch: ModifierLatch) -> [KeyStroke]? {
        guard state.phase == .streaming, state.inputReaches, state.host == host, pinned.contains(key) else { return nil }
        return key.remaining(with: latch)
    }
}

private extension NamedKeys {
    /// Independent of wording and list order. Used for lookup only, never decoded into input.
    var favoriteID: String { strokes.filter(\.down).map { String($0.usage) }.joined(separator: "-") }
}
