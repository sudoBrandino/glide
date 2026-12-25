import CoreGraphics
import Foundation
import GlideCore

/// The displays of one session that are sent next to the main one (PROTOCOL.md §13). Each has its own
/// capture, encoders and `VideoLink`. The session keeps what there is one of: input, the pointer, sound,
/// clipboard, files. A display is in at most one stream, and the main one goes first.
///
/// Everything here runs on the session's queue unless it says otherwise. The rules are the ones of the
/// other hosts (windows/src/host/session/streams.rs).
final class SessionStreams: @unchecked Sendable {
    /// Next to the main stream.
    static let maxExtra: UInt8 = 7
    /// A display that shows no picture for this long is given up, unless the main one is in trouble too.
    private static let giveUp: TimeInterval = 5
    /// So many captures in a row that stopped at once are too many.
    private static let maxStops = 5

    private let sessionId: Int
    private let queue: DispatchQueue
    private let video: VideoLink
    private let makeLink: (UInt8) -> VideoLink
    /// Sends to the viewer. Any thread.
    var send: (StreamMessage) -> Void = { _ in }
    /// The main stream's settings, which hold for every new one.
    var settings: () -> VideoPipeline.Options? = { nil }
    var maxWidth = Int.max
    /// The displays the main stream shows, or is about to.
    var mainShows: () -> [CGDirectDisplayID] = { [] }
    /// The main stream has no picture either now (locked, asleep).
    var mainInTrouble: () -> Bool = { false }
    /// Encoded pixels per point on a display; nil = it isn't sent any more. Any thread.
    var onScale: (CGDirectDisplayID, CGFloat?) -> Void = { _, _ in }

    /// The viewer set caps bit 19.
    var viewerTakesUdp = false

    private var open: [UInt8: Extra] = [:]
    private var ended = false
    /// How they share the encoder and the network. Any thread.
    private var shareValue = StreamShare()
    private let shareLock = NSLock()
    private func share<T>(_ body: (inout StreamShare) -> T) -> T { shareLock.withLock { body(&shareValue) } }
    /// Runs while there is an extra stream.
    private var timer: DispatchSourceTimer?
    private var nextStats: UInt64 = 0

    private final class Extra: @unchecked Sendable {
        let stream: UInt8
        let display: CGDirectDisplayID
        let link: VideoLink
        let pipeline: VideoPipeline
        /// Why it ends. The first reason counts.
        var end: StreamMessage.Reason?
        /// Called once it is over.
        var waiting: [CheckedContinuation<Void, Never>] = []
        /// No picture since.
        var failing: Date?
        var capturing = false
        var started: Date?
        var stops = 0
        var offered = false
        var recapture: DispatchWorkItem?
        /// Any thread: pictures may still go out.
        private let lock = NSLock()
        private var overValue = false
        var over: Bool {
            get { lock.withLock { overValue } }
            set { lock.withLock { overValue = newValue } }
        }

        init(stream: UInt8, display: CGDirectDisplayID, link: VideoLink, pipeline: VideoPipeline) {
            (self.stream, self.display, self.link, self.pipeline) = (stream, display, link, pipeline)
        }
    }

    init(sessionId: Int, queue: DispatchQueue, video: VideoLink, makeLink: @escaping (UInt8) -> VideoLink) {
        (self.sessionId, self.queue, self.video, self.makeLink) = (sessionId, queue, video, makeLink)
    }

    // MARK: What the viewer asks for

    /// `viewW`: nil = not known.
    func open(_ stream: UInt8, display: CGDirectDisplayID, viewW: Int?) {
        // One with this number that isn't closed yet stays; the new one is dropped.
        guard !ended, open[stream] == nil, let main = settings() else { return }
        var o = main
        (o.displayID, o.fixed, o.maxWidth, o.adaptiveCap, o.adaptiveFps) = (display, true, min(maxWidth, viewW ?? maxWidth), nil, nil)
        o.onProcessor = o.codec == .h264 && MacVideo.processorEncodesH264
        if o.onProcessor { share { $0.budget = StreamShare.processorBudget(threads: ProcessInfo.processInfo.activeProcessorCount) } }
        if let no = refusal(display, o) {
            log("session \(sessionId): the viewer asked for display \(display) as well; refused (\(no))")
            send(.state(stream: stream, open: false, display: 0, reason: no.rawValue))
            return
        }
        let e = Extra(stream: stream, display: display, link: makeLink(stream), pipeline: VideoPipeline(options: o))
        open[stream] = e
        setUp(e)
        log("\(e.link.name): the viewer opened display \(display) as well")
        send(.state(stream: stream, open: true, display: display, reason: 0))
        startTimer()
        capture(e)
    }

    private func refusal(_ display: CGDirectDisplayID, _ o: VideoPipeline.Options) -> StreamMessage.Reason? {
        guard let d = ActiveDisplay.descriptor(display) else { return .noDisplay }
        if mainShows().contains(display) || open.values.contains(where: { $0.display == display }) { return .taken }
        let size = ViewSizeLimits.captureSize(pixelW: Int(d.pixelWidth), pixelH: Int(d.pixelHeight), maxWidth: o.effectiveMaxWidth, codec: o.codec)
        return open.count < Int(Self.maxExtra) && share({ $0.fits(w: size.w, h: size.h) }) ? nil : .full
    }

    func focus(_ stream: UInt8) {
        share { $0.focus(stream) }
        applyLimits()
    }

    /// Where a pointer move on this stream goes.
    func display(of stream: UInt8) -> CGDirectDisplayID? { open[stream].flatMap { $0.end == nil ? $0.display : nil } }

    /// A message for one stream. What to write in the log about one that is ignored.
    func receive(_ m: ClientMessage, for stream: UInt8) -> String? {
        guard let e = open[stream], e.end == nil else { return nil }
        switch m {
        case .requestKeyframe: e.pipeline.requestKeyframe(alreadyCovered: { [weak e] in e?.link.keyframeUnsent ?? false })
        case let .viewSize(w, h):
            guard let view = ViewSizeLimits.clamp(Int(w), Int(h)) else { return "ignoring ViewSize \(w)x\(h) of display \(stream)" }
            let width = min(maxWidth, view.w)
            guard width != e.pipeline.options.maxWidth else { return nil }
            e.pipeline.setMaxWidth(width)
            recapture(e, after: 0.3, onlyIfNeeded: true)
        case let .udp(m): return e.link.receive(m)
        default: break
        }
        return nil
    }

    /// SetMode holds for every stream.
    func set(mode: StreamMode, bitrateKbps: Int, fps: Int) {
        for e in open.values where e.end == nil {
            let o = e.pipeline.options
            guard (mode, bitrateKbps, fps) != (o.mode, o.bitrateKbps, o.fps) else { continue }
            restart(e) { try await $0.restart(mode: mode, bitrateKbps: bitrateKbps, fps: fps) }
        }
    }

    // MARK: What happens on this Mac

    /// Displays came, went or changed: a stream whose display is gone ends.
    func displaysChanged() {
        let now = ActiveDisplay.displays()
        guard !now.isEmpty else { return }  // all asleep
        for e in open.values {
            if now.contains(where: { $0.id == e.display }) { recapture(e, after: 1, onlyIfNeeded: true) } else { end(e.stream, .noDisplay) }
        }
    }

    /// The main stream was captured (again). Pipeline queue.
    func mainCaptured(_ c: VideoConfig, fps: Int) { share { $0.set(0, w: Int(c.width), h: Int(c.height), fps: fps) } }

    /// The viewer closed the main window.
    func mainClosed() {
        share { $0.remove(0) }
        applyLimits()
    }

    /// The main stream is about to show this display: the stream that does so now ends first. Any thread.
    func makeRoom(_ display: CGDirectDisplayID) async {
        await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
            queue.async {
                guard let e = self.open.values.first(where: { $0.display == display }) else { done.resume(); return }
                e.waiting.append(done)
                self.end(e.stream, .taken)
            }
        }
    }

    // MARK: One stream

    private func setUp(_ e: Extra) {
        let p = e.pipeline, link = e.link, stream = e.stream, display = e.display
        link.pipeline = { [weak p] in p }
        link.isOver = { [weak e] in e?.over ?? true }
        p.canSend = { [weak e] in e.map { !$0.over && $0.link.canSend() } ?? false }
        p.onCeilingChanged = { [weak link] in link?.newCeiling($0) }
        p.onFrame = { [weak e] f in if let e, !e.over { e.link.frame(f) } }
        p.onConfig = { [weak self, weak e] base, sharp in
            guard let self, let e, !e.over else { return }
            self.share { $0.set(stream, w: Int(base.width), h: Int(base.height), fps: e.pipeline.options.effectiveFps) }
            e.link.newCapture(base, sharp)
            e.link.announce(base, sharp)
            let native = CGFloat(ActiveDisplay.mode(of: display)?.pixelWidth ?? Int(base.width))
            self.onScale(display, CGFloat(base.scale) * CGFloat(base.width) / max(native, 1))
            self.queue.async {
                e.failing = nil
                self.applyLimits()
                // Only to viewers with caps bit 19, as for the main stream (§9.1).
                if !e.offered, e.end == nil, self.viewerTakesUdp { e.offered = true; e.link.offerUdp() }
            }
        }
        note(link, stream)
        p.onAdaptiveCap = { [weak self, weak e] change in
            self?.queue.async { if let self, let e { self.restart(e) { try await $0.restart(adaptive: change) } } }
        }
        p.onStreamStopped = { [weak self, weak e] error in
            self?.queue.async {
                guard let self, let e, e.end == nil else { return }
                e.stops = e.started.map { Date().timeIntervalSince($0) < 10 } ?? true ? e.stops + 1 : 1
                e.failing = e.failing ?? Date()
                log("\(e.link.name): capture stopped (\(error.localizedDescription))")
                if e.stops > Self.maxStops { self.end(stream, .failed) } else { self.recapture(e, after: 0.5, onlyIfNeeded: false) }
            }
        }
    }

    /// Starts the capture, and tries again until it works or the stream ends.
    private func capture(_ e: Extra) {
        guard e.end == nil, !e.capturing else { return }
        e.capturing = true
        Task {
            var failure: Error?
            do { try await e.pipeline.start() } catch { failure = error }
            queue.async {
                e.capturing = false
                guard e.end == nil else { return }
                guard let failure else { e.started = Date(); return }
                if failure is VideoPipeline.Stopped { self.capture(e); return }  // something else had to go first
                if e.failing == nil { log("\(e.link.name): can't be captured: \(failure.localizedDescription); trying again") }
                e.failing = e.failing ?? Date()
                self.queue.asyncAfter(deadline: .now() + 0.5) { self.capture(e) }
            }
        }
    }

    private func restart(_ e: Extra, _ body: @escaping (VideoPipeline) async throws -> Void) {
        Task {
            do { try await body(e.pipeline) } catch {
                if !(error is VideoPipeline.Stopped) { queue.async { self.capture(e) } }
            }
        }
    }

    /// `onlyIfNeeded`: not if the running capture still captures what a new one would.
    private func recapture(_ e: Extra, after delay: TimeInterval, onlyIfNeeded: Bool) {
        guard e.end == nil else { return }
        e.recapture?.cancel()
        let work = DispatchWorkItem { [weak self, weak e] in
            guard let self, let e, e.end == nil else { return }
            if onlyIfNeeded, let running = e.pipeline.runningTarget, !CaptureTarget.recaptureNeeded(running: running, wanted: e.pipeline.wantedTarget()) { return }
            Task {
                await e.pipeline.stop()
                self.queue.async { self.capture(e) }
            }
        }
        e.recapture = work
        queue.asyncAfter(deadline: .now() + delay, execute: work)
    }

    func end(_ stream: UInt8, _ reason: StreamMessage.Reason) {
        guard let e = open[stream], e.end == nil else { return }
        e.end = reason
        e.over = true
        e.recapture?.cancel()
        Task {
            await e.pipeline.shutdown()
            queue.async { self.finish(e) }
        }
    }

    /// Its display isn't captured any more: the number is free, and the viewer hears so, as the last
    /// thing about this stream.
    private func finish(_ e: Extra) {
        e.link.stop()
        open[e.stream] = nil
        share { $0.remove(e.stream) }
        onScale(e.display, nil)
        let reason = e.end ?? .failed
        log("\(e.link.name): closed (\(reason))")
        if !ended { send(.state(stream: e.stream, open: false, display: 0, reason: reason.rawValue)) }
        e.waiting.forEach { $0.resume() }
        e.waiting = []
        applyLimits()
        if open.isEmpty { stopTimer() }
    }

    /// The session ended.
    func stop() {
        ended = true
        for s in Array(open.keys) { end(s, .asked) }
        stopTimer()
    }

    // MARK: Sharing

    private func startTimer() {
        guard timer == nil else { return }
        nextStats = hostTimeMicros() + 60_000_000
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.1, repeating: 0.1, leeway: .milliseconds(10))
        t.setEventHandler { [weak self] in self?.tick() }
        t.resume()
        timer = t
        note(video, 0)
    }

    private func stopTimer() {
        timer?.cancel()
        timer = nil
        video.onPicture = nil
    }

    /// Every stream with the frame rate it would have on its own.
    private var all: [(stream: UInt8, link: VideoLink, fps: Int)] {
        var a: [(stream: UInt8, link: VideoLink, fps: Int)] = [(0, video, settings()?.effectiveFps ?? 60)]
        for (stream, e) in open { a.append((stream, e.link, e.pipeline.options.effectiveFps)) }
        return a
    }

    private func note(_ link: VideoLink, _ stream: UInt8) {
        link.onPicture = { [weak self] short in self?.share { $0.note(stream, short: short, nowUs: hostTimeMicros()) } }
    }

    private func tick() {
        let now = hostTimeMicros(), asleep = mainInTrouble()
        // A picture that waits for long counts as well; without one, only the time goes on.
        for (stream, link, _) in all {
            share { $0.note(stream, short: link.waitingUs(now: now) >= 100_000 ? true : nil, nowUs: now) }
        }
        applyLimits()
        for e in Array(open.values) where e.end == nil {
            if asleep || CGDisplayIsAsleep(e.display) != 0 { e.failing = e.failing.map { _ in Date() } }
            if let since = e.failing, Date().timeIntervalSince(since) >= Self.giveUp { end(e.stream, .failed) }
        }
        guard now >= nextStats else { return }
        nextStats = now + 60_000_000
        for e in open.values {
            let p = e.pipeline, name = e.link.name
            p.queue.async {
                let s = p.stats
                p.stats.reset()
                log(String(format: "\(name): sent %.1f fps, %.1f Mbps, captured %d, keyframes %d, skipped busy %d / net %d", Double(s.encoded) / 60, Double(s.bytes) * 8 / 60 / 1e6,
                           s.captured, s.keyframes, s.skippedBusy, s.skippedNet))
            }
        }
    }

    private func applyLimits() {
        guard !open.isEmpty else {
            video.apply(.init(fps: .max, step: 0), fps: 0)
            return
        }
        for (stream, link, fps) in all {
            link.apply(share { $0.limit(stream, fps: fps) }, fps: fps)
        }
    }
}
