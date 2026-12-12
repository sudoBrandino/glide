import Foundation

/// Hybrid mode's 4:4:4 sharp layer (glide-host VideoPipeline): spacing between sharp attempts after
/// failures, when to rebuild the sharp encoder, and when to give up on the layer for this capture.
/// Pure so the self-test can check it.
public struct SharpRetryPolicy: Equatable {
    /// Spacing between sharp frames while nothing fails.
    public static let baseIntervalUs: UInt64 = 250_000
    public static let maxIntervalUs: UInt64 = 30_000_000
    /// Consecutive encoder failures before the sharp encoder is rebuilt.
    public static let rebuildAfter = 2
    /// Consecutive failures (screenshot or encode) before the sharp layer is turned off.
    public static let disableAfter = 8
    /// After the layer is turned off, how long until it is tried again (a fresh encoder and a
    /// fresh backoff) while the same capture keeps running. The cause is often transient (a
    /// screenshot failure around sleep/wake), and without this a session with no display change
    /// or reconnect stayed in the softer base-only mode for good.
    public static let reprobeAfterUs: UInt64 = 300_000_000

    public enum Action: Equatable {
        /// Try again after `intervalUs`.
        case retry
        /// Replace the sharp encoder, then try again after `intervalUs`.
        case rebuildEncoder
        /// Stop sharpening: fall back to the base layer alone, and try again after `reprobeAfterUs`
        /// (or at the next capture start).
        case disable
    }

    public private(set) var failures = 0
    private var encoderFailures = 0

    public init() {}

    /// Minimum time between sharp attempts: 250 ms, doubling per consecutive failure, at most 30 s.
    public var intervalUs: UInt64 {
        min(Self.baseIntervalUs << UInt64(min(failures, 8)), Self.maxIntervalUs)
    }

    /// Whether a sharp layer turned off at `disabledAtUs` should be tried again at `nowUs`.
    public static func reprobeDue(disabledAtUs: UInt64, nowUs: UInt64) -> Bool {
        nowUs >= disabledAtUs && nowUs - disabledAtUs >= reprobeAfterUs
    }

    /// Microseconds from `nowUs` until a layer turned off at `disabledAtUs` is due again (0: due).
    public static func reprobeDelayUs(disabledAtUs: UInt64, nowUs: UInt64) -> UInt64 {
        let due = disabledAtUs &+ reprobeAfterUs
        return nowUs >= due ? 0 : due - nowUs
    }

    public mutating func succeeded() {
        failures = 0
        encoderFailures = 0
    }

    /// A sharp attempt failed. `encoder`: the encode failed (rather than the screenshot);
    /// `sessionInvalid`: the encoder's session is gone (every later encode would fail too).
    public mutating func failed(encoder: Bool, sessionInvalid: Bool = false) -> Action {
        failures += 1
        if failures >= Self.disableAfter { return .disable }
        guard encoder else { return .retry }
        encoderFailures += 1
        if sessionInvalid || encoderFailures >= Self.rebuildAfter {
            encoderFailures = 0
            return .rebuildEncoder
        }
        return .retry
    }
}

/// Output generation of an asynchronous decoder (glide-viewer VideoDecoder): once an epoch is
/// retired, no new delivery for it starts. `deliver` checks under the lock and runs the handler
/// outside it, so a slow consumer (the display layer) never blocks `retire` on the decode queue or
/// VideoToolbox's threads; the flip side is that a delivery already past the check when `retire`
/// runs still finishes (the viewer's StreamGate drops frames once a stream is closed).
public final class OutputEpoch: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0

    public init() {}

    public var current: Int { lock.withLock { value } }

    /// Retires `epoch`, or the current epoch when nil. Retiring an epoch that is already retired
    /// does nothing (one failure among many in-flight frames retires their epoch once).
    public func retire(_ epoch: Int? = nil) {
        lock.withLock { if epoch == nil || epoch == value { value &+= 1 } }
    }

    /// Runs `body` if `epoch` is still current. True if it ran.
    @discardableResult
    public func deliver(_ epoch: Int, _ body: () -> Void) -> Bool {
        guard lock.withLock({ value == epoch }) else { return false }
        body()
        return true
    }
}

/// Display-layer failure recovery (glide-viewer VideoView): re-show the last frame after the layer
/// fails, at most `maxRestores` times in a row, so a frame that itself makes the layer fail can't
/// loop forever. A newly decoded frame resets the count.
public struct LayerRestorePolicy: Equatable {
    public static let maxRestores = 3
    public private(set) var restores = 0

    public init() {}

    public mutating func frameShown() { restores = 0 }

    /// The layer failed: true if the last frame should be re-shown.
    public mutating func layerFailed() -> Bool {
        guard restores < Self.maxRestores else { return false }
        restores += 1
        return true
    }
}
