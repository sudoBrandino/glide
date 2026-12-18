import Foundation

/// Mac host capture/encode defaults, chosen from `glide-host --encode-bench N --matrix` on an
/// M3 Pro (docs/LATENCY.md, "Capture size, frames in flight and frame rate"):
/// - two frames in flight: VideoToolbox pipelines them, so a 4K frame no longer waits behind the
///   previous one (4K60 capture -> encoded p50 31.7 -> 23.2 ms, 42 -> 60 fps); a third adds nothing;
/// - normal rate control: low-latency RC was slower at every size, and much slower pipelined;
/// - up to 120 fps where the encoder keeps up (1080p, 1440p); native 4K keeps up with 60 only,
///   which `CaptureSizeGovernor` handles in fast and hybrid modes.
public enum StreamTuning {
    /// Base frames inside VideoToolbox at once.
    public static let defaultInFlight = 2
    /// Host frame-rate cap (the viewer's refresh rate, from ClientHello, caps it further).
    public static let defaultFpsCap = 120

    /// `GLIDE_INFLIGHT` (1...4) or the default.
    public static func inFlight(env: String?) -> Int {
        guard let env, let n = Int(env.trimmingCharacters(in: .whitespaces)) else { return defaultInFlight }
        return max(1, min(n, 4))
    }
}

/// What a capture start captures. A display reconfiguration only needs a re-capture (and with it a
/// new keyframe) when this changes; a monitor joining or leaving a mirror set, or another
/// display's arrangement changing, leaves it alone.
public struct CaptureTarget: Equatable, Sendable, CustomStringConvertible {
    public var displayID: UInt32
    /// The display's size in points and pixels (the backing scale follows from them).
    public var pointWidth: Int, pointHeight: Int
    public var pixelWidth: Int, pixelHeight: Int
    /// The encoded size.
    public var captureWidth: Int, captureHeight: Int

    public init(displayID: UInt32, pointWidth: Int, pointHeight: Int, pixelWidth: Int, pixelHeight: Int, captureWidth: Int, captureHeight: Int) {
        self.displayID = displayID
        self.pointWidth = pointWidth; self.pointHeight = pointHeight
        self.pixelWidth = pixelWidth; self.pixelHeight = pixelHeight
        self.captureWidth = captureWidth; self.captureHeight = captureHeight
    }

    public var description: String {
        "display \(displayID) \(pointWidth)x\(pointHeight)pt (\(pixelWidth)x\(pixelHeight)px) -> \(captureWidth)x\(captureHeight)"
    }

    /// Whether a display configuration change needs a re-capture. Unknown on either side (no
    /// running capture, a mode CoreGraphics can't report) re-captures, as before.
    public static func recaptureNeeded(running: CaptureTarget?, wanted: CaptureTarget?) -> Bool {
        guard let running, let wanted else { return true }
        return running != wanted
    }
}

/// Fast and hybrid modes: caps the capture width while the encoder can't keep up with the frame
/// rate at the native size, and lifts the cap again once the screen has been still for a while.
///
/// "Can't keep up" is measured, not guessed: in a window of sustained motion (at least half the
/// frame rate captured), more than `skipRatio` of the captured frames were replaced by a newer one
/// before the encoder took them. Two such windows in a row step the cap down one rung
/// (2560, then 1920; never below 1920 or the native width). Once no frame has been captured for
/// `idleUs`, the cap is lifted (a re-capture while nothing moves, so a still screen, and in hybrid
/// mode its sharp layer, gets the native size back). When the encoder falls behind again within
/// `relapseUs` of a lift, the next lift needs a longer stillness (`idleSteps`: 5 s, 20 s, then
/// 60 s), so content that keeps doing it re-captures rarely but never stays capped for good.
public struct CaptureSizeGovernor: Sendable {
    public static let rungs = [2560, 1920]
    public static let defaultIdleSteps: [UInt64] = [5_000_000, 20_000_000, 60_000_000]
    public let fps: Int
    public let skipRatio: Double
    public let windowUs: UInt64
    /// Stillness needed before a lift, by the number of relapses so far (the last step repeats).
    public let idleSteps: [UInt64]
    /// A step down this soon after a lift counts as a relapse.
    public let relapseUs: UInt64

    /// The current cap (nil = native).
    public private(set) var cap: Int?
    private var windowStart: UInt64?
    private var captured = 0, skipped = 0
    private var strugglingWindows = 0
    private var lastCaptureUs: UInt64 = 0
    private var liftedAt: UInt64?
    /// Step-downs that came within `relapseUs` of a lift.
    public private(set) var relapses = 0
    /// The stillness the next lift needs.
    public var idleUs: UInt64 { idleSteps[min(relapses, idleSteps.count - 1)] }

    public init(fps: Int, skipRatio: Double = 0.15, windowUs: UInt64 = 1_000_000, idleSteps: [UInt64] = CaptureSizeGovernor.defaultIdleSteps,
                relapseUs: UInt64 = 60_000_000, cap: Int? = nil) {
        self.fps = max(1, fps)
        self.skipRatio = skipRatio
        self.windowUs = windowUs
        self.idleSteps = idleSteps.isEmpty ? CaptureSizeGovernor.defaultIdleSteps : idleSteps
        self.relapseUs = relapseUs
        self.cap = cap
    }

    /// A new capture start at `captureWidth`: counting starts over.
    public mutating func restarted(nowUs: UInt64) {
        windowStart = nowUs
        captured = 0; skipped = 0; strugglingWindows = 0
        lastCaptureUs = nowUs
    }

    /// A captured frame; `replacedPending` when it replaced one the encoder hadn't taken yet.
    /// Returns a new cap to re-capture with, or nil to carry on.
    public mutating func frameCaptured(nowUs: UInt64, replacedPending: Bool, captureWidth: Int) -> Int? {
        lastCaptureUs = nowUs
        let start = windowStart ?? nowUs
        if windowStart == nil { windowStart = nowUs }
        captured += 1
        if replacedPending { skipped += 1 }
        guard nowUs >= start, nowUs - start >= windowUs else { return nil }
        let seconds = Double(nowUs - start) / 1e6
        let busy = Double(captured) >= Double(fps) * seconds * 0.5
        let struggling = busy && Double(skipped) > Double(captured) * skipRatio
        strugglingWindows = struggling ? strugglingWindows + 1 : 0
        windowStart = nowUs
        captured = 0; skipped = 0
        guard strugglingWindows >= 2, let next = Self.rungs.first(where: { $0 < captureWidth }) else { return nil }
        strugglingWindows = 0
        if let liftedAt, nowUs >= liftedAt, nowUs - liftedAt < relapseUs { relapses += 1 }
        liftedAt = nil
        cap = next
        return next
    }

    /// Periodic check while capturing: lift the cap once the screen has been still for `idleUs`.
    /// Returns true when the cap was lifted (re-capture at the native width).
    public mutating func idleCheck(nowUs: UInt64) -> Bool {
        guard cap != nil, nowUs >= lastCaptureUs, nowUs - lastCaptureUs >= idleUs else { return false }
        cap = nil
        liftedAt = nowUs
        return true
    }
}
