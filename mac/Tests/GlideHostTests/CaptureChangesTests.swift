import CoreGraphics
import Foundation
import Testing
@testable import glide_host

@Suite struct CaptureChangesTests {
    private let size = CGSize(width: 128, height: 64)
    private let patch = CGRect(x: 8, y: 12, width: 16, height: 20)

    @Test func firstFrameAndEmptyListsUseTheWholeImage() {
        for hybrid in [true, false] {
            let empty = NSArray()
            #expect(CaptureChanges.regions(empty, first: true, hybrid: hybrid, size: size) == nil)
            #expect(CaptureChanges.regions(empty, first: false, hybrid: hybrid, size: size) == nil)
            #expect(CaptureChanges.regions(nil, first: false, hybrid: hybrid, size: size) == nil)
        }
        let raw = [patch.dictionaryRepresentation]
        #expect(CaptureChanges.regions(raw, first: true, hybrid: true, size: size) == nil)
        #expect(CaptureChanges.regions(raw, first: false, hybrid: false, size: size) == nil)
        #expect(CaptureChanges.regions(raw, first: false, hybrid: true, size: size) == [patch])
    }

    @Test func hybridBoundsAreClippedAndIncompleteListsFallBackToFullComparison() {
        let edge = CGRect(x: 120, y: -8, width: 64, height: 16)
        let raw = [patch.dictionaryRepresentation, edge.dictionaryRepresentation]
        let clipped = CaptureChanges.regions(raw, first: false, hybrid: true, size: size)
        #expect(clipped == [patch, CGRect(x: 120, y: 0, width: 8, height: 8)])
        let broken: [Any] = [patch.dictionaryRepresentation, NSNull()]
        #expect(CaptureChanges.regions(broken, first: false, hybrid: true, size: size) == nil)
        #expect(CaptureChanges.regions([NSNull()], first: false, hybrid: true, size: size) == nil)
        let zero = CGRect.zero.dictionaryRepresentation
        #expect(CaptureChanges.regions([zero], first: false, hybrid: true, size: size) == nil)
        #expect(CaptureChanges.regions([zero, patch.dictionaryRepresentation], first: false, hybrid: true, size: size) == nil)
        let outside = [patch.offsetBy(dx: size.width, dy: 0).dictionaryRepresentation]
        #expect(CaptureChanges.regions(outside, first: false, hybrid: true, size: size) == nil)
        for invalid in [CGRect(x: 16, y: 0, width: -8, height: 8),
                        CGRect(x: CGFloat.nan, y: 0, width: 8, height: 8),
                        CGRect(x: 0, y: 0, width: CGFloat.infinity, height: 8),
                        patch.offsetBy(dx: size.width, dy: 0)] {
            let mixed = [patch.dictionaryRepresentation, invalid.dictionaryRepresentation]
            #expect(CaptureChanges.regions(mixed, first: false, hybrid: true, size: size) == nil)
        }
        let fragmented = Array(repeating: patch.dictionaryRepresentation, count: 257)
        #expect(CaptureChanges.regions(fragmented, first: false, hybrid: true, size: size) == nil)
    }

    @Test func presentationTimesStayOrdered() {
        #expect(CaptureChanges.timeUs(seconds: 1.25, callbackUs: 1_251_000, previousUs: nil) == 1_250_000)
        for bad in [Double.nan, .infinity, -.infinity, -1, 0, 0.0000001, 9, .greatestFiniteMagnitude] {
            #expect(CaptureChanges.timeUs(seconds: bad, callbackUs: 1_251_000, previousUs: nil) == 1_251_000)
        }
        #expect(CaptureChanges.timeUs(seconds: 1, callbackUs: 1_000_000, previousUs: 1_000_000) == 1_000_001)
        #expect(CaptureChanges.timeUs(seconds: 1, callbackUs: 1_500_000, previousUs: 1_250_000) == 1_500_000)
        #expect(CaptureChanges.timeUs(seconds: Double(UInt64.max) / 1e6, callbackUs: .max, previousUs: .max) == .max)
    }

    @Test func slowDiffFallsBackOnceWithoutConsumingTheNextFrame() {
        var queue = CaptureDiffQueue()
        #expect(queue.start(us: 10, bounds: [patch]) == true)
        #expect(queue.start(us: 20, bounds: nil) == true)
        #expect(queue.start(us: 30, bounds: nil) == false)
        #expect(!queue.needsDiff(through: 9))
        #expect(queue.needsDiff(through: 10))
        let fallback = queue.fallback(through: 15)
        #expect(fallback?.us == 10)
        #expect(fallback?.bounds == [patch])
        #expect(queue.fallback(through: 15) == nil)
        #expect(queue.start(us: 40, bounds: nil) == false, "the late comparison still holds capture surfaces")
        #expect(queue.finish() == nil, "ignore the result already covered by the fallback")
        #expect(queue.needsDiff(through: 20))
        #expect(queue.finish()?.us == 20)
        #expect(queue.isEmpty)
        #expect(queue.start(us: 50, bounds: nil) == true)
        #expect(queue.finish()?.us == 50)
    }

    @Test func finalFrameCanFlushAllEarlierChangesWithoutAnotherCapture() {
        var queue = CaptureDiffQueue()
        #expect(queue.start(us: 10, bounds: nil) == true)
        #expect(queue.start(us: 20, bounds: [patch]) == true)
        #expect(CaptureDiffQueue.remainingWaitUs(encodedUs: 100, now: 100) == 25_000)
        #expect(CaptureDiffQueue.remainingWaitUs(encodedUs: 100, now: 25_099) == 1)
        #expect(CaptureDiffQueue.remainingWaitUs(encodedUs: 100, now: 25_101) == 0)
        let first = queue.fallback(through: 20)
        #expect(first?.us == 10 && first?.bounds == nil)
        #expect(queue.fallback(through: 20)?.bounds == [patch])
        #expect(queue.isEmpty)
        #expect(queue.finish() == nil)
        #expect(queue.finish() == nil)
        #expect(queue.start(us: 30, bounds: [patch]) == true)
    }
}
