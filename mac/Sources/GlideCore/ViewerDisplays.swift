import Foundation

/// The other computer's displays during a session (PROTOCOL.md §3.5), viewer side: its list, what to
/// remember for the next connection, and what the menu, toasts and connection bar say. The same
/// rules as the Windows viewer's `displays.rs`. Pure state; `ViewerSession` sends the messages.
public struct ViewerDisplays: Equatable, Sendable {
    /// The display being streamed.
    public private(set) var streamed: UInt32
    /// The session's choice; 0 = whatever is the main display.
    public private(set) var selected: UInt32
    /// Left to right.
    public private(set) var list: [DisplayDescriptor]
    /// Every name seen in this connection, for a display that just went away.
    private var names: [UInt32: String] = [:]
    /// The remembered display was asked for, and its answer isn't here yet.
    private var restoring: UInt32?

    private static let maxNames = 512

    public init(streamed: UInt32, selected: UInt32, list: [DisplayDescriptor]) {
        self.streamed = streamed; self.selected = selected; self.list = Self.clean(list)
        remember(self.list)
    }

    public mutating func update(streamed: UInt32, selected: UInt32, list: [DisplayDescriptor]) {
        self.streamed = streamed; self.selected = selected; self.list = Self.clean(list)
        remember(self.list)
    }

    /// The names are the other computer's: they go into the menu, the title bar and viewer.json.
    private static func clean(_ list: [DisplayDescriptor]) -> [DisplayDescriptor] {
        list.map {
            var d = $0
            d.name = CloudText.deviceName(d.name)
            return d
        }
    }

    private mutating func remember(_ list: [DisplayDescriptor]) {
        // The list comes from the other computer: keep this bounded.
        if names.count + list.count > Self.maxNames { names.removeAll() }
        for d in list { names[d.id] = d.name }
    }

    /// There is something to choose from.
    public var offersChoice: Bool { list.count > 1 }

    /// The display remembered for this computer, if it should be asked for now. Call it after a
    /// connection's first list only.
    public mutating func restore(_ remembered: DisplayIdentity?) -> UInt32? {
        guard let id = remembered?.match(in: list), id != selected else { return nil }
        restoring = id
        return id
    }

    public enum Memory: Equatable, Sendable {
        case keep
        case forget
        case remember(DisplayIdentity)
    }

    /// DisplayChanged: what to say, and what to remember for the next connection (only what was
    /// chosen here counts).
    public mutating func changed(to id: UInt32, reason: DisplayChangeReason?, requested: UInt32) -> (toast: String, memory: Memory) {
        streamed = id
        let restored = restoring != nil && restoring == requested
        restoring = nil
        let now = name(id)
        var memory = Memory.keep
        if reason == .selected {
            if requested == 0 { memory = .forget } else if let d = list.first(where: { $0.id == id }) { memory = .remember(d.identity) }
        }
        let place = offersChoice ? position(id).map { " (\($0)/\(list.count))" } ?? "" : ""
        switch reason {
        case .selected? where restored: return ("Showing “\(now)”, as last time", memory)
        case .selected? where requested == 0: return ("Showing the main display, “\(now)”", memory)
        case .unavailable?: return ("That display isn't available. Still showing “\(now)”", memory)
        case .fallback?: return ("“\(name(requested))” went away. Showing “\(now)”", memory)
        case .restored?: return ("“\(now)” is back", memory)
        default: return ("Showing “\(now)”\(place)", memory)
        }
    }

    /// The display to the right (`step` 1) or left (-1) of `from`, or of the streamed one, going round.
    public func next(_ step: Int, from: UInt32? = nil) -> UInt32? {
        guard offersChoice else { return nil }
        guard let i = list.firstIndex(where: { $0.id == from ?? streamed }) else { return step > 0 ? list.first?.id : list.last?.id }
        return list[(i + step + list.count) % list.count].id
    }

    /// 1-based place in the list.
    private func position(_ id: UInt32) -> Int? { list.firstIndex { $0.id == id }.map { $0 + 1 } }

    /// Never empty: a display without a name is "Display 2".
    public func name(_ id: UInt32) -> String {
        let n = (names[id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if !n.isEmpty { return n }
        return position(id).map { "Display \($0)" } ?? "Unnamed display"
    }

    /// "DELL U2723QE — 3840×2160 @ 60 Hz · main".
    public func label(_ d: DisplayDescriptor) -> String {
        var named = d
        named.name = name(d.id)
        return named.summary + (d.isMain ? " · main" : d.isBuiltIn ? " · built-in" : "")
    }

    /// The name with a number where several displays have the same one: "DELL U2723QE (2)", from the left.
    public func distinctName(_ id: UInt32) -> String {
        let n = name(id), same = list.filter { name($0.id) == n }
        guard same.count > 1, let i = same.firstIndex(where: { $0.id == id }) else { return n }
        return "\(n) (\(i + 1))"
    }

    /// `label` with that name, for the menu.
    public func distinctLabel(_ d: DisplayDescriptor) -> String {
        let n = name(d.id), l = label(d)
        return l.hasPrefix(n) ? distinctName(d.id) + l.dropFirst(n.count) : l
    }

    /// "DELL U2723QE (2/3)" for the connection bar, or nil with nothing to choose from. 0 = the streamed
    /// display.
    public var barLabel: String? { barLabel(of: 0) }
    public func barLabel(of display: UInt32) -> String? {
        let id = display != 0 ? display : streamed
        guard offersChoice, let i = position(id) else { return nil }
        let n = name(id)
        return "\(n.count > 28 ? n.prefix(27).trimmingCharacters(in: .whitespaces) + "…" : n) (\(i)/\(list.count))"
    }
}
