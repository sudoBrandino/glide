import AppKit
import GlideCore

/// One picture of a connection on its way to the screen: a decoder, and a UDP path if the host offers
/// one. The main stream has one, and every other display with a window (PROTOCOL.md §13).
final class PictureFeed: @unchecked Sendable {
    /// 0 = the main stream.
    let stream: UInt8
    let gate = StreamGate()
    let decoder: PictureDecoder
    let meter = SessionMeter()
    let log = SessionLog()
    /// nil when UDP is off, or the session is relayed by Glide Cloud.
    let udp: UdpViewer?
    /// Main thread: a config for the window, the pointer's visibility, and what went wrong.
    var onConfig: ((VideoConfig) -> Void)?
    var onCursorPos: ((_ visible: Bool) -> Void)?
    var onError: ((String) -> Void)?
    /// The main thread: the sharp layer failed (`PictureDecoder.onSharpError`). Another display goes on by itself.
    var onSharpError: ((_ why: String, _ giveUp: Bool) -> Void)?
    /// The host goes on sending the sharp layer, but this display's keeps failing.
    private var sharpIsOff = false
    private let lock = NSLock()
    /// Main thread: the pictures come over UDP.
    private(set) var onUdp = false

    /// `sharp`: the ClientHello asked for hybrid mode. `send` puts a message about this stream's UDP path on the TCP connection; nil = no UDP.
    init(stream: UInt8, sharp: Bool, view: VideoView, queue: DispatchQueue, send: ((UdpPathMessage) -> Void)?) {
        self.stream = stream
        decoder = PictureDecoder(sharp: sharp)
        decoder.mayWait = stream == 0
        udp = send.map { UdpViewer(queue: queue, send: $0) }
        let gate = self.gate, meter = self.meter, log = self.log
        decoder.onFrame = { [weak view] pb, decodeUs, arrival in
            gate.present {
                view?.show(pb)
                meter.shown(decodeUs: decodeUs)
                log.shown(arrival, decodeUs: decodeUs, atUs: hostTimeMicros())
            }
        }
        decoder.onError = { [weak self] why in DispatchQueue.main.async { self?.onError?(why) } }
        let name = stream == 0 ? "" : "display \(stream): "
        decoder.onSharpError = { [weak self] why, giveUp in
            guard let self else { return }
            if stream != 0 {
                viewerLog("\(name)sharp text: \(why); \(giveUp ? "off for this display" : "trying again")")
                if giveUp { return self.lock.withLock { self.sharpIsOff = true } }
            }
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if stream == 0 { self.onSharpError?(why, giveUp) } else { self.onError?(why) }
            }
        }
        udp?.log = { viewerLog(name + $0) }
        udp?.onReceived = { meter.received(bytes: $0) }
        udp?.onLoss = { log.udpLost(frames: $0, resyncs: $1) }
        udp?.onPath = { [weak self] on in
            log.videoPath(udp: on, atUs: hostTimeMicros())
            DispatchQueue.main.async { self?.onUdp = on }
        }
    }

    func end() {
        gate.close()
        decoder.invalidate()
        udp?.stop()
    }

    /// The network queue: a message for an extra stream, taken out of its StreamData.
    func receive(_ d: Data, hostIP: String?) {
        meter.received(bytes: d.count)
        // A frame that was still on its way when the video moved to UDP.
        if d.first == 0x40, udp?.active == true { return }
        handle(d, hostIP: hostIP)
    }

    func handle(_ d: Data, hostIP: String?) {
        guard let m = try? HostMessage.decode(d) else {
            if let t = d.first, t == UdpPathMessage.offerType || t == UdpPathMessage.videoPathType { udp?.malformed(type: t) }
            return
        }
        switch m {
        case let .videoFrame(_, captureUs, keyframe, refresh, sharp, rects, data):
            frame(data, captureUs: captureUs, keyframe: keyframe, refresh: refresh, sharp: sharp, rects: rects)
        case let .videoConfig(cfg):
            udp?.config()  // hands the decoder the last frames before this config
            decoder.reset(cfg)
            if !gate.isStreaming {
                gate.openHello()
                _ = gate.acceptServerHello()
                log.start(atUs: hostTimeMicros())
            }
            DispatchQueue.main.async { [weak self] in self?.onConfig?(cfg) }
        case let .cursorPos(_, _, visible): DispatchQueue.main.async { [weak self] in self?.onCursorPos?(visible) }
        case let .udp(p): udp?.handle(p, hostIP: hostIP)
        default: break
        }
    }

    func frame(_ data: Data, captureUs: UInt64, keyframe: Bool, refresh: Bool, sharp: Bool, rects: [FrameRect]?) {
        guard gate.acceptsFrames, !(sharp && lock.withLock { sharpIsOff }) else { return }
        decoder.decode(data, sharp: sharp, keyframe: keyframe, rects: keyframe ? nil : rects, log.received(captureUs: captureUs, refresh: refresh, nowUs: hostTimeMicros()))
    }
}

/// The extra streams of one connection: filled on the main thread, read on the network queue.
final class PictureFeeds: @unchecked Sendable {
    private let lock = NSLock()
    private var feeds: [UInt8: PictureFeed] = [:]
    subscript(_ stream: UInt8) -> PictureFeed? {
        get { lock.withLock { feeds[stream] } }
        set { lock.withLock { feeds[stream] = newValue } }
    }
    var isEmpty: Bool { lock.withLock { feeds.isEmpty } }
}

/// macOS's own full-screen button and menu item do what the session's do: all its windows go together.
private final class SessionNSWindow: NSWindow {
    var onToggleFullScreen: (() -> Void)?
    /// The session itself passes nil.
    override func toggleFullScreen(_ sender: Any?) {
        if sender != nil, let onToggleFullScreen { onToggleFullScreen() } else { super.toggleFullScreen(nil) }
    }
}

/// One window of a session: one display's picture and what is drawn over it. The session decides
/// (`ViewerSession`); most have only one of these, and with *Show All Displays* there is one for each
/// display of the other computer. Main thread.
final class SessionWindow: NSObject, VideoViewInput {
    let pane: ViewerPanes.Pane
    weak var owner: ViewerSession?
    let window: NSWindow
    let video: VideoView
    /// The status card over the video (connecting, waiting to retry, stopped) and the "keyboard
    /// released" pill, drawn from the session's overlay.
    private let card = SessionCardView()
    private let pill = KeyboardReleasedPill()
    let toast = ToastView()
    /// The toast sits under the pill while the pill is up, else near the top of the safe area.
    private let toastAtTop: NSLayoutConstraint
    private let toastBelowPill: NSLayoutConstraint
    private let pillTop: NSLayoutConstraint
    private let titlebarButton = SessionTitlebarButton()
    /// Full screen only: the bar at the top (`bar` decides when it shows).
    private let barView = ConnectionBarView()
    var bar: ConnectionBar
    private var barTimer: Timer?
    private let statsView = SessionStatsView()

    /// Its picture in this connection; nil while there is none.
    var feed: PictureFeed?
    var config: VideoConfig?
    var lastAppliedSize: CGSize?
    var sentViewSize: (w: Int, h: Int)?
    var lastKeyframeRequest = Date.distantPast
    /// Whether to decode while the window can't be seen.
    var hidden = HiddenWindow(visible: true)
    private var lastSample = SessionCounters()
    private(set) var rates = SessionRates()

    private static let pillInset: CGFloat = 12
    private static let toastInset: CGFloat = 24

    init(pane: ViewerPanes.Pane, title: String, barPinned: Bool) {
        self.pane = pane
        bar = ConnectionBar(pinned: barPinned)
        let frame = NSRect(x: 0, y: 0, width: 960, height: 540)
        let w = SessionNSWindow(contentRect: frame, styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        w.title = title
        w.collectionBehavior = [.fullScreenPrimary]
        w.acceptsMouseMovedEvents = true
        w.isReleasedWhenClosed = false
        w.backgroundColor = .black

        let container = NSView(frame: frame)
        container.wantsLayer = true
        let v = VideoView(frame: container.bounds)
        v.autoresizingMask = [.width, .height]
        container.addSubview(v)
        // Above the video: the card, the pill, then the (click-through) toast.
        card.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(card)
        let cardWidth = card.widthAnchor.constraint(equalToConstant: 420)
        cardWidth.priority = .defaultHigh
        NSLayoutConstraint.activate([
            card.centerXAnchor.constraint(equalTo: container.centerXAnchor),
            card.centerYAnchor.constraint(equalTo: container.centerYAnchor),
            cardWidth,
            card.widthAnchor.constraint(lessThanOrEqualTo: container.widthAnchor, constant: -40),
        ])
        // Under the safe area's top: clear of the notch (and the menu bar) in full screen.
        let safe = container.safeAreaLayoutGuide
        statsView.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(statsView)
        NSLayoutConstraint.activate([
            statsView.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: 12),
            statsView.topAnchor.constraint(equalTo: safe.topAnchor, constant: 12),
        ])
        pillTop = pill.topAnchor.constraint(equalTo: safe.topAnchor, constant: Self.pillInset)
        pill.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(pill)
        NSLayoutConstraint.activate([
            pill.centerXAnchor.constraint(equalTo: container.centerXAnchor),
            pillTop,
            pill.widthAnchor.constraint(lessThanOrEqualTo: container.widthAnchor, constant: -40),
        ])
        toast.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(toast)
        let atTop = toast.topAnchor.constraint(equalTo: safe.topAnchor, constant: Self.toastInset)
        toastAtTop = atTop
        toastBelowPill = toast.topAnchor.constraint(equalTo: pill.bottomAnchor, constant: 10)
        NSLayoutConstraint.activate([
            toast.centerXAnchor.constraint(equalTo: container.centerXAnchor),
            atTop,
            toast.widthAnchor.constraint(lessThanOrEqualTo: container.widthAnchor, constant: -40),
        ])
        // On top of everything: the connection bar.
        barView.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(barView)
        NSLayoutConstraint.activate([
            barView.centerXAnchor.constraint(equalTo: container.centerXAnchor),
            barView.topAnchor.constraint(equalTo: safe.topAnchor),
            barView.widthAnchor.constraint(lessThanOrEqualTo: container.widthAnchor, constant: -40),
        ])
        w.contentView = container
        w.addTitlebarAccessoryViewController(titlebarButton)
        window = w
        video = v
        super.init()
        window.delegate = self
        w.onToggleFullScreen = { [weak self] in self?.owner?.toggleFullScreen() }
        video.input = self
        card.onAction = { [weak self] a in self?.owner?.cardAction(a) }
        card.onClick = { [weak self] in self?.owner?.cardClicked() }
        titlebarButton.onClick = { [weak self] v in self?.showControls(under: v) }
        titlebarButton.onMicrophone = { [weak self] in self?.owner?.perform(.toggleMicrophone, in: self) }
        barView.perform = { [weak self] c in self?.owner?.perform(c, in: self) }
        barView.onMenu = { [weak self] v in self?.showControls(under: v) }
        pill.onClick = { [weak self] in self?.owner?.setKeyboardReleased(false) }
        pill.toolTip = "Shortcuts stay on this Mac. Click here or in the session, or press \(ShortcutBindings.label(.releaseKeyboard)), to send keys to the other computer again."
    }

    var isFullScreen: Bool { window.styleMask.contains(.fullScreen) }

    /// Closes it without asking the session.
    func close() {
        window.delegate = nil
        closed()
        window.close()
    }

    /// It is closing: this Mac's pointer is free again.
    func closed() {
        video.pointerLocked = false
        barTimer?.invalidate()
        barTimer = nil
    }

    /// The Controls menu, just under the button that opened it.
    private func showControls(under v: NSView) {
        owner?.runMenu(at: NSPoint(x: 0, y: v.isFlipped ? v.bounds.maxY + 6 : v.bounds.minY - 6), in: v, of: self)
    }

    // MARK: Drawing

    /// Draws the session's overlay: the card, the dimmed kept frame, the pill. While the card is up the
    /// video takes no input and shows the normal pointer, so the card's buttons can be seen and clicked
    /// (keys aren't captured either: `capturingKeys` needs `.streaming`, so Return and Escape
    /// reach the card's buttons). `trouble`: what this display alone has to say, while there is nothing
    /// else. `live`: it has a picture of its own now. `blocked`: the other computer shows a secure screen, on
    /// whichever display, so no ordinary picture takes input (PROTOCOL.md §10.5).
    func draw(_ overlay: ViewerSessionOverlay, trouble: SessionCard?, live: Bool, blocked: Bool, late: Bool) {
        let cardWasVisible = !card.isHidden
        let shown = overlay.card.isVisible ? overlay.card : trouble ?? .hidden
        card.render(shown, late: late)
        let stopped = overlay.dimsStoppedPicture || shown.isVisible && overlay.streaming
        video.setDimmed(overlay.dimsLastFrame || stopped || overlay.streaming && !live, hold: stopped)
        let pillUp = overlay.showsKeyboardPill && !shown.isVisible
        pill.setVisible(pillUp)
        if toastBelowPill.isActive != pillUp {
            // Deactivate first: both active at once would conflict.
            let (off, on) = pillUp ? (toastAtTop, toastBelowPill) : (toastBelowPill, toastAtTop)
            off.isActive = false
            on.isActive = true
        }
        let active = overlay.streaming && live && !shown.isVisible && !blocked
        if video.active != active {
            video.active = active
            // The PC sends its pointer's shape only when it changes: keep it for when the
            // desktop is back.
            if !active, !stopped, !blocked { video.resetHostCursor() }
        }
        if cardWasVisible, !shown.isVisible { window.makeFirstResponder(video) }
    }

    /// Draws the bar's contents and the stats overlay (`stats` nil = it is off).
    func render(_ menu: @autoclosure () -> SessionMenuState, delay: String, stats: SessionStats?) {
        if !barView.isHidden || bar.visible { barView.render(menu(), delay: delay, small: bar.small) }
        statsView.render(stats)
    }

    /// This Mac's microphone is on for the other computer, and whether a program there listens; nil: off (PROTOCOL.md §14).
    func showMicrophone(_ sign: Bool?, other: String) {
        titlebarButton.setMicrophone(sign, other: other)
        guard bar.kept != (sign != nil) else { return }
        bar.kept = sign != nil
        barChanged()
    }

    var isSeen: Bool { owner?.countsAsSeen == true || window.occlusionState.contains(.visible) }

    /// A new connection, or its picture is new.
    func start(_ feed: PictureFeed) {
        self.feed?.end()
        self.feed = feed
        hidden = HiddenWindow(visible: isSeen)
        feed.gate.setVisible(hidden.decodes)
        video.beginStream()
        lastSample = SessionCounters()
        rates = SessionRates()
    }

    /// Once a second while streaming: the rates since the last time.
    func sample() -> SessionCounters? {
        guard let feed else { return nil }
        let now = feed.meter.sample(at: hostTimeMicros())
        rates = lastSample.timeUs == 0 ? SessionRates() : SessionRates.between(lastSample, now)
        lastSample = now
        return now
    }

    /// The picture's size: the window follows its shape.
    func apply(_ cfg: VideoConfig) {
        let encodedSize = CGSize(width: Int(cfg.width), height: Int(cfg.height))
        let resize = SessionWindowSizing.shouldResize(from: lastAppliedSize, to: encodedSize)
        lastAppliedSize = encodedSize
        if let old = config, (old.width, old.height, old.codec) != (cfg.width, cfg.height, cfg.codec) {
            viewerLog("picture: \(old.width)x\(old.height) -> \(cfg.width)x\(cfg.height) \(cfg.codec)")
        }
        config = cfg
        video.videoSize = CGSize(width: CGFloat(cfg.width), height: CGFloat(cfg.height))
        guard cfg.width > 0, cfg.height > 0 else { return }
        window.contentAspectRatio = NSSize(width: CGFloat(cfg.width), height: CGFloat(cfg.height))
        guard resize, !isFullScreen else { return }
        // 1:1 physical pixels, shrunk (aspect kept) to fit the screen.
        let scale = window.backingScaleFactor
        var size = NSSize(width: CGFloat(cfg.width) / scale, height: CGFloat(cfg.height) / scale)
        if let vis = (window.screen ?? NSScreen.main)?.visibleFrame {
            let maxContent = window.contentRect(forFrameRect: vis).size
            let fit = PointerMath.fitRect(content: size, in: CGRect(origin: .zero, size: maxContent))
            if fit.width < size.width { size = fit.size }
        }
        var frame = window.frameRect(forContentRect: NSRect(origin: .zero, size: size))
        let old = window.frame
        // On a whole point, so that video pixels fall on screen pixels.
        frame.origin = NSPoint(x: (old.midX - frame.width / 2).rounded(), y: (old.maxY - frame.height).rounded())
        if let vis = (window.screen ?? NSScreen.main)?.visibleFrame {
            frame.origin.x = min(max(frame.origin.x, vis.minX), max(vis.maxX - frame.width, vis.minX))
            frame.origin.y = min(max(frame.origin.y, vis.minY), max(vis.maxY - frame.height, vis.minY))
        }
        window.setFrame(frame, display: true)
    }

    /// Puts it on a screen that has `n` of the session's windows already: as large as fits comfortably,
    /// in the display's shape, beside the ones before it.
    /// `beside`: those windows, none of which it lies exactly on.
    func place(on screen: NSScreen, after n: Int, display: CGSize, beside others: [NSRect] = []) {
        let vis = screen.visibleFrame
        let room = window.contentRect(forFrameRect: NSRect(x: 0, y: 0, width: vis.width * 0.8, height: vis.height * 0.8)).size
        let size = PointerMath.fitRect(content: display, in: CGRect(origin: .zero, size: room)).size
        var frame = window.frameRect(forContentRect: NSRect(origin: .zero, size: size))
        let step = vis.height / 24 * CGFloat(min(n, 8))
        frame.origin.x = max(min(vis.midX - frame.width / 2 + step, vis.maxX - frame.width), vis.minX)
        frame.origin.y = max(min(vis.midY - frame.height / 2 - step, vis.maxY - frame.height), vis.minY)
        window.setFrame(Self.cascade(frame, over: others, in: vis), display: true)
    }

    /// `frame` moved until its title bar is clear of those of `others`: down and to the right, from the top left
    /// again where the screen ends.
    static func cascade(_ frame: NSRect, over others: [NSRect], in vis: NSRect) -> NSRect {
        let step: CGFloat = 32
        var f = frame
        for _ in 0..<64 {
            guard others.contains(where: { abs($0.minX - f.minX) < step && abs($0.maxY - f.maxY) < step }) else { break }
            f.origin.x += step
            f.origin.y -= step
            if f.maxX > vis.maxX { f.origin.x = vis.minX }
            if f.minY < vis.minY { f.origin.y = vis.maxY - f.height }
        }
        return f
    }

    // MARK: The connection bar

    /// `bar` may have changed: show or hide the view, and run its timer only while it's needed.
    /// The bar is a full-screen control; a window has the title bar's button.
    func barChanged() {
        let up = isFullScreen && bar.visible
        barView.setVisible(up)
        if up, let owner { barView.render(owner.menuState(for: self), delay: owner.rttText, small: bar.small) }
        let below = up ? ConnectionBarView.height(small: bar.small) : 0
        pillTop.constant = Self.pillInset + below
        toastAtTop.constant = Self.toastInset + below
        guard isFullScreen, bar.needsTimer else {
            barTimer?.invalidate()
            barTimer = nil
            return
        }
        guard barTimer == nil else { return }
        let t = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in
            guard let self else { return }
            self.bar.tick(now: ProcessInfo.processInfo.systemUptime)
            self.barChanged()
        }
        RunLoop.main.add(t, forMode: .common)
        barTimer = t
    }

    /// The bar's frame in the video view's coordinates (y down).
    private var barFrame: NSRect { video.convert(barView.bounds, from: barView) }

    // MARK: What the video view reports

    func pointerSeen(at p: NSPoint?, dragging: Bool) -> Bool {
        guard isFullScreen else { return false }
        let was = (bar.visible, bar.small, bar.needsTimer)
        bar.pointer(p, width: video.bounds.width, top: video.safeAreaInsets.top, bar: barFrame, dragging: dragging,
                    now: ProcessInfo.processInfo.systemUptime)
        if (bar.visible, bar.small, bar.needsTimer) != was { barChanged() }
        return p.map(isOverControls) ?? false
    }

    func isOverControls(_ p: NSPoint) -> Bool { isFullScreen && bar.hit(p, bar: barFrame) }
    func pointerMoved(x: Float, y: Float) { owner?.pointerMoved(x: x, y: y, in: self) }
    func pointerDragged(to p: NSPoint) -> Bool { owner?.pointerDragged(to: p, from: self) ?? false }
    var sharesPointer: Bool { owner?.sharesPointer ?? false }
    func pointerMovedBy(dx: Double, dy: Double) { owner?.pointerMovedBy(dx: dx, dy: dy) }
    func mouseButton(_ button: UInt8, down: Bool) { owner?.mouseButton(button, down: down) }
    func pen(_ p: PenState, onControls: Bool) -> Bool { owner?.pen(p, onControls: onControls, in: self) ?? false }
    func penLeft() { owner?.penLeft(self) }
    func scrolled(dx: Double, dy: Double, precise: Bool) { owner?.scrolled(dx: dx, dy: dy, precise: precise) }
    func clickToCapture() -> Bool { owner?.clickToCapture() ?? false }
    func filesDragged(count: Int) -> Bool { owner?.filesDragged(count: count, over: self) ?? false }
    func filesDropped(_ urls: [URL]) { owner?.filesDropped(urls) }
    func promisesDropped(_ from: [NSFilePromiseReceiver]) { owner?.promisesDropped(from) }
}

// Conformance in an extension: a global-actor protocol in the class declaration would make the
// whole class @MainActor in Swift 5 mode.
extension SessionWindow: NSWindowDelegate {
    func windowDidResignKey(_ notification: Notification) { owner?.windowResignedKey() }
    func windowDidBecomeKey(_ notification: Notification) { owner?.windowBecameKey(self) }
    func windowDidEndSheet(_ notification: Notification) { owner?.sheetEnded() }
    func windowDidEnterFullScreen(_ notification: Notification) { owner?.fullScreenChanged(self) }
    func windowDidExitFullScreen(_ notification: Notification) { owner?.fullScreenChanged(self) }
    func windowDidFailToEnterFullScreen(_ window: NSWindow) { owner?.nextFullScreen() }
    func windowDidFailToExitFullScreen(_ window: NSWindow) { owner?.nextFullScreen() }
    func windowDidChangeScreen(_ notification: Notification) { owner?.sendStreamLimitsIfChanged() }
    /// The Mac's menu bar and Dock stay away: they would slide over the PC's own top and bottom
    /// edges. The connection bar is there instead.
    func window(_ window: NSWindow, willUseFullScreenPresentationOptions proposed: NSApplication.PresentationOptions) -> NSApplication.PresentationOptions {
        [.fullScreen, .hideMenuBar, .hideDock]
    }
    func windowDidChangeOcclusionState(_ notification: Notification) {
        switch hidden.changed(visible: isSeen) {
        case .none: break
        case .wait:
            guard let hiding = hidden.waiting else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + HiddenWindow.graceSeconds) { [weak self] in
                guard let self, self.hidden.graceOver(hiding) else { return }
                self.feed?.gate.setVisible(false)
                if self.owner?.phase == .streaming, let cfg = self.config {
                    self.feed?.decoder.reset(cfg)
                    viewerLog("window hidden: the picture isn't decoded until it's back")
                }
            }
        case .show: video.restoreFrame()
        case .resume:
            feed?.gate.setVisible(true)
            guard owner?.phase == .streaming else { return }
            video.restoreFrame()
            viewerLog("window visible again: asking for a fresh picture")
            owner?.requestKeyframe(for: self)
        }
    }
    func windowWillClose(_ notification: Notification) { owner?.windowClosing(self) }
}
