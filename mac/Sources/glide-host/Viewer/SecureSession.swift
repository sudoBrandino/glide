import AppKit
import Carbon
import CryptoKit
import Foundation
import GlideCore

// A PC's administrator prompts and lock screen in a viewer session (docs/PROTOCOL.md §10): what
// GlideCore's `SecureScreens` decides, carried out. In no release yet (`SecureScreensRelease`).

/// The file with the PCs that this Mac was set up with.
enum SecureStore {
    /// *Forget* was chosen in the list of computers: running sessions look again.
    static let forgotten = Notification.Name("glide.secureScreens.forgotten")

    static func load() throws -> SecureScreensStore {
        try ConfigFile.read(SecureScreensStore.self, from: ViewerPaths.secureScreens) ?? SecureScreensStore()
    }

    static func update(_ change: (inout SecureScreensStore) -> Void) -> Error? {
        do {
            try ViewerPaths.ensureDirectory()
            _ = try ConfigFile.update(ViewerPaths.secureScreens, defaults: { SecureScreensStore() }) { change(&$0) }
            return nil
        } catch {
            viewerLog("error: \(error)")
            return error
        }
    }

    /// Whether *Forget* has something to do for this PC. `pcKey`: nil if it isn't paired any more.
    static func isSetUp(pcKey: Data?, address: String) -> Bool {
        SecureScreensRelease.offered && (try? load())?.broker(pcKey: pcKey ?? Data(), address: address) != nil
    }

    /// Returns what went wrong.
    static func forget(pcKey: Data?, address: String) -> Error? {
        if let e = update({ $0.forget(pcKey: pcKey ?? Data(), address: address) }) { return e }
        NotificationCenter.default.post(name: forgotten, object: nil)
        return nil
    }
}

/// What a secure session needs from the ordinary one that carries it (main thread).
protocol SecureSessionOwner: AnyObject {
    func secureSend(_ m: SecureOuter)
    /// The ordinary session may not be used from now on: let go of every key there, once, and take its picture away.
    func secureBlocked()
    func secureUnblocked()
    func secureSetupClosed()
    /// Let go of this key in the ordinary session.
    func secureRelease(_ usage: UInt16)
    /// What is shown changed.
    func secureChanged()
    func secureClickToCapture() -> Bool
    /// Whether the window with this view can be seen.
    func secureIsSeen(_ v: NSView) -> Bool
    /// `p` in the coordinates of the ordinary picture, as in `VideoViewInput`.
    func securePointerSeen(at p: NSPoint?, dragging: Bool) -> Bool
    func secureIsOverControls(_ p: NSPoint) -> Bool
}

/// One for each connection, like the decoder. Main thread only.
final class SecureSession: NSObject, VideoViewInput {
    private let screens: SecureScreens
    private let pcKey: Data
    private let address: String
    private weak var owner: SecureSessionOwner?
    private final class Names {
        /// As the ordinary Glide there says it.
        var pc = ""
        /// What the PC was called at its set-up: in the lock frame only this counts.
        var atSetUp: String?
        /// `SecureWords`
        var words: String?
    }
    private let names: Names
    private var pc: String { names.pc }
    private let view = SecureView()
    private weak var ordinary: VideoView?
    private var decoder: VideoDecoder?
    private var timer: Timer?
    private var lastTick = SecureSession.now
    private var ended = false
    private var pumping = false
    /// An attempt to pair that couldn't be saved: nothing more of that connection goes out.
    private var unsaved: UInt32?
    private var learned = false
    private var lastKeyframeRequest = -Double.infinity
    private var shows = SecureScreens.Shows.normal(continued: false)
    private var point = SecureInputGate.Point(x: 0, y: 0, viewX: 0, viewY: 0)
    private var scroll = ScrollAccumulator()
    private var sheet: SecureSetupSheet?
    private let onlyHere = SecureKeyboard()
    private var hasKeyboard = false

    /// The clock of `NSEvent.timestamp`.
    static var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    /// Throws if the stored keys can't be read: this Mac then doesn't know what to expect from the PC.
    init(identity: Curve25519.KeyAgreement.PrivateKey, name: String, pcKey: Data, address: String, owner: SecureSessionOwner) throws {
        let store = try SecureStore.load()
        self.pcKey = pcKey
        self.address = address
        self.owner = owner
        let names = Names()
        self.names = names
        screens = SecureScreens(identity: identity, name: name, storedKey: store.broker(pcKey: pcKey, address: address), limit: store.limit(pcKey: pcKey), now: Self.now) { key in
            var words: String?
            guard let e = SecureStore.update({
                $0.setUp(key, pcKey: pcKey, address: address, name: names.pc, at: Date())
                words = $0.words(broker: key)
            }) else {
                (names.atSetUp, names.words) = (SecureScreensText.short(names.pc), words)
                return true
            }
            viewerLog("secure screens: the PC's key couldn't be saved (\(e))")
            return false
        }
        names.atSetUp = screens.storedKey.flatMap { store.name(broker: $0) }
        names.words = screens.storedKey.flatMap { store.words(broker: $0) }
        super.init()
        view.picture.input = self
        view.onClick = { [weak self] in self?.showSignIn() }
        NotificationCenter.default.addObserver(self, selector: #selector(storeChanged), name: SecureStore.forgotten, object: nil)
    }

    /// Whether the ordinary session may be used. Asked before the connection sends its ClientHello.
    var isNormalOpen: Bool { screens.isNormalOpen }
    /// The guide can open before the PC starts its services.
    var menuState: Bool { screens.storedKey != nil }
    /// A picture of a secure screen is up.
    var showsPicture: Bool { view.showsPicture }
    /// The PC's protected part says that the lock screen is up.
    var showsLockScreen: Bool {
        switch shows {
        case let .screen(s), let .waiting(s): return s.kind == .lock
        default: return false
        }
    }
    /// *Continue without it* is offered: it isn't known when this ends.
    var offersToContinue: Bool { card?.canContinue == true }
    /// The card over the picture.
    var card: SecureScreensText? { SecureScreensText.card(shows, pc: pc) }

    func sees(_ s: HostScreenState) -> HostScreenState { screens.sees(s, Self.now) }

    /// The connection streams.
    func start(over ordinary: VideoView, pc: String, hasKeyboard: Bool) {
        names.pc = pc
        keyboard(here: hasKeyboard)
        view.autoresizingMask = [.width, .height]
        move(over: ordinary)
        if screens.storedKey != nil { startTimer() }
        pump()
        refresh(force: true)
    }

    /// Into this window, which goes on when the one before was closed.
    func move(over ordinary: VideoView) {
        guard !ended else { return }
        self.ordinary = ordinary
        view.frame = ordinary.frame
        ordinary.superview?.addSubview(view, positioned: .above, relativeTo: ordinary)
    }

    /// The connection is over.
    func end() {
        guard !ended else { return }
        screens.stopPairing(now: Self.now)
        pump()
        ended = true
        timer?.invalidate()
        timer = nil
        decoder?.invalidate()
        decoder = nil
        sheet?.close()
        sheet = nil
        onlyHere.set(false)
        view.removeFromSuperview()
        NotificationCenter.default.removeObserver(self)
    }

    /// A message of the ordinary session that belongs here. `arrived`: when the network queue got it.
    func received(_ m: SecureOuter, arrived: TimeInterval) {
        guard !ended else { return }
        let now = Self.now
        switch m {
        case let .caps(version, flags):
            screens.caps(version: version, flags: flags, now: now)
            startTimer()
        case let .data(conn, bytes): screens.data(conn, bytes, arrived: arrived, now: now)
        case let .close(conn, reason):
            viewerLog("secure screens: connection \(conn) closed by the PC (\(reason))")
            screens.closed(conn, now: now)
        case .open: return  // only a viewer says that
        }
        pump()
        refresh()
    }

    // MARK: Time

    private func startTimer() {
        guard timer == nil, !ended else { return }
        lastTick = Self.now
        let t = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    private func tick() {
        let now = Self.now
        screens.seen(owner?.secureIsSeen(view) ?? false, now: now)
        screens.tick(now, down: screens.storedKey != nil && Self.somethingIsDown(since: lastTick, now))
        lastTick = now
        pump()
        refresh()
    }

    /// Whether a key or button is down on this Mac, or went down since the last look: this app may have been
    /// busy meanwhile, and the event still waits for it.
    private static func somethingIsDown(since last: TimeInterval, _ now: TimeInterval) -> Bool {
        if NSEvent.pressedMouseButtons != 0 { return true }
        for t in [CGEventType.flagsChanged, .leftMouseDown, .rightMouseDown, .otherMouseDown]
        where CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: t) <= now - last { return true }
        return keyIsDown(since: last, now)
    }

    /// The same for keys alone, and without Caps Lock, which counts as down for as long as it is on.
    static func keyIsDown(since last: TimeInterval, _ now: TimeInterval) -> Bool {
        let source = CGEventSourceStateID.hidSystemState
        return CGEventSource.secondsSinceLastEventType(source, eventType: .keyDown) <= now - last
            || (0 ..< 128).contains { $0 != Int(MacKeymap.capsLockKeyCode) && CGEventSource.keyState(source, key: CGKeyCode($0)) }
    }

    // MARK: What `SecureScreens` says

    private func pump() {
        guard !pumping, !ended else { return }
        pumping = true
        defer { pumping = false }
        while true {
            let out = screens.take()
            if out.isEmpty { return }
            for o in out { carryOut(o) }
        }
    }

    private func carryOut(_ o: SecureScreens.Out) {
        switch o {
        case let .open(c): owner?.secureSend(.open(c))
        case let .data(c, d): if c != unsaved { owner?.secureSend(.data(c, d)) }
        case let .close(c, reason): owner?.secureSend(.close(c, reason))
        case .blocked:
            viewerLog("secure screens: the ordinary session is blocked until the PC's protected part says that the desktop is up")
            owner?.secureBlocked()
        case .unblocked:
            viewerLog("secure screens: the desktop is up")
            owner?.secureUnblocked()
        case let .release(usage): owner?.secureRelease(usage)
        case .clearPicture: clearPicture()
        case let .video(w, h):
            clearPicture()
            view.picture.videoSize = CGSize(width: w, height: h)
            view.needsLayout = true
        case let .frame(prompt, id, keyframe, data): decode(data, prompt: prompt, id: id, keyframe: keyframe)
        case let .limit(l): save(l)
        case .changed: learn()
        }
    }

    /// Before the next message goes out. If that fails, the attempt must not go on: it would be a free one.
    private func save(_ l: SecurePairingLimit) {
        let key = pcKey
        guard SecureStore.update({ $0.setLimit(l, pcKey: key) }) != nil, let c = screens.connection else { return }
        unsaved = c
        screens.stopPairing(now: Self.now)
    }

    /// The stored broker answered: this address and ordinary key belong to that PC.
    private func learn() {
        guard !learned, screens.screen != nil, let broker = screens.storedKey else { return }
        learned = true
        let (key, address) = (pcKey, address)
        if (try? SecureStore.load()).map({ var s = $0; return s.seen(broker, pcKey: key, address: address) }) == true {
            _ = SecureStore.update { $0.seen(broker, pcKey: key, address: address) }
        }
    }

    @objc private func storeChanged() {
        guard let key = screens.storedKey, let s = try? SecureStore.load(), s.broker(pcKey: pcKey, address: address) != key else { return }
        viewerLog("secure screens: forgotten on this Mac")
        learned = false
        screens.forget(now: Self.now)
        pump()
        refresh()
    }

    // MARK: Pictures

    private func clearPicture() {
        decoder?.invalidate()
        decoder = nil
        view.setPicture(nil)
        view.picture.active = false
        view.picture.endStream(keepLastFrame: false)
    }

    /// One decoder for each prompt, so that nothing of one can appear in the picture of the next.
    private func decode(_ data: Data, prompt: UInt64, id: UInt32, keyframe: Bool) {
        let d: VideoDecoder
        if let old = decoder { d = old } else {
            d = VideoDecoder()
            d.reset(codec: .h264)
            d.onError = { [weak self, weak d] why in
                DispatchQueue.main.async { if let self, let d, self.decoder === d { self.decodeFailed(why) } }
            }
            d.onFrame = { [weak self, weak d] pb, _, arrival in
                let id = arrival.capturedUs.map { UInt32(truncatingIfNeeded: $0) } ?? 0
                DispatchQueue.main.async { if let self, let d, self.decoder === d { self.show(pb, prompt: prompt, id: id) } }
            }
            decoder = d
        }
        // The frame's number travels with it through the decoder.
        d.decode(data, keyframe: keyframe, FrameArrival(capturedUs: Int64(id), receivedUs: hostTimeMicros()))
    }

    private func show(_ pb: CVPixelBuffer, prompt: UInt64, id: UInt32) {
        guard !ended, let s = screens.screen, s.prompt == prompt, s.kind != .desktop, s.access != .none else { return }
        view.setPicture(s, of: names.atSetUp ?? "", words: names.words ?? "")
        guard view.picture.show(pb) else { return }
        view.picture.active = s.access == .control
        let now = Self.now
        screens.seen(owner?.secureIsSeen(view) ?? false, now: now)
        screens.shown(prompt: prompt, id: id, now: now)
        pump()
        refresh()
    }

    private func decodeFailed(_ why: String) {
        let now = Self.now
        guard now - lastKeyframeRequest > 0.5 else { return }
        lastKeyframeRequest = now
        viewerLog("secure screens: decode problem (\(why)); asking for a whole picture")
        screens.needKeyframe()
        pump()
    }

    // MARK: What is on screen

    private func refresh(force: Bool = false) {
        guard !ended else { return }
        onlyHere.set(hasKeyboard && view.showsPicture && !screens.isNormalOpen)
        let new = screens.shows(Self.now)
        // Covers the ordinary picture completely for as long as it isn't allowed.
        view.isHidden = screens.isNormalOpen
        view.setNotice(view.showsPicture ? SecureScreensText.notice(screens, pc: names.atSetUp ?? "the PC") : nil)
        sheet?.update(screens.pairing, status: screens.setupStatus)
        let state = (new, menuState, view.showsPicture)
        guard force || state.0 != shows || state.1 != lastMenu || state.2 != lastPicture else { return }
        (shows, lastMenu, lastPicture) = state
        owner?.secureChanged()
    }

    private var lastMenu = false
    private var lastPicture = false

    // MARK: From the person

    func continueWithout() {
        screens.continueWithout(now: Self.now)
        pump()
        refresh()
    }

    /// The set-up, on a sheet of the session's window. Keys stay on this Mac meanwhile.
    func setUp(in window: NSWindow) {
        guard !ended, sheet == nil, window.attachedSheet == nil else { return }
        let s = SecureSetupSheet(pc: SecureScreensText.short(pc), again: screens.storedKey != nil) { [names] in names.words }
        sheet = s
        s.onStart = { [weak self] in
            guard let self, !self.ended, self.screens.setupStatus == .windowOpen else { return }
            self.screens.pair(now: Self.now, date: Date())
            self.pump()
            self.refresh()
        }
        s.onAnswer = { [weak self] same in
            guard let self else { return }
            self.screens.confirm(same, now: Self.now)
            self.pump()
            self.refresh()
        }
        s.onClose = { [weak self] in
            guard let self else { return }
            self.sheet = nil
            self.screens.stopPairing(now: Self.now)
            self.pump()
            self.refresh()
            self.owner?.secureSetupClosed()
        }
        s.begin(in: window, status: screens.setupStatus)
    }

    /// The person clicked where the PC shows the clock of its lock screen.
    func showSignIn() {
        screens.showSignIn(now: Self.now)
        pump()
    }

    /// A window of the session got the keyboard, or none has it any more.
    func keyboard(here: Bool) {
        hasKeyboard = here
        screens.keyboard(here: here, now: Self.now)
        refresh()
    }

    func forgetHeld() {
        screens.forgetHeld(now: Self.now)
        view.picture.resetPointer()
        scroll.reset()
    }

    // MARK: Input. Each returns whether it goes to the ordinary session.

    /// An event's own time; some tools make events without one.
    private static func time(_ t: TimeInterval?) -> TimeInterval? { t.flatMap { $0 > 0 ? $0 : nil } }
    private static var clickTime: TimeInterval? { time(NSApp.currentEvent?.timestamp) }

    func key(_ usage: UInt16, down: Bool, capsLetter: Bool, happened: TimeInterval?) -> Bool {
        defer { pump(); refresh() }
        return screens.key(usage, down: down, capsLetter: capsLetter, happened: Self.time(happened), now: Self.now)
    }

    /// `rect`: where the picture is, in points.
    func moved(x: Float, y: Float, in rect: CGRect) -> Bool {
        point = .init(x: Double(x), y: Double(y), viewX: Double(x) * rect.width, viewY: Double(y) * rect.height)
        return movedBy()
    }

    /// The relative mouse, which says nothing about where the pointer is.
    func movedBy() -> Bool {
        defer { pump() }
        return screens.moved(to: point, happened: Self.clickTime, now: Self.now)
    }

    func button(_ b: UInt8, down: Bool) -> Bool {
        defer { pump(); refresh() }
        return screens.button(b, down: down, at: point, happened: Self.clickTime, now: Self.now)
    }

    func wheel(_ dy: Double) -> Bool {
        defer { pump() }
        return screens.wheel(dy, at: point, happened: Self.clickTime, now: Self.now)
    }

    // MARK: VideoViewInput: the pointer on the picture of a secure screen

    func pointerMoved(x: Float, y: Float) { _ = moved(x: x, y: y, in: view.picture.videoRect) }
    /// It stays on this picture: the PC's other displays aren't shown meanwhile.
    func pointerDragged(to p: NSPoint) -> Bool { false }
    var sharesPointer: Bool { false }
    func pointerMovedBy(dx: Double, dy: Double) {}  // never locked there
    func mouseButton(_ b: UInt8, down: Bool) { _ = button(b, down: down) }
    func scrolled(dx: Double, dy: Double, precise: Bool) {
        if let n = scroll.add(dx: 0, dy: dy, precise: precise) { _ = wheel(Double(n.dy)) }
    }
    // A pen counts as a mouse there.
    func pen(_ p: PenState, onControls: Bool) -> Bool { false }
    func penLeft() {}
    func clickToCapture() -> Bool { owner?.secureClickToCapture() ?? false }
    func pointerSeen(at p: NSPoint?, dragging: Bool) -> Bool { owner?.securePointerSeen(at: p.map(inOrdinary), dragging: dragging) ?? false }
    func isOverControls(_ p: NSPoint) -> Bool { owner?.secureIsOverControls(inOrdinary(p)) ?? false }
    func filesDragged(count: Int) -> Bool { false }
    func filesDropped(_ urls: [URL]) {}
    func promisesDropped(_ from: [NSFilePromiseReceiver]) {}

    private func inOrdinary(_ p: NSPoint) -> NSPoint { ordinary.map { view.picture.convert(p, to: $0) } ?? p }
}

/// While a protected screen takes the keys, no other program on this Mac may read them: macOS' "secure input", as for its own
/// password fields. Glide's own event tap gets none then either, and `KeyCapture`'s monitor takes them.
private final class SecureKeyboard {
    private var on = false

    /// macOS counts the calls of a program, so each one is undone once.
    func set(_ new: Bool) {
        guard new != on, (new ? EnableSecureEventInput() : DisableSecureEventInput()) == noErr else { return }
        on = new
    }

    deinit { set(false) }
}

/// Lies over the ordinary picture while that isn't allowed: black, or a secure screen in the lock frame. The
/// frame is outside the picture, and only a picture from the inner connection gets it.
final class SecureView: NSView {
    let picture = VideoView(frame: .zero)
    private let rim = NSView()
    private let lock = NSImageView()
    /// What only this Mac knows (`SecureWords`): never cut off, so before everything else.
    private let words = NSTextField(labelWithString: "")
    private let title = NSTextField(labelWithString: "")
    /// Beside what Glide says, so that it can't push that out.
    private let name = NSTextField(labelWithString: "")
    private let notice = NSTextField(labelWithString: "")
    private let noticeBox = NSView()
    private(set) var showsPicture = false
    var onClick: (() -> Void)?

    private static let bar: CGFloat = 32, side: CGFloat = 10, line: CGFloat = 4
    private static let color = NSColor.systemGreen

    override var isFlipped: Bool { true }

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        isHidden = true
        rim.wantsLayer = true
        rim.layer?.backgroundColor = Self.color.cgColor
        rim.layer?.cornerRadius = 5
        lock.image = NSImage(systemSymbolName: "lock.fill", accessibilityDescription: "Protected")
        lock.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 13, weight: .semibold)
        lock.contentTintColor = Self.color
        words.font = NSFont.systemFont(ofSize: 13, weight: .bold)
        words.textColor = Self.color
        title.font = NSFont.systemFont(ofSize: 13, weight: .semibold)
        title.textColor = .white
        title.lineBreakMode = .byTruncatingTail
        name.font = NSFont.systemFont(ofSize: 13)
        name.textColor = NSColor.white.withAlphaComponent(0.7)
        name.lineBreakMode = .byTruncatingTail
        noticeBox.wantsLayer = true
        noticeBox.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.82).cgColor
        noticeBox.layer?.cornerRadius = 8
        noticeBox.isHidden = true
        notice.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        notice.textColor = .white
        notice.lineBreakMode = .byTruncatingTail
        noticeBox.addSubview(notice)
        for v in [rim, picture, lock, words, title, name, noticeBox] as [NSView] { addSubview(v) }
        setPicture(nil)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    /// nil: no picture, and no frame either.
    func setPicture(_ s: SecureScreen?, of pc: String = "", words own: String = "") {
        showsPicture = s != nil
        (words.stringValue, title.stringValue, name.stringValue) = s.map { (own, SecureScreensText.frame($0), pc) } ?? ("", "", "")
        for v in [rim, picture, lock, words, title, name] as [NSView] { v.isHidden = s == nil }
        if s == nil { setNotice(nil) }
        needsLayout = true
    }

    func setNotice(_ text: String?) {
        guard notice.stringValue != text ?? "" || noticeBox.isHidden != (text == nil) else { return }
        notice.stringValue = text ?? ""
        noticeBox.isHidden = text == nil
        needsLayout = true
        // It says why nothing happens when someone types: not only for the eyes.
        if let text { NSAccessibility.post(element: self, notification: .announcementRequested, userInfo: [.announcement: text, .priority: NSAccessibilityPriorityLevel.high.rawValue]) }
    }

    override func layout() {
        super.layout()
        let top = safeAreaInsets.top + Self.bar
        let room = NSRect(x: Self.side, y: top, width: max(bounds.width - 2 * Self.side, 1), height: max(bounds.height - top - Self.side, 1))
        let r = PointerMath.fitRect(content: picture.videoSize, in: room)
        picture.frame = r.isEmpty ? room : r
        rim.frame = picture.frame.insetBy(dx: -Self.line, dy: -Self.line)
        // From left to right. Each one gets what those before it leave, so nothing pushes the words out.
        let gap: CGFloat = 12
        var left = bounds.width - 60, width: CGFloat = 20
        let labels = [words, title, name].map { l -> (NSTextField, NSSize) in
            let f = l.fittingSize, w = l.stringValue.isEmpty || left < 20 ? 0 : min(f.width, left)
            if w > 0 { left -= w + gap; width += w + gap }
            return (l, NSSize(width: w, height: f.height))
        }
        var x = (bounds.width - width + gap) / 2
        let y = picture.frame.minY - Self.line - (Self.bar - Self.line) / 2
        lock.frame = NSRect(x: x, y: y - 9, width: 16, height: 18)
        x += 20
        for (l, s) in labels {
            l.frame = NSRect(x: x, y: y - s.height / 2, width: s.width, height: s.height)
            if s.width > 0 { x += s.width + gap }
        }
        let n = notice.fittingSize, nw = min(n.width, max(picture.frame.width - 44, 40))
        noticeBox.frame = NSRect(x: picture.frame.midX - nw / 2 - 12, y: picture.frame.minY + 10, width: nw + 24, height: n.height + 12)
        notice.frame = NSRect(x: 12, y: 6, width: nw, height: n.height)
    }

    override func mouseDown(with event: NSEvent) { onClick?() }
    override func resetCursorRects() { if !showsPicture { addCursorRect(bounds, cursor: .arrow) } }
}

/// The set-up on this Mac's side: one sheet for all its steps (§10.3).
final class SecureSetupSheet: NSObject {
    var onStart: (() -> Void)?
    /// The person compared the codes.
    var onAnswer: ((Bool) -> Void)?
    var onClose: (() -> Void)?

    private let pc: String
    private let again: Bool
    private let words: () -> String?
    private let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 460, height: 240), styleMask: [.titled], backing: .buffered, defer: false)
    private let title = NSTextField(wrappingLabelWithString: "")
    private let detail = NSTextField(wrappingLabelWithString: "")
    private let spinner = NSProgressIndicator()
    private let buttons = NSStackView()
    private var shown: SecureScreensText.SetupStep?
    private var started = false
    private var closed = false
    /// Counts the steps, so that a button of an earlier one isn't enabled late.
    private var step = 0

    init(pc: String, again: Bool, words: @escaping () -> String?) {
        self.pc = pc
        self.again = again
        self.words = words
        super.init()
        title.alignment = .center
        detail.alignment = .center
        detail.font = NSFont.systemFont(ofSize: 13)
        for l in [title, detail] { l.preferredMaxLayoutWidth = 412 }
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isDisplayedWhenStopped = false
        buttons.orientation = .horizontal
        buttons.spacing = 10
        let stack = NSStackView(views: [title, detail, spinner, buttons])
        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 14
        stack.edgeInsets = NSEdgeInsets(top: 24, left: 24, bottom: 20, right: 24)
        stack.translatesAutoresizingMaskIntoConstraints = false
        let content = NSView()
        content.addSubview(stack)
        panel.contentView = content
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            stack.topAnchor.constraint(equalTo: content.topAnchor),
            stack.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            stack.widthAnchor.constraint(equalToConstant: 460),
        ])
    }

    func begin(in window: NSWindow, status: SecureScreens.SetupStatus) {
        update(nil, status: status)
        window.beginSheet(panel)
    }

    /// Without telling anyone: the session is over.
    func close() {
        guard !closed else { return }
        closed = true
        panel.sheetParent?.endSheet(panel)
        panel.orderOut(nil)
    }

    func update(_ pairing: SecureScreens.Pairing?, status: SecureScreens.SetupStatus) {
        let next = SecureScreensText.SetupStep(started: started, pairing: pairing, status: status)
        guard !closed, next != shown else { return }
        shown = next
        step += 1
        let p = next.pairing
        let t = next.text(pc: pc, again: again, words: words())
        title.stringValue = t.title
        detail.stringValue = t.detail
        detail.isHidden = t.detail.isEmpty
        var code = false, busy = false
        for b in buttons.arrangedSubviews { b.removeFromSuperview() }
        switch p {
        case .none:
            add("Cancel", #selector(cancel), key: "\u{1b}")
            add("Start", #selector(start), key: "").isEnabled = next.canStart
        case .connecting, .saving:
            busy = true
            add("Cancel", #selector(cancel), key: "\u{1b}")
        case .typing:
            code = true
            add("Cancel", #selector(cancel), key: "\u{1b}")
        case .comparing:
            code = true
            add("It's the Same Code", #selector(same), key: "").isEnabled = false
            add("Doesn't Match", #selector(different), key: "\u{1b}")
            // Not by a click or key that was meant for the step before.
            let now = step
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
                guard let self, self.step == now else { return }
                for case let b as NSButton in self.buttons.arrangedSubviews { b.isEnabled = true }
            }
        case .done: add("Done", #selector(cancel), key: "\r")
        case .failed:
            add("Close", #selector(cancel), key: "\u{1b}")
            add("Try Again", #selector(start), key: "").isEnabled = next.canStart
        case .refused: add("Close", #selector(cancel), key: "\r")
        }
        title.font = code ? NSFont.monospacedDigitSystemFont(ofSize: 34, weight: .semibold) : NSFont.systemFont(ofSize: 15, weight: .semibold)
        if busy { spinner.startAnimation(nil) } else { spinner.stopAnimation(nil) }
        spinner.isHidden = !busy
        panel.layoutIfNeeded()
        if let c = panel.contentView { panel.setContentSize(c.fittingSize) }
        NSAccessibility.post(element: panel, notification: .layoutChanged)
    }

    @discardableResult private func add(_ name: String, _ action: Selector, key: String) -> NSButton {
        let b = NSButton(title: name, target: self, action: action)
        b.controlSize = .large
        b.keyEquivalent = key
        buttons.addArrangedSubview(b)
        return b
    }

    @objc private func start() {
        guard !closed, shown?.canStart == true else { return }
        started = true
        onStart?()
    }

    @objc private func same() { onAnswer?(true) }
    @objc private func different() { onAnswer?(false) }

    @objc private func cancel() {
        close()
        onClose?()
    }
}
