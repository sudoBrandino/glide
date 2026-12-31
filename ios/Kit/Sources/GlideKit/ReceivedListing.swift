import Foundation

/// Sort once when the order or the files change, then search within that order.
public struct ReceivedListing {
    public enum Order { case newest, oldest, name, reverseName, largest, smallest }

    public private(set) var items: [ReceivedFiles.Item]?
    public var order: Order = .newest {
        didSet { if order != oldValue { sort() } }
    }

    public init() {}

    /// ReceivedFiles.all() already puts the newest first, including after deletion.
    public mutating func update(newestFirst items: [ReceivedFiles.Item]) {
        self.items = items
        if order != .newest { sort() }
    }

    private mutating func sort() {
        let order = order
        items?.sort { a, b in
            switch order {
            case .newest, .oldest:
                if a.date != b.date { return order == .newest ? a.date > b.date : a.date < b.date }
            case .largest, .smallest:
                if a.bytes != b.bytes { return order == .largest ? a.bytes > b.bytes : a.bytes < b.bytes }
            case .name, .reverseName: break
            }
            let comparison = a.name.localizedStandardCompare(b.name)
            return comparison == (order == .reverseName ? .orderedDescending : .orderedAscending)
        }
    }
}
