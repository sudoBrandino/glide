import CoreGraphics
import CoreVideo
import Foundation

/// Finds the tiles that actually changed between two NV12 (420v/420f) frames.
///
/// ScreenCaptureKit's dirty rects are coarse: Electron/Chromium apps (T3, VS Code, Discord...) report
/// their whole window dirty for a one-line change. We compare real pixels, but only inside SCK's
/// dirty rects, in `tileW`x`tileH` tiles (Y and interleaved CbCr planes).
enum TileDiff {
    static let tileW = 64, tileH = 32

    /// Reusable diff workspace (one per serial diff queue) that keeps flat bitsets and run-merge
    /// buffers across frames to avoid per-frame allocations.
    final class Differ {
        private var checkedBits: [UInt64] = []
        private var changedBits: [UInt64] = []
        private var openRuns: [(key: Int, rect: CGRect)] = []
        private var nextRuns: [(key: Int, rect: CGRect)] = []

        /// Returns merged changed rects in pixel coordinates, or nil if the buffers can't be compared
        /// (different size/format). An empty array means nothing changed.
        func changedRects(prev: CVPixelBuffer, cur: CVPixelBuffer, within bounds: [CGRect]?) -> [CGRect]? {
            let W = CVPixelBufferGetWidth(cur), H = CVPixelBufferGetHeight(cur)
            guard CVPixelBufferGetWidth(prev) == W, CVPixelBufferGetHeight(prev) == H,
                  CVPixelBufferGetPixelFormatType(prev) == CVPixelBufferGetPixelFormatType(cur),
                  CVPixelBufferGetPlaneCount(cur) == 2 else { return nil }
            guard CVPixelBufferLockBaseAddress(prev, .readOnly) == kCVReturnSuccess else { return nil }
            defer { CVPixelBufferUnlockBaseAddress(prev, .readOnly) }
            guard CVPixelBufferLockBaseAddress(cur, .readOnly) == kCVReturnSuccess else { return nil }
            defer { CVPixelBufferUnlockBaseAddress(cur, .readOnly) }
            guard let pY = CVPixelBufferGetBaseAddressOfPlane(prev, 0), let cY = CVPixelBufferGetBaseAddressOfPlane(cur, 0),
                  let pC = CVPixelBufferGetBaseAddressOfPlane(prev, 1), let cC = CVPixelBufferGetBaseAddressOfPlane(cur, 1) else { return nil }
            let pYs = CVPixelBufferGetBytesPerRowOfPlane(prev, 0), cYs = CVPixelBufferGetBytesPerRowOfPlane(cur, 0)
            let pCs = CVPixelBufferGetBytesPerRowOfPlane(prev, 1), cCs = CVPixelBufferGetBytesPerRowOfPlane(cur, 1)

            let tx = (W + tileW - 1) / tileW, ty = (H + tileH - 1) / tileH
            let tileCount = tx * ty
            let words = (tileCount + 63) >> 6
            if checkedBits.count < words {
                checkedBits = [UInt64](repeating: 0, count: words)
                changedBits = [UInt64](repeating: 0, count: words)
            } else {
                for w in 0..<words {
                    checkedBits[w] = 0
                    changedBits[w] = 0
                }
            }

            var anyChanged = false
            var minChangedY = ty
            var maxChangedY = -1

            @inline(__always)
            func compareRegion(_ r: CGRect) {
                let x0 = max(0, Int(r.minX) / tileW)
                let x1 = min(tx - 1, (Int(r.maxX.rounded(.up)) - 1) / tileW)
                let y0 = max(0, Int(r.minY) / tileH)
                let y1 = min(ty - 1, (Int(r.maxY.rounded(.up)) - 1) / tileH)
                guard x1 >= x0, y1 >= y0 else { return }
                for j in y0...y1 {
                    let py = j * tileH
                    let ph = min(tileH, H - py)
                    let cStart = py >> 1
                    let cEnd = (py + ph + 1) >> 1
                    let rowBase = j * tx
                    for i in x0...x1 {
                        let k = rowBase + i
                        let wordIdx = k >> 6
                        let bit: UInt64 = 1 &<< (k & 63)
                        if (checkedBits[wordIdx] & bit) != 0 { continue }
                        checkedBits[wordIdx] |= bit

                        let px = i * tileW
                        let pw = min(tileW, W - px)
                        var diff = false
                        var pRow = pY + py * pYs + px
                        var cRow = cY + py * cYs + px

                        if pw == 64 {
                            // Full 64-byte tile row: compare with SIMD8<UInt64> (no memcmp call overhead).
                            for _ in 0..<ph {
                                if pRow.loadUnaligned(as: SIMD8<UInt64>.self) != cRow.loadUnaligned(as: SIMD8<UInt64>.self) {
                                    diff = true
                                    break
                                }
                                pRow += pYs
                                cRow += cYs
                            }
                            if !diff {
                                var pCRow = pC + cStart * pCs + px
                                var cCRow = cC + cStart * cCs + px
                                for _ in cStart..<cEnd {
                                    if pCRow.loadUnaligned(as: SIMD8<UInt64>.self) != cCRow.loadUnaligned(as: SIMD8<UInt64>.self) {
                                        diff = true
                                        break
                                    }
                                    pCRow += pCs
                                    cCRow += cCs
                                }
                            }
                        } else {
                            // Partial rightmost tile (< 64 bytes wide).
                            for _ in 0..<ph {
                                if Self.rowsDiffer(pRow, cRow, width: pw) {
                                    diff = true
                                    break
                                }
                                pRow += pYs
                                cRow += cYs
                            }
                            if !diff {
                                let cw = pw & ~1
                                if cw > 0 {
                                    var pCRow = pC + cStart * pCs + px
                                    var cCRow = cC + cStart * cCs + px
                                    for _ in cStart..<cEnd {
                                        if Self.rowsDiffer(pCRow, cCRow, width: cw) {
                                            diff = true
                                            break
                                        }
                                        pCRow += pCs
                                        cCRow += cCs
                                    }
                                }
                            }
                        }

                        if diff {
                            changedBits[wordIdx] |= bit
                            anyChanged = true
                            if j < minChangedY { minChangedY = j }
                            if j > maxChangedY { maxChangedY = j }
                        }
                    }
                }
            }

            if let bounds {
                for r in bounds { compareRegion(r) }
            } else {
                compareRegion(CGRect(x: 0, y: 0, width: W, height: H))
            }

            if !anyChanged { return [] }

            // Merge: horizontal runs per tile row (strictly ascending key = s << 16 | e),
            // merged vertically against the previous row's open runs in O(N) without Dictionaries.
            openRuns.removeAll(keepingCapacity: true)
            nextRuns.removeAll(keepingCapacity: true)
            var out: [CGRect] = []

            for j in minChangedY...maxChangedY {
                let ry = j * tileH
                let rh = min(tileH, H - ry)
                let rowBase = j * tx
                var oi = 0
                var i = 0
                while i < tx {
                    let k = rowBase + i
                    if (changedBits[k >> 6] & (1 &<< (k & 63))) != 0 {
                        let s = i
                        i += 1
                        while i < tx {
                            let k2 = rowBase + i
                            if (changedBits[k2 >> 6] & (1 &<< (k2 & 63))) == 0 { break }
                            i += 1
                        }
                        let e = i - 1
                        let key = (s << 16) | e
                        let rx = s * tileW
                        let rw = min((e + 1) * tileW, W) - rx

                        while oi < openRuns.count && openRuns[oi].key < key {
                            out.append(openRuns[oi].rect)
                            oi += 1
                        }
                        if oi < openRuns.count && openRuns[oi].key == key {
                            var r = openRuns[oi].rect
                            r.size.height += CGFloat(rh)
                            nextRuns.append((key, r))
                            oi += 1
                        } else {
                            nextRuns.append((key, CGRect(x: rx, y: ry, width: rw, height: rh)))
                        }
                    } else {
                        i += 1
                    }
                }
                while oi < openRuns.count {
                    out.append(openRuns[oi].rect)
                    oi += 1
                }
                swap(&openRuns, &nextRuns)
                nextRuns.removeAll(keepingCapacity: true)
            }
            for (_, r) in openRuns { out.append(r) }
            openRuns.removeAll(keepingCapacity: true)
            return out
        }

        @inline(__always)
        private static func rowsDiffer(_ a: UnsafeRawPointer, _ b: UnsafeRawPointer, width: Int) -> Bool {
            var off = 0
            while off + 8 <= width {
                if a.loadUnaligned(fromByteOffset: off, as: UInt64.self) != b.loadUnaligned(fromByteOffset: off, as: UInt64.self) {
                    return true
                }
                off += 8
            }
            while off < width {
                if a.load(fromByteOffset: off, as: UInt8.self) != b.load(fromByteOffset: off, as: UInt8.self) {
                    return true
                }
                off += 1
            }
            return false
        }
    }

    /// Returns merged changed rects in pixel coordinates, or nil if the buffers can't be compared
    /// (different size/format). An empty array means nothing changed.
    static func changedRects(prev: CVPixelBuffer, cur: CVPixelBuffer, within bounds: [CGRect]?) -> [CGRect]? {
        Differ().changedRects(prev: prev, cur: cur, within: bounds)
    }
}
