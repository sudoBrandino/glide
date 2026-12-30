import Foundation
import GlideCore
import Testing
@testable import glide_host

/// No displays or sessions are opened in these tests.
@Suite struct DisplayMatchSessionTests {
    private func request(_ n: UInt32) -> DisplayMatch {
        DisplayMatch(token: n, display: 5, virtual: false, size: .init(width: 1024, height: 768))
    }

    @Test func resizeKeepsOriginalUndoAndDiscardsLateReadback() {
        let session = DisplayMatchSession()
        var answers: [DisplayMatch.Result] = [], restored: [Int] = []
        let a = session.begin(request(1)) { answers.append($0) }
        session.remember { restored.append(1); return true }
        let b = session.begin(request(2)) { answers.append($0) }
        session.remember { restored.append(2); return true }
        session.verified(a, success: false)
        #expect(answers.isEmpty && restored.isEmpty)
        session.verified(b, success: true)
        session.end(.released)
        session.end()
        #expect(answers == [.matched, .released])
        #expect(restored == [1])
    }

    @Test func failedReadbackOrTeardownRestoresEvenBeforeSettling() {
        for disconnect in [false, true] {
            let session = DisplayMatchSession()
            var count = 0, answers: [DisplayMatch.Result] = []
            let a = session.begin(request(1)) { answers.append($0) }
            session.remember { count += 1; return true }
            if disconnect { session.end() } else { session.verified(a, success: false) }
            session.verified(a, success: true)
            #expect(answers == [disconnect ? .overridden : .refused])
            #expect(count == 1)
        }
    }

    @Test func manualModeWinsAndRestoreFailureIsReported() {
        for manual in [true, false] {
            let session = DisplayMatchSession()
            var restored = false, answer: DisplayMatch.Result?
            _ = session.begin(request(1)) { answer = $0 }
            session.remember { restored = true; return false }
            let ok = session.end(manual: manual)
            #expect(ok == manual)
            #expect(restored != manual)
            #expect(answer == (manual ? .overridden : .refused))
        }
    }

    @Test func needsControl() {
        let m = ClientMessage.matchDisplay(request(1))
        #expect(!ManagedPermissions.hostAccepts(m, .none))
        #expect(!ManagedPermissions.viewerMaySend(m, .none))
        #expect(!ManagedPermissions.hostMaySend(.displayMatchResult(token: 1, result: .matched), .none))
        #expect(!ManagedPermissions.viewerCaps([.displayMatch, .displays], .none).contains(.displayMatch))
        #expect(ManagedPermissions.hostAccepts(m, .full))
        #expect(!StreamMessage.mayCarry(0x16, from: .viewer))
    }
}
