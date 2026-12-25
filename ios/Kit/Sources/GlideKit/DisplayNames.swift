import GlideCore

extension ViewerDisplays {
    /// The name in the menu: with a number where several displays have the same one.
    public func shortName(_ id: UInt32) -> String {
        let n = name(id), same = list.filter { name($0.id) == n }
        guard same.count > 1, let i = same.firstIndex(where: { $0.id == id }) else { return n }
        return "\(n) \(i + 1)"
    }
}
