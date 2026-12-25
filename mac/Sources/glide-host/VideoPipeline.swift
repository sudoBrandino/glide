import CoreMedia
import VideoToolbox
import Foundation
import GlideCore
@preconcurrency import ScreenCaptureKit

/// Screen capture (ScreenCaptureKit) -> hardware encode, with latest-frame-wins scheduling,
/// network backpressure, dirty-rect tracking and (hybrid mode) a 4:4:4 refinement layer.
///
/// Modes:
///  - fast:   base layer only, 4:2:0, idle "refresh" re-encodes for quality.
///  - sharp:  base layer only, 4:4:4 every frame.
///  - hybrid: base layer 4:2:0 while the screen changes (with dirty rects), plus a standalone
///            4:4:4 IDR on the sharp layer once the screen has been still for `sharpDelay`.
final class VideoPipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    struct Options {
        var displayID: CGDirectDisplayID
        var mode: StreamMode
        var codec: Codec
        var fps: Int
        var bitrateKbps: Int  // 0 = auto
        var maxWidth: Int
        /// Fast and hybrid modes: the width `CaptureSizeGovernor` capped the capture at because the encoder
        /// couldn't keep up at the native size (nil = native). Kept across restarts.
        var adaptiveCap: Int? = nil
        /// Fast and hybrid modes: the frame rate `CaptureSizeGovernor` capped the capture at because the
        /// encoder couldn't keep up at `fps` (nil = `fps`). Kept across restarts.
        var adaptiveFps: Int? = nil
        /// The processor encodes: start smaller, and step further down.
        var onProcessor = false
        /// An extra stream's (PROTOCOL.md §13): captures `displayID` and never another one. The main
        /// stream follows `ActiveDisplay`.
        var fixed = false

        func changesOnlyRate(from old: Options) -> Bool {
            displayID == old.displayID && mode == old.mode && codec == old.codec &&
                bitrateKbps == old.bitrateKbps && maxWidth == old.maxWidth && adaptiveCap == old.adaptiveCap &&
                (fps != old.fps || adaptiveFps != old.adaptiveFps)
        }

        func ceiling(width: Int, height: Int, chroma: Chroma) -> Int {
            if bitrateKbps > 0 { return bitrateKbps * 1000 }
            return min(Int(Double(width * height * effectiveFps) * (chroma == .yuv444 ? 0.25 : 0.2)), 250_000_000)
        }

        /// The width a start captures at most.
        var effectiveMaxWidth: Int { min(maxWidth, adaptiveCap ?? .max, onProcessor ? CaptureSizeGovernor.processorWidth : .max) }
        /// The frame rate a start captures at (1...240).
        var effectiveFps: Int { max(1, min(fps, adaptiveFps ?? .max, 240)) }
        /// `fps` clamped to 1...240: what `CaptureSizeGovernor` steps down from.
        var nominalFps: Int { max(1, min(fps, 240)) }
    }

    struct Frame {
        let data: Data
        let keyframe: Bool
        let captureUs: UInt64
        let refresh: Bool
        let sharp: Bool
        let rects: [FrameRect]?
        /// Host-clock stamps (µs) for FrameTiming (PROTOCOL.md §3.4): the capture callback ran,
        /// the buffer was handed to the encoder, the encoder output arrived.
        var callbackUs: UInt64? = nil
        var submitUs: UInt64? = nil
        var encodedUs: UInt64? = nil
    }

    /// Called on `queue` with each encoded access unit.
    var onFrame: ((Frame) -> Void)?
    /// Called on `queue` when the encoded config changes (before the next keyframe).
    /// `sharp` is the refinement-layer config in hybrid mode.
    var onConfig: ((_ base: VideoConfig, _ sharp: VideoConfig?) -> Void)?
    /// Returns false when the network is backed up and new frames should be skipped.
    var canSend: () -> Bool = { true }
    /// Called on `queue`. Freeze sampling until this decision is applied or a new capture
    /// supersedes it. Otherwise slow configuration updates could count old frames at the new rate.
    var onAdaptiveCap: ((AdaptiveChange) -> Void)?
    struct AdaptiveChange: Equatable {
        let generation: UInt64
        let width: Int?
        let fps: Int?
    }
    private var pendingAdaptive: AdaptiveChange?
    /// A new ceiling: returns what the line takes of it.
    var onCeilingChanged: ((Int) -> Int?)?
    /// Inside `lifecycle`, before a display is captured: ends the extra stream that shows it (§13).
    var makeRoom: ((CGDirectDisplayID) async -> Void)?

    /// System audio rides on the base stream when set (see AudioPipeline). Set before `start()`.
    var audio: AudioPipeline?

    let queue = DispatchQueue(label: "glide.video", qos: .userInteractive)
    private let diffQueue = DispatchQueue(label: "glide.video.diff", qos: .userInteractive)
    private let tileDiffer = TileDiff.Differ()
    /// Read from any thread (Session, the pipeline queue); written inside `lifecycle` and by
    /// `setMaxWidth`. Guarded by `optionsLock`.
    var options: Options { optionsLock.withLock { optionsValue } }
    private var optionsValue: Options
    private let optionsLock = NSLock()
    private func updateOptions(_ body: (inout Options) -> Void) { optionsLock.withLock { body(&optionsValue) } }
    /// The base stream of the current (or in-progress) start. Set and cleared on `queue`, only by
    /// operations inside `lifecycle`.
    private var baseStream: SCStream?
    /// On-demand sharp capture filter/config for hybrid mode (used with `SCScreenshotManager`).
    private var sharpFilter: SCContentFilter?
    private var sharpConfig: SCStreamConfiguration?
    /// Bumped on every start/teardown so stale async callbacks (encode, diff, sharp screenshot) are ignored.
    private var sessionGen: UInt64 = 0
    /// start / stop / restart / shutdown run one at a time (they await ScreenCaptureKit).
    private let lifecycle = SerialGate()
    /// A stop requested while a start is still awaiting cancels that start (see `StopEpoch`).
    private let epoch = StopEpoch()

    /// A start that gave up because the pipeline was stopped (or shut down) meanwhile.
    struct Stopped: LocalizedError {
        let final: Bool
        var errorDescription: String? { final ? "capture was shut down" : "capture was stopped while starting" }
    }
    private var encoder: VideoEncoder?
    private var sharpEncoder: VideoEncoder?
    /// The base encoder's current ceiling (bits/s): auto or the viewer's
    /// SetMode rate. The rate controller's ceiling (PROTOCOL.md §9.8). `optionsLock`.
    private var ceilingBpsValue = 0
    var ceilingBps: Int { optionsLock.withLock { ceilingBpsValue } }

    /// Sets the running base encoder's target bitrate (the rate controller).
    func setLiveBitrate(_ bps: Int) {
        queue.async { [weak self] in
            guard let self else { return }
            // Feedback queued just before a downshift may still reflect the old ceiling.
            self.encoder?.setProperty(kVTCompressionPropertyKey_AverageBitRate, min(bps, self.ceilingBps) as CFNumber)
        }
    }
    private(set) var config: VideoConfig?
    /// Configs of the current start not yet passed to `onConfig`: announced once capture is running
    /// (or before its first frame, whichever comes first), never for a start that failed.
    private var pendingConfig: (base: VideoConfig, sharp: VideoConfig?)?

    // Scheduling state (queue-confined)
    /// `us` = SCK presentation time (capture), `cb` = when our capture callback ran.
    private var latest: (pb: CVPixelBuffer, us: UInt64, cb: UInt64)?
    private var prevBase: CVPixelBuffer?
    private var dirty = false
    private var encoding = 0
    private var sharpEncoding = false
    /// Base frames inside VideoToolbox at once (StreamTuning.inFlight, `GLIDE_INFLIGHT`).
    private var maxInFlight: Int { encoder?.oneAtATime == true ? 1 : allowedInFlight }
    private let allowedInFlight = StreamTuning.inFlight(env: ProcessInfo.processInfo.environment["GLIDE_INFLIGHT"])
    /// Base encodes in flight that were submitted as forced keyframes.
    private var keyEncodesInFlight = 0
    /// With more than one frame in flight, a `lost` frame (it may be in the encoder's reference
    /// chain but never reaches the viewer) makes the deltas already submitted after it
    /// undecodable: drop base output until the keyframe it requested comes out.
    private var discardUntilKeyframe = false
    private var refinesLeft = 0
    private var nextIsRefresh = false
    private var lastNewFrameAt: UInt64 = 0
    private var lastBaseCaptureUs: UInt64 = 0
    /// Consecutive base encodes that delivered nothing (reset by a delivered frame and on start).
    private var encodeFailures = 0
    private static let maxEncodeFailures = 20
    /// Capture time of the newest buffer handed to the base encoder.
    private var lastSubmittedUs: UInt64 = 0
    /// Changes not yet delivered on the base layer: (capture time, rects or nil = full frame).
    /// Consumed by the encoded frame whose capture is at least as new (rects attach at send time,
    /// so the pixel diff runs in parallel with the hardware encode).
    private var pendingChanges: [(us: UInt64, rects: [CGRect]?)] = []
    /// Past this many pending changes (the network is backed up), newer ones collapse into one
    /// full-frame marker: the next frame is a full update anyway, and merging thousands of rects
    /// would cost O(n²).
    private static let maxPendingChanges = 64
    /// Capture timestamps of pixel diffs currently running on `diffQueue` (FIFO).
    private var inFlightDiffs: [UInt64] = []
    /// Encoded frames waiting for an earlier-or-equal diff on `diffQueue` so rects attach accurately
    /// and wire frame order is strictly preserved.
    private struct PendingEncoded {
        let data: Data
        let keyframe: Bool
        let captureUs: UInt64
        let isRefresh: Bool
        let callbackUs: UInt64
        let submitUs: UInt64
        let encodedUs: UInt64
    }
    private var awaitingDiff: [PendingEncoded] = []
    private var idleTimer: DispatchSourceTimer?
    private var idleTimerDeadlineUs: UInt64 = .max
    private var running = false
    private var frameSize = CGSize.zero
    private let sharpDelayUs: UInt64 = UInt64(ProcessInfo.processInfo.environment["GLIDE_SHARP_DELAY_MS"].flatMap { UInt64($0) } ?? 200) * 1000
    private let noDiff: Bool
    private let noSharpStream: Bool
    private var lastSignificantAt: UInt64 = 0
    private var lastSharpAt: UInt64 = 0
    private var dirtySinceSharp = true
    /// A large change happened since the last sharp frame (sharpen once it settles).
    private var significantSinceSharp = true
    /// Area (px) of small changes since the last sharp frame (sharpen once it adds up and goes quiet).
    private var smallAreaSinceSharp: CGFloat = 0
    private var colorLogged = 0
    private var sharpCaptureUs: UInt64 = 0
    /// Base-layer changes captured at or after the sharp frame's request, re-sent as a patch after it.
    private var rectsDuringSharp: [CGRect] = []
    private var fullDuringSharp = false
    private static let maxRectsDuringSharp = 256
    /// Spacing, encoder rebuilds and give-up after failed sharp frames (GlideCore SharpRetryPolicy).
    private var sharpRetry = SharpRetryPolicy()
    /// The sharp layer `disableSharp` turned off in this capture: what it needs to come back, and
    /// when it went off (`resumeSharpIfDue` tries it again after `SharpRetryPolicy.reprobeAfterUs`).
    private var sharpSuspended: (filter: SCContentFilter, config: SCStreamConfiguration, settings: VideoEncoder.Settings, atUs: UInt64)?
    // While small areas keep changing (spinners, clocks), re-sharpen at most this often: each 4K 4:4:4
    // IDR occupies the encoder ~25-40 ms and delays base frames behind it.
    private let sharpMinIntervalUs: UInt64 = 3_000_000
    private var debugRects = Int(ProcessInfo.processInfo.environment["GLIDE_DEBUG_RECTS"] ?? "") ?? 0
    /// Encoder PTS: a frame counter at the nominal rate (default), or wall-clock time
    /// (`GLIDE_PTS=wallclock`). VideoToolbox's real-time mode paces itself by PTS gaps: an
    /// isolated frame after an idle period (the usual interactive case: one keystroke, one frame)
    /// measured ~20 ms to encode at 2560x1440 with wall-clock PTS vs ~11 ms with consecutive
    /// PTS, at the same size (docs/LATENCY.md). The PTS is not used for anything else.
    private let wallclockPts = ProcessInfo.processInfo.environment["GLIDE_PTS"] == "wallclock"
    private var basePts = CMTime.zero
    private var sharpPtsIndex: Int64 = 0

    /// Mode / effective rate of the current start, copied from `options` on `queue` when it starts
    /// (queue-confined: read per frame without taking `optionsLock`).
    private var hybridActive = false
    private var ptsFps = 60
    /// Queue-confined (see `hybridActive`).
    private var hybrid: Bool { hybridActive }

    // Stats
    var stats = Stats()
    struct Stats {
        var captured = 0, encoded = 0, skippedBusy = 0, skippedNet = 0, bytes = 0, keyframes = 0
        var sharpSent = 0, sharpDropped = 0, rectFrames = 0, rectCount = 0
        var identical = 0
        /// Base frames encoded but not sent: submitted behind a lost frame (see discardUntilKeyframe).
        var discarded = 0
        /// Viewer keyframe requests already covered by a keyframe on its way (not encoded again).
        var keyframeRequestsCoalesced = 0
        var encodeMs: [Double] = [], sharpMs: [Double] = [], diffUs: [Double] = []
        /// SCK frame PTS -> our capture callback (base stream), ms.
        var captureMs: [Double] = []
        /// Capture callback -> encoder submit (encoder busy / backpressure wait), ms.
        var waitMs: [Double] = []
        mutating func reset() { self = Stats() }
    }

    /// Called on `queue` when the base SCStream stopped on its own (ScreenCaptureKit error: display
    /// gone, WindowServer restart, permission revoked). The pipeline is still "started" until
    /// `stop()`/`restart()`; the owner should re-capture (Session does, with backoff).
    var onStreamStopped: ((Error) -> Void)?

    init(options: Options) {
        self.optionsValue = options
        let env = ProcessInfo.processInfo.environment
        self.noDiff = env["GLIDE_NO_DIFF"] == "1"
        self.noSharpStream = env["GLIDE_NO_SHARP_STREAM"] == "1"
        super.init()
        CaptureCover.register(self)
    }

    // Latency tuning knobs (docs/LATENCY.md hypothesis a): SCK's queue depth and frame-rate cap.
    private let queueDepth = Int(ProcessInfo.processInfo.environment["GLIDE_SCK_QUEUE_DEPTH"] ?? "").map { max(1, min($0, 8)) } ?? 5
    private let nativeInterval = ProcessInfo.processInfo.environment["GLIDE_SCK_INTERVAL"] == "native"
    private func streamConfig(width pw: Int, height ph: Int, bgra: Bool, fps: Int) -> SCStreamConfiguration {
        let cfg = SCStreamConfiguration()
        cfg.width = pw
        cfg.height = ph
        // "native": no cap (CMTime.zero = every display refresh); default: 1/fps.
        cfg.minimumFrameInterval = nativeInterval ? .zero : CMTime(value: 1, timescale: CMTimeScale(fps))
        cfg.queueDepth = queueDepth
        cfg.showsCursor = false
        cfg.capturesAudio = false
        cfg.pixelFormat = bgra ? kCVPixelFormatType_32BGRA : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.colorMatrix = CGDisplayStream.yCbCrMatrix_ITU_R_709_2
        cfg.colorSpaceName = CGColorSpace.sRGB
        cfg.scalesToFit = true
        return cfg
    }

    // MARK: Lifecycle

    /// Starts capturing, unless it already is. Throws `Stopped` if `stop()`/`shutdown()` was called
    /// before the start completed; whatever it had set up is torn down again.
    func start() async throws {
        try await lifecycle.run { try await self.startLocked() }
    }

    /// Stops capturing; cancels a start that is still in progress. A later `start()` captures again.
    func stop() async {
        epoch.requestStop()
        await lifecycle.run { await self.stopLocked() }
    }

    /// Stops capturing for good (the session ended): a start in progress or still to come does
    /// nothing. Idempotent.
    func shutdown() async {
        epoch.close()
        await lifecycle.run { await self.stopLocked() }
    }

    /// The viewer closed the main window while others are open (§13): no pictures until
    /// `hold(false)`. Whatever starts the capture meanwhile only keeps the sound going, which comes from
    /// the same capture stream.
    func hold(_ on: Bool) async throws {
        heldLock.withLock { heldValue = on }
        epoch.requestStop()
        try await lifecycle.run {
            await self.stopLocked()
            try await self.startLocked()
        }
    }
    private let heldLock = NSLock()
    private var heldValue = false
    var held: Bool { heldLock.withLock { heldValue } }

    /// Adaptive work belongs to the capture that requested it. Never cancel a newer start
    /// or apply an old display's caps to it.
    func restart(mode: StreamMode? = nil, bitrateKbps: Int? = nil, fps: Int? = nil, maxWidth: Int? = nil, adaptive: AdaptiveChange? = nil) async throws {
        if adaptive == nil { epoch.requestStop() }
        try await lifecycle.run {
            guard let token = self.epoch.begin() else { throw Stopped(final: true) }
            let old = self.options
            var next = old
            if let adaptive {
                guard self.queue.sync(execute: { self.running && self.pendingAdaptive == adaptive }) else { return }
                next.adaptiveCap = adaptive.width
                next.adaptiveFps = adaptive.fps
            }
            if let mode { next.mode = mode }
            if let bitrateKbps { next.bitrateKbps = bitrateKbps }
            if let fps, fps > 0, fps != old.fps {
                next.fps = fps
                next.adaptiveFps = nil
            }
            if let maxWidth, maxWidth > 0 { next.maxWidth = maxWidth }
            if next.changesOnlyRate(from: old), try await self.updateRateLocked(next) { return }

            await self.stopLocked()
            self.updateOptions { o in
                // setMaxWidth can run while awaiting ScreenCaptureKit.
                if maxWidth == nil { next.maxWidth = o.maxWidth }
                o = next
            }
            guard self.epoch.isCurrent(token) else { throw Stopped(final: self.epoch.isClosed) }
            try await self.startLocked()
        }
    }

    /// Inside lifecycle. Keep delivering frames while SCK applies the interval. No onConfig:
    /// FPS isn't in VideoConfig, so the decoder, UDP epoch and hybrid canvas all stay valid.
    private func updateRateLocked(_ next: Options) async throws -> Bool {
        guard let (stream, settings) = queue.sync(execute: { () -> (SCStream, VideoEncoder.Settings)? in
            guard running, let baseStream, let encoder else { return nil }
            return (baseStream, encoder.settings)
        }) else { return false }
        let fps = next.effectiveFps
        // The viewer can request exactly the rate the governor has already applied.
        if fps == options.effectiveFps {
            queue.sync { commitRate(next) }
            return true
        }
        let cfg = streamConfig(width: settings.width, height: settings.height, bgra: settings.chroma == .yuv444, fps: fps)
        audio?.configure(cfg)
        let start = hostTimeMicros()
        do {
            try await stream.updateConfiguration(cfg)
        } catch {
            guard !epoch.isClosed else { throw Stopped(final: true) }
            log("capture: live FPS update failed (\(error.localizedDescription)), restarting capture")
            return false
        }
        // A queued SetMode may itself be live. Even if it requested a stop, it needs to
        // see the rate SCK actually applied when it acquires the gate.
        guard !epoch.isClosed else { throw Stopped(final: true) }
        return queue.sync {
            guard running, let encoder else { return false }
            let ceiling = next.ceiling(width: settings.width, height: settings.height, chroma: settings.chroma)
            optionsLock.withLock { ceilingBpsValue = ceiling }
            let bitrate = onCeilingChanged?(ceiling) ?? ceiling
            guard encoder.updateRate(fps: fps, bitrate: bitrate) else {
                log("capture: live encoder rate update failed, restarting capture")
                return false
            }
            let old = ptsFps
            commitRate(next)
            log("capture: live FPS \(old) -> \(fps) in \((hostTimeMicros() - start) / 1000) ms, ceiling \(ceiling / 1_000_000) Mbps\(governor?.holdingFps == true ? ", holding for this target" : "")")
            return true
        }
    }

    /// On queue. Leave a concurrent setMaxWidth intact.
    private func commitRate(_ next: Options) {
        updateOptions { o in
            o.fps = next.fps
            o.adaptiveFps = next.adaptiveFps
        }
        ptsFps = next.effectiveFps
        resetGovernor(next)
    }

    /// Inside `lifecycle`.
    private func startLocked() async throws {
        guard let token = epoch.begin() else { throw Stopped(final: true) }
        if queue.sync(execute: { baseStream != nil }) { return }  // already capturing (a retry that lost to a restart)
        func stillWanted() throws {
            if !epoch.isCurrent(token) { throw Stopped(final: epoch.isClosed) }
        }
        var content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        try stillWanted()
        // Re-resolve on every (re)start: the display from the last start may be gone (lid closed).
        let fixed = options.fixed
        let want = fixed ? options.displayID : ActiveDisplay.current()
        // A just-created virtual display can take a moment to show up in ScreenCaptureKit; don't
        // silently capture another display meanwhile.
        var tries = 0
        while ActiveDisplay.isVirtual(want), !content.displays.contains(where: { $0.displayID == want }), tries < 10 {
            tries += 1
            try await Task.sleep(nanoseconds: 300_000_000)
            try stillWanted()
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            try stillWanted()
        }
        // ScreenCaptureKit may not list a display CoreGraphics already reports (just plugged in, or a
        // virtual display being set up): fall back to the default display, then to any.
        let def = ActiveDisplay.defaultDisplay()
        let any = fixed ? nil : content.displays.first(where: { $0.displayID == def }) ?? content.displays.first
        guard let display = content.displays.first(where: { $0.displayID == want }) ?? any else {
            throw NSError(domain: "Glide", code: 1, userInfo: [NSLocalizedDescriptionKey: "no display to capture"])
        }
        if held { return try await startSoundOnly(display) }
        await makeRoom?(display.displayID)
        try stillWanted()
        let prevDisplay = options.displayID
        if display.displayID != prevDisplay { log("capture: display \(prevDisplay) -> \(display.displayID)") }
        // ActiveDisplay.mode: CoreGraphics reports no mode for our own virtual display.
        let mode = ActiveDisplay.mode(of: display.displayID)
        let nativeW = mode?.pixelWidth ?? display.width
        let nativeH = mode?.pixelHeight ?? display.height
        let scale = Float(nativeW) / Float(max(display.width, 1))
        // Downscale very large displays (keep aspect), round to even; never below 2x2 (a tiny
        // ViewSize used to make this 0x0, ViewSizeLimits).
        var changedTarget = false
        let onProcessor = options.codec == .h264 && MacVideo.processorEncodesH264
        let opts = optionsLock.withLock { () -> Options in
            var o = optionsValue
            o.displayID = display.displayID
            o.onProcessor = onProcessor
            let size = ViewSizeLimits.captureSize(pixelW: nativeW, pixelH: nativeH, maxWidth: o.maxWidth, codec: o.codec)
            let scope = (display.displayID, size.w, size.h)
            changedTarget = governorTarget.map { $0 != scope } ?? false
            governorTarget = scope
            if o.mode == .hybrid && o.codec != .hevc { o.mode = .fast }
            // The adaptive caps are for fast and hybrid modes. Sharp mode (4:4:4 every frame) is the
            // user's explicit choice of detail over frame rate: it keeps the native size and rate.
            if changedTarget || o.mode == .sharp || !Self.adaptiveWidthEnabled { o.adaptiveCap = nil; o.adaptiveFps = nil }
            // A nominal rate at or below the cap (the viewer asked for less) makes the cap moot:
            // drop it, so a later lift doesn't re-capture at the same rate.
            if let f = o.adaptiveFps, o.nominalFps <= f { o.adaptiveFps = nil }
            optionsValue = o
            return o
        }
        if changedTarget { queue.sync { governor = nil } }
        let (pw, ph) = ViewSizeLimits.captureSize(pixelW: nativeW, pixelH: nativeH, maxWidth: opts.effectiveMaxWidth, codec: opts.codec)
        let target = mode.map { CaptureTarget(displayID: display.displayID, pointWidth: $0.width, pointHeight: $0.height,
                                              pixelWidth: $0.pixelWidth, pixelHeight: $0.pixelHeight, captureWidth: pw, captureHeight: ph) }
        let hybrid = opts.mode == .hybrid
        let baseChroma: Chroma = (opts.mode == .sharp && opts.codec == .hevc) ? .yuv444 : .yuv420
        let fps = opts.effectiveFps
        let bps = opts.ceiling(width: pw, height: ph, chroma: baseChroma)
        optionsLock.withLock { ceilingBpsValue = bps }

        // Its first picture is a big one: no more than what the line is known to take.
        let enc = try VideoEncoder(.init(width: pw, height: ph, codec: opts.codec, chroma: baseChroma, fps: fps, bitrate: onCeilingChanged?(bps) ?? bps))
        let vc = VideoConfig(width: UInt16(pw), height: UInt16(ph), codec: opts.codec, chroma: baseChroma, scale: scale)
        var sharpEnc: VideoEncoder?
        var sharpVC: VideoConfig?
        if hybrid {
            // Rare, standalone IDRs: give them a generous budget so a still screen is crisp.
            sharpEnc = try VideoEncoder(.init(width: pw, height: ph, codec: .hevc, chroma: .yuv444, fps: 5, bitrate: min(Int(Double(pw * ph) * 4), 250_000_000)))
            sharpVC = VideoConfig(width: UInt16(pw), height: UInt16(ph), codec: .hevc, chroma: .yuv444, scale: scale)
        }

        let filter = try CaptureCover.filter(display, content)
        let baseCfg = streamConfig(width: pw, height: ph, bgra: baseChroma == .yuv444, fps: fps)
        audio?.configure(baseCfg)
        let base = SCStream(filter: filter, configuration: baseCfg, delegate: self)
        try base.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        if let audio {
            do { try audio.attach(to: base) } catch { log("audio: cannot add audio output (\(error.localizedDescription)); continuing without audio") }
        }
        // Hybrid mode captures the 4:4:4 sharp frame on demand via SCScreenshotManager instead of
        // running a second full-rate BGRA SCStream continuously.
        let sharpCfg: SCStreamConfiguration? = (hybrid && !noSharpStream) ? streamConfig(width: pw, height: ph, bgra: true, fps: 5) : nil

        try stillWanted()
        let gen = queue.sync { () -> UInt64 in
            self.sessionGen &+= 1
            self.baseStream = base
            self.sharpFilter = sharpCfg != nil ? filter : nil
            self.sharpConfig = sharpCfg
            self.encoder = enc
            self.sharpEncoder = sharpEnc
            self.config = vc
            self.pendingConfig = (vc, sharpVC)
            self.sharpRetry = SharpRetryPolicy()
            self.sharpSuspended = nil
            self.latest = nil
            self.dirty = false
            self.encoding = 0
            self.keyEncodesInFlight = 0
            self.discardUntilKeyframe = false
            self.encodeFailures = 0
            self.sharpEncoding = false
            self.pendingChanges = []
            self.inFlightDiffs = []
            self.awaitingDiff = []
            self.rectsDuringSharp = []
            self.fullDuringSharp = false
            self.dirtySinceSharp = true
            self.significantSinceSharp = true
            self.smallAreaSinceSharp = 0
            self.lastSignificantAt = 0
            self.lastSharpAt = 0
            self.prevBase = nil
            self.frameSize = CGSize(width: pw, height: ph)
            self.hybridActive = hybrid
            self.ptsFps = fps
            self.running = true
            self.captureWidth = pw
            self.resetGovernor(opts)
            if self.governor != nil { self.startGovernorTimer() }
            self.optionsLock.withLock { self.runningTargetValue = target }
            return self.sessionGen
        }
        do {
            try await base.startCapture()
            try stillWanted()
        } catch {
            // Stopped meanwhile, or stream failed to start: leave nothing running (and announce
            // nothing: the owner keeps the config it has).
            try? await base.stopCapture()
            queue.sync { teardownQueueState() }
            throw error
        }
        // Synchronously, so ServerHello is queued on the channel before start() returns and the
        // session starts the cursor monitor: its messages can't overtake it. Safe: this runs inside
        // `lifecycle`, never on `queue`, and onConfig only queues sends (as the queue.sync above).
        queue.sync { if self.sessionGen == gen { self.announceConfigIfNeeded() } }
        // A stop() from here on waits for this start to return, then stops what it started.
        if wallclockPts { log("capture: encoder PTS = wall clock (GLIDE_PTS=wallclock)") }
        if queueDepth != 5 || nativeInterval { log("capture: SCK queueDepth \(queueDepth), minimumFrameInterval \(nativeInterval ? "native (none)" : "1/\(fps)")") }
        if let cap = opts.adaptiveCap, cap < opts.maxWidth, cap < nativeW { log("capture: capped at \(cap) px wide (the encoder couldn't keep up at \(min(nativeW, opts.maxWidth)) px)") }
        if fps < opts.nominalFps { log("capture: capped at \(fps) fps (the encoder couldn't keep up at \(opts.nominalFps) fps)") }
        log("capture: display \(display.displayID) \(display.width)x\(display.height)pt (\(nativeW)px wide) -> \(pw)x\(ph)px, mode \(opts.mode), \(opts.codec) base \(baseChroma == .yuv444 ? "4:4:4" : "4:2:0")\(hybrid ? " + 4:4:4 sharp layer (on-demand)" : ""), \(fps)fps, \(bps / 1_000_000) Mbps")
    }

    /// Inside `lifecycle`, while held: the smallest capture there is, one picture a second that nobody
    /// gets (`running` stays false), for the sound that rides on it.
    private func startSoundOnly(_ display: SCDisplay) async throws {
        guard let audio else { return }
        let cfg = streamConfig(width: 2, height: 2, bgra: false, fps: 1)
        audio.configure(cfg)
        let base = SCStream(filter: SCContentFilter(display: display, excludingWindows: []), configuration: cfg, delegate: self)
        try base.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
        try audio.attach(to: base)
        try await base.startCapture()
        queue.sync { self.sessionGen &+= 1; self.baseStream = base }
        log("capture: the viewer closed the main window; only the sound goes on")
    }

    /// The privacy screen began or ended (`CaptureCover`): the running capture follows. One that starts
    /// later does so by itself, and nobody gets the picture of one that is only there for the sound.
    func coverChanged() async throws {
        try await lifecycle.run {
            guard let stream = self.queue.sync(execute: { self.running ? self.baseStream : nil }) else { return }
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
            // Without its display the capture is about to start again.
            guard let display = content.displays.first(where: { $0.displayID == self.options.displayID }) else { return }
            let filter = try CaptureCover.filter(display, content)
            try await stream.updateContentFilter(filter)
            self.queue.sync {
                guard self.baseStream === stream else { return }
                if self.sharpFilter != nil { self.sharpFilter = filter }
                self.sharpSuspended?.filter = filter
            }
        }
    }

    /// Inside `lifecycle`.
    private func stopLocked() async {
        let base = queue.sync { () -> SCStream? in
            running = false
            cancelIdleTimer()
            return baseStream
        }
        if let base { try? await base.stopCapture() }
        queue.sync { teardownQueueState() }
    }

    /// On `queue`: forget the stream, encoders and buffers of the last start.
    private func teardownQueueState() {
        running = false
        sessionGen &+= 1
        cancelIdleTimer()
        baseStream = nil
        pendingAdaptive = nil
        sharpFilter = nil
        sharpConfig = nil
        encoder?.invalidate(); encoder = nil
        sharpEncoder?.invalidate(); sharpEncoder = nil
        latest = nil; prevBase = nil
        encoding = 0; sharpEncoding = false
        keyEncodesInFlight = 0; discardUntilKeyframe = false
        governorTimer?.cancel(); governorTimer = nil
        optionsLock.withLock { runningTargetValue = nil }
        pendingChanges = []
        inFlightDiffs = []
        awaitingDiff = []
        pendingConfig = nil
        rectsDuringSharp = []
        fullDuringSharp = false
        sharpSuspended = nil
    }

    /// On `queue`: passes the current start's configs to `onConfig` once, before its first frame.
    private func announceConfigIfNeeded() {
        guard let c = pendingConfig else { return }
        pendingConfig = nil
        onConfig?(c.base, c.sharp)
    }

    /// Sets the max encoded width for the next (re)start without restarting now (used when a display
    /// mode switch is about to trigger a re-capture anyway).
    func setMaxWidth(_ w: Int) { if w > 0 { updateOptions { $0.maxWidth = w } } }

    /// `alreadyCovered` (evaluated on `queue`, where frames are handed on): the owner still holds a
    /// base keyframe the viewer hasn't received. A viewer request is then answered by that one,
    /// or by a keyframe this pipeline is about to encode or is encoding, instead of another
    /// full-size frame (several 4K keyframes in a row are what turned one display change into
    /// seconds of backlog).
    func requestKeyframe(alreadyCovered: (() -> Bool)? = nil) {
        queue.async {
            if let alreadyCovered, self.running,
               self.encoder?.keyframePending == true || self.keyEncodesInFlight > 0 || alreadyCovered() {
                self.stats.keyframeRequestsCoalesced += 1
                return
            }
            self.encoder?.requestKeyframe()
            self.dirty = true
            // The keyframe replaces the whole canvas: resend the sharp layer once it settles.
            self.dirtySinceSharp = true
            self.significantSinceSharp = true
            self.pump()
            self.scheduleIdleTimerIfNeeded()
        }
    }

    // MARK: Adaptive capture size (fast and hybrid modes)

    /// `GLIDE_ADAPTIVE_WIDTH=0` turns the adaptive cap (fast and hybrid modes) off.
    static let adaptiveWidthEnabled = ProcessInfo.processInfo.environment["GLIDE_ADAPTIVE_WIDTH"] != "0"
    /// Inside lifecycle: display and size *before* adaptive width limits. Stepping down the
    /// width must not erase what we learned at native size.
    private var governorTarget: (UInt32, Int, Int)?
    /// Queue-confined. Kept across restarts at the same target and nominal rate.
    private var governor: CaptureSizeGovernor?
    private var governorTimer: DispatchSourceTimer?
    /// Encoded width of the current start (queue-confined).
    private var captureWidth = 0

    private func resetGovernor(_ opts: Options) {
        pendingAdaptive = nil
        guard opts.mode != .sharp, Self.adaptiveWidthEnabled else { governor = nil; return }
        if governor?.fps != opts.nominalFps {
            governor = opts.onProcessor ? CaptureSizeGovernor.processor(fps: opts.nominalFps) : CaptureSizeGovernor(fps: opts.nominalFps)
        }
        governor?.adopt(cap: opts.adaptiveCap, fpsCap: opts.adaptiveFps)
        governor?.restarted(nowUs: hostTimeMicros())
    }

    private func requestAdaptiveChange() {
        guard let governor, let onAdaptiveCap else { return }
        let change = AdaptiveChange(generation: sessionGen, width: governor.cap, fps: governor.fpsCap)
        pendingAdaptive = change
        onAdaptiveCap(change)
    }

    private func startGovernorTimer() {
        governorTimer?.cancel()
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 1, repeating: 1, leeway: .milliseconds(100))
        t.setEventHandler { [weak self] in
            guard let self, self.running, self.pendingAdaptive == nil, var g = self.governor else { return }
            let lifted = g.idleCheck(nowUs: hostTimeMicros())
            self.governor = g
            if lifted {
                log("capture: the screen has been still for \(g.idleUs / 1_000_000) s; restoring native width at \(g.effectiveFps) fps")
                self.requestAdaptiveChange()
            }
        }
        t.resume()
        governorTimer = t
    }

    /// What the running capture captures (nil while stopped, or when the mode was unknown).
    private var runningTargetValue: CaptureTarget?
    var runningTarget: CaptureTarget? { optionsLock.withLock { runningTargetValue } }

    /// What a start would capture now. Any thread.
    func wantedTarget() -> CaptureTarget? {
        let o = options
        let id = o.fixed ? o.displayID : ActiveDisplay.current()
        guard let m = ActiveDisplay.mode(of: id) else { return nil }
        let (pw, ph) = ViewSizeLimits.captureSize(pixelW: m.pixelWidth, pixelH: m.pixelHeight, maxWidth: o.effectiveMaxWidth, codec: o.codec)
        return CaptureTarget(displayID: id, pointWidth: m.width, pointHeight: m.height, pixelWidth: m.pixelWidth, pixelHeight: m.pixelHeight,
                             captureWidth: pw, captureHeight: ph)
    }

    // MARK: Capture

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        let cbUs = hostTimeMicros()
        guard type == .screen, running, sb.isValid else { return }
        guard let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let info = atts.first,
              let raw = info[.status] as? Int, let status = SCFrameStatus(rawValue: raw), status == .complete,
              let pb = CMSampleBufferGetImageBuffer(sb) else { return }
        // PTS is host-clock time (CLOCK_UPTIME_RAW timebase).
        let us = UInt64(max(0, CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sb))) * 1_000_000)

        // Dirty rects for this update. SCK's are coarse (Electron apps report whole windows), so in
        // hybrid mode refine them with a real pixel diff against the previous capture.
        var sckRects: [CGRect]? = nil
        if let rawRects = info[.dirtyRects] as? [Any] {
            let rects = rawRects.compactMap { r -> CGRect? in
                guard let d = r as? NSDictionary else { return nil }
                return CGRect(dictionaryRepresentation: d as CFDictionary)
            }.filter { $0.width > 0 && $0.height > 0 }
            if rects.isEmpty { return }  // nothing visibly changed (e.g. cursor-only update)
            sckRects = rects
        }
        // Start encoding right away; the pixel diff runs asynchronously on `diffQueue` while the
        // hardware encoder works, so diffing never stalls encode completion callbacks on `queue`.
        stats.captured += 1
        stats.captureMs.append(Double(Int64(cbUs) - Int64(us)) / 1000)
        let replacedPending = latest != nil && dirty
        if replacedPending { stats.skippedBusy += 1 }
        // Only frames skipped because the encoder was full count against the capture size; frames
        // held back by network backpressure (`canSend`) are the send queue's business.
        if pendingAdaptive == nil, let step = governor?.frameCaptured(nowUs: cbUs, replacedPending: replacedPending && encoding >= maxInFlight, captureWidth: captureWidth) {
            log("capture: the encoder can't keep up at \(captureWidth) px wide and \(ptsFps) fps (more than \(Int((governor?.skipRatio ?? 0) * 100))% of frames skipped); stepping down to \(step)")
            requestAdaptiveChange()
        }
        resumeSharpIfDue(now: cbUs)
        latest = (pb, us, cbUs)
        lastBaseCaptureUs = us
        dirty = true
        refinesLeft = hybrid ? 0 : 2
        nextIsRefresh = false
        lastNewFrameAt = hostTimeMicros()
        pump()

        let prev = prevBase
        prevBase = pb
        // Bounded backlog: each diff holds two SCK surfaces, and SCK's pool is only `queueDepth`
        // deep. If diffs fall behind, keep SCK's coarser rects for this frame instead.
        if hybrid, !noDiff, let prev, inFlightDiffs.count < Self.maxInFlightDiffs {
            let gen = sessionGen
            let differ = tileDiffer
            inFlightDiffs.append(us)
            diffQueue.async { [weak self] in
                let t0 = hostTimeMicros()
                let diff = differ.changedRects(prev: prev, cur: pb, within: sckRects)
                let elapsed = Double(hostTimeMicros() - t0)
                guard let self else { return }
                self.queue.async {
                    self.finishDiff(gen: gen, us: us, sckRects: sckRects, diff: diff, diffUs: elapsed)
                }
            }
        } else {
            recordChange(us: us, rects: sckRects)
            scheduleIdleTimerIfNeeded()
        }
    }

    private static let maxInFlightDiffs = 2

    private func finishDiff(gen: UInt64, us: UInt64, sckRects: [CGRect]?, diff: [CGRect]?, diffUs: Double) {
        guard running, sessionGen == gen else { return }
        if !inFlightDiffs.isEmpty { inFlightDiffs.removeFirst() }
        var rects = sckRects
        if let diff {
            stats.diffUs.append(diffUs)
            if diff.isEmpty { stats.identical += 1 }
            rects = diff
        }
        recordChange(us: us, rects: rects)
        drainAwaitingDiff()
        scheduleIdleTimerIfNeeded()
    }

    private func recordChange(us: UInt64, rects: [CGRect]?) {
        if pendingChanges.count >= Self.maxPendingChanges {
            // Changes up to the newest submitted capture belong to encodes in flight; everything
            // newer becomes one full-frame marker, stamped with the newest capture it replaces (a
            // diff finishing now can be older than changes already recorded without one).
            let inFlight = lastSubmittedUs
            var newest = us
            pendingChanges.removeAll { c in
                guard c.us > inFlight else { return false }
                newest = max(newest, c.us)
                return true
            }
            pendingChanges.append((newest, nil))
        } else {
            pendingChanges.append((us, rects))
        }
        if let rects {
            if !rects.isEmpty { noteChange(rects: rects, area: rects.reduce(CGFloat(0)) { $0 + $1.width * $1.height }, captureUs: us) }
        } else {
            noteChange(rects: nil, area: frameSize.width * frameSize.height, captureUs: us)
        }
    }

    private func drainAwaitingDiff() {
        while let item = awaitingDiff.first {
            if let oldestDiff = inFlightDiffs.first, oldestDiff <= item.captureUs { break }
            awaitingDiff.removeFirst()
            emitEncodedFrame(item)
        }
    }

    private func emitEncodedFrame(_ item: PendingEncoded) {
        let r = item.isRefresh ? nil : takeRects(upTo: item.captureUs, keyframe: item.keyframe)
        if let r { stats.rectFrames += 1; stats.rectCount += r.count }
        if hybrid, r == nil {
            // A full update (keyframe, or too many / too large rects) replaces the whole canvas,
            // sharp pixels included: sharpen again once the screen settles.
            lastSignificantAt = hostTimeMicros()
            significantSinceSharp = true
            dirtySinceSharp = true
        }
        announceConfigIfNeeded()
        onFrame?(Frame(data: item.data, keyframe: item.keyframe, captureUs: item.captureUs, refresh: item.isRefresh, sharp: false, rects: r,
                       callbackUs: item.callbackUs, submitUs: item.submitUs, encodedUs: item.encodedUs))
    }

    // SCK dirty rects are in output-frame pixels (measured at 2560 and 3840 outputs of a 5120px display).

    /// Hybrid bookkeeping. "Significant" changes (big areas) restart the sharp countdown; small ones
    /// (spinners, clocks, a blinking caret) don't, but are remembered so the sharp frame can be
    /// followed by a base-layer patch of anything that changed during its encode.
    private func noteChange(rects: [CGRect]?, area: CGFloat, captureUs: UInt64) {
        guard hybrid else { return }
        let now = hostTimeMicros()
        if rects == nil || area > frameSize.width * frameSize.height * 0.05 {
            lastSignificantAt = now
            significantSinceSharp = true
            if debugSharp, sigLogs < 40 { sigLogs += 1; log("debug: significant change: \(rects == nil ? "no rects (full)" : "area \(Int(area)) = \(String(format: "%.1f", area * 100 / (frameSize.width * frameSize.height)))% in \(rects!.count) rects: \(rects!.prefix(3).map { "\(Int($0.minX)),\(Int($0.minY)) \(Int($0.width))x\(Int($0.height))" })")") }
        }
        dirtySinceSharp = true
        if rects != nil { smallAreaSinceSharp += area }
        // `>=`: anything captured at or after the sharp request may postdate the screenshot's
        // pixels; patching a change the screenshot already shows is harmless.
        if sharpEncoding, captureUs >= sharpCaptureUs, !fullDuringSharp {
            if let rects, rectsDuringSharp.count + rects.count <= Self.maxRectsDuringSharp {
                rectsDuringSharp.append(contentsOf: rects)
            } else {
                fullDuringSharp = true
                rectsDuringSharp = []
            }
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        log("capture: stream stopped: \(error.localizedDescription)")
        queue.async {
            // Only the live base stream of a running capture; a stream we stopped ourselves (or one
            // from an earlier start) is not news. `start()` returns early while `baseStream` is set,
            // so the owner must stop() + start() (or restart()) to capture again.
            guard self.running || self.held, stream === self.baseStream else { return }
            self.running = false
            self.optionsLock.withLock { self.runningTargetValue = nil }
            self.cancelIdleTimer()
            self.onStreamStopped?(error)
        }
    }

    // MARK: Scheduling (queue)

    /// Consumes pending changes captured at or before `upTo` and returns padded/aligned/merged rects,
    /// or nil when a full update is required or cheaper.
    private func takeRects(upTo: UInt64, keyframe: Bool) -> [FrameRect]? {
        let taken = pendingChanges.filter { $0.us <= upTo }
        pendingChanges.removeAll { $0.us <= upTo }
        if keyframe || !hybrid || taken.contains(where: { $0.rects == nil }) { return nil }
        // Nothing changed since the last frame sent (e.g. a re-encode of a buffer whose changes an
        // earlier frame already carried): decode only (§3.1 bit3 with n = 0). A full update here
        // would paste 4:2:0 over the sharp layer.
        if taken.isEmpty { return [] }
        let W = frameSize.width, H = frameSize.height
        let pad: CGFloat = 8, align: CGFloat = 16
        var out: [CGRect] = []
        for r in taken.flatMap({ $0.rects! }) {
            var x0 = floor((r.minX - pad) / align) * align, y0 = floor((r.minY - pad) / align) * align
            var x1 = ceil((r.maxX + pad) / align) * align, y1 = ceil((r.maxY + pad) / align) * align
            x0 = max(0, x0); y0 = max(0, y0); x1 = min(W, x1); y1 = min(H, y1)
            guard x1 > x0, y1 > y0 else { continue }
            var nr = CGRect(x: x0, y: y0, width: x1 - x0, height: y1 - y0)
            var merged = true
            while merged {
                merged = false
                if let i = out.firstIndex(where: { $0.intersects(nr.insetBy(dx: -1, dy: -1)) }) {
                    nr = nr.union(out.remove(at: i)); merged = true
                }
            }
            out.append(nr)
        }
        let area = out.reduce(0) { $0 + $1.width * $1.height }
        if out.count > 64 || area > W * H * 0.5 { return nil }
        return out.map { FrameRect(x: UInt16($0.minX), y: UInt16($0.minY), w: UInt16($0.width), h: UInt16($0.height)) }
    }

    private func pump() {
        guard running, dirty, encoding < maxInFlight, let enc = encoder, let f = latest else { return }
        guard canSend() else {
            stats.skippedNet += 1
            scheduleIdleTimerIfNeeded()  // retry after backpressure clears
            return
        }
        dirty = false
        let isRefresh = nextIsRefresh
        let gen = sessionGen
        let forcedKey = enc.keyframePending
        lastSubmittedUs = f.us
        encoding += 1
        if forcedKey { keyEncodesInFlight += 1 }
        // Encoder PTS: strictly increasing even when re-encoding the same buffer (see wallclockPts).
        let submitUs = hostTimeMicros()
        if !isRefresh { stats.waitMs.append(Double(Int64(submitUs) - Int64(f.cb)) / 1000) }
        // Add the next duration instead of reinterpreting the entire frame count at the
        // new rate (which jumps forward on a drop and goes backwards on recovery).
        basePts = CMTimeAdd(basePts, CMTime(value: 1, timescale: CMTimeScale(ptsFps)))
        let encPts = wallclockPts ? CMTime(value: CMTimeValue(submitUs), timescale: 1_000_000)
                                  : basePts
        enc.encode(f.pb, pts: encPts) { [weak self] result, _, ms in
            let encodedUs = hostTimeMicros()
            guard let self else { return }
            self.queue.async {
                // A completion from an earlier start: teardown already reset `encoding`.
                guard self.running, self.sessionGen == gen else { return }
                self.encoding -= 1
                if forcedKey { self.keyEncodesInFlight -= 1 }
                if case let .frame(_, key) = result, self.discardUntilKeyframe {
                    if key {
                        self.discardUntilKeyframe = false
                    } else {
                        // Submitted before the lost frame's keyframe request: references it.
                        self.stats.discarded += 1
                        self.dirty = true
                        self.scheduleIdleTimerIfNeeded()
                        return
                    }
                }
                guard case let .frame(data, key) = result else {
                    self.encodeFailures += 1
                    if result.isSessionInvalid || self.encodeFailures >= Self.maxEncodeFailures {
                        // The encoder is broken, not hiccuping (its session is gone, e.g. after
                        // sleep/wake, or it keeps failing): stop and let the owner re-capture, which
                        // rebuilds both encoders (onStreamStopped -> Session, with backoff).
                        let why = result.isSessionInvalid ? "video encoder session invalidated" : "video encoder keeps failing"
                        log("capture: \(why) (\(self.encodeFailures) failed encodes in a row); restarting capture")
                        self.encodeFailures = 0
                        self.running = false
                        self.optionsLock.withLock { self.runningTargetValue = nil }
                        self.cancelIdleTimer()
                        self.onStreamStopped?(NSError(domain: "Glide", code: 2, userInfo: [NSLocalizedDescriptionKey: why]))
                        return
                    }
                    // Nothing delivered: re-encode the latest buffer (this frame's changes are still
                    // pending). Via the idle timer, not pump(), so an encoder that keeps failing
                    // can't spin. A frame that may have entered the reference chain (`lost`), or a
                    // dropped forced keyframe, needs a keyframe next.
                    if case .lost = result {
                        self.encoder?.requestKeyframe()
                        if self.encoding > 0 { self.discardUntilKeyframe = true }
                    } else if forcedKey { self.encoder?.requestKeyframe() }
                    self.dirty = true
                    self.scheduleIdleTimerIfNeeded()
                    return
                }
                self.encodeFailures = 0
                self.stats.encoded += 1
                self.stats.bytes += data.count
                if key { self.stats.keyframes += 1 }
                self.stats.encodeMs.append(ms)
                let item = PendingEncoded(data: data, keyframe: key, captureUs: f.us, isRefresh: isRefresh,
                                          callbackUs: f.cb, submitUs: submitUs, encodedUs: encodedUs)
                if !self.awaitingDiff.isEmpty || (self.inFlightDiffs.first.map { $0 <= f.us } ?? false) {
                    self.awaitingDiff.append(item)
                } else {
                    self.emitEncodedFrame(item)
                }
                self.pump()
                self.scheduleIdleTimerIfNeeded()
            }
        }
    }

    /// Hybrid: once no *significant* change has happened for `sharpDelayUs`, capture one BGRA frame
    /// on demand via `SCScreenshotManager` and send a standalone 4:4:4 IDR. Anything captured after
    /// the sharp frame's capture is re-sent as a base-layer patch right after it, so the canvas
    /// never regresses.
    private var lastWhyLog: UInt64 = 0
    private var sigLogs = 0
    private let debugSharp = ProcessInfo.processInfo.environment["GLIDE_DEBUG_SHARP"] == "1"
    private func maybeSendSharp() {
        let now = hostTimeMicros()
        if debugSharp, now - lastWhyLog > 500_000 {
            lastWhyLog = now
            log("debug: sharp? hybrid=\(hybrid) encodingSharp=\(sharpEncoding) baseEncoding=\(encoding) dirty=\(dirty) dirtySinceSharp=\(dirtySinceSharp) haveEnc=\(sharpEncoder != nil) haveSharpCapture=\(sharpFilter != nil && sharpConfig != nil) inFlightDiffs=\(inFlightDiffs.count) sigAgo=\((now - lastSignificantAt) / 1000)ms newAgo=\((now - lastNewFrameAt) / 1000)ms sinceSharp=\((now - lastSharpAt) / 1000)ms canSend=\(canSend())")
        }
        guard hybrid, running, !sharpEncoding, encoding == 0, !dirty, dirtySinceSharp,
              inFlightDiffs.isEmpty, awaitingDiff.isEmpty,
              sharpEncoder != nil, let filter = sharpFilter, let cfg = sharpConfig, latest != nil,
              now - lastSignificantAt >= sharpDelayUs,
              canSend() else { return }
        // Sharpen after a big change settles, or once small changes add up (>3% of the screen) and
        // the screen has been quiet for a second. A blinking caret or ticking clock alone never
        // triggers a full 4:4:4 IDR (each costs ~25-40 ms of encoder time at 4K).
        let screenArea = frameSize.width * frameSize.height
        let smallEnough = smallAreaSinceSharp > screenArea * 0.03 && now - lastNewFrameAt >= 1_000_000
            && now - lastSharpAt >= sharpMinIntervalUs
        guard significantSinceSharp || smallEnough else { return }
        guard now - lastSharpAt >= sharpRetry.intervalUs else { return }

        let gen = sessionGen
        let requestUs = now
        let wasSig = significantSinceSharp
        let prevSmall = smallAreaSinceSharp
        sharpEncoding = true
        sharpCaptureUs = requestUs
        rectsDuringSharp = []
        fullDuringSharp = false
        dirtySinceSharp = false
        significantSinceSharp = false
        smallAreaSinceSharp = 0
        lastSharpAt = now

        SCScreenshotManager.captureSampleBuffer(contentFilter: filter, configuration: cfg) { [weak self] sb, error in
            let cbUs = hostTimeMicros()
            var pb: CVPixelBuffer?
            if error == nil, let sb, sb.isValid { pb = CMSampleBufferGetImageBuffer(sb) }
            guard let self else { return }
            nonisolated(unsafe) let shot = pb  // handed to the queue once
            self.queue.async {
                // The screenshot shows the screen at some point after the request. Treat it as
                // captured at the request: every base change after that is patched on top of the
                // sharp frame (a superset is harmless; a missed change would leave stale pixels).
                self.handleSharpScreenshot(gen: gen, pb: shot, captureUs: requestUs, callbackUs: cbUs, error: error, wasSig: wasSig, prevSmall: prevSmall)
            }
        }
    }

    private func handleSharpScreenshot(gen: UInt64, pb: CVPixelBuffer?, captureUs sUs: UInt64, callbackUs cbUs: UInt64, error: Error?, wasSig: Bool, prevSmall: CGFloat) {
        guard running, sessionGen == gen, let senc = sharpEncoder else { return }
        guard let pb else {
            sharpEncoding = false
            if let error { log("capture: sharp screenshot failed: \(error.localizedDescription)") }
            sharpFailed(encoder: false, wasSig: wasSig, prevSmall: prevSmall)
            return
        }
        if debugRects > 0 { log("debug: sharp screenshot us=\(sUs) lastBase=\(lastBaseCaptureUs)") }
        // Base frames captured since the request (`sharpCaptureUs`, set in maybeSendSharp) have been
        // collecting in rectsDuringSharp / fullDuringSharp (noteChange): they're patched on top.
        // Tag as BT.709 so VideoToolbox converts with the matrix only. SCK tags BGRA as sRGB, which
        // makes VT also convert the transfer curve: dark grays land ~1 code value off the base layer,
        // visible as faint squares where base-layer patches meet sharp pixels.
        CVBufferRemoveAttachment(pb, kCVImageBufferCGColorSpaceKey)
        CVBufferRemoveAttachment(pb, kCVImageBufferICCProfileKey)
        CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        if colorLogged < 2, let base = latest?.pb { colorLogged += 1; logColorSample(base: base, sharp: pb) }
        senc.requestKeyframe()
        sharpPtsIndex += 1
        let submitUs = hostTimeMicros()
        let encPts = wallclockPts ? CMTime(value: CMTimeValue(submitUs), timescale: 1_000_000) : CMTime(value: sharpPtsIndex, timescale: 5)
        senc.encode(pb, pts: encPts) { [weak self] result, _, ms in
            let encodedUs = hostTimeMicros()
            guard let self else { return }
            self.queue.async {
                guard self.running, self.sessionGen == gen else { return }
                self.sharpEncoding = false
                self.stats.sharpMs.append(ms)
                // Failed or not an IDR (each sharp frame is standalone): not sent, re-armed.
                guard case let .frame(data, key) = result, key else {
                    self.sharpFailed(encoder: true, sessionInvalid: result.isSessionInvalid, wasSig: wasSig, prevSmall: prevSmall)
                    return
                }
                self.sharpRetry.succeeded()
                self.stats.sharpSent += 1
                self.stats.bytes += data.count
                self.announceConfigIfNeeded()
                self.onFrame?(Frame(data: data, keyframe: true, captureUs: sUs, refresh: true, sharp: true, rects: nil,
                                    callbackUs: cbUs, submitUs: submitUs, encodedUs: encodedUs))
                // Patch whatever changed after the sharp capture (it was already sent on the base
                // layer, but the sharp frame just overwrote it on the viewer's canvas).
                if (self.fullDuringSharp || !self.rectsDuringSharp.isEmpty), let cur = self.latest {
                    self.pendingChanges.append((cur.us, self.fullDuringSharp ? nil : self.rectsDuringSharp))
                    self.rectsDuringSharp = []
                    self.fullDuringSharp = false
                    // If `latest` itself is being encoded right now, that frame goes out after this
                    // sharp frame and carries the patch; another encode of it would be redundant.
                    if !(self.encoding > 0 && self.lastSubmittedUs == cur.us) {
                        self.dirty = true
                        self.pump()
                    }
                }
                self.scheduleIdleTimerIfNeeded()
            }
        }
    }

    /// A sharp attempt failed: re-arm it (spaced out by `sharpRetry`), rebuild the sharp encoder, or
    /// give up on the sharp layer for this capture. Without these, a dead sharp encoder (its session
    /// invalidated by sleep/wake) took a full-screen screenshot every 250 ms forever.
    private func sharpFailed(encoder: Bool, sessionInvalid: Bool = false, wasSig: Bool, prevSmall: CGFloat) {
        stats.sharpDropped += 1
        dirtySinceSharp = true
        if wasSig { significantSinceSharp = true }
        smallAreaSinceSharp += prevSmall
        switch sharpRetry.failed(encoder: encoder, sessionInvalid: sessionInvalid) {
        case .retry:
            break
        case .rebuildEncoder:
            guard let old = sharpEncoder else { break }
            old.invalidate()
            if let fresh = try? VideoEncoder(old.settings) {
                sharpEncoder = fresh
                log("capture: sharp encoder rebuilt after \(sharpRetry.failures) failed sharp frames\(sessionInvalid ? " (session invalidated)" : "")")
            } else {
                disableSharp("the sharp encoder could not be rebuilt")
            }
        case .disable:
            disableSharp("\(sharpRetry.failures) sharp frames in a row failed")
        }
        scheduleIdleTimerIfNeeded()
    }

    /// Falls back to fast mode: base layer only (full updates, idle refresh), no more sharp
    /// screenshots or 4:4:4 encodes. `resumeSharpIfDue` tries the layer again after
    /// `SharpRetryPolicy.reprobeAfterUs`; the next capture start does too.
    private func disableSharp(_ why: String) {
        log("capture: \(why); sharp layer off, trying it again in \(SharpRetryPolicy.reprobeAfterUs / 60_000_000) min")
        if let filter = sharpFilter, let cfg = sharpConfig, let settings = sharpEncoder?.settings ?? sharpSuspended?.settings {
            sharpSuspended = (filter, cfg, settings, hostTimeMicros())
        }
        sharpEncoder?.invalidate()
        sharpEncoder = nil
        sharpFilter = nil
        sharpConfig = nil
        rectsDuringSharp = []
        fullDuringSharp = false
        hybridActive = false
        // The menu shouldn't keep reporting hybrid. Only the live session's pipeline gets here
        // (callers are gated on `running` and `sessionGen`), and HostStatus has one viewer.
        if let viewer = HostStatus.shared.snapshot.viewer, let config {
            HostStatus.shared.video(id: viewer.sessionId, config: config, hybrid: false)
        }
    }

    /// Brings back a sharp layer `disableSharp` turned off, once `SharpRetryPolicy.reprobeAfterUs`
    /// has passed: a fresh encoder and a fresh backoff. If it keeps failing, `sharpFailed` turns it
    /// off again and the wait starts over.
    private func resumeSharpIfDue(now: UInt64) {
        guard running, !hybridActive, let s = sharpSuspended,
              SharpRetryPolicy.reprobeDue(disabledAtUs: s.atUs, nowUs: now) else { return }
        guard let enc = try? VideoEncoder(s.settings) else {
            sharpSuspended?.atUs = now
            log("capture: the sharp encoder still can't be created; trying again in \(SharpRetryPolicy.reprobeAfterUs / 60_000_000) min")
            return
        }
        sharpSuspended = nil
        sharpEncoder = enc
        sharpFilter = s.filter
        sharpConfig = s.config
        sharpRetry = SharpRetryPolicy()
        hybridActive = true
        refinesLeft = 0
        rectsDuringSharp = []
        fullDuringSharp = false
        smallAreaSinceSharp = 0
        lastSharpAt = 0
        log("capture: trying the sharp layer again")
        if let viewer = HostStatus.shared.snapshot.viewer, let config {
            HostStatus.shared.video(id: viewer.sessionId, config: config, hybrid: true)
        }
        // Start from a full base frame (a keyframe replaces the whole canvas), then sharpen it once
        // the screen settles, as after any keyframe. The callers pump: the idle timer when `dirty`,
        // the capture callback with its new frame.
        encoder?.requestKeyframe()
        if latest != nil { dirty = true }
        dirtySinceSharp = true
        significantSinceSharp = true
        lastSignificantAt = now
    }

    /// Diagnostic: compares the same pixel in the base (420v from SCK) and sharp (BGRA) buffers.
    private func logColorSample(base: CVPixelBuffer, sharp: CVPixelBuffer) {
        CVPixelBufferLockBaseAddress(base, .readOnly); CVPixelBufferLockBaseAddress(sharp, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(sharp, .readOnly); CVPixelBufferUnlockBaseAddress(base, .readOnly) }
        guard CVPixelBufferGetPlaneCount(base) == 2, let yP = CVPixelBufferGetBaseAddressOfPlane(base, 0), let cP = CVPixelBufferGetBaseAddressOfPlane(base, 1),
              let bP = CVPixelBufferGetBaseAddress(sharp) else { return }
        var out: [String] = []
        for (fx, fy) in [(0.5, 0.5), (0.1, 0.9), (0.9, 0.1)] {
            let x = Int(Double(CVPixelBufferGetWidth(base)) * fx) & ~1, y = Int(Double(CVPixelBufferGetHeight(base)) * fy) & ~1
            let Y = yP.load(fromByteOffset: y * CVPixelBufferGetBytesPerRowOfPlane(base, 0) + x, as: UInt8.self)
            let cb = cP.load(fromByteOffset: (y / 2) * CVPixelBufferGetBytesPerRowOfPlane(base, 1) + x, as: UInt8.self)
            let cr = cP.load(fromByteOffset: (y / 2) * CVPixelBufferGetBytesPerRowOfPlane(base, 1) + x + 1, as: UInt8.self)
            let o = y * CVPixelBufferGetBytesPerRow(sharp) + x * 4
            let b = Double(bP.load(fromByteOffset: o, as: UInt8.self)) / 255, g = Double(bP.load(fromByteOffset: o + 1, as: UInt8.self)) / 255, r = Double(bP.load(fromByteOffset: o + 2, as: UInt8.self)) / 255
            let ly = 0.2126 * r + 0.7152 * g + 0.0722 * b
            out.append(String(format: "(%d,%d) base YCbCr %d/%d/%d vs sharp-RGB->709 %.1f/%.1f/%.1f", x, y, Y, cb, cr, 16 + 219 * ly, 128 + 224 * (b - ly) / 1.8556, 128 + 224 * (r - ly) / 1.5748))
        }
        log("color check: " + out.joined(separator: "; "))
    }

    // MARK: On-demand one-shot idle timer (queue)

    private func cancelIdleTimer() {
        idleTimer?.cancel()
        idleTimer = nil
        idleTimerDeadlineUs = .max
    }

    /// Returns the delay (µs) until the next deferred action (backpressure retry, hybrid sharp
    /// refinement, or fast-mode idle refinement), or nil when nothing is pending.
    private func nextIdleDelayUs(now: UInt64) -> UInt64? {
        guard running else { return nil }
        // 1. Network backpressure retry for a pending base frame.
        if dirty && encoding < maxInFlight && latest != nil {
            return 25_000
        }
        // While a base frame is encoding or dirty, its completion will re-evaluate.
        if encoding > 0 || dirty || latest == nil { return nil }
        // 2. Hybrid sharp refinement.
        if hybrid {
            guard !sharpEncoding, dirtySinceSharp, sharpEncoder != nil, sharpFilter != nil, sharpConfig != nil,
                  inFlightDiffs.isEmpty, awaitingDiff.isEmpty else { return nil }
            let screenArea = frameSize.width * frameSize.height
            let wantSmall = smallAreaSinceSharp > screenArea * 0.03
            guard significantSinceSharp || wantSmall else { return nil }
            var waitUs: UInt64 = 0
            let sinceSig = now >= lastSignificantAt ? now - lastSignificantAt : 0
            if sinceSig < sharpDelayUs { waitUs = max(waitUs, sharpDelayUs - sinceSig) }
            let sinceSharp = now >= lastSharpAt ? now - lastSharpAt : 0
            let interval = sharpRetry.intervalUs
            if sinceSharp < interval { waitUs = max(waitUs, interval - sinceSharp) }
            if !significantSinceSharp {
                let sinceNew = now >= lastNewFrameAt ? now - lastNewFrameAt : 0
                if sinceNew < 1_000_000 { waitUs = max(waitUs, 1_000_000 - sinceNew) }
                if sinceSharp < sharpMinIntervalUs { waitUs = max(waitUs, sharpMinIntervalUs - sinceSharp) }
            }
            if waitUs == 0 && !canSend() { return 25_000 }
            return waitUs == 0 ? 5_000 : waitUs + 1_000
        }
        // 3. Fast-mode idle refinement, and trying a turned-off sharp layer again.
        var next: UInt64?
        if refinesLeft > 0 {
            let sinceNew = now >= lastNewFrameAt ? now - lastNewFrameAt : 0
            if sinceNew <= 120_000 { next = (120_000 - sinceNew) + 1_000 } else { next = canSend() ? 5_000 : 25_000 }
        }
        if let s = sharpSuspended {
            let d = SharpRetryPolicy.reprobeDelayUs(disabledAtUs: s.atUs, nowUs: now) + 1_000
            next = min(next ?? d, d)
        }
        return next
    }

    private func scheduleIdleTimerIfNeeded() {
        let now = hostTimeMicros()
        guard let delayUs = nextIdleDelayUs(now: now) else {
            cancelIdleTimer()
            return
        }
        let targetUs = now &+ delayUs
        if idleTimer != nil, targetUs >= idleTimerDeadlineUs, targetUs - idleTimerDeadlineUs <= 5_000 {
            return
        }
        if idleTimer == nil {
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.setEventHandler { [weak self] in
                self?.onIdleTimerFired()
            }
            t.resume()
            idleTimer = t
        }
        idleTimerDeadlineUs = targetUs
        idleTimer?.schedule(deadline: .now() + .microseconds(Int(delayUs)), repeating: .never, leeway: .milliseconds(5))
    }

    private func onIdleTimerFired() {
        idleTimerDeadlineUs = .max
        guard running else { cancelIdleTimer(); return }
        resumeSharpIfDue(now: hostTimeMicros())
        if dirty {
            pump()
        } else if hybrid {
            maybeSendSharp()
        } else if refinesLeft > 0, encoding == 0, latest != nil,
                  hostTimeMicros() - lastNewFrameAt > 120_000 {
            refinesLeft -= 1
            nextIsRefresh = true
            dirty = true
            pump()
        }
        scheduleIdleTimerIfNeeded()
    }
}
