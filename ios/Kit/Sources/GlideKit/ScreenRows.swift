import Foundation
import GlideCore

/// How the list lays out the computers' screens: rows from edge to edge, each as high as the shapes in it make it.
public enum ScreenRows {
    public struct Row: Equatable, Sendable {
        public var items: Range<Int>
        public var height: CGFloat
    }

    /// Between two screens in a row.
    public static let gap: CGFloat = 2
    /// The shape of a screen that was never seen.
    public static let unseen: CGFloat = 1.6
    /// Has a row of its own on a phone.
    static let wide: CGFloat = 2.2

    /// Width by height, as it is drawn: an upright monitor would fill the list, and a row of them be a line.
    public static func shape(_ size: CGSize) -> CGFloat { size.width > 0 && size.height > 0 ? min(max(size.width / size.height, 1.2), 3.6) : unseen }

    /// `shapes`: in the list's order. `single`: one in each row, for very large text.
    public static func rows(_ shapes: [CGFloat], in size: CGSize, single: Bool = false) -> [Row] {
        guard !shapes.isEmpty, size.width > 0, size.height > 0 else { return [] }
        let parts: [Range<Int>]
        if single { parts = shapes.indices.map { $0..<$0 + 1 } } else { parts = size.width < 600 ? phone(shapes) : even(shapes, in: size) }
        return parts.map { r in
            let h = (size.width - gap * CGFloat(r.count - 1)) / shapes[r].reduce(0, +)
            // Alone in a wide window it would leave no room for its name.
            return Row(items: r, height: min(h, size.width < 600 || r.count > 1 ? .infinity : size.height * 0.62))
        }
    }

    /// The first one is large, the others are in twos.
    private static func phone(_ shapes: [CGFloat]) -> [Range<Int>] {
        var out = [0..<1], i = 1
        while i < shapes.count {
            let two = i + 1 < shapes.count && shapes[i] < wide && shapes[i + 1] < wide
            out.append(i..<i + (two ? 2 : 1))
            i += two ? 2 : 1
        }
        return out
    }

    /// Rows as even in height as the order allows, so that no corner stays empty.
    private static func even(_ shapes: [CGFloat], in size: CGSize) -> [Range<Int>] {
        let ideal = max(min(size.height * 0.36, size.width * 0.42), 150)
        var best = [(cost: 0.0, from: 0)]
        for end in 1...shapes.count {
            var pick = (cost: Double.infinity, from: 0)
            for from in max(0, end - 8)..<end {
                let h = (size.width - gap * CGFloat(end - from - 1)) / shapes[from..<end].reduce(0, +)
                let off = log(Double(h / ideal)), cost = best[from].cost + off * off
                if cost < pick.cost { pick = (cost, from) }
            }
            best.append(pick)
        }
        var out: [Range<Int>] = [], end = shapes.count
        while end > 0 { out.append(best[end].from..<end); end = best[end].from }
        return out.reversed()
    }
}

extension ViewerConfig {
    /// The list's order: the one used last, then favorites, then the others, as they were added.
    public var listed: [SavedConnection] {
        let last = connections.filter { $0.lastConnected != nil }.max { $0.lastConnected! < $1.lastConnected! }?.id
        return connections.filter { $0.id == last } + connections.filter { $0.id != last && $0.favorite } + connections.filter { $0.id != last && !$0.favorite }
    }
}
