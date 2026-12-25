import Foundation
import GlideCore

/// A small deterministic generator, so a failure can be repeated.
private struct Dice {
    var s: UInt64
    mutating func roll(_ n: Int) -> Int {
        s ^= s << 13; s ^= s >> 7; s ^= s << 17
        return Int(s % UInt64(n))
    }
}

/// A screen of 6×4 blocks: what is in each one (a counter), and whether it is sharp.
private struct Screen: Equatable {
    static let w = 6, h = 4
    struct Block: Equatable { var content = 0, sharp = false }
    var blocks = [Block](repeating: Block(), count: w * h)

    mutating func copy(_ rects: [FrameRect], from o: Screen) {
        for r in rects {
            for y in Int(r.y) / 16 ..< (Int(r.y) + Int(r.h)) / 16 { for x in Int(r.x) / 16 ..< (Int(r.x) + Int(r.w)) / 16 { blocks[y * Self.w + x] = o.blocks[y * Self.w + x] } }
        }
    }
}

private struct Shown {
    var order = CanvasOrder<Screen>()
    var screen = Screen()
    var copies = 0

    mutating func apply(_ step: CanvasOrder<Screen>.Step) {
        switch step {
        case .none: break
        case let .show(p): screen = p
        case let .patch(from, rects): screen.copy(rects, from: from); copies += 1
        case let .merge(on, from, rects): screen = on; screen.copy(rects, from: from); copies += 1
        }
    }
}

func canvasTests() {
    print("sharp layer (§3.1):")
    func rect(_ x: Int, _ y: Int, _ w: Int = 1, _ h: Int = 1) -> FrameRect { FrameRect(x: UInt16(x * 16), y: UInt16(y * 16), w: UInt16(w * 16), h: UInt16(h * 16)) }
    func picture(_ content: Int, sharp: Bool = false) -> Screen { Screen(blocks: .init(repeating: .init(content: content, sharp: sharp), count: Screen.w * Screen.h)) }

    // Without sharp pixels on screen, every base picture is shown as it is.
    var s = Shown()
    for i in 1...3 {
        let n = s.order.arrived(sharp: false, rects: i == 1 ? nil : [rect(0, 0)])
        s.apply(s.order.decoded(base: picture(i), n, rects: i == 1 ? nil : [rect(0, 0)]))
    }
    check(s.screen == picture(3) && s.copies == 0 && !s.order.showsSharp, "moving pictures are shown without a copy")

    // A sharp picture; then a patch keeps it everywhere else.
    var n = s.order.arrived(sharp: true, rects: nil)
    check(s.order.isWanted(n), "sharp frame wanted")
    s.apply(s.order.decoded(sharp: picture(3, sharp: true), n))
    check(s.screen == picture(3, sharp: true) && s.copies == 0 && s.order.showsSharp, "the sharp picture is shown without a copy")
    n = s.order.arrived(sharp: false, rects: [rect(2, 1)])
    s.apply(s.order.decoded(base: picture(4), n, rects: [rect(2, 1)]))
    check(s.screen.blocks.filter { $0 == .init(content: 4, sharp: false) }.count == 1 && s.screen.blocks.filter(\.sharp).count == 23, "a patch changes only its rectangle")
    let before = s.screen
    n = s.order.arrived(sharp: false, rects: [])
    s.apply(s.order.decoded(base: picture(5), n, rects: []))
    check(s.screen == before, "no rectangles: the picture stays")

    // A patch overtakes the sharp frame before it: shown at once, and still there afterwards.
    n = s.order.arrived(sharp: true, rects: nil)
    var m = s.order.arrived(sharp: false, rects: [rect(0, 0), rect(5, 3)])
    s.apply(s.order.decoded(base: picture(6), m, rects: [rect(0, 0), rect(5, 3)]))
    check(s.screen.blocks[0].content == 6, "a change doesn't wait for the sharp picture before it")
    s.apply(s.order.decoded(sharp: picture(5, sharp: true), n))
    check(s.screen.blocks[0].content == 6 && s.screen.blocks[23].content == 6 && s.screen.blocks.filter { $0 == .init(content: 5, sharp: true) }.count == 22, "a sharp picture that comes late keeps later changes")

    // A whole base picture overtakes it: not decoded, and not shown if it was.
    n = s.order.arrived(sharp: true, rects: nil)
    m = s.order.arrived(sharp: false, rects: nil)
    check(!s.order.isWanted(n), "a sharp frame that is replaced already isn't decoded")
    s.apply(s.order.decoded(base: picture(7), m, rects: nil))
    s.apply(s.order.decoded(sharp: picture(6, sharp: true), n))
    check(s.screen == picture(7) && !s.order.showsSharp, "a late sharp picture doesn't cover a newer whole one")

    // A new stream: what an earlier one still decodes doesn't count.
    var old = s
    n = old.order.arrived(sharp: true, rects: nil)
    m = old.order.arrived(sharp: false, rects: nil)
    old.order.reset()
    old.apply(old.order.decoded(sharp: picture(90, sharp: true), n))
    old.apply(old.order.decoded(base: picture(91), m, rects: nil))
    check(old.screen == picture(7) && !old.order.showsSharp && !old.order.isWanted(n), "pictures of an earlier stream aren't shown")
    n = old.order.arrived(sharp: true, rects: nil)
    old.apply(old.order.decoded(sharp: picture(92, sharp: true), n))
    check(old.screen == picture(92, sharp: true) && old.order.showsSharp, "the new stream's are")

    var f = SharpFailures()
    let answers = [f.failed(), f.failed(), { f.decoded(); return f.failed() }(), f.failed(), f.failed(), f.failed()]
    check(answers == [false, false, false, false, true, false], "fast mode after three failures in a row, asked for once")

    // Lost sharp pixels.
    n = s.order.arrived(sharp: true, rects: nil)
    s.apply(s.order.decoded(sharp: picture(7, sharp: true), n))
    check(s.order.dropSharp() == picture(7) && !s.order.showsSharp, "without a canvas the soft picture is there")

    // More waiting changes than are kept one by one.
    n = s.order.arrived(sharp: true, rects: nil)
    for i in 0 ..< 3000 {
        let r = [FrameRect(x: UInt16(i % 60), y: UInt16(i / 60), w: 1, h: 1)]
        m = s.order.arrived(sharp: false, rects: r)
        _ = s.order.decoded(base: picture(8), m, rects: r)
    }
    if case let .merge(_, _, rects) = s.order.decoded(sharp: picture(7, sharp: true), n) {
        check(rects.count <= 513 && (0 ..< 3000).allSatisfy { i in rects.contains { Int($0.x) <= i % 60 && i % 60 < Int($0.x) + Int($0.w) && Int($0.y) <= i / 60 && i / 60 < Int($0.y) + Int($0.h) } }, "waiting changes are bounded and none is lost")
    } else { check(false, "waiting changes are merged") }

    check(FrameRect(x: 90, y: 10, w: 20, h: 65535).clamped(width: 100, height: 50) == FrameRect(x: 90, y: 10, w: 10, h: 40)
          && FrameRect(x: 100, y: 0, w: 5, h: 5).clamped(width: 100, height: 50) == nil && FrameRect(x: 3, y: 3, w: 0, h: 9).clamped(width: 100, height: 50) == nil, "rectangles are cut to the picture")

    let all = FrameRect(x: 0, y: 0, w: 100, h: 50)
    check(FrameRect.limited(.init(repeating: all, count: 65535), width: 100, height: 50) == [all] && FrameRect.limited([all, all], width: 100, height: 50) == [all]
          && FrameRect.limited((0 ..< 600).map { FrameRect(x: UInt16($0 % 90), y: UInt16($0 % 40), w: 1, h: 1) }, width: 100, height: 50) == [FrameRect(x: 0, y: 0, w: 90, h: 40)]
          && FrameRect.limited([FrameRect(x: 16, y: 16, w: 32, h: 16), FrameRect(x: 200, y: 0, w: 1, h: 1)], width: 100, height: 50) == [FrameRect(x: 16, y: 16, w: 32, h: 16)]
          && FrameRect.limited([], width: 100, height: 50) == [], "a frame's rectangles never cost more than the whole picture")

    // A patch made by the processor: only its rectangles change, brightness exactly, color from the
    // samples around (3/8 and 1/8 of the nearer and the farther row, on the left and on the right).
    func pixels(_ x: UInt16, _ y: UInt16, _ w: UInt16, _ h: UInt16) -> FrameRect { FrameRect(x: x, y: y, w: w, h: h) }
    for (w, h) in [(8, 6), (7, 5)] {
        let cw = (w + 1) / 2, ch = (h + 1) / 2, ys = w + 3, cs = 2 * w + 5
        var softY = (0 ..< ys * h).map { UInt8($0 % 200) }, softC = (0 ..< cs * ch).map { UInt8($0 * 37 % 251) }
        var y = [UInt8](repeating: 9, count: ys * h), c = [UInt8](repeating: 8, count: cs * h)
        let rects = [pixels(1, 1, 3, 2), pixels(5, 3, 90, 90), pixels(60, 0, 4, 4)]
        softY.withUnsafeMutableBufferPointer { a in softC.withUnsafeMutableBufferPointer { b in y.withUnsafeMutableBufferPointer { p in c.withUnsafeMutableBufferPointer { q in
            SoftPatch.apply(rects, from: .init(luma: a.baseAddress!, lumaStride: ys, chroma: b.baseAddress!, chromaStride: cs),
                            to: .init(luma: p.baseAddress!, lumaStride: ys, chroma: q.baseAddress!, chromaStride: cs), width: w, height: h)
        } } } }
        var good = true
        for row in 0 ..< h { for x in 0 ..< ys {
            let inside = x < w && ((1 ..< 4).contains(x) && (1 ..< 3).contains(row) || x >= 5 && row >= 3)
            good = good && y[row * ys + x] == (inside ? softY[row * ys + x] : 9)
            for k in 0 ..< 2 where x < w {
                func at(_ cx: Int, _ cy: Int) -> Double { Double(softC[min(max(cy, 0), ch - 1) * cs + min(cx, cw - 1) * 2 + k]) }
                let near = row / 2, far = row % 2 == 0 ? near - 1 : near + 1
                let want = 0.375 * (at(x / 2, near) + at((x + 1) / 2, near)) + 0.125 * (at(x / 2, far) + at((x + 1) / 2, far))
                good = good && c[row * cs + 2 * x + k] == (inside ? UInt8((want + 0.5).rounded(.down)) : 8)
            }
        } }
        check(good, "a small patch by the processor on \(w)x\(h)")
    }
    check(SoftPatch.isSmall([pixels(0, 0, 320, 32)]) && !SoftPatch.isSmall([pixels(0, 0, 300, 200), pixels(0, 0, 300, 200)]), "only small patches are made by the processor")

    // Any order in which two decoders can finish gives the picture of §3.1, frame after frame.
    var wrong = 0, sharpAtEnd = 0
    for seed in 1...3000 {
        var d = Dice(s: UInt64(seed) &* 0x9E37_79B9_7F4A_7C15)
        struct Frame { var seq: Int, sharp: Bool, rects: [FrameRect]?, picture: Screen }
        var host = Screen(), spec = Screen(), ours = Shown(), frames: [Frame] = [], content = 0
        for i in 0 ..< 4 + d.roll(20) {
            var f: Frame
            if i > 0, d.roll(4) == 0 {
                var p = host
                for b in p.blocks.indices { p.blocks[b].sharp = true }
                f = Frame(seq: 0, sharp: true, rects: nil, picture: p)
                spec = p
            } else {
                var rects: [FrameRect]? = nil
                if i > 0, d.roll(5) != 0 {
                    rects = (0 ..< d.roll(4)).map { _ in
                        let x = d.roll(Screen.w), y = d.roll(Screen.h)
                        return rect(x, y, 1 + d.roll(Screen.w - x), 1 + d.roll(Screen.h - y))
                    }
                }
                content += 1
                let new = Screen(blocks: .init(repeating: .init(content: content), count: Screen.w * Screen.h))
                host.copy(rects ?? [rect(0, 0, Screen.w, Screen.h)], from: new)
                f = Frame(seq: 0, sharp: false, rects: rects, picture: host)
                if let rects { spec.copy(rects, from: host) } else { spec = host }
            }
            f.seq = ours.order.arrived(sharp: f.sharp, rects: f.rects)
            frames.append(f)
            // Some decoded pictures come out in between, each layer in its own order.
            while !frames.isEmpty, d.roll(3) == 0 { finish(&frames, &ours, d.roll(2) == 0) }
        }
        while !frames.isEmpty { finish(&frames, &ours, d.roll(2) == 0) }
        func finish(_ frames: inout [Frame], _ ours: inout Shown, _ sharp: Bool) {
            guard let i = frames.firstIndex(where: { $0.sharp == sharp }) ?? frames.indices.first else { return }
            let f = frames.remove(at: i)
            if f.sharp { ours.apply(ours.order.decoded(sharp: f.picture, f.seq)) } else { ours.apply(ours.order.decoded(base: f.picture, f.seq, rects: f.rects)) }
        }
        if ours.screen != spec { wrong += 1 }
        if ours.screen.blocks.contains(where: \.sharp) { sharpAtEnd += 1 }
    }
    check(wrong == 0 && sharpAtEnd > 500, "3000 random streams end as in arrival order (\(wrong) don't, \(sharpAtEnd) end with sharp text)")
}
