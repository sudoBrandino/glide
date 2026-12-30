import GlideCore

/// Owned by DisplayModeController on the main queue. A resize replaces the pending
/// verification, never the original undo. Even an in-flight switch can be cancelled.
final class DisplayMatchSession {
    final class Attempt {
        let request: DisplayMatch
        let answer: (DisplayMatch.Result) -> Void
        init(_ request: DisplayMatch, answer: @escaping (DisplayMatch.Result) -> Void) {
            self.request = request
            self.answer = answer
        }
    }

    private(set) var current: Attempt?
    private var undo: (() -> Bool)?

    func begin(_ request: DisplayMatch, answer: @escaping (DisplayMatch.Result) -> Void) -> Attempt {
        let attempt = Attempt(request, answer: answer)
        current = attempt
        return attempt
    }

    func remember(_ restore: @escaping () -> Bool) {
        if undo == nil { undo = restore }
    }

    func verified(_ attempt: Attempt, success: Bool) {
        guard current === attempt else { return }
        if success { attempt.answer(.matched) } else { end(.refused) }
    }

    @discardableResult
    func end(_ result: DisplayMatch.Result = .overridden, manual: Bool = false) -> Bool {
        let old = current, restore = undo
        current = nil
        undo = nil
        let ok = manual || (restore?() ?? true)
        old?.answer(ok ? result : .refused)
        return ok
    }
}
