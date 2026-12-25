// What a host says about updates of its Glide (PROTOCOL.md §3.11).

/// Who updates a computer's Glide (§3.11).
public enum UpdatedBy: UInt8, CaseIterable, Sendable {
    /// Glide, also when a viewer asks.
    case itself = 1
    case homebrew = 2
    case store = 3
    case organization = 4
    case packages = 5
    case byHand = 6
    /// Glide, but not when a viewer asks.
    case notFromViewers = 7

    public init(wire: UInt8) { self = UpdatedBy(rawValue: wire) ?? .byHand }

    /// Glide replaces its own files here.
    public var isGlide: Bool { self == .itself || self == .notFromViewers }
}

/// How an update goes (§3.11).
public enum UpdateStep: Equatable, Sendable {
    case looking, downloading, restarting
    /// Nothing newer exists.
    case current
    /// Couldn't find out.
    case unchecked
    case badDownload, inUse, refused, noRoom
    /// The last update went back to the old version.
    case wentBack
    /// A step, or an end without an update, that this version doesn't know.
    case other(UInt8)

    private static let known: [(UInt8, UpdateStep)] = [
        (1, .looking), (2, .downloading), (3, .restarting), (4, .current), (16, .unchecked), (17, .badDownload),
        (18, .inUse), (19, .refused), (20, .noRoom), (21, .wentBack),
    ]

    public init(wire: UInt8) { self = Self.known.first { $0.0 == wire }?.1 ?? .other(wire) }

    public var wire: UInt8 {
        if case let .other(v) = self { return v }
        return Self.known.first { $0.1 == self }?.0 ?? 255
    }

    /// Over, without an update.
    public var failed: Bool { wire >= 16 }
    /// Under way.
    public var isBusy: Bool { !failed && self != .current }
}
