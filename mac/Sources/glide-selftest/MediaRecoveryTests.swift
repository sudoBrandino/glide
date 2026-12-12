import Foundation
import GlideCore

/// Media pipeline recovery policies (GlideCore/MediaRecovery.swift).
func mediaRecoveryTests() {
    print("media recovery:")

    // SharpRetryPolicy: spacing, encoder rebuilds, give-up.
    var p = SharpRetryPolicy()
    check(p.intervalUs == 250_000, "sharp: 250 ms between sharp frames while nothing fails")
    check(p.failed(encoder: false) == .retry && p.intervalUs == 500_000, "sharp: a failed screenshot retries, spacing doubles")
    check(p.failed(encoder: true) == .retry, "sharp: one encoder failure retries on the same encoder")
    check(p.failed(encoder: true) == .rebuildEncoder, "sharp: two encoder failures in a row rebuild the encoder")
    check(p.intervalUs == 2_000_000, "sharp: spacing keeps doubling across a rebuild (\(p.intervalUs))")
    p.succeeded()
    check(p.failures == 0 && p.intervalUs == 250_000, "sharp: a sent sharp frame resets the backoff")
    check(p.failed(encoder: true, sessionInvalid: true) == .rebuildEncoder, "sharp: an invalidated session rebuilds at once")
    p = SharpRetryPolicy()
    var actions: [SharpRetryPolicy.Action] = []
    var intervals: [UInt64] = []
    for _ in 0..<SharpRetryPolicy.disableAfter {
        actions.append(p.failed(encoder: false))
        intervals.append(p.intervalUs / 1000)
    }
    check(actions.dropLast().allSatisfy { $0 == .retry } && actions.last == .disable,
          "sharp: \(SharpRetryPolicy.disableAfter) failures in a row turn the sharp layer off")
    check(intervals.allSatisfy { $0 <= 30_000 } && intervals.contains(30_000) && intervals == intervals.sorted(),
          "sharp: spacing grows to a 30 s cap \(intervals)")
    let off: UInt64 = 1_000_000_000, wait = SharpRetryPolicy.reprobeAfterUs
    check(!SharpRetryPolicy.reprobeDue(disabledAtUs: off, nowUs: off + wait - 1) && SharpRetryPolicy.reprobeDue(disabledAtUs: off, nowUs: off + wait),
          "sharp: a turned-off sharp layer is tried again after \(wait / 60_000_000) min")
    check(!SharpRetryPolicy.reprobeDue(disabledAtUs: off, nowUs: off - 1), "sharp: a clock before the fallback never counts as due")
    check(SharpRetryPolicy.reprobeDelayUs(disabledAtUs: off, nowUs: off + 1_000) == wait - 1_000
          && SharpRetryPolicy.reprobeDelayUs(disabledAtUs: off, nowUs: off + wait + 5) == 0, "sharp: the re-probe delay counts down to 0")

    // OutputEpoch: retirement drops in-flight output; delivery runs outside the lock.
    let e = OutputEpoch()
    let first = e.current
    var delivered = 0
    check(e.deliver(first) { delivered += 1 } && delivered == 1, "decoder epoch: current-epoch frames are delivered")
    e.retire()
    check(!e.deliver(first) { delivered += 1 } && delivered == 1, "decoder epoch: frames of a retired epoch are dropped")
    let second = e.current
    e.retire(first)  // a late failure from the old epoch
    check(e.current == second, "decoder epoch: retiring an already-retired epoch doesn't retire the new one")
    e.retire(second)
    check(e.current != second, "decoder epoch: a failure retires its own epoch")
    // The handler may retire (another thread would block on the lock if it were held): no deadlock.
    let third = e.current
    check(e.deliver(third) { e.retire() } && e.current != third, "decoder epoch: the frame handler runs outside the epoch lock")

    // LayerRestorePolicy: bounded re-shows of the last frame.
    var l = LayerRestorePolicy()
    let tries = (0..<5).map { _ in l.layerFailed() }
    check(tries == [true, true, true, false, false], "layer: re-show the last frame at most \(LayerRestorePolicy.maxRestores) times in a row \(tries)")
    l.frameShown()
    check(l.layerFailed(), "layer: a new decoded frame resets the restore budget")
}
