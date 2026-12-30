import Foundation
import GlideCore

// Mac host stream latency (docs/LATENCY.md, "Capture size, frames in flight and frame rate"):
// the video send queue (stale frames dropped instead of sent as a backlog, one keyframe per
// request), the re-capture decision on display changes, the fast-mode capture-size governor,
// and the tuning defaults.

func streamLatencyTests() {
    sendQueueTests()
    linkBacklogTests()
    recaptureTests()
    governorTests()
    tuningTests()
    hybridRefinementTests()
}

private func hybridRefinementTests() {
    print("hybrid sharp frames:")
    var s = HybridRefinement()
    func wait(_ now: UInt64, retry: UInt64 = 250_000) -> UInt64? {
        s.delayUs(now: now, screenArea: 1_000_000, settleUs: 200_000, retryUs: retry)
    }
    check(wait(0) == nil, "sharp: nothing to do before the first picture")
    s.largeChange(at: 0)
    check(wait(25_000) == 175_000, "sharp: a full frame's encode counts toward the settle delay")
    s.smallChange(area: 100, now: 190_000)
    check(wait(199_999) == 1 && wait(200_000) == 0, "sharp: a caret doesn't delay a whole picture")
    s.begin(now: 200_000)
    check(wait(500_000) == nil && !s.outdated, "sharp: one screenshot or encode at a time")
    s.largeChange(at: 510_000)
    s.largeChange(at: 505_000)  // an older base encode finished after the change
    check(s.outdated, "sharp: scrolling during capture or encode makes the IDR obsolete")
    s.finish(sent: false)
    check(wait(520_000) == 190_000, "sharp: re-arm from the newer change")
    s.begin(now: 710_000)
    s.finish(sent: false)
    check(wait(720_000) == 240_000 && wait(720_000, retry: 500_000) == 490_000,
          "sharp: a busy link preserves the request, an encoder failure respects backoff")
    s.begin(now: 1_210_000)
    s.smallChange(area: 100, now: 1_220_000)
    check(!s.outdated, "sharp: patch a small change over the new IDR")
    s.finish(sent: true)
    check(wait(3_220_000) == 7_990_000 && wait(11_210_000) == 0,
          "sharp: a single small edit during encode is remembered, spaced ten seconds apart")
    s.begin(now: 11_210_000)
    s.finish(sent: true)
    check(wait(20_000_000) == nil, "sharp: no repeat without another change")
    var stayedQuiet = true
    for i in 0..<30 {
        let now = 22_000_000 + UInt64(i) * 500_000
        s.smallChange(area: 100, now: now)
        if wait(now + 499_999) == 0 { stayedQuiet = false }
    }
    check(stayedQuiet, "sharp: a blinking caret never settles")
    check(wait(38_499_999) == 1 && wait(38_500_000) == 0, "sharp: two seconds of quiet after a tiny edit")
    s.begin(now: 38_500_000)
    s.finish(sent: true)
    s.smallChange(area: 30_001, now: 38_600_000)
    check(wait(39_600_000) == 1_900_000, "sharp: accumulated edits use the three-second interval")
    s.smallChange(area: 1, now: 41_000_000)
    check(wait(41_500_000) == 500_000 && wait(42_000_000) == 0, "sharp: accumulated edits need one quiet second")
}

private func sendQueueTests() {
    print("video send queue:")
    var q = VideoSendQueue<String>(maxAgeUs: 50_000, maxChannelBytes: 1_000_000)
    check(q.canEncode(nowUs: 0, channelBytesInFlight: 0), "send queue: empty and idle -> encode")
    q.push("k1", bytes: 900_000, baseKeyframe: true)
    check(!q.canEncode(nowUs: 0, channelBytesInFlight: 0), "send queue: a frame waiting -> don't encode another")
    let a = q.next(nowUs: 1_000)
    check(a?.item == "k1" && q.isEmpty, "send queue: an idle link takes the frame right away")
    check(q.keyframeUnsent, "send queue: a keyframe the stack hasn't taken counts as on its way")
    check(q.canEncode(nowUs: 20_000, channelBytesInFlight: 500_000), "send queue: young record in flight -> still encode")
    check(!q.canEncode(nowUs: 20_000, channelBytesInFlight: 1_000_000), "send queue: channel full of other traffic -> don't encode")

    // The link backs up: the keyframe sits unprocessed past maxAge.
    q.push("d1", bytes: 10_000, baseKeyframe: false)
    q.push("d2", bytes: 10_000, baseKeyframe: false)
    let d1 = q.next(nowUs: 20_000)
    check(d1?.item == "d1", "send queue: link keeping up -> frames go on")
    check(q.backedUp(nowUs: 60_000) && q.next(nowUs: 60_000) == nil, "send queue: oldest record older than maxAge -> backed up, nothing handed")
    check(!q.canEncode(nowUs: 60_000, channelBytesInFlight: 0), "send queue: backed up -> don't encode")
    // A new keyframe makes the waiting delta stale.
    q.push("d3", bytes: 10_000, baseKeyframe: false)
    let droppedForKey = q.push("k2", bytes: 900_000, baseKeyframe: true)
    check(droppedForKey == 2 && q.queued.map(\.item) == ["k2"], "send queue: a base keyframe drops the deltas queued before it")
    // A sharp frame (not a base keyframe) never drops anything.
    q.push("s1", bytes: 400_000, baseKeyframe: false)
    check(q.queued.map(\.item) == ["k2", "s1"], "send queue: a sharp IDR drops nothing")
    // The stack takes the first keyframe and the delta: the queue drains in order.
    q.processed(a!.token)
    q.processed(d1!.token)
    check(!q.backedUp(nowUs: 70_000), "send queue: records processed -> not backed up")
    let b = q.next(nowUs: 70_000), c = q.next(nowUs: 70_000)
    check(b?.item == "k2" && c?.item == "s1" && q.next(nowUs: 70_000) == nil, "send queue: drains in order once the link keeps up")
    q.processed(b!.token); q.processed(c!.token)
    check(!q.keyframeUnsent, "send queue: keyframe taken by the stack -> a new request needs a new keyframe")

    // Capture restart: everything queued is stale.
    q.push("old1", bytes: 1, baseKeyframe: false)
    q.push("old2", bytes: 1, baseKeyframe: false)
    q.push("old3", bytes: 1, baseKeyframe: false)
    let h = q.next(nowUs: 100_000)  // one goes out; the link then stalls
    check(h?.item == "old1", "send queue: first frame of the burst handed")
    check(q.next(nowUs: 200_000) == nil, "send queue: stalled link holds the rest")
    check(q.dropAll() == 2 && q.isEmpty, "send queue: capture restart drops what's still queued")
    check(q.takeDropped() == 4 && q.takeDropped() == 0, "send queue: stale frames counted (2 before the keyframe, 2 at the restart)")
    q.processed(h!.token)
    check(q.handedCount == 0, "send queue: handed records forgotten once processed")

    // Keyframe storm on a slow link: three re-captures, each with a 1 MB keyframe, while the
    // first is still going out. Only the newest keyframe follows the first.
    var s = VideoSendQueue<Int>(maxAgeUs: 50_000)
    s.push(1, bytes: 1_000_000, baseKeyframe: true)
    let first = s.next(nowUs: 0)!
    for (i, t) in [(2, UInt64(100_000)), (3, UInt64(300_000)), (4, UInt64(500_000))] {
        s.dropAll()  // the re-capture's VideoConfig
        s.push(i, bytes: 1_000_000, baseKeyframe: true)
        check(s.next(nowUs: t) == nil, "send queue: keyframe \(i) waits while the link is backed up")
    }
    s.processed(first.token)
    check(s.next(nowUs: 900_000)?.item == 4 && s.isEmpty && s.takeDropped() == 2, "send queue: keyframe storm -> only the newest keyframe follows the first (2 MB never sent)")
}

private func linkBacklogTests() {
    print("link backlog budget:")
    var b = LinkBacklog(floorBytes: 128 * 1024, targetUs: 100_000)
    check(b.rate == nil && b.budget == 1024 * 1024, "backlog: rate unknown -> 1 MiB budget")
    // A fast link that never backs up: the rate is never measured, nothing is held back.
    var processed = 0
    for i in 0..<100 {
        processed += 150_000
        b.sample(nowUs: UInt64(i) * 16_667, processedTotal: processed, unacked: 20_000)
    }
    check(b.rate == nil && !b.backedUp(pending: 300_000), "backlog: an idle socket measures nothing and holds nothing back")
    // A 20 Mbps link (2.5 MB/s) with 1 MB unacknowledged in the socket.
    var acked = 0
    var t: UInt64 = 0
    for _ in 0..<40 {
        t += 25_000
        acked += 62_500  // 2.5 MB/s
        b.sample(nowUs: t, processedTotal: acked + 1_000_000, unacked: 1_000_000)
    }
    let r = b.rate ?? 0
    check(abs(r - 2_500_000) < 100_000, "backlog: drain rate measured while backed up (\(Int(r)) B/s)")
    check(b.budget == 250_000, "backlog: budget = 100 ms at the link rate")
    check(b.backedUp(pending: 1_000_000) && !b.backedUp(pending: 200_000), "backlog: 400 ms queued -> hold back; 80 ms -> encode")
    // Very slow link: the floor still lets a frame through.
    var slow = LinkBacklog(floorBytes: 128 * 1024)
    t = 0; acked = 0
    for _ in 0..<40 { t += 25_000; acked += 2_500; slow.sample(nowUs: t, processedTotal: acked + 500_000, unacked: 500_000) }
    check(slow.budget == 128 * 1024, "backlog: 0.8 Mbps link -> the 128 KiB floor")
    // Unacked drops below half the floor: the window starts over, the rate is kept.
    b.sample(nowUs: t + 25_000, processedTotal: 10_000_000, unacked: 10_000)
    check(b.rate == r, "backlog: link caught up -> last rate kept for the next backlog")
}

private func recaptureTests() {
    print("re-capture on display changes:")
    let t = CaptureTarget(displayID: 11, pointWidth: 1920, pointHeight: 1080, pixelWidth: 3840, pixelHeight: 2160, captureWidth: 3840, captureHeight: 2160)
    check(!CaptureTarget.recaptureNeeded(running: t, wanted: t), "re-capture: same display, mode and size (a monitor left the mirror) -> keep capturing")
    var other = t; other.displayID = 1
    check(CaptureTarget.recaptureNeeded(running: t, wanted: other), "re-capture: another display -> re-capture")
    var scaled = t; scaled.pointWidth = 3840; scaled.pointHeight = 2160
    check(CaptureTarget.recaptureNeeded(running: t, wanted: scaled), "re-capture: same pixels, different scale -> re-capture")
    var capped = t; capped.captureWidth = 2560; capped.captureHeight = 1440
    check(CaptureTarget.recaptureNeeded(running: t, wanted: capped), "re-capture: new max width -> re-capture")
    check(CaptureTarget.recaptureNeeded(running: nil, wanted: t), "re-capture: capture not running -> re-capture")
    check(CaptureTarget.recaptureNeeded(running: t, wanted: nil), "re-capture: mode unknown -> re-capture")
}

private func governorTests() {
    print("capture size governor (fast and hybrid modes):")
    // 4K at 120 fps, two in flight: ~25% of frames skipped (the bench), sustained.
    var g = CaptureSizeGovernor(fps: 120)
    g.restarted(nowUs: 0)
    var now: UInt64 = 0
    var step: CaptureSizeGovernor.Step?
    func feed(_ g: inout CaptureSizeGovernor, seconds: Double, fps: Int, skipEvery: Int, width: Int) -> CaptureSizeGovernor.Step? {
        let n = Int(seconds * Double(fps))
        for i in 0..<n {
            now += UInt64(1_000_000 / fps)
            if let s = g.frameCaptured(nowUs: now, replacedPending: skipEvery > 0 && i % skipEvery == 0, captureWidth: width) { return s }
        }
        return nil
    }
    step = feed(&g, seconds: 1.05, fps: 120, skipEvery: 4, width: 3840)
    check(step == nil, "governor: one struggling window is not enough")
    step = feed(&g, seconds: 1.2, fps: 120, skipEvery: 4, width: 3840)
    check(step == .fps(60) && g.fpsCap == 60 && g.cap == nil && g.effectiveFps == 60,
          "governor: two struggling windows at 4K120 -> 60 fps, still 3840 wide (frame rate before width)")

    // 4K at 60: nothing skipped (the bench) -> keeps up, stays native.
    g.restarted(nowUs: now)
    step = feed(&g, seconds: 5, fps: 60, skipEvery: 0, width: 3840)
    check(step == nil && g.cap == nil && g.fpsCap == 60, "governor: 4K60 keeping up -> no further step")

    // Still struggling at 60 fps: only now does the width step down, and the rate stays 60.
    var slow = CaptureSizeGovernor(fps: 120)
    slow.restarted(nowUs: now)
    step = feed(&slow, seconds: 2.2, fps: 120, skipEvery: 4, width: 3840)
    check(step == .fps(60), "governor: slow encoder, first step is 60 fps")
    slow.restarted(nowUs: now)
    step = feed(&slow, seconds: 2.2, fps: 60, skipEvery: 4, width: 3840)
    check(step == .width(2560) && slow.cap == 2560 && slow.fpsCap == 60, "governor: still struggling at 4K60 -> 2560 wide at 60 fps")
    slow.restarted(nowUs: now)
    step = feed(&slow, seconds: 2.2, fps: 60, skipEvery: 2, width: 2560)
    check(step == .width(1920), "governor: still struggling at 2560 -> 1920")
    slow.restarted(nowUs: now)
    step = feed(&slow, seconds: 5, fps: 60, skipEvery: 2, width: 1920)
    check(step == nil, "governor: never below 1920")

    // Busy is judged against the current rate: 40 captures a second at a 60 fps cap is sustained
    // motion (at least half of 60), though it would not be against the nominal 120.
    var capped = CaptureSizeGovernor(fps: 120, fpsCap: 60)
    capped.restarted(nowUs: now)
    step = feed(&capped, seconds: 2.2, fps: 40, skipEvery: 4, width: 3840)
    check(step == .width(2560), "governor: busy counted against the capped rate (40 of 60, not 40 of 120)")
    var uncapped = CaptureSizeGovernor(fps: 120)
    uncapped.restarted(nowUs: now)
    step = feed(&uncapped, seconds: 2.2, fps: 40, skipEvery: 4, width: 3840)
    check(step == nil, "governor: 40 captures a second at 120 fps nominal is not sustained motion")

    // A 60 fps session goes straight to the width.
    var at60 = CaptureSizeGovernor(fps: 60)
    at60.restarted(nowUs: now)
    step = feed(&at60, seconds: 2.2, fps: 60, skipEvery: 4, width: 3840)
    check(step == .width(2560) && at60.fpsCap == nil, "governor: at 60 fps nominal, the first step is the width")

    // The processor encodes: 30 fps comes before a smaller picture, and 1280 px is the end.
    var cpu = CaptureSizeGovernor.processor(fps: 60)
    cpu.restarted(nowUs: now)
    step = feed(&cpu, seconds: 2.2, fps: 60, skipEvery: 2, width: 1920)
    check(step == .fps(30), "governor: the processor encodes, first step is 30 fps")
    cpu.restarted(nowUs: now)
    step = feed(&cpu, seconds: 2.2, fps: 30, skipEvery: 2, width: 1920)
    check(step == .width(1280) && cpu.fpsCap == 30, "governor: the processor encodes, then 1280 px")
    cpu.restarted(nowUs: now)
    step = feed(&cpu, seconds: 5, fps: 30, skipEvery: 2, width: 1280)
    check(step == nil, "governor: the processor encodes, never below 1280")

    // Overlapping restarts: a fresh, uncapped governor (a viewer mode change) and then a start that
    // committed the 60 fps step from before. The governor adopts it and can still lift it.
    var raced = CaptureSizeGovernor(fps: 90)
    raced.adopt(cap: nil, fpsCap: 60)
    raced.restarted(nowUs: now)
    check(raced.fpsCap == 60 && raced.effectiveFps == 60, "governor: adopts the committed 60 fps cap after overlapping restarts")
    check(raced.idleCheck(nowUs: now + 5_000_000) && raced.fpsCap == nil && raced.effectiveFps == 90, "governor: an adopted cap is lifted when the screen is still")
    var moot = CaptureSizeGovernor(fps: 30, fpsCap: 60)
    check(moot.fpsCap == nil && !moot.idleCheck(nowUs: now + 60_000_000), "governor: a cap at or above the nominal rate is moot (no lift re-capture)")
    moot.adopt(cap: nil, fpsCap: 30)
    check(moot.fpsCap == nil, "governor: adopting a cap equal to the nominal rate keeps none")

    // Sparse updates (typing) never count as struggling, even if every one was skipped.
    var sparse = CaptureSizeGovernor(fps: 60)
    sparse.restarted(nowUs: now)
    step = feed(&sparse, seconds: 5, fps: 10, skipEvery: 1, width: 3840)
    check(step == nil, "governor: sparse frames are not sustained motion")

    // Lifting after the screen has been still (counted from the last frame or capture start).
    g.restarted(nowUs: now)
    check(!g.idleCheck(nowUs: now + 1_000_000), "governor: 1 s still -> keep the cap")
    check(g.idleCheck(nowUs: now + 5_000_000) && g.cap == nil && g.fpsCap == nil && g.effectiveFps == 120,
          "governor: 5 s still -> lift the caps (back to 120 fps)")
    check(!g.idleCheck(nowUs: now + 10_000_000), "governor: nothing to lift -> no re-capture")
    let liftedAt = now + 5_000_000
    now = liftedAt
    g.restarted(nowUs: now)
    step = feed(&g, seconds: 2.2, fps: 120, skipEvery: 4, width: 3840)
    check(step == .fps(60) && g.relapses == 1 && g.idleUs == 20_000_000, "governor: struggling again within a minute of a lift -> 60 fps, next lift needs 20 s still")
    check(!g.idleCheck(nowUs: now + 10_000_000) && g.fpsCap == 60, "governor: after a relapse, 10 s still is not enough")
    g.adopt(cap: nil, fpsCap: 60)
    g.restarted(nowUs: now)
    check(g.holdingFps && !g.idleCheck(nowUs: now + 3_600_000_000) && g.effectiveFps == 60,
          "governor: a second failure holds 60 through a restart and an hour of stillness")
    step = feed(&g, seconds: 2.2, fps: 60, skipEvery: 4, width: 3840)
    check(step == .width(2560) && g.relapses == 1, "governor: frame rate then width after one lift counts one relapse")
    now += 20_000_000
    check(g.idleCheck(nowUs: now) && g.cap == nil && g.fpsCap == 60, "governor: restore full width independently of the held rate")
    g.restarted(nowUs: now)
    step = feed(&g, seconds: 2.2, fps: 60, skipEvery: 4, width: 3840)
    check(step == .width(2560) && g.relapses == 2 && g.idleUs == 60_000_000, "governor: a second width relapse needs 60 s still")
    now += 60_000_000
    check(g.idleCheck(nowUs: now) && g.cap == nil && g.effectiveFps == 60, "governor: another width recovery still keeps 60 fps")

    var fresh = CaptureSizeGovernor(fps: 120)
    fresh.restarted(nowUs: now)
    step = feed(&fresh, seconds: 5, fps: 120, skipEvery: 0, width: 3840)
    check(step == nil && fresh.effectiveFps == 120, "governor: a capable encoder keeps 4K120 on a fresh target")
    // A second overload after a long pause still counts, independently of width relapse timing.
    now += 120_000_000
    slow.restarted(nowUs: now)
    now += 5_000_000
    check(slow.idleCheck(nowUs: now) && slow.cap == nil && slow.fpsCap == nil, "governor: first recovery lifts both caps")
    now += 120_000_000
    slow.restarted(nowUs: now)
    step = feed(&slow, seconds: 2.2, fps: 120, skipEvery: 4, width: 3840)
    check(step == .fps(60) && slow.relapses == 0 && slow.holdingFps, "governor: long pauses do not grant extra high-rate retries")
}

private func tuningTests() {
    print("stream tuning defaults:")
    check(StreamTuning.inFlight(env: nil) == 2, "tuning: two frames in flight by default")
    check(StreamTuning.inFlight(env: "1") == 1 && StreamTuning.inFlight(env: " 3 ") == 3, "tuning: GLIDE_INFLIGHT overrides")
    check(StreamTuning.inFlight(env: "0") == 1 && StreamTuning.inFlight(env: "99") == 4 && StreamTuning.inFlight(env: "x") == 2, "tuning: GLIDE_INFLIGHT clamped to 1...4, junk ignored")
    check(StreamTuning.defaultFpsCap == 120, "tuning: host fps cap 120 (the viewer's refresh caps it further)")
    check(SetModeLimits.clamp(bitrateKbps: 0, maxFps: 240, hostFps: StreamTuning.defaultFpsCap, currentFps: 60).fps == 120, "tuning: a 240 Hz viewer gets 120 fps")
}
