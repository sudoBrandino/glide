import Foundation

/// Decides when the Mac host should spend an encode on a standalone 4:4:4 picture.
/// Keep changes that arrive during the screenshot and encode separate from those it covers.
public struct HybridRefinement {
    private struct Changes {
        var largeAt: UInt64?
        var smallAt: UInt64?
        var smallArea: CGFloat = 0
    }

    private var pending = Changes()
    private var inProgress: Changes?
    private var lastAttempt: UInt64?
    public var busy: Bool { inProgress != nil }

    public init() {}

    public mutating func largeChange(at time: UInt64) {
        // A full base encode can complete after a newer capture's pixel diff.
        pending.largeAt = max(time, pending.largeAt ?? 0)
    }

    public mutating func smallChange(area: CGFloat, now: UInt64) {
        pending.smallAt = now
        pending.smallArea += area
    }

    /// Used both to arm the idle timer and to check again when it fires. A blinking caret
    /// doesn't hold up a large change, and never gets a quiet interval of its own.
    public func delayUs(now: UInt64, screenArea: CGFloat, settleUs: UInt64, retryUs: UInt64) -> UInt64? {
        guard !busy else { return nil }
        func remaining(_ interval: UInt64, since time: UInt64?) -> UInt64 {
            guard let time else { return 0 }
            let elapsed = now >= time ? now - time : 0
            return interval > elapsed ? interval - elapsed : 0
        }
        let retry = remaining(retryUs, since: lastAttempt)
        if let large = pending.largeAt {
            return max(retry, remaining(settleUs, since: large))
        }
        guard let small = pending.smallAt else { return nil }
        // As on Windows, even a single edited line should eventually regain full chroma.
        let accumulated = pending.smallArea > screenArea * 0.03
        return max(retry, remaining(accumulated ? 1_000_000 : 2_000_000, since: small),
                   remaining(accumulated ? 3_000_000 : 10_000_000, since: lastAttempt))
    }

    public mutating func begin(now: UInt64) {
        lastAttempt = now
        inProgress = pending
        pending = Changes()
    }

    /// A large change or a full base update overtook the screenshot. Small changes can
    /// still be patched after it. Check before submitting to VideoToolbox and before sending.
    public var outdated: Bool { busy && pending.largeAt != nil }

    public mutating func finish(sent: Bool) {
        if !sent, let previous = inProgress {
            pending.largeAt = pending.largeAt ?? previous.largeAt
            pending.smallAt = pending.smallAt ?? previous.smallAt
            pending.smallArea += previous.smallArea
        }
        inProgress = nil
    }
}
