import Foundation

/// Annex-B byte-stream helpers (PROTOCOL.md §3: the host sends 4-byte start codes; 3-byte ones are
/// accepted too).
public enum AnnexB {
    /// Calls `body` with the byte range of each NAL unit in `base[0..<count]`, in order, without
    /// copying. Empty NALs (back-to-back start codes) are skipped.
    public static func forEachNAL(in base: UnsafePointer<UInt8>, count: Int, _ body: (Range<Int>) -> Void) {
        var i = 0
        var start = -1
        while i + 3 <= count {
            let b2 = base[i + 2]
            // No start code can begin at i, i+1 or i+2 when base[i+2] > 1.
            if b2 > 1 {
                i += 3
                continue
            }
            if base[i] == 0, base[i + 1] == 0 {
                if b2 == 1 {
                    if start >= 0, start < i { body(start ..< i) }
                    i += 3
                    start = i
                    continue
                } else if i + 3 < count, base[i + 3] == 1 {
                    if start >= 0, start < i { body(start ..< i) }
                    i += 4
                    start = i
                    continue
                }
            }
            i += 1
        }
        if start >= 0, start < count { body(start ..< count) }
    }

    /// The NAL ranges of `d` (indices relative to `d.startIndex`).
    public static func nalRanges(_ d: Data) -> [Range<Int>] {
        d.withUnsafeBytes { raw in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return [] }
            var out: [Range<Int>] = []
            forEachNAL(in: base, count: raw.count) { out.append($0) }
            return out
        }
    }

    /// `general_profile_idc` of an HEVC stream's parameter sets: 1 Main, 4 and up the extensions
    /// with 4:4:4. Nil without one.
    public static func hevcProfile(_ d: Data) -> UInt8? {
        // SPS: two bytes of NAL header, one with its id and layers, then the profile's.
        for r in nalRanges(d) where r.count > 3 {
            let start = d.startIndex + r.lowerBound
            let type: UInt8 = (d[start] >> 1) & 0x3F
            if type == 33 { return d[start + 3] & 0x1F }
        }
        return nil
    }
}
