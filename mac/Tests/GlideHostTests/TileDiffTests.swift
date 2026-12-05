import CoreGraphics
import CoreVideo
import Foundation
import Testing
@testable import glide_host

/// The optimized `TileDiff.Differ` must report exactly the tiles the original memcmp/Dictionary
/// implementation did (same rect set; order is not significant).
@Suite struct TileDiffTests {
    static let format = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange

    static func makeNV12(_ w: Int, _ h: Int, seed: UInt64) -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(nil, w, h, format, nil, &pb)
        let b = pb!
        CVPixelBufferLockBaseAddress(b, [])
        var rng = SplitMix(seed)
        for plane in 0..<2 {
            let base = CVPixelBufferGetBaseAddressOfPlane(b, plane)!.assumingMemoryBound(to: UInt8.self)
            let n = CVPixelBufferGetBytesPerRowOfPlane(b, plane) * CVPixelBufferGetHeightOfPlane(b, plane)
            for i in 0..<n { base[i] = UInt8(truncatingIfNeeded: rng.next()) }
        }
        CVPixelBufferUnlockBaseAddress(b, [])
        return b
    }

    static func copy(_ src: CVPixelBuffer) -> CVPixelBuffer {
        let w = CVPixelBufferGetWidth(src), h = CVPixelBufferGetHeight(src)
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(nil, w, h, format, nil, &pb)
        let d = pb!
        CVPixelBufferLockBaseAddress(src, .readOnly); CVPixelBufferLockBaseAddress(d, [])
        for plane in 0..<2 {
            let rows = CVPixelBufferGetHeightOfPlane(src, plane)
            let ss = CVPixelBufferGetBytesPerRowOfPlane(src, plane), ds = CVPixelBufferGetBytesPerRowOfPlane(d, plane)
            let s = CVPixelBufferGetBaseAddressOfPlane(src, plane)!, dd = CVPixelBufferGetBaseAddressOfPlane(d, plane)!
            for r in 0..<rows { memcpy(dd + r * ds, s + r * ss, min(ss, ds)) }
        }
        CVPixelBufferUnlockBaseAddress(d, []); CVPixelBufferUnlockBaseAddress(src, .readOnly)
        return d
    }

    /// Flips one byte at (x, y) in the luma plane, or in the chroma plane at (x, y/2).
    static func poke(_ b: CVPixelBuffer, x: Int, y: Int, chroma: Bool) {
        CVPixelBufferLockBaseAddress(b, [])
        let plane = chroma ? 1 : 0
        let row = chroma ? y / 2 : y
        let p = CVPixelBufferGetBaseAddressOfPlane(b, plane)!.assumingMemoryBound(to: UInt8.self)
        p[row * CVPixelBufferGetBytesPerRowOfPlane(b, plane) + x] ^= 0x5A
        CVPixelBufferUnlockBaseAddress(b, [])
    }

    static func key(_ rects: [CGRect]) -> [String] {
        rects.map { "\(Int($0.minX)),\(Int($0.minY)),\(Int($0.width)),\(Int($0.height))" }.sorted()
    }

    @Test func matchesReferenceOnRandomChanges() {
        let differ = TileDiff.Differ()
        var rng = SplitMix(42)
        // Odd sizes exercise partial right/bottom tiles and the byte-wise tail compare.
        for (w, h) in [(640, 360), (1000, 562), (130, 66), (3840, 64), (64, 32), (72, 34)] {
            let prev = Self.makeNV12(w, h, seed: UInt64(w * h))
            for _ in 0..<12 {
                let cur = Self.copy(prev)
                for _ in 0..<Int(rng.next() % 40) {
                    let x = Int(rng.next() % UInt64(w)), y = Int(rng.next() % UInt64(h))
                    Self.poke(cur, x: rng.next() % 2 == 0 ? x : x & ~1, y: y, chroma: rng.next() % 3 == 0)
                }
                var bounds: [CGRect]? = nil
                if rng.next() % 2 == 0 {
                    bounds = (0..<Int(1 + rng.next() % 4)).map { _ in
                        let x = Double(rng.next() % UInt64(w)), y = Double(rng.next() % UInt64(h))
                        return CGRect(x: x, y: y, width: Double(1 + rng.next() % UInt64(w)), height: Double(1 + rng.next() % UInt64(h)))
                    }
                }
                let got = differ.changedRects(prev: prev, cur: cur, within: bounds)
                let want = ReferenceTileDiff.changedRects(prev: prev, cur: cur, within: bounds)
                #expect(got != nil)
                #expect(Self.key(got ?? []) == Self.key(want ?? []), "size \(w)x\(h) bounds \(String(describing: bounds))")
            }
        }
    }

    @Test func identicalFramesReportNothing() {
        let a = Self.makeNV12(800, 600, seed: 7)
        #expect(TileDiff.Differ().changedRects(prev: a, cur: Self.copy(a), within: nil) == [])
    }

    @Test func mismatchedBuffersAreNotComparable() {
        let a = Self.makeNV12(800, 600, seed: 7), b = Self.makeNV12(640, 600, seed: 7)
        #expect(TileDiff.Differ().changedRects(prev: a, cur: b, within: nil) == nil)
    }

    @Test func verticalRunsMerge() {
        let a = Self.makeNV12(256, 128, seed: 3)
        let b = Self.copy(a)
        for y in [0, 40, 70, 100] { Self.poke(b, x: 70, y: y, chroma: false) }  // tile column 1, rows 0-3
        let r = TileDiff.Differ().changedRects(prev: a, cur: b, within: nil)
        #expect(r == [CGRect(x: 64, y: 0, width: 64, height: 128)])
    }
}

/// The pre-optimization implementation, verbatim apart from the name: the oracle for the tests.
enum ReferenceTileDiff {
    static let tileW = 64, tileH = 32

    static func changedRects(prev: CVPixelBuffer, cur: CVPixelBuffer, within bounds: [CGRect]?) -> [CGRect]? {
        let W = CVPixelBufferGetWidth(cur), H = CVPixelBufferGetHeight(cur)
        guard CVPixelBufferGetWidth(prev) == W, CVPixelBufferGetHeight(prev) == H,
              CVPixelBufferGetPixelFormatType(prev) == CVPixelBufferGetPixelFormatType(cur),
              CVPixelBufferGetPlaneCount(cur) == 2 else { return nil }
        CVPixelBufferLockBaseAddress(prev, .readOnly)
        CVPixelBufferLockBaseAddress(cur, .readOnly)
        defer {
            CVPixelBufferUnlockBaseAddress(cur, .readOnly)
            CVPixelBufferUnlockBaseAddress(prev, .readOnly)
        }
        guard let pY = CVPixelBufferGetBaseAddressOfPlane(prev, 0), let cY = CVPixelBufferGetBaseAddressOfPlane(cur, 0),
              let pC = CVPixelBufferGetBaseAddressOfPlane(prev, 1), let cC = CVPixelBufferGetBaseAddressOfPlane(cur, 1) else { return nil }
        let pYs = CVPixelBufferGetBytesPerRowOfPlane(prev, 0), cYs = CVPixelBufferGetBytesPerRowOfPlane(cur, 0)
        let pCs = CVPixelBufferGetBytesPerRowOfPlane(prev, 1), cCs = CVPixelBufferGetBytesPerRowOfPlane(cur, 1)

        let tx = (W + tileW - 1) / tileW, ty = (H + tileH - 1) / tileH
        var checked = [Bool](repeating: false, count: tx * ty)
        var changed = [Bool](repeating: false, count: tx * ty)
        let regions = bounds ?? [CGRect(x: 0, y: 0, width: W, height: H)]

        for r in regions {
            let x0 = max(0, Int(r.minX) / tileW), x1 = min(tx - 1, (Int(r.maxX.rounded(.up)) - 1) / tileW)
            let y0 = max(0, Int(r.minY) / tileH), y1 = min(ty - 1, (Int(r.maxY.rounded(.up)) - 1) / tileH)
            guard x1 >= x0, y1 >= y0 else { continue }
            for j in y0...y1 {
                for i in x0...x1 {
                    let k = j * tx + i
                    if checked[k] { continue }
                    checked[k] = true
                    let px = i * tileW, pw = min(tileW, W - px)
                    let py = j * tileH, ph = min(tileH, H - py)
                    var diff = false
                    var row = py
                    while row < py + ph {
                        if memcmp(pY + row * pYs + px, cY + row * cYs + px, pw) != 0 { diff = true; break }
                        row += 1
                    }
                    if !diff {
                        var crow = py / 2
                        while crow < (py + ph + 1) / 2 {
                            if memcmp(pC + crow * pCs + px, cC + crow * cCs + px, pw & ~1) != 0 { diff = true; break }
                            crow += 1
                        }
                    }
                    changed[k] = diff
                }
            }
        }

        var open: [Int: CGRect] = [:]
        var out: [CGRect] = []
        for j in 0..<ty {
            var runs: [(Int, Int)] = []
            var i = 0
            while i < tx {
                if changed[j * tx + i] {
                    let s = i
                    while i < tx && changed[j * tx + i] { i += 1 }
                    runs.append((s, i - 1))
                } else { i += 1 }
            }
            var next: [Int: CGRect] = [:]
            for (s, e) in runs {
                let key = s << 16 | e
                let rx = s * tileW, rw = min((e + 1) * tileW, W) - rx
                let ry = j * tileH, rh = min(tileH, H - ry)
                if var r = open.removeValue(forKey: key) {
                    r.size.height += CGFloat(rh)
                    next[key] = r
                } else {
                    next[key] = CGRect(x: rx, y: ry, width: rw, height: rh)
                }
            }
            out.append(contentsOf: open.values)
            open = next
        }
        out.append(contentsOf: open.values)
        return out
    }
}

struct SplitMix {
    var state: UInt64
    init(_ seed: UInt64) { state = seed }
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }
}
