import CoreGraphics
import Foundation
import GlideKit
import XCTest

final class IPadWindowTests: XCTestCase {
    private let c = SessionControls(mode: .direct, fillHeight: true)
    private var sent: [LinkInput] = []
    private var now: TimeInterval = 0
    private let landscape = CGRect(x: 16, y: 24, width: 1024, height: 720)

    override func setUp() {
        super.setUp()
        c.send = { [weak self] in self?.sent.append($0) }
        c.setContent(CGSize(width: 1920, height: 1080))
        c.setBounds(landscape)
    }

    // Use known screen landmarks so a shared offset in point() and normalized() can't cancel out.
    private func checkTap(_ x: CGFloat, _ y: CGFloat, sendsX u: Float, y v: Float,
                          file: StaticString = #filePath, line: UInt = #line) {
        c.began([.init(id: 1, point: CGPoint(x: x, y: y))], now)
        c.ended([1], now + 0.05)
        c.frame(now + 0.5)  // Let a trackpad tap release its button.
        now += 1
        XCTAssertEqual(sent, [.move(x: u, y: v), .button(0, down: true), .button(0, down: false)], file: file, line: line)
        sent.removeAll()
    }

    private func swipe(from start: CGPoint, to end: CGPoint) {
        c.began([.init(id: 1, point: start)], now)
        c.moved([.init(id: 1, point: end)], now + 0.4)
        c.ended([1], now + 0.6)
        now += 1
    }

    private func pinch(at p: CGPoint, by factor: CGFloat) {
        func fingers(_ radius: CGFloat) -> [TouchEngine.Touch] {
            [.init(id: 1, point: CGPoint(x: p.x - radius, y: p.y)),
             .init(id: 2, point: CGPoint(x: p.x + radius, y: p.y))]
        }
        c.began(fingers(50), now)
        c.moved(fingers(50 * factor), now + 0.1)
        c.ended([1, 2], now + 0.2)
        now += 1
    }

    func testDirectTapFollowsInsetsRotationAndWholePictureInSplitView() {
        // Fill height crops 128 points from each side. Only the safe origin changes.
        checkTap(208, 564, sendsX: 0.25, y: 0.75)
        c.setBounds(landscape.offsetBy(dx: -16, dy: 12))
        checkTap(192, 576, sendsX: 0.25, y: 0.75)

        c.toggleZoom()  // Whole picture, 1024 × 576 with 72 points above and below.
        checkTap(256, 540, sendsX: 0.25, y: 0.75)
        c.setBounds(CGRect(x: 12, y: 32, width: 768, height: 1024))
        checkTap(204, 652, sendsX: 0.25, y: 0.75)

        c.setBounds(CGRect(x: 24, y: 40, width: 384, height: 896))
        c.toggleZoom()  // Back out of the narrow window's automatic zoom.
        checkTap(120, 542, sendsX: 0.25, y: 0.75)
        c.setBounds(CGRect(x: 8, y: 44, width: 448, height: 840))
        checkTap(120, 527, sendsX: 0.25, y: 0.75)
        checkTap(8, 100, sendsX: 0, y: 0)  // In the top bar.
        checkTap(456, 800, sendsX: 1, y: 1)
        c.setBounds(landscape)
        checkTap(272, 528, sendsX: 0.25, y: 0.75)
    }

    func testWholePictureMapsTapsWhileTheStreamCatchesUpWithTheWindow() {
        c.toggleZoom()
        c.setBounds(CGRect(x: 12.5, y: 31.5, width: 640, height: 960))
        // First the old wide frame with bars above and below, then a frame matching Split View.
        checkTap(492.5, 421.5, sendsX: 0.75, y: 0.25)
        c.setContent(CGSize(width: 1280, height: 1920))
        checkTap(492.5, 271.5, sendsX: 0.75, y: 0.25)

        // The portrait frame now has 272 points of padding on either side.
        c.setBounds(CGRect(x: 24.5, y: 19.5, width: 1024, height: 720))
        checkTap(656.5, 199.5, sendsX: 0.75, y: 0.25)
        checkTap(36.5, 379.5, sendsX: 0, y: 0.5)
        checkTap(1036.5, 379.5, sendsX: 1, y: 0.5)
        c.setContent(CGSize(width: 2048, height: 1440))
        checkTap(792.5, 199.5, sendsX: 0.75, y: 0.25)
    }

    func testKeyboardRevealsLastTapAndChangesVerticalSwipeUntilDismissed() {
        checkTap(528, 699, sendsX: 0.5, y: 0.9375)
        let free = CGRect(x: 16, y: 24, width: 1024, height: 400)
        c.setBounds(free, whole: landscape)
        // The same target is still 45 points above the bottom, now just above the keyboard.
        XCTAssertEqual(c.viewport.rect.maxY, free.maxY, accuracy: 0.01)
        checkTap(528, 379, sendsX: 0.5, y: 0.9375)
        swipe(from: CGPoint(x: 528, y: 124), to: CGPoint(x: 528, y: 304))
        XCTAssertTrue(sent.isEmpty)
        checkTap(528, 244, sendsX: 0.5, y: 0.5)

        c.setBounds(landscape)
        swipe(from: CGPoint(x: 528, y: 384), to: CGPoint(x: 528, y: 324))
        XCTAssertEqual(sent, [.move(x: 0.5, y: 0.5), .scroll(dx: 0, dy: -60, precise: true)])
    }

    func testDirectPinchKeepsItsAnchorThroughResizeAndPanReachesBothCorners() {
        c.setContent(CGSize(width: 1600, height: 1200))
        c.setBounds(CGRect(x: 16, y: 24, width: 960, height: 720))
        pinch(at: CGPoint(x: 256, y: 294), by: 1.5)
        checkTap(256, 294, sendsX: 0.25, y: 0.375)
        c.setBounds(CGRect(x: 32, y: 40, width: 640, height: 480))
        checkTap(192, 220, sendsX: 0.25, y: 0.375)

        // The picture is now 960 × 720. Pan past the stops in both directions.
        swipe(from: CGPoint(x: 192, y: 220), to: CGPoint(x: 432, y: 400))
        checkTap(32, 40, sendsX: 0, y: 0)
        checkTap(272, 220, sendsX: 0.25, y: 0.25)
        swipe(from: CGPoint(x: 592, y: 460), to: CGPoint(x: 192, y: 160))
        checkTap(672, 520, sendsX: 1, y: 1)
        checkTap(432, 340, sendsX: 0.75, y: 0.75)
    }

    func testTrackpadZoomAndMotionFollowPointerUntilSwitchingBackToDirect() {
        c.setContent(CGSize(width: 1600, height: 1200))
        c.setBounds(CGRect(x: 32, y: 40, width: 640, height: 480))
        checkTap(512, 160, sendsX: 0.75, y: 0.25)
        c.setMode(.trackpad)
        pinch(at: CGPoint(x: 192, y: 400), by: 2)
        c.setBounds(CGRect(x: 16, y: 32, width: 800, height: 600))
        XCTAssertEqual(c.viewport.point(c.pointer.position), CGPoint(x: 616, y: 182))

        // Slow motion of 16 × 12 points is 1% of the resized, zoomed picture on each axis.
        swipe(from: CGPoint(x: 400, y: 300), to: CGPoint(x: 384, y: 312))
        XCTAssertEqual(sent, [.move(x: 0.74, y: 0.26)])
        sent.removeAll()
        checkTap(216, 482, sendsX: 0.74, y: 0.26)
        c.setMode(.direct)
        checkTap(216, 482, sendsX: 0.5, y: 0.5)
    }
}
