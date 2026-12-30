import XCTest
@testable import GlideCore

/// The Mac, iPhone and iPad show the same progress snapshots. All times below are monotonic seconds.
final class TransferSpeedTests: XCTestCase {
    typealias Speed = FileTransferEngine.Speed
    typealias Progress = FileTransferEngine.Progress

    func testWarmupAndSmoothing() {
        var speed = Speed()
        speed.confirm(0, at: 0)
        speed.confirm(1_000, at: 10)
        speed.confirm(2_000, at: 11)
        speed.confirm(2_999, at: 11.999)
        XCTAssertNil(speed.estimate)
        speed.confirm(3_000, at: 12)
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 1_000)
        speed.confirm(9_000, at: 12.01)
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 1_000, "A burst between updates should not jump the rate")
        speed.confirm(11_000, at: 14)
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 2_500)
        for n in 1...4 { speed.confirm(11_000 + UInt64(n) * 100, at: 14 + Double(n)) }
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 100, "The earlier burst has left the window")
    }

    func testStallExpiresEvenWithoutAnotherMessage() {
        var speed = Speed()
        speed.confirm(100, at: 0)
        speed.confirm(100, at: 1)
        speed.confirm(300, at: 2)
        XCTAssertNil(speed.estimate, "A duplicate acknowledgement is not a sample")
        speed.confirm(400, at: 3)
        speed.confirm(500, at: 4)
        speed.confirm(500, at: 8)
        let p = Progress(incoming: true, files: 1, done: 500, total: 1_000, estimate: speed.estimate)
        XCTAssertEqual(ViewerFiles.text([p], at: 8), "Receiving 1 file, 50% · 100 B/s · about 5 sec left")
        XCTAssertEqual(ViewerFiles.text([p], at: 9), "Receiving 1 file, 50%")
        speed.confirm(600, at: 9)
        XCTAssertNil(speed.estimate)
        speed.confirm(610, at: 10)
        speed.confirm(620, at: 11)
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 10)
    }

    func testSimultaneousDirectionsExpireIndependently() {
        var send = Speed(), receive = Speed()
        for n in 1...3 {
            send.confirm(UInt64(n) * 2_400_000, at: Double(n))
            receive.confirm(UInt64(n) * 1_500, at: Double(n + 1))
        }
        let out = Progress(incoming: false, files: 2, done: 7_200_000, total: 439_200_000, estimate: send.estimate)
        let incoming = Progress(incoming: true, files: 1, done: 4_500, total: 19_500, estimate: receive.estimate)
        let both = [out, incoming]
        let receiving = "Receiving 1 file, 23% · 1.5 KB/s · about 10 sec left"
        XCTAssertEqual(ViewerFiles.text(both, at: 4), "Sending 2 files, 1% · 2.4 MB/s · about 3 min left · " + receiving)
        XCTAssertEqual(ViewerFiles.text(both, at: 8), "Sending 2 files, 1% · " + receiving)
    }

    func testNewTransferAndResumeStartWithFreshSamples() {
        var speed = Speed()
        for n in 1...3 { speed.confirm(UInt64(n) * 1_000, at: Double(n)) }
        XCTAssertNotNil(speed.estimate)
        speed.confirm(100, at: 4)
        XCTAssertNil(speed.estimate, "A counter that goes back starts over")

        // A new connection can already have most of the file, even more than the previous counter.
        speed = Speed()
        let offset: UInt64 = 9_000_000_000
        speed.confirm(offset + 100, at: 5)
        speed.confirm(offset + 200, at: 6)
        XCTAssertNil(speed.estimate)
        speed.confirm(offset + 300, at: 7)
        XCTAssertEqual(speed.estimate?.bytesPerSecond, 100)
        let resumed = Progress(incoming: true, files: 1, done: offset + 300, total: offset + 720_300, estimate: speed.estimate)
        XCTAssertEqual(ViewerFiles.text([resumed], at: 7), "Receiving 1 file, 99% · 100 B/s · about 2 hr left")
    }

    func testShortEmptyAndFinishedTransfers() {
        XCTAssertNil(ViewerFiles.text([], at: 0))
        var p = Progress(incoming: false, files: 1, done: 0, total: 0)
        XCTAssertEqual(ViewerFiles.text([p], at: 0), "Sending 1 file, 100%")
        p.total = 100
        p.done = 99
        XCTAssertEqual(ViewerFiles.text([p], at: 0), "Sending 1 file, 99%")
        p.estimate = .init(bytesPerSecond: 1e9, expires: 5)
        XCTAssertEqual(ViewerFiles.text([p], at: 0), "Sending 1 file, 99% · 1.0 GB/s · about 1 sec left")
        p.done = 100
        XCTAssertEqual(ViewerFiles.text([p], at: 0), "Sending 1 file, 100%")
    }

    func testUnitBoundariesAndVerySlowTransfers() {
        func text(_ rate: Double, remaining: UInt64) -> String? {
            let p = Progress(incoming: true, files: 1, done: 1, total: remaining + 1, estimate: .init(bytesPerSecond: rate, expires: 5))
            return ViewerFiles.text([p], at: 1)
        }
        XCTAssertEqual(text(999.5, remaining: 59_900), "Receiving 1 file, 0% · 1.0 KB/s · about 1 min left")
        XCTAssertEqual(text(999_999, remaining: 3_599_000_000), "Receiving 1 file, 0% · 1.0 MB/s · about 1 hr left")
        XCTAssertEqual(text(0.5, remaining: UInt64.max - 1), "Receiving 1 file, 0% · <1 B/s · over 99 hr left")
    }
}
