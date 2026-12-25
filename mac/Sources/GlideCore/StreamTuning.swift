import Foundation

/// Mac host capture/encode defaults, chosen from `glide-host --encode-bench N --matrix` on an
/// M3 Pro (docs/LATENCY.md, "Capture size, frames in flight and frame rate"):
/// - two frames in flight: VideoToolbox pipelines them, so a 4K frame no longer waits behind the
///   previous one (4K60 capture -> encoded p50 31.7 -> 23.2 ms, 42 -> 60 fps); a third adds nothing;
/// - normal rate control: low-latency RC was slower at every size, and much slower pipelined;
/// - up to 120 fps where the encoder keeps up (1080p, 1440p); native 4K keeps up with 60 only,
///   so in fast and hybrid modes `CaptureSizeGovernor` drops 4K to 60 fps (keeping the width).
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

/// Fast and hybrid modes: when the encoder can't keep up, lowers the frame rate first and the
/// capture width only after that. Each governor follows one display, uncapped size and nominal rate.
/// Text stays sharp: a 4K screen at 60 fps beats 2560 px at 120 fps for a desktop.
///
/// "Can't keep up" is measured, not guessed: in a window of sustained motion (at least half the
/// current frame rate captured), more than `skipRatio` of the captured frames were replaced by a
/// newer one before the encoder took them. Two such windows in a row take one step: above
/// `fpsRung` fps, the frame rate drops to `fpsRung` at the same width (4K keeps up with 60 fps on
/// an M3 Pro, not 120); at or below it, the width steps down one rung (2560, then 1920; never
/// below 1920 or the native width). Stillness restores the width and allows one retry at full
/// speed. A second sustained overload holds the lower rate even across long pauses: a still
/// desktop tells us nothing about encoder throughput. Width recovery still backs off after
/// quick relapses (5 s, 20 s, then 60 s).
public struct CaptureSizeGovernor: Sendable {
    public static let rungs = [2560, 1920]
    /// The frame rate tried at the same width before the width is capped. 60 Hz, 120 Hz and
    /// 240 Hz displays all show 60 fps evenly.
    public static let fpsRung = 60
    /// Where the processor encodes: never wider than this, then 30 fps, then 1280 px.
    public static let processorWidth = 1920
    public static func processor(fps: Int) -> CaptureSizeGovernor {
        var g = CaptureSizeGovernor(fps: fps)
        g.widths = [1280]
        g.rate = 30
        return g
    }
    public static let defaultIdleSteps: [UInt64] = [5_000_000, 20_000_000, 60_000_000]

    /// One step down.
    public enum Step: Equatable, Sendable, CustomStringConvertible {
        /// Capture at this frame rate (same width).
        case fps(Int)
        /// Capture at most this wide.
        case width(Int)
        public var description: String {
            switch self {
            case .fps(let f): return "\(f) fps"
            case .width(let w): return "\(w) px"
            }
        }
    }

    /// The nominal frame rate (the session's, before any cap).
    public let fps: Int
    private var widths = CaptureSizeGovernor.rungs
    private var rate = CaptureSizeGovernor.fpsRung
    public let skipRatio: Double
    public let windowUs: UInt64
    /// Stillness needed before a lift, by the number of relapses so far (the last step repeats).
    public let idleSteps: [UInt64]
    /// A step down this soon after a lift counts as a relapse.
    public let relapseUs: UInt64

    /// The current width cap (nil = native).
    public private(set) var cap: Int?
    /// The current frame-rate cap (nil = the nominal rate).
    public private(set) var fpsCap: Int?
    /// The frame rate captures run at now.
    public var effectiveFps: Int { min(fps, fpsCap ?? fps) }
    private var windowStart: UInt64?
    private var captured = 0, skipped = 0
    private var strugglingWindows = 0
    private var lastCaptureUs: UInt64 = 0
    private var fpsDrops = 0
    public var holdingFps: Bool { fpsDrops >= 2 && fpsCap != nil }
    private var liftedAt: UInt64?
    /// Step-downs that came within `relapseUs` of a lift.
    public private(set) var relapses = 0
    /// The stillness the next lift needs.
    public var idleUs: UInt64 { idleSteps[min(relapses, idleSteps.count - 1)] }

    public init(fps: Int, skipRatio: Double = 0.15, windowUs: UInt64 = 1_000_000, idleSteps: [UInt64] = CaptureSizeGovernor.defaultIdleSteps,
                relapseUs: UInt64 = 60_000_000, cap: Int? = nil, fpsCap: Int? = nil) {
        self.fps = max(1, fps)
        self.skipRatio = skipRatio
        self.windowUs = windowUs
        self.idleSteps = idleSteps.isEmpty ? CaptureSizeGovernor.defaultIdleSteps : idleSteps
        self.relapseUs = relapseUs
        self.cap = cap
        self.fpsCap = fpsCap.flatMap { $0 < self.fps ? max(1, $0) : nil }
    }

    /// Takes the caps a (re)start actually committed (they can differ from this governor's when
    /// restarts overlap, e.g. a viewer mode change racing a step). Relapse history is kept.
    public mutating func adopt(cap: Int?, fpsCap: Int?) {
        self.cap = cap
        self.fpsCap = fpsCap.flatMap { $0 < fps ? max(1, $0) : nil }
    }

    /// A new capture start at `captureWidth`: counting starts over.
    public mutating func restarted(nowUs: UInt64) {
        windowStart = nowUs
        captured = 0; skipped = 0; strugglingWindows = 0
        lastCaptureUs = nowUs
    }

    /// A captured frame; `replacedPending` when it replaced one the encoder hadn't taken yet.
    /// Returns the step to re-capture with, or nil to carry on.
    public mutating func frameCaptured(nowUs: UInt64, replacedPending: Bool, captureWidth: Int) -> Step? {
        lastCaptureUs = nowUs
        let start = windowStart ?? nowUs
        if windowStart == nil { windowStart = nowUs }
        captured += 1
        if replacedPending { skipped += 1 }
        guard nowUs >= start, nowUs - start >= windowUs else { return nil }
        let seconds = Double(nowUs - start) / 1e6
        let busy = Double(captured) >= Double(effectiveFps) * seconds * 0.5
        let struggling = busy && Double(skipped) > Double(captured) * skipRatio
        strugglingWindows = struggling ? strugglingWindows + 1 : 0
        windowStart = nowUs
        captured = 0; skipped = 0
        guard strugglingWindows >= 2 else { return nil }
        let step: Step
        if effectiveFps > rate {
            step = .fps(rate)
        } else if let next = widths.first(where: { $0 < captureWidth }) {
            step = .width(next)
        } else {
            return nil
        }
        strugglingWindows = 0
        if let liftedAt, nowUs >= liftedAt, nowUs - liftedAt < relapseUs { relapses += 1 }
        liftedAt = nil
        switch step {
        case .fps(let f):
            fpsDrops += 1
            fpsCap = f
        case .width(let w): cap = w
        }
        return step
    }

    /// Returns true when stillness changed at least one cap. Restore native size even if
    /// full speed proved unsustainable twice.
    public mutating func idleCheck(nowUs: UInt64) -> Bool {
        guard cap != nil || (fpsCap != nil && !holdingFps), nowUs >= lastCaptureUs, nowUs - lastCaptureUs >= idleUs else { return false }
        cap = nil
        if !holdingFps { fpsCap = nil }
        liftedAt = nowUs
        return true
    }
}
