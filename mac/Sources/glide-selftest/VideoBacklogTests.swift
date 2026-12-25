import Foundation
import GlideCore

/// Pictures waiting for a decoder that is slow, or that stands still.
func videoBacklogTests() {
    print("video backlog:")
    func now() -> Double { ProcessInfo.processInfo.systemUptime }
    func timed(_ body: () -> Void) -> Double { let t = now(); body(); return now() - t }

    // Waiting even once would take the whole patience, so a busy computer can't look like waiting.
    let quick = VideoBacklog(patience: 60)
    var ok = true
    let took = timed { for i in 0 ..< 1000 { ok = quick.take(keyframe: i == 0) && !quick.done() && ok } }
    check(ok && !quick.needsKeyframe && took < 30, "a decoder that keeps up: nothing waits, nothing is asked for (\(took) s)")

    // Slow, but going on: the ninth picture waits for the first one, as long as that takes.
    let slow = VideoBacklog(patience: 2)
    for i in 0 ..< 8 { ok = slow.take(keyframe: i == 0) && ok }
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { _ = slow.done() }
    let held = timed { ok = slow.take(keyframe: false) && ok }
    check(ok && held > 0.08 && held < 1.5, "a slow decoder holds the sender up (\(held) s)")

    let still = VideoBacklog(patience: 0.2)
    for i in 0 ..< 8 { ok = still.take(keyframe: i == 0) && ok }
    let whole = timed { for _ in 8 ..< 30 { ok = still.take(keyframe: false) && ok } }
    check(ok && whole < 1, "one that stands still holds it up only once, for a moment (\(whole) s)")
    let rest = timed {
        ok = !still.take(keyframe: false)
        ok = !still.take(keyframe: true) && ok
        ok = !still.take(keyframe: false) && ok
    }
    check(ok && rest < 0.1 && !still.needsKeyframe, "with 30 waiting even a keyframe is left out, and nothing is asked for yet")
    ok = !still.done() && !still.take(keyframe: false)
    for _ in 0 ..< 28 { ok = !still.done() && ok }
    check(ok && !still.needsKeyframe, "it goes on: what depends on a missing picture stays out")
    check(still.done() && still.needsKeyframe, "caught up: now a keyframe is needed")
    check(!still.take(keyframe: false) && still.needsKeyframe, "still needed until it comes")
    check(still.take(keyframe: true) && !still.needsKeyframe && still.take(keyframe: false), "with the keyframe it goes on")
    check(!still.done() && !still.done(), "and nothing more is asked for")

    let shared = VideoBacklog(patience: 2)
    shared.mayWait = false
    let free = timed { for i in 0 ..< 16 { ok = shared.take(keyframe: i == 0) && ok } }
    ok = ok && !shared.take(keyframe: false) && !shared.take(keyframe: true)
    check(ok && free < 0.5, "with several displays a slow one holds nobody up, and leaves its own out from 16 on (\(free) s)")
    for _ in 0 ..< 15 { ok = !shared.done() && ok }
    check(ok && shared.done() && shared.take(keyframe: true), "and goes on with a keyframe once it has caught up")

    let second = VideoBacklog(patience: 5)
    for i in 0 ..< 8 { _ = second.take(keyframe: i == 0) }
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { second.mayWait = false }
    let opened = timed { ok = second.take(keyframe: false) }
    check(ok && opened < 2, "a second display that opens ends the wait")

    let early = VideoBacklog(most: 4, steady: 4, patience: 0.01)
    for i in 0 ..< 5 { _ = early.take(keyframe: i == 0) }
    ok = !early.done() && early.take(keyframe: true) && early.take(keyframe: false) == false
    check(ok, "a keyframe that has room again is taken before the others are done")

    let reset = VideoBacklog(most: 4, steady: 4, patience: 0.01)
    for i in 0 ..< 5 { _ = reset.take(keyframe: i == 0) }
    reset.reset()
    check(!reset.take(keyframe: true), "a new stream doesn't forget what still waits")
    reset.reset()
    ok = true
    for _ in 0 ..< 4 { ok = !reset.done() && ok }
    check(ok && !reset.needsKeyframe && reset.take(keyframe: true), "a new stream begins with a keyframe anyway: none is asked for")

    let over = VideoBacklog(most: 4, steady: 4, patience: 5)
    for i in 0 ..< 4 { _ = over.take(keyframe: i == 0) }
    DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { over.close() }
    let ended = timed { ok = !over.take(keyframe: false) }
    for _ in 0 ..< 4 { ok = !over.done() && ok }
    check(ok && ended < 2 && !over.needsKeyframe && !over.take(keyframe: true), "the end wakes who waits, and nothing is asked for afterwards")

    print("silence:")
    var c = SilenceClock()
    c.start(100)
    var t = 100.0
    ok = true
    while t < 104 { t += 0.5; ok = abs(c.tick(t, received: nil) - (t - 100)) < 1e-9 && ok }
    check(ok, "the host's silence counts from the start")
    t += 20
    check(c.tick(t, received: 20) < 5 && !c.gone, "20 s in which this app stood still don't")
    c.heard(t)
    check(abs(c.tick(t + 0.5, received: 0) - 0.5) < 1e-9, "an answer ends it")
    var quiet = 0.0
    for i in 2 ... 14 { quiet = c.tick(t + Double(i) * 0.5, received: Double(i - 1) * 0.5) }
    check(abs(quiet - 7) < 1e-9 && c.gone, "a host that is gone is noticed in time")
    c.start(t)
    for i in 1 ... 40 { quiet = c.tick(t + Double(i) * 0.5, received: 0.1) }
    check(abs(quiet - 20) < 1e-9 && !c.gone, "one whose video still arrives isn't gone")
    _ = c.tick(t + 20.5, received: 0.1)
    check(c.gone, "unless it doesn't answer at all")
}
