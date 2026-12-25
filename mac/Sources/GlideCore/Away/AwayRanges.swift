import Foundation

/// A set of numbers, kept as ranges that neither overlap nor touch.
public struct AwayRanges {
    public private(set) var ranges: [Range<UInt64>] = []

    /// The first range for which `after` is false. `after` is true for the first ones only.
    public init() {}

    private func first(_ after: (Range<UInt64>) -> Bool) -> Int {
        var lo = 0, hi = ranges.count
        while lo < hi {
            let mid = (lo + hi) / 2
            if after(ranges[mid]) { lo = mid + 1 } else { hi = mid }
        }
        return lo
    }

    public mutating func add(_ from: UInt64, _ to: UInt64) {
        guard from < to else { return }
        // Nearly always at the end.
        if let last = ranges.last, last.upperBound == from { ranges[ranges.count - 1] = last.lowerBound ..< to; return }
        let a = first { $0.upperBound < from }, b = first { $0.lowerBound <= to }
        var new = from ..< to
        if a < b { new = min(from, ranges[a].lowerBound) ..< max(to, ranges[b - 1].upperBound) }
        ranges.replaceSubrange(a ..< max(a, b), with: CollectionOfOne(new))
    }

    public mutating func remove(_ from: UInt64, _ to: UInt64) {
        guard from < to else { return }
        let a = first { $0.upperBound <= from }, b = first { $0.lowerBound < to }
        guard a < b else { return }
        var left: [Range<UInt64>] = []
        if ranges[a].lowerBound < from { left.append(ranges[a].lowerBound ..< from) }
        if to < ranges[b - 1].upperBound { left.append(to ..< ranges[b - 1].upperBound) }
        ranges.replaceSubrange(a ..< b, with: left)
    }

    /// The parts of `from ..< to` that aren't in the set.
    public func missing(_ from: UInt64, _ to: UInt64) -> [Range<UInt64>] {
        var at = from, out: [Range<UInt64>] = []
        for r in ranges[first { $0.upperBound <= from }...] {
            if r.lowerBound >= to { break }
            if at < r.lowerBound { out.append(at ..< r.lowerBound) }
            at = max(at, r.upperBound)
        }
        if at < to { out.append(at ..< to) }
        return out
    }

    public mutating func dropFirst() { ranges.removeFirst() }
    public var sum: UInt64 { ranges.reduce(0) { $0 + UInt64($1.count) } }
}

/// Bytes in a ring, taken from the front and written anywhere behind it.
struct AwayBytes {
    private var store = [UInt8](repeating: 0, count: 64 * 1024)
    private var start = 0
    private(set) var count = 0

    private mutating func grow(to n: Int) {
        guard n > store.count else { return }
        var size = store.count
        while size < n { size *= 2 }
        var new = [UInt8](repeating: 0, count: size)
        let old = copy(0, count)
        new.replaceSubrange(0 ..< old.count, with: old)
        (store, start) = (new, 0)
    }

    /// Writes `d` with its first byte at `offset`; what is missing before it reads as anything.
    mutating func write(_ d: Data, at offset: Int) {
        guard !d.isEmpty else { return }
        grow(to: offset + d.count)
        let at = (start + offset) & (store.count - 1), n = min(d.count, store.count - at)
        store.withUnsafeMutableBytes { to in
            d.withUnsafeBytes { from in
                to.baseAddress!.advanced(by: at).copyMemory(from: from.baseAddress!, byteCount: n)
                if n < d.count { to.baseAddress!.copyMemory(from: from.baseAddress!.advanced(by: n), byteCount: d.count - n) }
            }
        }
        count = max(count, offset + d.count)
    }
    mutating func append(_ d: Data) { write(d, at: count) }

    func copy(_ offset: Int, _ n: Int) -> Data {
        precondition(offset + n <= count)
        let at = (start + offset) & (store.count - 1), first = min(n, store.count - at)
        return store.withUnsafeBytes { b in
            var out = Data(b[at ..< at + first])
            if first < n { out.append(contentsOf: b[0 ..< n - first]) }
            return out
        }
    }

    mutating func drop(_ n: Int) {
        precondition(n <= count)
        start = (start + n) & (store.count - 1)
        count -= n
    }
}
