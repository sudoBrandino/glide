import CoreGraphics
import Foundation
import GlideCore

/// The other computer's displays, drawn as they stand on its desk.
public enum DisplayMap {
    /// Smaller than this nobody hits a display with a finger.
    public static let smallest: CGFloat = 44

    /// A place in `size` for every display, in the order of `list`. nil: a map wouldn't help (displays that show the
    /// same, or have no place; too small to touch), so show a list.
    public static func places(_ list: [DisplayDescriptor], in size: CGSize) -> [CGRect]? {
        guard list.count > 1, size.width > 0, size.height > 0 else { return nil }
        let all = list.map { CGRect(x: CGFloat($0.x), y: CGFloat($0.y), width: CGFloat($0.width), height: CGFloat($0.height)) }
        guard all.allSatisfy({ $0.width > 0 && $0.height > 0 }) else { return nil }
        for (i, a) in all.enumerated() {
            for b in all[(i + 1)...] {
                let w = min(a.maxX, b.maxX) - max(a.minX, b.minX), h = min(a.maxY, b.maxY) - max(a.minY, b.minY)
                if w > 0, h > 0, w * h > 0.05 * min(a.width * a.height, b.width * b.height) { return nil }
            }
        }
        let x = all.map(\.minX).min()!, y = all.map(\.minY).min()!
        let w = all.map(\.maxX).max()! - x, h = all.map(\.maxY).max()! - y
        let k = min(size.width / w, size.height / h)
        let left = (size.width - w * k) / 2, top = (size.height - h * k) / 2
        let out = all.map { CGRect(x: left + ($0.minX - x) * k, y: top + ($0.minY - y) * k, width: $0.width * k, height: $0.height * k) }
        return out.allSatisfy { $0.width >= smallest && $0.height >= smallest } ? out : nil
    }
}

extension ViewerDisplays {
    /// The name on the map: with a number where several displays have the same one.
    public func shortName(_ id: UInt32) -> String {
        let n = name(id), same = list.filter { name($0.id) == n }
        guard same.count > 1, let i = same.firstIndex(where: { $0.id == id }) else { return n }
        return "\(n) \(i + 1)"
    }

    /// "DELL U2723QE 2 — 3840×2160 @ 60 Hz · main".
    public func fullName(_ d: DisplayDescriptor) -> String {
        let n = name(d.id), l = label(d)
        return l.hasPrefix(n) ? shortName(d.id) + l.dropFirst(n.count) : l
    }
}
