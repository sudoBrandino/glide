import CoreGraphics
import Foundation

enum CaptureChanges {
    /// SCK presentation times and callbacks use the host clock. Changes are
    /// consumed by timestamp, so distinct samples must stay strictly ordered.
    static func timeUs(seconds: Double, callbackUs: UInt64, previousUs: UInt64?) -> UInt64 {
        let micros = seconds * 1_000_000
        let us = micros >= 1 && micros < Double(UInt64.max) && micros <= Double(callbackUs) ? UInt64(micros) : callbackUs
        guard let previousUs, us <= previousUs else { return us }
        guard previousUs < .max else { return .max }
        return max(callbackUs, previousUs + 1)
    }

    /// An empty list is not proof that a complete sample is unchanged. Nil means use
    /// the whole image. A hybrid comparison can still prove that no pixels changed.
    static func regions(_ attachment: Any?, first: Bool, hybrid: Bool, size: CGSize) -> [CGRect]? {
        // Only hybrid sends patches. For highly fragmented updates, compare the
        // whole image instead of walking an unbounded list on the capture queue.
        guard !first, hybrid, let raw = attachment as? NSArray, (1...256).contains(raw.count) else { return nil }
        let frame = CGRect(origin: .zero, size: size)
        var rects: [CGRect] = []
        rects.reserveCapacity(raw.count)
        for entry in raw {
            // A partial list could leave stale pixels on the viewer. Bad coordinates
            // also must not reach the conversion to integer tile indices.
            guard let dict = entry as? NSDictionary,
                  let r = CGRect(dictionaryRepresentation: dict as CFDictionary),
                  r.origin.x.isFinite, r.origin.y.isFinite, r.maxX.isFinite, r.maxY.isFinite else { return nil }
            guard r.size.width > 0, r.size.height > 0 else { return nil }
            let clipped = r.intersection(frame)
            guard !clipped.isEmpty else { return nil }
            rects.append(clipped)
        }
        return rects
    }
}

/// Pixel comparisons run in order on the serial diff queue. When encoding gets
/// ahead, use the original capture bounds once and ignore the late comparison.
/// Retired jobs still hold capture surfaces until their callbacks arrive.
struct CaptureDiffQueue {
    struct Job {
        let us: UInt64
        let bounds: [CGRect]?
    }

    private var pending: [Job] = []
    private var retired = 0

    var count: Int { pending.count }
    var isEmpty: Bool { pending.isEmpty }

    static func remainingWaitUs(encodedUs: UInt64, now: UInt64) -> UInt64 {
        let limit: UInt64 = 25_000
        let elapsed = now > encodedUs ? now - encodedUs : 0
        return limit - min(elapsed, limit)
    }

    func needsDiff(through us: UInt64) -> Bool {
        guard let first = pending.first else { return false }
        return first.us <= us
    }

    mutating func start(us: UInt64, bounds: [CGRect]?) -> Bool {
        guard retired == 0, pending.count < 2 else { return false }
        pending.append(Job(us: us, bounds: bounds))
        return true
    }

    mutating func fallback(through us: UInt64) -> Job? {
        guard needsDiff(through: us) else { return nil }
        retired += 1
        return pending.removeFirst()
    }

    mutating func finish() -> Job? {
        if retired > 0 {
            retired -= 1
            return nil
        }
        return pending.removeFirst()
    }
}
