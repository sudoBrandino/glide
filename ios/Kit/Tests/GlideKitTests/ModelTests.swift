import CoreGraphics
import CryptoKit
import GlideCore
import XCTest
@testable import GlideKit

final class TouchTests: XCTestCase {
    private func t(_ id: Int, _ x: CGFloat, _ y: CGFloat, _ k: TouchEngine.Kind = .finger) -> TouchEngine.Touch { .init(id: id, point: CGPoint(x: x, y: y), kind: k) }
    private let click: [TouchAction] = [.button(0, down: true), .button(0, down: false)]
    private let rightClick: [TouchAction] = [.button(1, down: true), .button(1, down: false)]

    func testDirectTap() {
        var e = TouchEngine(mode: .direct)
        XCTAssertEqual(e.began([t(1, 10, 20)], 0), [.stopFling])
        XCTAssertEqual(e.moved([t(1, 13, 22)], 0.05), [], "a finger slips a little")
        XCTAssertEqual(e.ended([1], 0.1), [.pointTo(CGPoint(x: 10, y: 20))] + click)
        XCTAssertNil(e.deadline)
    }

    func testDirectHoldIsRightClick() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 10, 20)], 0)
        XCTAssertEqual(e.deadline, TouchEngine.holdTime)
        XCTAssertEqual(e.tick(0.44), [])
        XCTAssertEqual(e.tick(0.45), [.holdRecognized])
        XCTAssertEqual(e.ended([1], 0.8), [.pointTo(CGPoint(x: 10, y: 20))] + rightClick)
    }

    func testHoldThenMoveDrags() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 10, 20)], 0)
        _ = e.tick(0.5)
        XCTAssertEqual(e.moved([t(1, 40, 20)], 0.6), [.pointTo(CGPoint(x: 10, y: 20)), .button(0, down: true), .pointTo(CGPoint(x: 40, y: 20))])
        XCTAssertTrue(e.isPressing)
        XCTAssertEqual(e.moved([t(1, 50, 20)], 0.7), [.pointTo(CGPoint(x: 50, y: 20))])
        XCTAssertEqual(e.ended([1], 0.8), [.button(0, down: false)])
    }

    func testDirectSwipeScrollsAndRollsOn() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 100, 300)], 0)
        XCTAssertEqual(e.moved([t(1, 100, 280)], 0.016), [.pointTo(CGPoint(x: 100, y: 300)), .scroll(dx: 0, dy: -20)])
        XCTAssertEqual(e.moved([t(1, 100, 260)], 0.032), [.scroll(dx: 0, dy: -20)])
        XCTAssertEqual(e.moved([t(1, 100, 240)], 0.048), [.scroll(dx: 0, dy: -20)])
        guard case let .flingScroll(vx, vy)? = e.ended([1], 0.05).first else { return XCTFail("no fling") }
        XCTAssertEqual(vx, 0)
        XCTAssertEqual(vy, -1250, accuracy: 60)
        XCTAssertEqual(e.began([t(2, 0, 0)], 0.3), [.stopFling])
    }

    func testStandingStillBeforeLiftingDoesntRoll() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 100, 300)], 0)
        _ = e.moved([t(1, 100, 260)], 0.03)
        _ = e.moved([t(1, 100, 240)], 0.05)
        XCTAssertEqual(e.ended([1], 0.4), [])
    }

    func testZoomedDirectSwipeMovesThePicture() {
        var e = TouchEngine(mode: .direct)
        e.zoomed = true
        _ = e.began([t(1, 100, 300)], 0)
        XCTAssertEqual(e.moved([t(1, 100, 280)], 0.1), [.pan(dx: 0, dy: -20)])
    }

    func testTrackpadMovesAndTaps() {
        var e = TouchEngine(mode: .trackpad)
        _ = e.began([t(1, 0, 0)], 0)
        guard case let .moveBy(dx, dy, _)? = e.moved([t(1, 20, 5)], 0.05).first else { return XCTFail() }
        XCTAssertEqual(dx, 20); XCTAssertEqual(dy, 5)
        XCTAssertEqual(e.ended([1], 0.1), [])
        _ = e.began([t(2, 0, 0)], 1)
        XCTAssertEqual(e.ended([2], 1.1), [.button(0, down: true)])
        XCTAssertEqual(try XCTUnwrap(e.deadline), 1.1 + TouchEngine.tapDragTime, accuracy: 0.001)
        XCTAssertEqual(e.tick(1.3), [.button(0, down: false)])
    }

    func testSlowPointerMotionUsesTheWholeFirstStep() {
        for mode in [TouchMode.pointer, .trackpad] {
            let c = SessionControls(mode: mode)
            c.setContent(CGSize(width: 800, height: 400))
            c.setBounds(CGRect(x: 0, y: 0, width: 800, height: 400))
            c.began([t(1, 50, 50)], 0)
            // The last two samples are only a frame apart, but this is still 50 points/s.
            for x in 1...12 { c.moved([t(1, 50 + CGFloat(x), 50)], Double(x) / 50) }
            c.ended(at: [t(1, 63, 50)], 0.26)
            XCTAssertEqual(c.viewport.point(c.pointer.position).x, 413, accuracy: 0.001)
            // Small corrections at the pointer should not click.
            var sent: [LinkInput] = []
            c.send = { sent.append($0) }
            c.began([t(2, 200, 200)], 0.5)
            c.ended(at: [t(2, 200, 206)], 0.65)
            XCTAssertEqual(sent, [.move(x: Float(413.0 / 800), y: Float(206.0 / 400))])
        }
    }

    func testLiftFinishesADragButDoesNotMoveATap() {
        let c = SessionControls(mode: .pointer)
        c.setContent(CGSize(width: 800, height: 400))
        c.setBounds(CGRect(x: 0, y: 0, width: 800, height: 400))
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.began([t(1, 200, 100)], 0)
        c.ended(at: [t(1, 203, 101)], 0.1)
        XCTAssertEqual(sent, [.move(x: 0.25, y: 0.25), .button(0, down: true), .button(0, down: false)])
        sent = []
        c.began([t(2, 200, 100)], 1)
        c.moved([t(2, 400, 200)], 1.6)
        c.ended(at: [t(2, 600, 300)], 1.7)
        XCTAssertEqual(sent, [.move(x: 0.25, y: 0.25), .button(0, down: true), .move(x: 0.5, y: 0.5),
                              .move(x: 0.75, y: 0.75), .button(0, down: false)])
    }

    func testTrackpadDoubleTap() {
        var e = TouchEngine(mode: .trackpad)
        _ = e.began([t(1, 0, 0)], 0)
        var all = e.ended([1], 0.05)
        all += e.began([t(2, 0, 0)], 0.15)
        all += e.ended([2], 0.2)
        all += e.tick(0.5)
        XCTAssertEqual(all, [.button(0, down: true), .stopFling, .button(0, down: false), .button(0, down: true), .button(0, down: false)])
    }

    func testTrackpadTapAndDrag() {
        var e = TouchEngine(mode: .trackpad)
        _ = e.began([t(1, 0, 0)], 0)
        XCTAssertEqual(e.ended([1], 0.05), [.button(0, down: true)])
        XCTAssertEqual(e.began([t(2, 0, 0)], 0.12), [.stopFling])
        XCTAssertNil(e.deadline, "a held second touch keeps the button down")
        let moved = e.moved([t(2, 30, 0)], 0.4)
        XCTAssertEqual(moved.count, 1)
        guard case .moveBy? = moved.first else { return XCTFail() }
        XCTAssertEqual(e.ended([2], 0.9), [.button(0, down: false)])
    }

    func testTwoFingers() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 100, 100)], 0)
        _ = e.began([t(2, 160, 100)], 0.03)
        XCTAssertEqual(e.ended([1], 0.15), [.pointTo(CGPoint(x: 100, y: 100))] + rightClick)
        XCTAssertEqual(e.ended([2], 0.16), [])

        _ = e.began([t(1, 100, 100), t(2, 160, 100)], 1)
        XCTAssertEqual(e.moved([t(1, 100, 120), t(2, 160, 120)], 1.1), [.pointTo(CGPoint(x: 130, y: 100)), .scroll(dx: 0, dy: 20)])
        XCTAssertEqual(e.moved([t(1, 60, 120), t(2, 200, 120)], 1.2), [], "a scroll doesn't turn into a pinch")
        XCTAssertEqual(e.ended([1, 2], 2), [])

        _ = e.began([t(1, 100, 100), t(2, 200, 100)], 3)
        XCTAssertEqual(e.moved([t(1, 90, 100), t(2, 210, 100)], 3.1), [.zoom(factor: 1.2, at: CGPoint(x: 150, y: 100))])
        XCTAssertEqual(e.moved([t(1, 100, 100), t(2, 220, 100)], 3.2), [.pan(dx: 10, dy: 0)])
        XCTAssertEqual(e.ended([2], 3.3), [])
        XCTAssertEqual(e.moved([t(1, 0, 0)], 3.4), [], "the finger that stays does nothing")
        XCTAssertEqual(e.ended([1], 3.5), [])
        XCTAssertEqual(e.began([t(9, 5, 5)], 4), [.stopFling])
        XCTAssertEqual(e.ended([9], 4.1).count, 3)
    }

    func testThreeFingersShowTheKeyboard() {
        var e = TouchEngine(mode: .trackpad)
        _ = e.began([t(1, 0, 0), t(2, 50, 0), t(3, 100, 0)], 0)
        XCTAssertEqual(e.ended([2], 0.1), [.toggleKeyboard])
        XCTAssertEqual(e.ended([1, 3], 0.12), [])
    }

    func testExtraFingerDoesNotEndAScrollOrPinch() {
        var e = TouchEngine(mode: .trackpad)
        for pinch in [false, true] {
            _ = e.began([t(1, 100, 100), t(2, 200, 100)], 0)
            _ = e.moved([t(1, 80, 100), t(2, pinch ? 220 : 180, 100)], 0.1)
            _ = e.began([t(3, 300, 100)], 0.11)
            XCTAssertEqual(e.ended([3], 0.12), [])
            XCTAssertEqual(e.isPinching, pinch)
            let next = e.moved([t(1, 70, 100), t(2, pinch ? 210 : 170, 100)], 0.2)
            XCTAssertEqual(next, [pinch ? .pan(dx: -10, dy: 0) : .scroll(dx: -10, dy: 0)])
            XCTAssertEqual(e.ended([2, 1], 0.4), [])
        }
    }

    func testMovingAwayAndBackIsNotAMultiFingerTap() {
        for count in 2...3 {
            var e = TouchEngine(mode: .direct)
            let ids = Array(1...count)
            _ = e.began(ids.map { t($0, CGFloat($0 * 100), 100) }, 0)
            XCTAssertEqual(e.moved([t(1, 100, 112)], 0.05), [])
            XCTAssertEqual(e.moved([t(1, 100, 100)], 0.1), [])
            XCTAssertEqual(e.ended(ids, 0.15), [])
        }
    }

    func testAddingAFingerAfterAimingScrollsAtThePointer() {
        var e = TouchEngine(mode: .pointer)
        _ = e.began([t(1, 100, 100)], 0)
        _ = e.moved([t(1, 150, 100)], 0.1)
        _ = e.began([t(2, 250, 100)], 0.15)
        XCTAssertTrue(e.isAiming(0.15))
        XCTAssertEqual(e.moved([t(1, 150, 120), t(2, 250, 120)], 0.2), [.scroll(dx: 0, dy: 20)])
        XCTAssertEqual(e.ended([1, 2], 0.25), [])
        XCTAssertTrue(e.isAiming(1))
    }

    func testPencilIsAButton() {
        var e = TouchEngine(mode: .trackpad)
        _ = e.began([t(1, 0, 0)], 0)  // the hand
        XCTAssertEqual(e.began([t(2, 50, 50, .pencil)], 0.01), [.pointTo(CGPoint(x: 50, y: 50)), .button(0, down: true)])
        XCTAssertEqual(e.moved([t(1, 40, 0), t(2, 51, 50, .pencil)], 0.02), [.pointTo(CGPoint(x: 51, y: 50))])
        XCTAssertEqual(e.ended([1], 0.03), [])
        XCTAssertEqual(e.ended([2], 0.04), [.button(0, down: false)])
    }

    func testCancelLetsGo() {
        var e = TouchEngine(mode: .direct)
        _ = e.began([t(1, 0, 0)], 0)
        _ = e.tick(1)
        _ = e.moved([t(1, 40, 0)], 1.1)
        XCTAssertEqual(e.cancel(), [.button(0, down: false)])
        XCTAssertEqual(e.ended([1], 1.2), [])
        _ = e.began([t(1, 0, 0)], 2)
        XCTAssertEqual(e.cancel(), [], "a tap that was taken away doesn't click")
    }

    /// Whatever the fingers do: every button that goes down goes up, and nothing is left behind.
    func testRandomTouchesNeverLeaveAButtonDown() {
        var rng = SystemRandomNumberGenerator()
        for round in 0..<3000 {
            var e = TouchEngine(mode: round % 2 == 0 ? .direct : .trackpad)
            var down = Set<UInt8>(), fingers: [Int: CGPoint] = [:], now = 0.0
            func see(_ a: [TouchAction]) {
                for case let .button(b, d) in a {
                    if d { XCTAssertTrue(down.insert(b).inserted, "pressed twice") } else { XCTAssertNotNil(down.remove(b), "released twice") }
                }
            }
            for step in 0..<40 {
                now += Double.random(in: 0.001...0.3, using: &rng)
                switch Int.random(in: 0..<5, using: &rng) {
                case 0 where fingers.count < 5:
                    let p = CGPoint(x: .random(in: 0...400, using: &rng), y: .random(in: 0...800, using: &rng))
                    fingers[step] = p
                    see(e.began([.init(id: step, point: p, kind: Int.random(in: 0..<12, using: &rng) == 0 ? .pencil : .finger)], now))
                case 1, 2:
                    guard let (id, p) = fingers.randomElement(using: &rng) else { break }
                    let q = CGPoint(x: p.x + .random(in: -30...30, using: &rng), y: p.y + .random(in: -30...30, using: &rng))
                    fingers[id] = q
                    see(e.moved([.init(id: id, point: q)], now))
                case 3:
                    guard let id = fingers.keys.randomElement(using: &rng) else { break }
                    fingers[id] = nil
                    see(e.ended([id], now))
                default: see(e.tick(now))
                }
                XCTAssertEqual(down.contains(0), e.isPressing)
            }
            see(e.ended(Array(fingers.keys), now))
            see(e.tick(now + 1))
            XCTAssertTrue(down.isEmpty)
        }
    }

    func testFling() {
        var f = Fling(vx: 0, vy: -1000), way: CGFloat = 0, steps = 0
        while let d = f.step(1.0 / 60) { way += d.dy; steps += 1; if steps > 1000 { break } }
        XCTAssertEqual(way, -500, accuracy: 15)
        XCTAssertLessThan(steps, 60 * 3)
    }
}

final class ViewportTests: XCTestCase {
    func testLandscapePadFillsHeightAndKeepsBothEdgesReachable() {
        let c = SessionControls(mode: .direct, fillHeight: true)
        let b = CGRect(x: 12, y: 20, width: 1024, height: 768)
        c.setBounds(b)
        c.setContent(CGSize(width: 3840, height: 2160))
        XCTAssertEqual(c.viewport.zoom, 4.0 / 3, accuracy: 0.001)
        XCTAssertEqual(c.viewport.rect.minY, b.minY, accuracy: 0.01)
        XCTAssertEqual(c.viewport.rect.maxY, b.maxY, accuracy: 0.01)
        XCTAssertEqual(c.viewport.rect.width / c.viewport.rect.height, 16.0 / 9, accuracy: 0.001)
        let center = c.viewport.rect
        c.hover(CGPoint(x: b.midX, y: b.midY))
        XCTAssertEqual(c.viewport.rect, center)
        for x in [b.minX, b.maxX] {
            c.hover(CGPoint(x: x, y: b.midY))
            XCTAssertEqual(c.pointer.position.x, x == b.minX ? 0 : 1, accuracy: 0.001)
            XCTAssertEqual(c.viewport.point(c.pointer.position).x, x, accuracy: 0.01)
        }

        c.toggleZoom()
        XCTAssertEqual(c.viewport.fillHeight, false)
        XCTAssertFalse(c.viewport.overflows)
        c.setContent(CGSize(width: 1920, height: 1080))
        XCTAssertFalse(c.viewport.isZoomed)
        c.toggleZoom()
        XCTAssertEqual(c.viewport.fillHeight, true)
        let resized = CGRect(x: 0, y: 0, width: 1180, height: 800)
        c.setBounds(resized)
        XCTAssertEqual(c.viewport.rect.height, 800, accuracy: 0.01)
        c.setBounds(CGRect(x: 0, y: 0, width: 1180, height: 430), whole: resized)
        XCTAssertEqual(c.viewport.rect.height, 800, accuracy: 0.01)
        XCTAssertFalse(c.touch.scrollVertically)
    }

    func testFillHeightIsLimitedToWideDesktopsOnLandscapePads() {
        let b = CGRect(x: 0, y: 0, width: 1024, height: 768)
        var monitor = Viewport()
        monitor.setBounds(b)
        XCTAssertFalse(monitor.isZoomed)
        var pad = Viewport(fillHeight: true)
        pad.setBounds(CGRect(x: 0, y: 0, width: 768, height: 1024))
        XCTAssertFalse(pad.isZoomed)
        pad.setBounds(b)
        XCTAssertTrue(pad.isZoomed)
        for size in [CGSize(width: 5120, height: 1440), CGSize(width: 900, height: 1600), b.size] {
            pad.setContent(size)
            XCTAssertFalse(pad.isZoomed)
        }
        pad.setContent(CGSize(width: 1920, height: 1080))
        pad.setZoom(2, at: .zero)
        pad.setContent(CGSize(width: 2560, height: 1440))
        XCTAssertEqual(pad.zoom, 2, "a manual pinch survives a stream resize")
    }

    func testFillHeightScrollsVerticallyAndPansHorizontally() {
        let c = SessionControls(mode: .direct, fillHeight: true)
        c.setBounds(CGRect(x: 0, y: 0, width: 1024, height: 768))
        var e = c.touch
        func t(_ x: CGFloat, _ y: CGFloat) -> [TouchEngine.Touch] { [.init(id: 1, point: CGPoint(x: x, y: y))] }
        _ = e.began(t(100, 200), 0)
        XCTAssertEqual(e.moved(t(100, 170), 0.02), [.pointTo(CGPoint(x: 100, y: 200)), .scroll(dx: 0, dy: -30)])
        XCTAssertEqual(e.moved(t(125, 170), 0.04), [.scroll(dx: 25, dy: 0)])
        _ = e.ended([1], 0.06)
        _ = e.began(t(100, 200), 1)
        XCTAssertEqual(e.moved(t(125, 201), 1.02), [.pan(dx: 25, dy: 1)])
        XCTAssertEqual(e.moved(t(125, 170), 1.04), [.pan(dx: 0, dy: -31)])
    }

    private func phone() -> Viewport {
        var v = Viewport()
        v.setContent(CGSize(width: 1920, height: 1080))
        v.setBounds(CGRect(x: 0, y: 0, width: 390, height: 800))
        v.setZoom(1, at: .zero)
        return v
    }

    /// Text on an upright iPhone can be read without a gesture.
    func testStartsReadable() {
        var v = Viewport()
        v.setContent(CGSize(width: 2560, height: 1600))
        let upright = CGRect(x: 0, y: 62, width: 402, height: 778), turned = CGRect(x: 62, y: 0, width: 750, height: 381)
        v.setBounds(upright)
        XCTAssertEqual(v.rect.height, 778, accuracy: 0.5, "it fills the height")
        XCTAssertGreaterThan(v.rect.width / 2560, 0.45, "text of a normal display is about as large as there")
        v.setBounds(turned)
        XCTAssertFalse(v.isZoomed, "turned: everything")
        XCTAssertFalse(v.overflows)
        v.setBounds(upright)
        XCTAssertTrue(v.isZoomed)
        v.toggleZoom(at: .zero)
        XCTAssertFalse(v.isZoomed, "one tap to the whole picture")
        v.setBounds(upright.insetBy(dx: 0, dy: 1))
        XCTAssertFalse(v.isZoomed, "and it stays")
        v.toggleZoom(at: .zero)
        XCTAssertEqual(v.zoom, v.startZoom, accuracy: 0.001)
        // Very wide: not only a sliver of it.
        v.setBounds(turned); v.setBounds(upright)
        v.setContent(CGSize(width: 5120, height: 1440))
        XCTAssertEqual(402 / v.rect.width, 0.3, accuracy: 0.001)
        // An upright display, an iPad: whole.
        v.setContent(CGSize(width: 1080, height: 1920))
        XCTAssertFalse(v.isZoomed)
        var pad = Viewport()
        pad.setContent(CGSize(width: 2560, height: 1600))
        pad.setBounds(CGRect(x: 0, y: 24, width: 1032, height: 1332))
        XCTAssertFalse(pad.isZoomed)
    }

    func testTheKeyboardMovesThePicture() {
        let whole = CGRect(x: 62, y: 0, width: 750, height: 381), free = CGRect(x: 62, y: 0, width: 750, height: 130)
        for mode in TouchMode.allCases {
            let c = SessionControls(mode: mode)
            c.setContent(CGSize(width: 2560, height: 1600))
            c.setBounds(whole)
            let before = c.viewport.rect
            c.hostPointer(CGPoint(x: 0.5, y: 0.9))
            c.setBounds(free, whole: whole)
            XCTAssertEqual(c.viewport.rect.width, before.width, accuracy: 0.01, "it doesn't get smaller")
            XCTAssertTrue(free.contains(c.viewport.point(CGPoint(x: 0.5, y: 0.9))), "what is typed into is in sight")
            XCTAssertFalse(c.viewport.isZoomed)
            c.setBounds(whole)
            XCTAssertEqual(c.viewport.rect, before)
        }
    }

    /// Two fingers around the middle of the screen, this far apart, one step after the other.
    private func pinch(_ c: SessionControls, _ apart: [CGFloat], lift: Bool = true) {
        func at(_ d: CGFloat) -> [TouchEngine.Touch] { [.init(id: 1, point: CGPoint(x: 400 - d / 2, y: 200)), .init(id: 2, point: CGPoint(x: 400 + d / 2, y: 200))] }
        c.began(at(apart[0]), 1)
        for (i, d) in apart.dropFirst().enumerated() { c.moved(at(d), 1.1 + Double(i) / 60) }
        if lift { c.ended([1, 2], 3) }
    }

    private func whole(_ mode: TouchMode) -> (SessionControls, () -> [String]) {
        let c = SessionControls(mode: mode)
        c.setContent(CGSize(width: 1600, height: 800))
        c.setBounds(CGRect(x: 0, y: 0, width: 800, height: 400))
        var said: [String] = []
        c.onLeave = { said.append("leave") }
        c.onStay = { said.append("stay") }
        c.onLeaveReady = { said.append($0 ? "ready" : "not ready") }
        c.send = { said.append("sent \($0)") }
        return (c, { said })
    }

    func testGradualPinchKeepsTheOriginalPointBetweenTheFingers() {
        let (c, said) = whole(.direct)
        func pair(_ x: CGFloat) -> [TouchEngine.Touch] {
            [.init(id: 1, point: CGPoint(x: 300, y: 200)), .init(id: 2, point: CGPoint(x: x, y: 200))]
        }
        c.began(pair(500), 0)
        c.moved(pair(510), 0.05)
        XCTAssertFalse(c.viewport.isZoomed)
        c.moved(pair(520), 0.1)
        c.ended(at: pair(540), 0.2)
        XCTAssertEqual(c.viewport.zoom, 1.2, accuracy: 0.001)
        XCTAssertEqual(c.viewport.point(CGPoint(x: 0.5, y: 0.5)).x, 420, accuracy: 0.001)
        XCTAssertEqual(said(), [])
    }

    func testPinchingTheWholePictureSmallLeaves() {
        for mode in TouchMode.allCases {
            let (c, said) = whole(mode)
            pinch(c, [400, 380, 300, 200], lift: false)
            XCTAssertEqual(c.leaving?.rect.width ?? 0, 400, accuracy: 0.01, "it is as small as the fingers make it")
            XCTAssertEqual(c.leaving?.rect.midX ?? 0, 400, accuracy: 0.01)
            XCTAssertFalse(c.viewport.isZoomed)
            XCTAssertEqual(said(), ["ready"], "nothing goes to the other computer")
            c.ended([2], 3)
            XCTAssertEqual(said(), ["ready", "leave"])
            c.ended([1], 3.1)
            c.releaseAll()
            XCTAssertNotNil(c.leaving, "it stays small while the screen closes")
            XCTAssertEqual(said().filter { !$0.hasPrefix("sent") }, ["ready", "leave"], "once")
        }
    }

    func testGoingBackBeforeLettingGoStays() {
        let (c, said) = whole(.pointer)
        pinch(c, [400, 380, 200, 270, 300])
        XCTAssertEqual(said(), ["ready", "not ready", "stay"])
        XCTAssertNil(c.leaving)

        let (little, heard) = whole(.pointer)
        pinch(little, [400, 380, 300])
        XCTAssertEqual(heard(), ["stay"], "not small enough")

        let (cut, seen) = whole(.pointer)
        pinch(cut, [400, 380, 200], lift: false)
        cut.cancelled()
        XCTAssertEqual(seen(), ["ready", "not ready", "stay"], "the system took the fingers")
    }

    func testAZoomedPictureOnlyGetsWhole() {
        let (c, said) = whole(.direct)
        c.toggleZoom()
        XCTAssertTrue(c.viewport.isZoomed)
        pinch(c, [600, 500, 60])
        XCTAssertFalse(c.viewport.isZoomed)
        XCTAssertEqual(said(), [], "whole now, but still here")
        pinch(c, [600, 580, 60])
        XCTAssertEqual(said(), ["ready", "leave"], "the next pinch leaves")

        let (both, heard) = whole(.direct)
        pinch(both, [200, 300, 400, 200, 40])
        XCTAssertEqual(heard(), [], "zoomed in and out again with the same fingers")
        XCTAssertFalse(both.viewport.isZoomed)

        let (far, seen) = whole(.trackpad)
        far.isRemote = true
        pinch(far, [400, 380, 100])
        XCTAssertEqual(seen(), [], "the picture is on a monitor")
    }

    /// The picture is on a monitor: in every mode the fingers do what they do on a trackpad.
    func testOnAMonitorTheScreenIsATrackpad() {
        for mode in TouchMode.allCases {
            let c = SessionControls(mode: mode)
            var sent: [LinkInput] = []
            c.setContent(CGSize(width: 1600, height: 1000))
            c.setBounds(CGRect(x: 0, y: 0, width: 1000, height: 700))
            c.isRemote = true
            c.send = { sent.append($0) }
            func finger(_ kind: TouchEngine.Kind = .finger, hold: Double, to x: CGFloat, at t: TimeInterval) -> [LinkInput] {
                sent = []
                c.began([.init(id: 1, point: CGPoint(x: 100, y: 100), kind: kind)], t)
                c.frame(t + hold)
                if x != 100 { for i in 1...10 { c.moved([.init(id: 1, point: CGPoint(x: 100 + (x - 100) * CGFloat(i) / 10, y: 100), kind: kind)], t + hold + Double(i) / 60) } }
                c.ended([1], t + hold + 0.2)
                c.frame(t + hold + 1)
                return sent
            }
            func moves(_ s: [LinkInput]) -> Int { s.filter { if case .move = $0 { true } else { false } }.count }
            for kind in [TouchEngine.Kind.finger, .pencil] {
                let at = c.pointer.position.x
                let moved = finger(kind, hold: 0, to: 200, at: 10)
                XCTAssertGreaterThan(c.pointer.position.x, at, "\(mode) \(kind)")
                XCTAssertEqual(moves(moved), moved.count, "\(mode) \(kind): only moves")
                // Long after the pointer moved, too.
                let drag = finger(kind, hold: 0.5, to: 60, at: 20)
                XCTAssertEqual(drag.filter { $0 == .button(0, down: true) }.count, 1)
                XCTAssertEqual(drag.last, .button(0, down: false))
                XCTAssertGreaterThan(moves(drag), 5, "\(mode) \(kind): it drags")
                let here = c.pointer.position
                XCTAssertTrue(finger(kind, hold: 0, to: 100, at: 30).contains(.button(0, down: true)))
                XCTAssertEqual(c.pointer.position, here, "a tap clicks at the pointer")
            }
            c.hover(CGPoint(x: 1000, y: 0))
            XCTAssertEqual(c.pointer.position, CGPoint(x: 1, y: 0), "a mouse reaches the corners")
            c.setMode(mode)
            XCTAssertEqual(c.mode, .trackpad)
            c.isRemote = false
            XCTAssertEqual(c.mode, mode, "as before the monitor")
        }
    }

    func testStartsAtTheOtherPointer() {
        let c = SessionControls(mode: .trackpad), screen = CGRect(x: 0, y: 62, width: 402, height: 778)
        c.setContent(CGSize(width: 2560, height: 1600))
        c.setBounds(screen)
        XCTAssertTrue(c.offersZoom)
        c.hostPointer(CGPoint(x: 0.7, y: 0.4))
        XCTAssertEqual(c.pointer.position, CGPoint(x: 0.7, y: 0.4))
        XCTAssertEqual(c.viewport.point(c.pointer.position).x, screen.midX, accuracy: 0.01)
        // It follows the pointer.
        c.began([.init(id: 1, point: CGPoint(x: 300, y: 400))], 1)
        for i in 1...40 { c.moved([.init(id: 1, point: CGPoint(x: 300 - Double(i) * 6, y: 400))], 1 + Double(i) / 60) }
        c.ended([1], 2)
        XCTAssertLessThan(c.pointer.position.x, 0.5)
        XCTAssertTrue(screen.contains(c.viewport.point(c.pointer.position)))
        let mine = c.pointer.position
        c.hostPointer(CGPoint(x: 0.1, y: 0.1))
        XCTAssertEqual(c.pointer.position, mine, "from now on this device moves it")
    }

    func testFits() {
        let v = phone()
        XCTAssertEqual(v.rect.width, 390, accuracy: 0.01)
        XCTAssertEqual(v.rect.midY, 400, accuracy: 0.01)
        XCTAssertEqual(v.normalized(CGPoint(x: 195, y: 400)).x, 0.5, accuracy: 1e-6)
        XCTAssertEqual(v.normalized(CGPoint(x: 0, y: 0)).y, 0, "beside the picture: its edge")
    }

    func testZoomKeepsThePointUnderTheFingers() {
        var v = phone()
        v.toggleZoom(at: CGPoint(x: 195, y: 400))
        XCTAssertEqual(v.zoom, v.startZoom, accuracy: 0.001)
        let at = CGPoint(x: 150, y: 380), n = v.normalized(at)
        v.zoom(by: 1.3, at: at)
        XCTAssertEqual(v.point(n).x, at.x, accuracy: 0.01)
        XCTAssertEqual(v.point(n).y, at.y, accuracy: 0.01)
        v.zoom(by: 100, at: at)
        XCTAssertEqual(v.zoom, v.maxZoom)
        v.zoom(by: 0.0001, at: at)
        XCTAssertFalse(v.isZoomed)
        XCTAssertEqual(v.rect.midX, 195, accuracy: 0.01)
    }

    func testNoGapAtTheEdge() {
        var v = phone()
        v.setZoom(4, at: CGPoint(x: 195, y: 400))
        XCTAssertTrue(v.pan(dx: 10_000, dy: 0))
        XCTAssertEqual(v.rect.minX, 0, accuracy: 0.01)
        XCTAssertFalse(v.pan(dx: 10, dy: 0))
        v.pan(dx: -10_000, dy: 0)
        XCTAssertEqual(v.rect.maxX, 390, accuracy: 0.01)
    }

    func testFollowsThePointer() {
        var v = phone()
        v.setZoom(4, at: CGPoint(x: 195, y: 400))
        v.reveal(CGPoint(x: 0.95, y: 0.5))
        XCTAssertTrue(v.bounds.contains(v.point(CGPoint(x: 0.95, y: 0.5))))
    }

    func testPointer() {
        var p = RemotePointer()
        let r = CGRect(x: 0, y: 0, width: 400, height: 200)
        p.move(dx: 4, dy: 0, seconds: 0.1, in: r)
        XCTAssertEqual(p.position.x, 0.51, accuracy: 1e-6, "a slow finger moves it as far as itself")
        p.move(dx: 40, dy: 0, seconds: 0.02, in: r)
        XCTAssertEqual(p.position.x, 0.81, accuracy: 1e-6, "a fast one three times as far")
        p.move(dx: 4000, dy: -4000, seconds: 0.02, in: r)
        XCTAssertEqual(p.position, CGPoint(x: 1, y: 0))
    }
}

final class KeyTests: XCTestCase {
    func testLatch() {
        var l = ModifierLatch()
        XCTAssertEqual(l.tap(.control), [KeyStroke(0xE0, true)])
        XCTAssertEqual(l.used(), [KeyStroke(0xE0, false)])
        _ = l.tap(.shift)
        XCTAssertEqual(l.tap(.shift), [])
        XCTAssertEqual(l[.shift], .locked)
        XCTAssertEqual(l.used(), [])
        XCTAssertEqual(l.tap(.shift), [KeyStroke(0xE1, false)])
        _ = l.tap(.option); _ = l.tap(.command)
        XCTAssertEqual(l.releaseAll(), [KeyStroke(0xE2, false), KeyStroke(0xE3, false)])
        XCTAssertFalse(l.isActive)
    }

    func testTypedText() {
        XCTAssertEqual(TypedText.strokes(for: "a"), [KeyStroke(0x04, true), KeyStroke(0x04, false)])
        XCTAssertEqual(TypedText.strokes(for: "?"), [KeyStroke(0xE1, true), KeyStroke(0x38, true), KeyStroke(0x38, false), KeyStroke(0xE1, false)])
        XCTAssertEqual(TypedText.strokes(for: "0")?.first?.usage, 0x27)
        XCTAssertEqual(TypedText.strokes(for: "\u{2019}")?.first?.usage, 0x34)
        XCTAssertNil(TypedText.strokes(for: "ß"))
        XCTAssertEqual(SessionControls(mode: .direct).type("aé字b"), ["é", "字"])
        // Every printable ASCII character has a key.
        for b in UInt8(0x20)...0x7E { XCTAssertNotNil(TypedText.strokes(for: Character(UnicodeScalar(b))), "\(b)") }
    }

    func testTextForAHostThatTakesIt() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.takesText = true
        XCTAssertEqual(c.type("Grüße 字\n👩‍💻"), [])
        XCTAssertEqual(sent, [.text("Grüße 字"), .key(0x28, down: true), .key(0x28, down: false), .text("👩‍💻")])
        // Ctrl+C is keys, and Ctrl+ß is nothing.
        sent = []
        c.tapModifier(.control)
        XCTAssertEqual(c.type("ß"), ["ß"])
        XCTAssertEqual(c.type("c"), [])
        XCTAssertEqual(sent, [.key(0xE0, down: true), .key(0x06, down: true), .key(0x06, down: false), .key(0xE0, down: false)])
        // Shift goes with the next letter, then it is up again.
        sent = []
        c.tapModifier(.shift)
        XCTAssertEqual(c.type("ab"), [])
        XCTAssertEqual(sent, [.key(0xE1, down: true), .key(0x04, down: true), .key(0x04, down: false), .key(0xE1, down: false), .text("b")])
    }

    func testOneShotShortcutEndsWithinAnInsertion() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.takesText = true
        c.tapModifier(.control)
        XCTAssertEqual(c.type("cé字👩‍💻\r\n\t!"), [])
        XCTAssertEqual(sent, [
            .key(0xE0, down: true), .key(Key.c, down: true), .key(Key.c, down: false), .key(0xE0, down: false),
            .text("é字👩‍💻"), .key(Key.enter, down: true), .key(Key.enter, down: false),
            .key(Key.tab, down: true), .key(Key.tab, down: false), .text("!")
        ])
        sent = []
        c.tapModifier(.shift)
        XCTAssertEqual(c.type("字a"), [])
        XCTAssertEqual(sent, [.key(0xE1, down: true), .text("字"), .key(0xE1, down: false), .text("a")])
    }

    func testLockedShiftSurvivesShiftedPunctuation() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.tapModifier(.shift)
        c.tapModifier(.shift)
        XCTAssertEqual(c.type("?a"), [])
        XCTAssertEqual(c.latch[.shift], .locked)
        c.releaseModifiers()
        XCTAssertEqual(sent, [
            .key(0xE1, down: true), .key(0x38, down: true), .key(0x38, down: false),
            .key(Key.a, down: true), .key(Key.a, down: false), .key(0xE1, down: false)
        ])
    }

    func testInputTextIsOnlyText() {
        let long = String(repeating: "👩‍👩‍👧‍👦字", count: 40)
        let pieces = InputText.pieces("a\n" + long + "\u{F700}")
        XCTAssertEqual(pieces.map(\.string).joined(), "a" + long)
        XCTAssertTrue(pieces.allSatisfy { $0.string.utf8.count <= 256 && !$0.string.hasPrefix("\u{200D}") })
        for bad in ["", "a\n", "\t", "\u{1B}", "\u{85}", "\u{2028}", "\u{F700}", String(repeating: "a", count: 257)] { XCTAssertNil(InputText(bad)) }
        for raw in [[0xC3], [0xFF], [0xED, 0xA0, 0x80], [0xC0, 0x80]] as [[UInt8]] {
            XCTAssertThrowsError(try ClientMessage.decode(Data([0x19, 2, UInt8(raw.count), 0] + raw)))
        }
        let m = ClientMessage.keyExtra(.text(InputText("ßé字👩‍💻")!))
        XCTAssertEqual(m.encoded, Data(hex: "19021200c39fc3a9e5ad97f09f91a9e2808df09f92bb"))
        XCTAssertEqual(try ClientMessage.decode(m.encoded).encoded, m.encoded)
        var said = "\(ClientMessage.keyExtra(.text(InputText("secret")!)))"
        dump(ClientMessage.keyExtra(.text(InputText("secret")!)), to: &said)
        XCTAssertFalse(said.contains("secret"), said)
        XCTAssertEqual(TextInput.events("ab👩‍👩‍👧‍👦👩‍👩‍👧‍👦字").map { String(decoding: $0, as: UTF16.self) }, ["ab👩‍👩‍👧‍👦", "👩‍👩‍👧‍👦字"])
        let huge = "e" + String(repeating: "\u{301}", count: 50)
        XCTAssertTrue(TextInput.events(huge).allSatisfy { $0.count <= 20 } && TextInput.events(huge).flatMap { $0 } == Array(huge.utf16))
    }

    func testHardwareKeyKeepsItsMapping() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.host = .windows
        c.hardwareKey(0xE3, down: true)
        c.host = .mac
        c.hardwareKey(0xE3, down: false)
        XCTAssertEqual(sent, [.key(0xE0, down: true), .key(0xE0, down: false)])
    }

    func testHardwareChordsAndDisconnect() {
        let keys: [UInt16] = [Key.c, 0xE7, Key.a, 0xE1]
        XCTAssertEqual(HardwareKeys.ordered(keys, down: true), [0xE7, 0xE1, Key.c, Key.a])
        XCTAssertEqual(HardwareKeys.ordered(keys, down: false), [Key.c, Key.a, 0xE7, 0xE1])
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.host = .windows
        c.hardwareKey(0xE7, down: true)
        c.hardwareKey(Key.c, down: true, 1)
        c.hardwareKey(Key.c, down: true, 1.1)
        c.releaseHardwareKeys()
        c.frame(2)
        XCTAssertFalse(c.needsFrames)
        XCTAssertEqual(sent, [.key(0xE4, down: true), .key(Key.c, down: true), .key(Key.c, down: false), .key(0xE4, down: false)])
        c.tapModifier(.shift)
        c.hardwareKey(Key.c, down: false)
        XCTAssertEqual(c.latch[.shift], .once)
        XCTAssertEqual(sent.count, 5)
        for key in [Key.capsLock, Key.numLock, Key.scrollLock] {
            c.hardwareKey(key, down: true)
            XCTAssertFalse(c.needsFrames)
            c.hardwareKey(key, down: false)
        }
    }

    func testPhysicalAndOnScreenModifiersShareTheSameKey() {
        let m = HeldModifiers()
        let c = SessionControls(mode: .direct, modifiers: m), other = SessionControls(mode: .direct, modifiers: m)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        other.send = c.send
        c.host = .windows
        other.takesText = true
        c.hardwareKey(0xE3, down: true)
        other.tapModifier(.control)
        other.press(KeyStroke.chord([0xE0], Key.c))
        XCTAssertEqual(other.type("a"), [])
        c.hardwareKey(0xE3, down: false)
        XCTAssertEqual(other.type("é"), [])
        XCTAssertEqual(sent, [
            .key(0xE0, down: true), .key(Key.c, down: true), .key(Key.c, down: false),
            .key(Key.a, down: true), .key(Key.a, down: false), .key(0xE0, down: false), .text("é")
        ])
        sent = []
        other.tapModifier(.control)
        c.hardwareKey(0xE3, down: true)
        c.hardwareKey(0xE3, down: false)
        other.releaseModifiers()
        XCTAssertEqual(sent, [.key(0xE0, down: true), .key(0xE0, down: false)])
        c.hardwareKey(0xE7, down: true)
        XCTAssertEqual(other.type("字"), ["字"])
        c.hardwareKey(Key.a, down: true, 1)
        other.releaseAll()
        XCTAssertFalse(c.needsFrames)
    }

    func testHeldHardwareKeyRepeats() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.hardwareKey(0x04, down: true, 1)
        XCTAssertTrue(c.needsFrames)
        c.frame(1.3)
        XCTAssertEqual(sent.count, 1)
        c.frame(1.41)
        c.frame(1.42)
        c.frame(1.46)
        XCTAssertEqual(sent, Array(repeating: .key(0x04, down: true), count: 3))
        c.hardwareKey(0x04, down: false, 1.47)
        XCTAssertFalse(c.needsFrames)
        c.hardwareKey(0xE1, down: true, 2)
        XCTAssertFalse(c.needsFrames, "Shift doesn't repeat")
        c.hardwareKey(0x05, down: true, 2)
        c.releaseAll()
        XCTAssertFalse(c.needsFrames)
    }

    func testLatchedKeyAppliesToAClick() {
        let c = SessionControls(mode: .direct)
        c.setBounds(CGRect(x: 0, y: 0, width: 100, height: 100))
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.tapModifier(.shift)
        c.began([.init(id: 1, point: CGPoint(x: 50, y: 50))], 0)
        c.ended([1], 0.1)
        XCTAssertEqual(sent, [.key(0xE1, down: true), .move(x: 0.5, y: 0.5), .button(0, down: true), .button(0, down: false), .key(0xE1, down: false)])
    }

    func testChangingModesEndsATrackpadClickOnce() {
        let c = SessionControls(mode: .trackpad)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.tapModifier(.shift)
        c.began([.init(id: 1, point: .zero)], 1)
        c.ended([1], 1.05)
        XCTAssertEqual(sent.last, .button(0, down: true))
        XCTAssertTrue(c.needsFrames, "the tap can still become a drag")

        sent = []
        c.setMode(.direct)
        XCTAssertFalse(c.needsFrames)
        c.frame(2)
        XCTAssertEqual(sent, [.button(0, down: false), .key(0xE1, down: false)])
        XCTAssertFalse(c.latch.isActive)
    }

    func testReleaseAllStopsRepeatsAndForgetsHeldButtons() {
        let c = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        c.send = { sent.append($0) }
        c.tapModifier(.control)
        c.tapModifier(.control)
        c.hardwareKey(Key.a, down: true, 1)
        c.mouse(buttons: 1)
        XCTAssertEqual(c.latch[.control], .locked)
        XCTAssertTrue(c.needsFrames)

        sent = []
        c.releaseAll()
        c.frame(2)
        XCTAssertEqual(sent, [.releaseAll])
        XCTAssertFalse(c.needsFrames)
        XCTAssertFalse(c.latch.isActive)

        // The button went up while the app was away. Its next press must get through.
        c.mouse(buttons: 1)
        c.mouse(buttons: 0)
        XCTAssertEqual(sent, [.releaseAll, .button(0, down: true), .button(0, down: false)])
    }

    func testMouseButtons() {
        let c = MouseButtons.changes(from: 0b1, to: 0b10)
        XCTAssertEqual(c.map(\.button), [0, 1])
        XCTAssertEqual(c.map(\.down), [false, true])
    }

    func testShortcutsReleaseAll() {
        for h in HostType.allCases {
            for s in KeyNames.shortcuts(h) {
                var down = Set<UInt16>()
                for k in s.strokes { if k.down { down.insert(k.usage) } else { XCTAssertNotNil(down.remove(k.usage)) } }
                XCTAssertTrue(down.isEmpty, s.title)
            }
            XCTAssertEqual(Set(KeyNames.shortcuts(h).map(\.id)).count, KeyNames.shortcuts(h).count)
        }
    }
}

final class VideoFrameTests: XCTestCase {
    func testStartCodesAmongPayloadBytes() {
        // False candidates right before and after a start code, an empty unit, and a sliced network record.
        let data = Data([9, 9, 0, 0, 1, 0x26, 1, 0, 0, 3, 1, 0, 0, 1, 0, 0, 0, 1, 1, 1, 1, 0, 0])
        XCTAssertEqual(AnnexB.nalRanges(data.dropFirst(2)), [3..<9, 16..<21])
    }
}

final class PictureSizeTests: XCTestCase {
    func testLimitSurvivesZoomScreenChangesAndReconnect() {
        var p = PictureSize(pixels: CGSize(width: 3840, height: 2160), resolution: .max1920)
        XCTAssertTrue(p.request == (1920, 1080))
        p.setDisplay(pixelWidth: 5120, now: 0)
        p.setZoom(4, now: 1)
        XCTAssertTrue(p.request == (1920, 1080))
        p.setScreen(CGSize(width: 2048, height: 2732))
        XCTAssertTrue(p.request == (1920, 1438))
        p.reset()
        XCTAssertTrue(p.request == (1820, 1364))
        p.setDisplay(pixelWidth: 5120, now: 2)
        XCTAssertTrue(p.request == (1920, 1438))
    }

    func testStartsWithTwoThirds() {
        let p = PictureSize(pixels: CGSize(width: 1179, height: 2556))
        XCTAssertTrue(p.request == (1704, 786))
    }

    func testDisplayMadeForThisDevice() {
        var p = PictureSize(pixels: CGSize(width: 1179, height: 2556))
        p.setDisplay(pixelWidth: 1704, now: 0)
        p.setZoom(4, now: 1)
        XCTAssertTrue(p.request == (1704, 786), "it must not grow by itself")
    }

    func testMorePixelsWithTheZoomAndBack() {
        var p = PictureSize(pixels: CGSize(width: 1179, height: 2556))
        p.setDisplay(pixelWidth: 3840, now: 0)
        XCTAssertTrue(p.request == (2556, 1178), "\(p.request)")
        p.setZoom(2, now: 1)
        XCTAssertEqual(p.request.w, 3840)
        p.setZoom(1, now: 2)
        XCTAssertEqual(p.request.w, 3840)
        p.tick(11)
        XCTAssertEqual(p.request.w, 3840)
        p.tick(12.1)
        XCTAssertEqual(p.request.w, 2556)
        p.setDisplay(pixelWidth: 1920, now: 13)
        XCTAssertEqual(p.request.w, 1920, "never more than the display has")
    }
}

final class ComputerTests: XCTestCase {
    private func store() -> ComputerStore {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("glide-\(UUID().uuidString)")
        addTeardownBlock { try? FileManager.default.removeItem(at: folder) }
        return ComputerStore(directory: folder)
    }

    func testDraft() throws {
        XCTAssertEqual(ComputerDraft(address: "studio.local").target?.portGiven, false)
        XCTAssertEqual(ComputerDraft(address: "10.0.0.5:9").target?.port, 9)
        for bad in ["", "  ", "a b", "http://x", "x:0", "x:99999"] { XCTAssertNil(ComputerDraft(address: bad).target, bad) }
        let c = try XCTUnwrap(ComputerDraft(name: " ", address: " box ").saved())
        XCTAssertEqual([c.name, c.address], ["box", "box"], "no port that nobody typed")
        XCTAssertNil(c.system)
        XCTAssertEqual(try XCTUnwrap(ComputerDraft(address: "box:7422").saved()).system, .linux)
        XCTAssertEqual(try XCTUnwrap(ComputerDraft(address: "box:7420").saved()).kind, .mac)
        // Only a new address changes what is known about the computer.
        var old = SavedConnection(name: "Studio", platform: "mac", address: "studio.local", system: .mac)
        old = try XCTUnwrap(ComputerDraft(name: "Desk", address: "studio.local").saved(old))
        XCTAssertEqual(old, SavedConnection(id: old.id, name: "Desk", platform: "mac", address: "studio.local", system: .mac))
        old = try XCTUnwrap(ComputerDraft(name: "Desk", address: "studio-2.local").saved(old))
        XCTAssertNil(old.system)
    }

    func testAddressFeedback() {
        XCTAssertNil(ComputerDraft(address: "  ").addressIssue)
        for bad in ["http://studio.local", "person@studio", "a b", "box:0", "box:65536", "box:12:34", "192.168.1.300", "[::1", "[box]:80", "::1%", "::1\0abc"] {
            let d = ComputerDraft(address: bad)
            XCTAssertNil(d.saved(), bad)
            XCTAssertNotNil(d.addressIssue, bad)
        }
        for good in [" studio.local ", "box:65535", "192.168.1.50", "::1", "[2001:db8::1]:7420", "fe80::1%en0"] {
            let d = ComputerDraft(address: good)
            XCTAssertNotNil(d.saved(), good)
            XCTAssertNil(d.addressIssue, good)
        }
    }

    func testRemovingForgetsTheKeyUnlessAnotherEntryHasIt() throws {
        let s = store()
        let a = try XCTUnwrap(ComputerDraft(name: "A", address: "box").saved()), b = try XCTUnwrap(ComputerDraft(name: "B", address: "box").saved())
        XCTAssertNil(s.save(a)); XCTAssertNil(s.save(b))
        let t = try XCTUnwrap(a.target)
        XCTAssertNil(s.update { $0.pin(t, key: Curve25519.KeyAgreement.PrivateKey().publicKey.rawRepresentation, name: "Box", at: Date()) })
        XCTAssertNil(s.remove(id: a.id))
        XCTAssertNotNil(try s.load().pinnedKey(for: t))
        XCTAssertNil(s.remove(id: b.id))
        XCTAssertNil(try s.load().pinnedKey(for: t))
        XCTAssertTrue(try s.load().connections.isEmpty)
    }

    func testAddingTwiceKeepsOneEntryAndItsKey() throws {
        let s = store()
        let first = try s.add(XCTUnwrap(ComputerDraft(name: "Studio", address: "box:7420").saved())).get(), t = try XCTUnwrap(first.target)
        XCTAssertNil(s.update { $0.pin(t, key: Curve25519.KeyAgreement.PrivateKey().publicKey.rawRepresentation, name: "Box", at: Date()) })
        let again = try s.add(XCTUnwrap(ComputerDraft(address: "BOX").saved())).get()
        XCTAssertEqual(again.id, first.id)
        XCTAssertEqual(again.name, "Studio", "no name was typed, so the old one stays")
        XCTAssertEqual(try s.add(XCTUnwrap(ComputerDraft(name: "Desk", address: "box:7420").saved())).get().name, "Desk")
        XCTAssertEqual(try s.load().connections.count, 1)
        XCTAssertNotNil(try s.load().pinnedKey(for: t))
        _ = try s.add(XCTUnwrap(ComputerDraft(address: "box:7422").saved())).get()
        XCTAssertEqual(try s.load().connections.count, 2, "another port is another computer")
        _ = try s.add(XCTUnwrap(ComputerDraft(address: "box").saved())).get()
        XCTAssertEqual(try s.load().connections.count, 3, "either of them, or a third one")
    }

    func testAnAnnouncementNeverChangesASavedComputer() throws {
        let s = store()
        let mine = try s.add(XCTUnwrap(ComputerDraft(name: "Studio", address: "box.local:7420").saved())).get(), before = try s.load().connections
        var n = NearbyList()
        n.add(name: "Bank PC", host: "BOX.local.", port: 7420)
        XCTAssertEqual(try s.add(XCTUnwrap(n.found[0].draft.saved()), announced: true).get(), mine, "it connects with the saved entry")
        XCTAssertEqual(try s.load().connections, before)
        n.add(name: "New", host: "new.local.", port: 7420)
        XCTAssertEqual(try s.add(XCTUnwrap(n.found[1].draft.saved()), announced: true).get().name, "New")
        XCTAssertEqual(try s.load().connections.count, 2)
    }

    func testNearbyChoosesTheAnnouncedPortAmongSeveralSavedAddresses() throws {
        let s = store()
        let mac = try s.add(XCTUnwrap(ComputerDraft(name: "Mac", address: "box.local:7420").saved())).get()
        let linux = try s.add(XCTUnwrap(ComputerDraft(name: "Linux", address: "box.local:7422").saved())).get()
        let unknown = try s.add(XCTUnwrap(ComputerDraft(address: "box.local").saved())).get()
        var nearby = NearbyList()
        nearby.add(name: "Someone", host: "BOX.local.", port: 7422)
        let announced = try XCTUnwrap(nearby.found.first?.draft.saved())
        XCTAssertEqual(try s.add(announced, announced: true).get(), linux)
        XCTAssertEqual(try s.load().connections, [mac, linux, unknown])
    }

    func testNearbyAfterAnUnsuccessfulFirstAttempt() throws {
        let s = store()
        let mine = try s.add(XCTUnwrap(ComputerDraft(name: "Desk", address: "box.local").saved())).get()
        var nearby = NearbyList()
        nearby.add(name: "Office", host: "BOX.local.", port: 7420)
        let found = try XCTUnwrap(nearby.readyToPair(in: s.load()).first)
        XCTAssertEqual(try s.add(XCTUnwrap(found.draft.saved()), announced: true).get(), mine)
        XCTAssertEqual(try s.load().connections, [mine])
        // The saved address without a port won't try a custom one.
        nearby.add(name: "Other", host: "box.local.", port: 9000)
        let other = try s.add(XCTUnwrap(nearby.found[1].draft.saved()), announced: true).get()
        XCTAssertNotEqual(other.id, mine.id)
        let t = try XCTUnwrap(mine.target)
        XCTAssertFalse(try t.destination(in: s.load(), announcedPort: nil).portGiven)
        XCTAssertEqual(try t.destination(in: s.load(), announcedPort: found.port).port, 7420)
        XCTAssertEqual(try other.target?.destination(in: s.load(), announcedPort: found.port).port, 9000)
        XCTAssertNil(s.update { $0.pin(t, key: Curve25519.KeyAgreement.PrivateKey().publicKey.rawRepresentation, name: "Desk", at: Date(), port: 7420) })
        XCTAssertEqual(try t.destination(in: s.load(), announcedPort: 7422).port, 7420, "the pin wins")
        XCTAssertEqual(try nearby.readyToPair(in: s.load()).map(\.name), ["Other"])
        XCTAssertNil(s.update { _ = $0.forget(t) })
        XCTAssertEqual(try nearby.readyToPair(in: s.load()), nearby.found)
    }

    func testNearby() throws {
        var n = NearbyList()
        n.add(name: "Studio Mac", host: "studio.local.", port: 7420)
        n.add(name: "Box", host: "box.local.", port: 7422)
        n.add(name: "Odd", host: "odd.local.", port: 9000)
        XCTAssertEqual(n.found.map(\.system), [.mac, .linux, nil])
        let d = n.found[0].draft
        XCTAssertEqual(d, ComputerDraft(name: "Studio Mac", address: "studio.local:7420"))
        XCTAssertEqual(d.target?.display, "studio.local:7420")
        XCTAssertNil(n.found[2].draft.saved()?.system)
        n.add(name: "Box", host: "box-2.local.", port: 7422)
        XCTAssertEqual(n.found.count, 3, "announced again, not twice")
        XCTAssertEqual(n.found[1].host, "box-2.local")
        n.remove(name: "Box")
        XCTAssertEqual(n.found.map(\.id), ["Studio Mac", "Odd"])
        // Anybody in the network can announce anything.
        n = NearbyList()
        for (h, p) in [(nil, 7420), ("", 7420), (".", 7420), ("a b", 7420), ("http://x", 7420), ("x", 0), ("x", -1), ("x", 70000)] { n.add(name: "x", host: h, port: p) }
        XCTAssertTrue(n.found.isEmpty, "\(n.found)")
        n.add(name: "\u{1b}[2J\n\u{202e}", host: "x.local", port: 7420)
        XCTAssertEqual(n.found.first?.name.contains(where: \.isNewline), false)
        XCTAssertEqual(n.found.first?.name.unicodeScalars.contains { $0.value < 32 || $0.value == 0x202E }, false)
        XCTAssertFalse(n.found[0].name.isEmpty)
        for i in 0..<100 { n.add(name: String(repeating: "n", count: 200) + "\(i)", host: "x\(i).local", port: 7420) }
        XCTAssertEqual(n.found.count, NearbyList.most)
        XCTAssertTrue(n.found.allSatisfy { $0.name.count <= 64 })
    }

    func testNearbyIsNeitherThisComputerNorOneThatIsSaved() {
        var n = NearbyList(own: "Studio.local")
        n.add(name: "Studio", host: "studio.local.", port: 7420)
        XCTAssertTrue(n.found.isEmpty, "this one")
        n.add(name: "PC", host: "Gaming-PC.local.", port: 7421)
        func saved(_ address: String, pin: PinnedHostEntry? = nil) -> String? {
            var c = ViewerConfig(connections: [SavedConnection(name: "Mine", address: address)])
            if let pin, let t = c.connections[0].target { c.pinnedHosts[t.pinKey] = pin }
            return n.found[0].saved(in: c)
        }
        XCTAssertEqual(saved("gaming-pc.local"), "Mine")
        XCTAssertEqual(saved("gaming-pc.local:7421"), "Mine")
        XCTAssertNil(saved("gaming-pc.local:7422"), "another Glide there")
        XCTAssertNil(saved("192.168.1.20"))
        var pin = PinnedHostEntry(key: String(repeating: "0", count: 64), name: "PC", paired: "")
        pin.networkNames = ["gaming-pc.local"]
        XCTAssertEqual(saved("192.168.1.20", pin: pin), "Mine", "the name it had the last time")
        pin.port = 7422
        XCTAssertNil(saved("192.168.1.20", pin: pin))
    }

    func testNetworkWatch() {
        var w = NetworkWatch()
        XCTAssertEqual(w.step(online: true, ways: ["wifi"]), .none, "the first report")
        XCTAssertEqual(w.step(online: true, ways: ["wifi"]), .none)
        XCTAssertEqual(w.step(online: true, ways: ["cellular"]), .usable)
        XCTAssertEqual(w.step(online: false, ways: []), .lost)
        XCTAssertEqual(w.step(online: false, ways: []), .none)
        XCTAssertEqual(w.step(online: true, ways: ["wifi"]), .usable)
        let home = [WakeNetwork(ip: IPv4("192.168.1.2")!, prefix: 24, name: "en0")]
        let away = [WakeNetwork(ip: IPv4("192.168.2.2")!, prefix: 24, name: "en0")]
        w = NetworkWatch()
        XCTAssertEqual(w.step(online: true, ways: ["en0"], networks: home), .none)
        XCTAssertEqual(w.step(online: true, ways: ["en0"], networks: away), .usable)
        XCTAssertEqual(w.step(online: true, ways: ["en0"], networks: away), .none)
        w = NetworkWatch()
        XCTAssertEqual(w.step(online: false, ways: []), .lost)
    }

    func testWords() {
        let w = DeviceWords(device: "iPad")
        for code in [AuthCode.unknownViewer, .pairingClosed, .declined, .timeout, .busy] {
            XCTAssertFalse(w.fit(ViewerStatusText.authResult(code, host: "Box", type: .windows)).lowercased().contains("this mac"))
        }
        XCTAssertFalse(w.fit(ViewerStatusText.refused(status: GlideHandshake.statusRateLimited, version: 2, host: "Box")).contains("Mac"))
        // A PC and a Linux computer show no digits to compare: they ask for them.
        for t in [HostType.windows, .linux] {
            XCTAssertEqual(w.pairing("Box", type: t).title, "Type these digits on Box. Were they accepted?")
            XCTAssertEqual(w.pairing("Box", type: t).yes, "Yes, accepted")
            XCTAssertTrue(w.pairingWaits(for: t).contains("Waiting"))
            XCTAssertFalse(w.pairingWaits(for: t).contains("type"))
            XCTAssertTrue(w.start(on: t).last!.text.contains("type six digits there"))
        }
        XCTAssertEqual(w.pairing("Box", type: .mac).title, "Does Box show these digits?")
        XCTAssertFalse(w.pairingWaits(for: .mac).contains("type"))
        XCTAssertTrue(w.start(on: .mac).last!.text.contains("compare"))
        // The other computer's own names for it, and what else keeps this one out.
        let steps = { (t: HostType) in w.start(on: t).map(\.text).joined(separator: "\n") }
        XCTAssertTrue(steps(.mac).contains("Settings → This Computer") && steps(.mac).contains("Pair New Viewer…") && steps(.mac).contains("two permissions"))
        XCTAssertTrue(steps(.windows).contains("Pair a computer") && steps(.windows).contains("firewall") && steps(.windows).contains("Repair"))
        XCTAssertTrue(steps(.linux).contains("Pair a computer") && steps(.linux).contains("Allow Glide…") && steps(.linux).contains("glide host pair"))
        // Not known yet: both.
        let both = w.pairing("Box", type: .unknown).title
        XCTAssertTrue(both.contains("Type these digits") && both.contains("shows the same"))
    }

    func testALongPressIsNoTap() {
        var p = PressLength()
        XCTAssertTrue(p.isTap(at: 5), "VoiceOver presses nothing")
        p.press(true, at: 10)
        XCTAssertTrue(p.isTap(at: 10.2))
        XCTAssertFalse(p.isTap(at: 11.2), "the button acts before it says that it was let go")
        p.press(false, at: 11.2)
        XCTAssertFalse(p.isTap(at: 11.3), "or after it")
        p.forget()
        XCTAssertTrue(p.isTap(at: 20), "the next one starts anew")
        p.press(true, at: 30)
        p.forget()
        XCTAssertFalse(p.isTap(at: 31.5), "pressed again before the last one was forgotten")
    }

    func testThePageSaysTheLikelyCause() {
        let w = DeviceWords(device: "iPhone"), target = ViewerTarget(host: "10.0.0.5", port: 7420)
        var s = LinkState()
        s.label = "Studio Mac"
        XCTAssertNil(w.page(s))
        s.overlay.busy(title: SessionCardText.connecting(s.label))
        XCTAssertEqual(w.page(s), PageWords(title: "Studio Mac", detail: "Connecting…"))
        s.trouble = .pairingClosed
        for h in HostType.allCases {
            s.host = h
            let p = w.page(s)
            XCTAssertEqual(p?.title, "Start pairing on Studio Mac")
            XCTAssertEqual(p?.action, .tryNow)
            XCTAssertTrue(p!.detail.contains(h == .mac ? "Pair New Viewer" : "Pair a computer"))
            XCTAssertTrue(p!.detail.contains("automatically"))
        }
        s.trouble = .silent
        XCTAssertEqual(w.page(s)?.title, "Studio Mac doesn’t answer", "also during the next attempt")
        XCTAssertTrue(w.page(s)!.detail.contains("asleep"))
        s.hasStreamed = true
        XCTAssertEqual(w.page(s)?.title, "Studio Mac stopped answering")
        // Asleep only when nothing answers at all, and trying again is no way around another key.
        for t in [Trouble.refused, .mute, .closed, .offline, .keptOut, .otherKey("x"), .otherDigits, .other("y")] {
            s.trouble = t
            XCTAssertFalse(w.page(s)!.detail.contains("asleep"), "\(t)")
        }
        s.trouble = .otherKey("x")
        XCTAssertEqual(w.page(s)?.action, .pairAgain)
        XCTAssertEqual(w.help(s, target: target).map(\.text), ["x"])
        s.trouble = .silent
        for h in HostType.allCases {
            s.host = h
            let all = w.help(s, target: target).map(\.text).joined()
            XCTAssertTrue(all.contains("your VPN") && all.contains("10.0.0.5"))
            XCTAssertEqual(all.contains("Windows"), h == .windows)
            XCTAssertEqual(all.contains("glide host"), h == .linux || h == .unknown)
        }
        s.overlay.streamStarted()
        XCTAssertNil(w.page(s))
        s.overlay.hostScreenChanged(HostScreenState(screen: .adminPrompt, access: []), on: .windows)
        XCTAssertNil(w.page(s)?.action)
        XCTAssertTrue(w.page(s)!.title.contains("administrator"))
    }

    func testTheHandle() {
        let room = CGSize(width: 390, height: 760)
        var h = EdgeHandle(isRight: true, y: 0.7)
        XCTAssertEqual(h.drag(dx: -3, dy: 3), nil)
        XCTAssertEqual(h.drag(dx: -20, dy: 6), .pull)
        XCTAssertEqual(h.drag(dx: -6, dy: 20), .move)
        XCTAssertEqual(h.drag(dx: 20, dy: 6), .move, "toward the edge it isn't pulled")
        let c = h.center(EdgeHandle.touch, in: room)
        XCTAssertEqual(c.x, 390 - 22)
        XCTAssertEqual(c.y, 532, accuracy: 0.01)
        h.drop(at: CGPoint(x: 100, y: 2000), in: room)
        XCTAssertEqual(h, EdgeHandle(isRight: false, y: 1))
        XCTAssertEqual(h.drag(dx: 20, dy: 6), .pull)
        // Also something large is inside, and with too little room in the middle.
        XCTAssertEqual(h.center(CGSize(width: 48, height: 260), in: room).y, 630)
        XCTAssertEqual(h.center(CGSize(width: 48, height: 260), in: CGSize(width: 390, height: 100)).y, 50)
        XCTAssertEqual(EdgeHandle(isRight: true, y: .nan).y, 0.5)
    }

    func testHintsForWhatIsHeld() {
        var l = ModifierLatch()
        XCTAssertTrue(KeyNames.hints(.mac, l).isEmpty)
        _ = l.tap(.command)
        let mac = KeyNames.hints(.mac, l)
        XCTAssertEqual(mac.first, NamedKeys("Tab", "Switch apps", KeyStroke.chord([], Key.tab)))
        XCTAssertEqual(mac.first { $0.spoken == "Lock screen" }?.title, "⌃Q")
        XCTAssertEqual(mac.first { $0.spoken == "Lock screen" }?.strokes, KeyStroke.chord([0xE0], 0x14))
        XCTAssertEqual(mac.first { $0.spoken == "Copy" }?.title, "C")
        XCTAssertNil(mac.first { $0.spoken == "Mission Control" })
        _ = l.tap(.shift)
        XCTAssertEqual(KeyNames.hints(.mac, l).map(\.spoken), ["Screenshot"])
        var pc = ModifierLatch()
        _ = pc.tap(.control)
        XCTAssertEqual(KeyNames.hints(.windows, pc).first { $0.spoken == "Task Manager" }?.title, "Shift+Esc")
        XCTAssertEqual(KeyNames.hints(.windows, pc).first { $0.spoken == "Undo" }?.title, "Z")
        var win = ModifierLatch()
        _ = win.tap(.command)
        // The key alone opens the start menu; held, it needs another one.
        XCTAssertNil(KeyNames.hints(.windows, win).first { $0.spoken == "Start menu" })
    }

    func testWordEditingHintsUseTheHostsModifier() {
        for host in HostType.allCases {
            var l = ModifierLatch()
            _ = l.tap(host == .mac ? .option : .control)
            let hints = KeyNames.hints(host, l)
            XCTAssertEqual(hints.first { $0.spoken == "Previous word" }?.strokes, KeyStroke.chord([], Key.left))
            XCTAssertEqual(hints.first { $0.spoken == "Next word" }?.strokes, KeyStroke.chord([], Key.right))
            XCTAssertEqual(hints.first { $0.spoken == "Delete previous word" }?.strokes, KeyStroke.chord([], Key.backspace))
        }
    }
}

/// A tap clicks under the finger; right after the pointer was moved, at the pointer.
final class PointerModeTests: XCTestCase {
    private func t(_ x: CGFloat, _ y: CGFloat = 100, id: Int = 1) -> [TouchEngine.Touch] { [.init(id: id, point: CGPoint(x: x, y: y))] }
    private let click: [TouchAction] = [.button(0, down: true), .button(0, down: false)]

    private func moved() -> TouchEngine {
        var e = TouchEngine(mode: .pointer)
        _ = e.began(t(100), 0)
        let out = e.moved(t(160), 0.1)
        XCTAssertEqual(out, [.moveBy(dx: 60, dy: 0, seconds: 0.1)], "nothing is pressed or scrolled")
        XCTAssertTrue(e.isAiming(0.1))
        XCTAssertEqual(e.ended([1], 0.2), [])
        return e
    }

    func testATapIsUnderTheFinger() {
        var e = TouchEngine(mode: .pointer)
        _ = e.began(t(100), 0)
        XCTAssertEqual(e.ended([1], 0.1), [.pointTo(CGPoint(x: 100, y: 100))] + click)
        XCTAssertFalse(e.isAiming(0.2))
    }

    func testRightAfterMovingItIsAtThePointer() {
        var e = moved()
        XCTAssertTrue(e.isAiming(2.1))
        XCTAssertFalse(e.isAiming(2.3))
        _ = e.began(t(300), 1)
        XCTAssertEqual(e.ended([1], 1.1) + e.tick(2), click)
        // Again, a little later: still there.
        XCTAssertTrue(e.isAiming(3))
        _ = e.began(t(300), 3)
        XCTAssertEqual(e.ended([1], 3.1) + e.tick(4), click)
    }

    /// The ring decides when the finger comes down, not when it leaves.
    func testTheRingCountsWhenTheFingerComesDown() {
        var e = moved()
        _ = e.began(t(300), 2.1)
        XCTAssertTrue(e.isAiming(2.35), "the ring stays while the finger is down")
        XCTAssertEqual(e.ended([1], 2.35) + e.tick(3), click)
        var late = moved()
        _ = late.began(t(300), 2.3)
        XCTAssertEqual(late.ended([1], 2.4), [.pointTo(CGPoint(x: 300, y: 100))] + click)
    }

    func testDragsFromTheFingerOrThePointer() {
        var e = TouchEngine(mode: .pointer)
        _ = e.began(t(100), 0)
        _ = e.tick(0.5)
        XCTAssertEqual(e.moved(t(150), 0.6), [.pointTo(CGPoint(x: 100, y: 100)), .button(0, down: true), .pointTo(CGPoint(x: 150, y: 100))])
        XCTAssertEqual(e.ended([1], 0.7), [.button(0, down: false)])
        XCTAssertFalse(e.isAiming(0.8))
        var aimed = moved()
        _ = aimed.began(t(300), 1)
        _ = aimed.tick(1.5)
        XCTAssertEqual(aimed.moved(t(350), 1.6).first, .button(0, down: true))
        XCTAssertTrue(aimed.isPressing)
    }

    func testTheRingGoesByItself() {
        let c = SessionControls(mode: .pointer)
        c.setBounds(CGRect(x: 0, y: 0, width: 390, height: 700))
        var laid = 0
        c.onLayout = { laid += 1 }
        c.began(t(100), 0)
        c.moved(t(200), 0.1)
        c.ended([1], 0.2)
        XCTAssertTrue(c.isAiming && c.needsFrames && !c.pointerIsUnderFinger)
        laid = 0
        c.frame(2.3)
        XCTAssertFalse(c.isAiming || c.needsFrames)
        XCTAssertEqual(laid, 1)
        c.began(t(100), 3)
        c.moved(t(200), 3.1)
        c.releaseAll()
        XCTAssertFalse(c.isAiming)
    }
}

final class GestureHelpTests: XCTestCase {
    func testDirectTouchAndTrackpadExplainDifferentTargetsAndShortcuts() {
        let direct = GestureHelp(mode: .direct), pad = GestureHelp(mode: .trackpad)
        XCTAssertEqual(direct.action(for: .tap), "Click where you tap")
        XCTAssertEqual(direct.action(for: .move), "Scroll")
        XCTAssertTrue(direct.hint(for: .move)?.contains("two fingers to scroll") == true)
        XCTAssertNil(direct.hint(for: .holdAndMove))
        XCTAssertEqual(direct.action(for: .twoTap), "Right-click under the first finger")
        XCTAssertEqual(direct.action(for: .pinch), "Zoom between your fingers")
        XCTAssertEqual(pad.action(for: .tap), "Click at the pointer")
        XCTAssertTrue(pad.hint(for: .tap)?.contains("anywhere") == true)
        XCTAssertEqual(pad.action(for: .move), "Move the pointer")
        XCTAssertEqual(pad.action(for: .twoMove), "Scroll")
        XCTAssertEqual(pad.action(for: .twoTap), "Right-click at the pointer")
        XCTAssertTrue(pad.hint(for: .holdAndMove)?.contains("second tap") == true)
        XCTAssertEqual(pad.action(for: .pinch), "Zoom at the pointer")
        XCTAssertTrue(pad.hint(for: .pinch)?.contains("Let go to leave") == true)
        XCTAssertTrue(pad.controls.contains("Touch mode"))
    }

    func testOnlyTouchAndPointerExplainsTheRing() {
        for mode in TouchMode.allCases {
            let help = GestureHelp(mode: mode)
            XCTAssertEqual(help.hint(for: .tap)?.contains("ring") == true, mode == .pointer)
        }
    }

    func testMonitorOnlyOffersTrackpadGesturesUntilAnotherDisplayAppearsHere() {
        for mode in TouchMode.allCases {
            let remote = GestureHelp(mode: mode, picture: .monitor)
            XCTAssertEqual(remote.mode, .trackpad)
            XCTAssertEqual(remote.gestures, TouchGesture.allCases.filter { $0 != .pinch })
            XCTAssertTrue(remote.hint(for: .threeTap)?.contains("Keyboard button") == true)
            XCTAssertFalse(remote.controls.contains("Touch mode"))
            XCTAssertTrue(remote.controls.contains("Leave"))
            let second = GestureHelp(mode: mode, picture: .secondDisplay)
            XCTAssertEqual(second.mode, mode)
            XCTAssertTrue(second.gestures.contains(.pinch))
            XCTAssertTrue(second.hint(for: .pinch)?.contains("Let go to close") == true)
        }
    }

    /// The help says what the fingers really do.
    func testEveryLineIsTrue() {
        func did(_ g: TouchGesture, _ mode: TouchMode) -> [TouchAction] {
            var e = TouchEngine(mode: mode), out: [TouchAction] = []
            func t(_ id: Int, _ x: CGFloat, _ y: CGFloat = 100) -> TouchEngine.Touch { .init(id: id, point: CGPoint(x: x, y: y)) }
            let fingers: Int
            switch g { case .twoTap, .twoMove, .pinch: fingers = 2; case .threeTap: fingers = 3; default: fingers = 1 }
            out += e.began((1...fingers).map { t($0, CGFloat($0) * 100) }, 0)
            var end = 0.1
            if g == .hold || g == .holdAndMove { end = 0.6; out += e.tick(0.5) }
            if g == .move || g == .twoMove || g == .holdAndMove { out += e.moved((1...fingers).map { t($0, CGFloat($0) * 100, 160) }, end) }
            if g == .pinch { out += e.moved([t(1, 60), t(2, 240)], end) }
            out += e.ended(Array(1...fingers), end + 0.1)
            return out + e.tick(end + 2)
        }
        for mode in TouchMode.allCases {
            for g in TouchGesture.allCases {
                var left = false, right = false, moves = false, scrolls = false, zooms = false, keyboard = false
                for a in did(g, mode) {
                    switch a {
                    case .button(0, down: true): left = true
                    case .button(1, down: true): right = true
                    case .moveBy: moves = true
                    case .pointTo: if left { moves = true }  // direct touch: only counts with the button down
                    case .scroll: scrolls = true
                    case .zoom: zooms = true
                    case .toggleKeyboard: keyboard = true
                    default: break
                    }
                }
                let all: [(Bool, TouchGesture.Meaning)] = [(left && !moves, .click), (left && moves, .drag), (right, .rightClick), (!left && moves, .movePointer),
                                                      (scrolls, .scroll), (zooms, .zoom), (keyboard, .keyboard)]
                let got = all.filter { $0.0 }.map { $0.1 }
                XCTAssertEqual(got, [g.meaning(mode)], "\(g) \(mode)")
            }
        }
    }
}

final class SilenceTests: XCTestCase {
    func testOnlyTheOthersSilenceCounts() {
        var c = SilenceClock()
        c.start(100)
        var t = 100.0
        while t < 104 { t += 0.5; XCTAssertEqual(c.tick(t, received: nil), t - 100, accuracy: 1e-9) }
        // This app stood still for 20 s; then the answers are read.
        t += 20
        XCTAssertLessThan(c.tick(t, received: 20), 5)
        XCTAssertFalse(c.gone)
        c.heard(t)
        XCTAssertEqual(c.tick(t + 0.5, received: 0), 0.5, accuracy: 1e-9)
        // Nobody answers: noticed in time.
        var quiet = 0.0
        for i in 2...14 { quiet = c.tick(t + Double(i) * 0.5, received: Double(i - 1) * 0.5) }
        XCTAssertEqual(quiet, 7, accuracy: 1e-9)
        XCTAssertTrue(c.gone)
        // The video still arrives, but no answer: a slow line, until it takes too long.
        c.start(t)
        for i in 1...40 { quiet = c.tick(t + Double(i) * 0.5, received: 0.1) }
        XCTAssertEqual(quiet, 20, accuracy: 1e-9)
        XCTAssertFalse(c.gone)
        _ = c.tick(t + 20.5, received: 0.1)
        XCTAssertTrue(c.gone)
    }
}

final class DisplayNameTests: XCTestCase {
    func testTheSameNameTwice() {
        func d(_ id: UInt32, _ name: String) -> DisplayDescriptor { .init(id: id, width: 1920, height: 1080, pixelWidth: 1920, pixelHeight: 1080, name: name) }
        let v = ViewerDisplays(streamed: 1, selected: 0, list: [d(1, "Built-in"), d(5, "DELL"), d(6, "DELL")])
        XCTAssertEqual([1, 5, 6].map { v.shortName($0) }, ["Built-in", "DELL 1", "DELL 2"])
    }
}

final class PictureRuleTests: XCTestCase {
    private let lock = HostScreenState(screen: .lock, access: [.shown, .input])

    func testKeepsOnlyWhatTheComputerVouchesFor() {
        var r = PictureRule()
        r.shown(at: 0)
        XCTAssertNil(r.tick(at: 100), "it never said what it shows")
        XCTAssertNil(r.said(.desktop, at: 101))
        r.shown(at: 100.9)  // already in the decoder when the desktop was announced
        XCTAssertNil(r.tick(at: 102), "no picture since")
        r.shown(at: 102)
        XCTAssertEqual(r.tick(at: 103), .take)
        XCTAssertNil(r.tick(at: 120), "one at a time")
        XCTAssertNil(r.answered(pingOf: 104.9), "it may not have noticed yet")
        XCTAssertEqual(r.answered(pingOf: 105), .keep)
        XCTAssertNil(r.answered(pingOf: 106))
        XCTAssertNil(r.tick(at: 107))
        XCTAssertEqual(r.tick(at: 108), .take)
    }

    func testALockScreenThatIsNoticedLate() {
        for s in [lock, .unsure, HostScreenState(screen: .protected, access: []), HostScreenState(screen: .desktop, access: [])] {
            var r = PictureRule()
            _ = r.said(.desktop, at: 0)
            r.shown(at: 0)
            XCTAssertEqual(r.tick(at: 1), .take)
            XCTAssertEqual(r.said(s, at: 2.5), .drop, "\(s)")
            XCTAssertNil(r.answered(pingOf: 9))
            r.shown(at: 3)
            XCTAssertNil(r.tick(at: 9))
            // Back at the desktop: a picture of the lock screen may still come.
            XCTAssertNil(r.said(.desktop, at: 10))
            r.shown(at: 11.9)
            XCTAssertNil(r.tick(at: 13))
            r.shown(at: 13)
            XCTAssertEqual(r.tick(at: 13), .take)
        }
    }

    func testEveryConnectionStartsAnew() {
        var r = PictureRule()
        _ = r.said(.desktop, at: 0)
        r.shown(at: 0)
        XCTAssertEqual(r.tick(at: 1), .take)
        XCTAssertEqual(r.ended(), .drop)
        XCTAssertNil(r.answered(pingOf: 9))
        r.shown(at: 9)
        XCTAssertNil(r.tick(at: 9))
        XCTAssertNil(r.ended())
    }

    private let a = Data(repeating: 1, count: 32), b = Data(repeating: 2, count: 32)

    /// A list with an entry for each name, paired with its key, and the folder for the pictures.
    private func list(_ entries: [(String, Data)]) throws -> (ComputerStore, KeptPictures) {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-\(UUID().uuidString)")
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let s = ComputerStore(directory: dir)
        for (name, key) in entries {
            let c = try s.add(XCTUnwrap(ComputerDraft(name: name, address: "\(name).local:7420").saved())).get()
            XCTAssertNil(s.update { $0.pin(c.target!, key: key, name: name, at: Date()) })
        }
        return (s, KeptPictures(directory: dir))
    }

    private func files(_ k: KeptPictures) -> [String] { (try? FileManager.default.contentsOfDirectory(atPath: k.folder.path)) ?? [] }

    func testTheKeptOnes() throws {
        let (s, k) = try list([("a", a), ("b", b)]), c = try s.load()
        XCTAssertNoThrow(try k.tidy(wanted: true, c), "nothing there yet")
        XCTAssertNil(k.picture(of: a))
        for (jpeg, key) in [("a", a), ("b", b), ("a2", a)] { XCTAssertTrue(try k.save(Data(jpeg.utf8), of: key, wanted: true, c)) }
        XCTAssertEqual(k.picture(of: a), Data("a2".utf8))
        XCTAssertEqual(files(k).count, 2)
        XCTAssertFalse(files(k).contains { $0.contains(a.hex) }, "a file's name doesn't say which key")
        try Data().write(to: k.folder.appendingPathComponent("left over"))
        try k.tidy(wanted: true, c)
        XCTAssertEqual(files(k).count, 2)
    }

    func testSwitchedOffDuringASession() throws {
        let (s, k) = try list([("a", a), ("b", b)])
        XCTAssertTrue(try k.save(Data("a".utf8), of: a, wanted: true, s.load()))
        // A session with `a` is open, and in another window the switch goes off.
        try k.tidy(wanted: false, s.load())
        XCTAssertEqual(files(k), [], "all at once")
        // That session ends.
        XCTAssertFalse(try k.save(Data("a2".utf8), of: a, wanted: false, s.load()))
        XCTAssertEqual(files(k), [])
    }

    func testOnePictureForTwoEntriesOfOneComputer() throws {
        let (s, k) = try list([("a", a), ("a-tailscale", a), ("b", b)])
        for key in [a, b] { XCTAssertTrue(try k.save(Data("x".utf8), of: key, wanted: true, s.load())) }
        XCTAssertNil(s.remove(id: try s.load().connections[0].id))
        try k.tidy(wanted: true, s.load())
        XCTAssertNotNil(k.picture(of: a), "the other entry is the same computer")
        XCTAssertNil(s.remove(id: try s.load().connections[0].id))
        try k.tidy(wanted: true, s.load())
        XCTAssertNil(k.picture(of: a))
        XCTAssertNotNil(k.picture(of: b))
        XCTAssertFalse(try k.save(Data("late".utf8), of: a, wanted: true, s.load()), "its session ends later")
        // Unpaired, it stays in the list.
        XCTAssertNil(s.update { c in _ = c.forget(c.connections[0].target!) })
        try k.tidy(wanted: true, s.load())
        XCTAssertEqual(files(k), [])
    }

    /// The entry of `a` leads to another computer: the old picture goes, also before anything answers there.
    func testAnEntryWithANewAddressLosesItsPicture() throws {
        let (s, k) = try list([("a", a)])
        XCTAssertTrue(try k.save(Data("x".utf8), of: a, wanted: true, s.load()))
        var c = try s.load().connections[0]
        c.address = "other.local:7420"
        XCTAssertNil(s.save(c))
        try k.tidy(wanted: true, s.load())
        XCTAssertEqual(files(k), [])
        let there = try XCTUnwrap(c.target)
        XCTAssertNil(s.update { $0.pin(there, key: self.b, name: "b", at: Date()) })
        XCTAssertFalse(try k.save(Data("x".utf8), of: a, wanted: true, s.load()))
        XCTAssertTrue(try k.save(Data("y".utf8), of: b, wanted: true, s.load()))
    }

    func testAKeyThatWasLeftBehindKeepsNoPicture() throws {
        let (s, k) = try list([("a", a)])
        XCTAssertTrue(try k.save(Data("x".utf8), of: a, wanted: true, s.load()))
        XCTAssertNil(s.update { $0.connections = [] })
        XCTAssertEqual(try s.load().pairedKeys, [a])
        try k.tidy(wanted: true, s.load())
        XCTAssertEqual(files(k), [])
        XCTAssertFalse(try k.save(Data("x".utf8), of: a, wanted: true, s.load()))
    }
}

final class ScreenRowsTests: XCTestCase {
    private let phone = CGSize(width: 402, height: 874), pad = CGSize(width: 1376, height: 1032)

    private func rows(_ shapes: [CGFloat], _ size: CGSize) -> [Range<Int>] { ScreenRows.rows(shapes, in: size).map(\.items) }

    func testPhone() {
        XCTAssertEqual(rows([1.6], phone), [0..<1])
        XCTAssertEqual(rows([1.6, 2.39, 1.78, 1.78], phone), [0..<1, 1..<2, 2..<4])
        XCTAssertEqual(rows([1.6, 1.6, 1.6, 1.6], phone), [0..<1, 1..<3, 3..<4], "no empty corner")
        let r = ScreenRows.rows([1.6, 1.6, 1.78], in: phone)
        XCTAssertEqual(r[0].height, 402 / 1.6)
        XCTAssertEqual(r[1].height, 400 / 3.38, accuracy: 0.01)
        XCTAssertEqual(ScreenRows.rows([1.6, 1.6, 1.6], in: phone, single: true).count, 3)
    }

    func testWideWindowsHaveNoEmptyCorner() {
        XCTAssertEqual(rows([1.6, 2.39, 1.78, 1.78], pad), [0..<2, 2..<4])
        for n in 1...20 {
            for size in [pad, CGSize(width: 1032, height: 1376), CGSize(width: 690, height: 1032), CGSize(width: 874, height: 402)] {
                let all: [CGFloat] = [1.6, 1.78, 2.39, 1.33, 3.56], shapes = (0..<n).map { all[$0 % 5] }, r = ScreenRows.rows(shapes, in: size)
                XCTAssertEqual(r.flatMap { Array($0.items) }, Array(0..<n))
                for x in r where n > 1 {
                    let wide = shapes[x.items].reduce(0, +) * x.height + ScreenRows.gap * CGFloat(x.items.count - 1)
                    XCTAssertEqual(wide, size.width, accuracy: 0.5, "\(n) in \(size): \(r)")
                }
            }
        }
        XCTAssertLessThan(ScreenRows.rows([1.6], in: pad)[0].height, 700)
        XCTAssertEqual(ScreenRows.rows([], in: pad), [])
        XCTAssertEqual(ScreenRows.rows([1.6], in: .zero), [])
    }

    func testShapes() {
        XCTAssertEqual(ScreenRows.shape(.zero), 1.6)
        XCTAssertEqual(ScreenRows.shape(CGSize(width: 1080, height: 1920)), 1.2)
        XCTAssertEqual(ScreenRows.shape(CGSize(width: 5120, height: 1440)), 3.5556, accuracy: 0.001)
    }

    func testOrder() {
        var c = ViewerConfig(connections: ["a", "b", "c", "d"].map { SavedConnection(name: $0, address: $0) })
        XCTAssertEqual(c.listed.map(\.name), ["a", "b", "c", "d"])
        c.connections[1].lastConnected = "2026-12-24T10:00:00Z"
        c.connections[2].lastConnected = "2026-12-25T10:00:00Z"
        c.connections[3].favorite = true
        XCTAssertEqual(c.listed.map(\.name), ["c", "d", "a", "b"])
    }
}
