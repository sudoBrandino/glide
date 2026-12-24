import Foundation
import GlideCore
import Testing

/// What a Mac keeps of its own clipboard while it is locked (PROTOCOL.md §5).
@Suite struct ClipboardLockTests {
    /// One step per poll.
    private func steps(_ polls: [(locked: Bool?, changed: Bool)]) -> [ClipboardLockGate.Step] {
        var g = ClipboardLockGate()
        return polls.map { g.poll(locked: $0.locked, changed: $0.changed) }
    }

    @Test func nothingCopiedWhileLockedIsLookedAt() {
        #expect(steps([(false, true), (true, false), (true, true), (true, true), (false, false), (false, true)]) == [.look, .look, .keep, .keep, .look, .look])
        #expect(steps([(true, false), (false, true), (false, true)]) == [.look, .keep, .look], "locked at the look before: perhaps copied then")
        #expect(steps([(false, false), (true, true)]) == [.look, .keep], "perhaps copied before, but not sent then")
    }

    @Test func aMacThatDoesNotSayIsAskedAgain() {
        #expect(steps([(nil, false), (nil, true), (nil, true), (false, true)]) == [.look, .ask, .ask, .look])
        #expect(steps([(nil, true), (true, true)]) == [.ask, .keep])
        #expect(steps([(true, false), (nil, true), (false, true)]) == [.look, .ask, .keep], "locked before, and no answer since")
        // Never an answer: each change is given up after a while, and the next one is asked about anew.
        let polls = Array(repeating: (locked: Bool?.none, changed: true), count: ClipboardLockGate.tries + 1)
        #expect(steps(polls + [(nil, true), (false, true)]) == Array(repeating: .ask, count: ClipboardLockGate.tries) + [.keep, .ask, .look])
    }

    @Test func aLockThatIsOverAlreadyWasNoticed() {
        /// Reads for as long as macOS is asked as often as there are answers.
        func wasLocked(_ answers: [Bool?]) -> Bool {
            let lock = NSLock(), all = DispatchSemaphore(value: 0)
            nonisolated(unsafe) var left = answers
            let w = ClipboardLockWatch(every: 0.01) {
                lock.withLock {
                    guard !left.isEmpty else { return false }
                    defer { if left.isEmpty { all.signal() } }
                    return left.removeFirst()
                }
            }
            #expect(all.wait(timeout: .now() + 5) == .success)
            Thread.sleep(forTimeInterval: 0.05)
            return w.end()
        }
        #expect(wasLocked([false, nil, true]))
        #expect(!wasLocked([false, nil, false]))
    }

    @Test func newsIsAskedForWithoutTakingNote() {
        var echo = ClipboardEchoGuard()
        echo.baseline(marker: 1)
        #expect(!echo.isNews(marker: 1) && echo.isNews(marker: 2) && echo.isNews(marker: 2))
        echo.didApply(hash: 7, marker: 3)
        #expect(!echo.isNews(marker: 3))
        echo.recheck()
        #expect(!echo.isNews(marker: 3) && echo.isNews(marker: 4), "its own write is never news")
    }
}
