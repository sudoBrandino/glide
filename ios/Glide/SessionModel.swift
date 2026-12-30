import Combine
import GlideCore
import GlideKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// One session as the screen sees it, and the picture in its own window.
@MainActor
final class SessionModel: PictureModel {
    let target: ViewerTarget
    /// The picture that the list shows of this computer.
    let kept: UIImage?
    private let entry: String?

    @Published private(set) var stats: SessionStats?
    /// The paste button, photo conversion and network can all finish after a new action or session.
    struct ClipboardActivity: Sendable {
        let id = UUID()
        var words: String?
        var busy: Bool { words != nil }
    }
    @Published private(set) var clipboardActivity = ClipboardActivity()
    /// The clipboard, to be typed there after a yes.
    @Published var toType: (text: ClipboardTyping.Text, question: ClipboardTyping.Question)?
    @Published var showsStats = false
    /// The last picture of a session that is interrupted.
    @Published private(set) var still: UIImage?
    /// What the fingers do.
    @Published var showsHelp = false { didSet { if showsHelp, !oldValue { controls.releaseAll() } } }
    @Published var filesPage: FilesPage? { didSet { if filesPage != nil, oldValue == nil { covered() } } }
    @Published var filesPick: FilesPick? { didSet { if filesPick != nil, oldValue == nil { covered() } } }
    /// Files that are copied before they go (`OutgoingFiles`).
    @Published var preparing: (words: String, work: Preparation)?
    /// What arrived last, until it was looked at or closed.
    @Published var received: [URL] = []
    /// Where the person looked through the other computer's folders last.
    private(set) lazy var folders = FolderModel(peer: state.name)
    /// How many times the session was connected.
    private(set) var connections = 0
    /// While a monitor shows this one: another display on this screen.
    @Published private(set) var second: ExtraDisplayModel?

    // Where these are in the window, like `controlFrame`.
    var unlockFrame = CGRect.zero
    var transferFrame = CGRect.zero
    var receivedFrame = CGRect.zero
    private var receivedEnds: DispatchWorkItem?
    /// The windows of other displays find their session by it.
    let id = UUID()
    /// Held on the other computer, so the same in all windows.
    let modifiers = HeldModifiers()
    private static let running = NSMapTable<NSUUID, SessionModel>.strongToWeakObjects()
    private var isOver = false
    private let network: NetworkMonitor
    private var powerChanges: AnyCancellable?

    init(_ setup: SessionLink.Setup, store: ComputerStore, kept: UIImage?) {
        self.kept = kept
        entry = setup.connectionID
        target = setup.target
        var setup = setup
        setup.isPad = UIDevice.current.userInterfaceIdiom == .pad
        let link = SessionLink(setup, store: store, screen: UIScreen.main.nativeBounds.size)
        network = NetworkMonitor(link)
        super.init(link, SessionControls(mode: Preferences.session.touchMode, modifiers: modifiers, fillHeight: Preferences.session.fillHeight))
        controls.host = setup.host
        Self.running.setObject(self, forKey: id as NSUUID)
        let layer = picture.picture
        link.log = { viewerLog($0) }
        layer.onShown = { [weak link] took, arrival in link?.shown(decodeUs: took, arrival) }
        link.makeVideo = { layer.decoder($0) }
        link.makeSound = { SoundPlayer(muted: $0, outputEnabled: false) }
        link.onState = { [weak self] s in DispatchQueue.main.async { self?.apply(s) } }
        link.onNotice = { [weak self] t, s in DispatchQueue.main.async { self?.say(t, seconds: s) } }
        link.onReceived = { [weak self] u in DispatchQueue.main.async { self?.arrived(u) } }
        link.onPicture = { layer.keep($0, of: $1) }
        link.onStats = { [weak self] s in DispatchQueue.main.async { if self?.showsStats == true { self?.stats = s } } }
        link.onCursor = { [weak self] c in
            DispatchQueue.main.async {
                self?.picture.setPointer(c)
                self?.onLayout()
            }
        }
        link.onHostPointer = { [weak self] p in DispatchQueue.main.async { self?.controls.hostPointer(p) } }
        link.onDragged = { [weak self] p in DispatchQueue.main.async { self?.controls.dragged(to: p) } }
        Controllers.shared.join(link)
        controls.send = { [weak link] in link?.send($0) }
    }

    /// The session that a window with another of its displays belongs to; nil = it has ended.
    static func running(_ id: UUID) -> SessionModel? { running.object(forKey: id as NSUUID).flatMap { $0.isOver ? nil : $0 } }

    /// A window that iOS closes takes its session with it.
    deinit {
        let id = id
        Controllers.shared.leave(link)
        // With the windows of its other displays.
        link.close()
        DispatchQueue.main.async { Self.release(id) }
    }

    private func release() {
        isOver = true
        resetClipboardActivity()
        Controllers.shared.leave(link)
        Self.release(id)
    }
    private static func release(_ id: UUID) {
        AppSound.shared.plays(id, nil)
        AppModel.shared.streams(id, false)
    }

    func start() {
        let center = NotificationCenter.default
        powerChanges = center.publisher(for: .NSProcessInfoPowerStateDidChange)
            .merge(with: center.publisher(for: ProcessInfo.thermalStateDidChangeNotification),
                   center.publisher(for: UIApplication.willEnterForegroundNotification))
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updatePower() }
        updatePower()
        link.start()
        network.start()
    }

    private func updatePower() {
        let process = ProcessInfo.processInfo, heat = process.thermalState
        link.setSavingPower(process.isLowPowerModeEnabled || heat == .serious || heat == .critical)
    }

    private func apply(_ s: LinkState) {
        guard !isOver else { return }
        let was = state
        follow(s)
        if s.ipadDisplay != was.ipadDisplay || (s.matchResult == .matched && was.matchResult != .matched) {
            controls.fitDesktop(s.ipadDisplay != nil)
        }
        if (was.canShareClipboard && !s.canShareClipboard) || (was.typesClipboard && !s.typesClipboard) { resetClipboardActivity() }
        if let v = s.video, v != was.video { controls.setContent(CGSize(width: Int(v.width), height: Int(v.height))) }
        if s.overlay.card.isVisible, still == nil, s.hasStreamed { takeStill() } else if !s.overlay.card.isVisible, still != nil { still = nil }
        let watching = s.phase == .streaming && s.hasVisibleWindow
        AppModel.shared.streams(id, watching)
        if let entry { AppModel.shared.tried(entry, s) }
        if s.phase != .streaming {
            stats = nil
            isCaptured = false
            showsHelp = false
            showsBar = false
            // While it connects again, the folders stay and say so.
            if s.phase == .stopped, filesPage == .folders { filesPage = nil }
            if was.phase == .streaming { controls.releaseAll() }
        } else if was.phase != .streaming {
            connections += 1
            folders.browser.peer = s.name
            AppModel.shared.reload()
            UIAccessibility.post(notification: .announcement, argument: "Connected to \(s.name)")
            if !Preferences.barShown { showBarOnce() }
        }
        if s.files?.busy == true, was.files?.busy != true, let p = s.files?.progress { UIAccessibility.post(notification: .announcement, argument: p) }
        if s.pairing != nil, was.pairing == nil { UIAccessibility.post(notification: .screenChanged, argument: nil) }
        if s.muted || s.phase == .stopped {
            AppSound.shared.plays(id, nil)
        } else if watching && s.soundOffered {
            AppSound.shared.plays(id, link)
        } else {
            AppSound.shared.suspend(id)
        }
        onLayout()
    }

    override func sized(_ pixels: CGSize) {
        guard UIDevice.current.userInterfaceIdiom == .pad, !isOnMonitor else { return }
        // SurfaceView has already excluded the safe insets. "whole" never loses
        // the space covered by the software keyboard.
        link.setIPadWindow(controls.viewport.whole.size)
    }

    func chooseDisplayFit(_ choice: IPadDisplayChoice?, on display: DisplayDescriptor? = nil) {
        showsBar = false
        // A new choice takes effect in follow once the link validates the display.
        if state.ipadDisplay == choice { controls.fitDesktop(choice != nil) }
        link.chooseIPadDisplay(choice, on: display)
    }

    override func sendZoom(_ z: CGFloat) { link.setZoom(z) }

    // MARK: What the buttons do

    /// The first time the bar is there, and then slides into its handle: so one has seen where it went.
    private func showBarOnce() {
        showsBar = true
        let w = DispatchWorkItem { [weak self] in
            Preferences.barShown = true
            // With VoiceOver nobody sees it slide away.
            if !UIAccessibility.isVoiceOverRunning { self?.showsBar = false }
        }
        barEnds = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 4, execute: w)
    }

    private func takeStill() {
        let layer = picture.picture
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let image = layer.still() else { return }
            DispatchQueue.main.async { if let self, self.state.overlay.card.isVisible { self.still = UIImage(cgImage: image) } }
        }
    }

    func chooseMode(_ m: TouchMode) {
        setMode(m)
        Preferences.session.touchMode = m
    }

    /// A sheet or a picker is over the picture: the keys belong to it.
    override var isCovered: Bool { showsHelp || filesPage != nil || filesPick != nil }

    /// One of Glide's own pages opens over the picture.
    private func covered() {
        controls.releaseAll()
        isCaptured = false
    }

    /// Files are here. The line about it goes away by itself; they stay in the list of received files.
    private func arrived(_ urls: [URL]) {
        guard !isOver, !urls.isEmpty else { return }
        received = urls
        UIAccessibility.post(notification: .announcement, argument: urls.count == 1 ? "Received \(urls[0].lastPathComponent)" : "Received \(urls.count) items")
        receivedEnds?.cancel()
        guard !UIAccessibility.isVoiceOverRunning else { return }
        let w = DispatchWorkItem { [weak self] in self?.received = [] }
        receivedEnds = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 15, execute: w)
    }

    /// A question opens: nothing stays held there, and the mouse answers it.
    func willAsk() {
        controls.releaseAll()
        isCaptured = false
        showsBar = false
    }

    func toggleMute() {
        link.setMuted(!state.muted)
        Preferences.session.muted = !state.muted
    }

    func resetClipboardActivity() {
        toType = nil
        clipboardActivity = ClipboardActivity()
    }

    func paste(_ p: Pasted, visit: UUID) {
        guard visit == clipboardActivity.id, !isOver, state.canShareClipboard, !clipboardActivity.busy else { return }
        let action = ClipboardActivity(words: "Pasting…")
        if let t = p.text, !t.isEmpty {
            clipboardActivity = action
            sendPaste(ClipboardPayload(text: t), action)
            return
        }
        guard state.clipboardImages, let image = p.image else { say("There is nothing to paste."); return }
        clipboardActivity = action
        let most = state.clipboardMaxBytes
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            // A photo becomes a PNG, and smaller if it has to.
            let png = ClipboardImage.png(from: image, maxBytes: most)
            DispatchQueue.main.async {
                guard let self, self.clipboardActivity.id == action.id else { return }
                guard let png else {
                    self.resetClipboardActivity()
                    self.say("That picture can't be pasted.")
                    return
                }
                self.sendPaste(ClipboardPayload(png: png), action)
            }
        }
    }

    private func sendPaste(_ payload: ClipboardPayload, _ action: ClipboardActivity) {
        link.paste(payload) { [weak self] _ in
            DispatchQueue.main.async {
                if self?.clipboardActivity.id == action.id { self?.resetClipboardActivity() }
            }
        }
    }

    /// iOS asks whether Glide may read the clipboard: a menu can't have the system's own paste button.
    func typeClipboard() {
        guard !isOver, state.typesClipboard, !clipboardActivity.busy else { return }
        guard let t = UIPasteboard.general.string, !t.isEmpty else { say("There is no text in the clipboard."); return }
        typeOut(t)
    }

    /// For a field that takes no paste. Asks first if keys are pressed for it.
    func typeOut(_ text: String) {
        do {
            let t = try ClipboardTyping.Text(text)
            if let q = t.question(on: state.name) { toType = (t, q) } else { typeOut(t) }
        } catch { say((error as? ClipboardTyping.Refused)?.why ?? "\(error)") }
    }

    func typeOut(_ text: ClipboardTyping.Text, visit: UUID? = nil) {
        guard !isOver, state.typesClipboard, !clipboardActivity.busy, visit == nil || visit == clipboardActivity.id else { return }
        toType = nil
        link.type(text)
    }

    func copy() {
        guard !isOver, state.canShareClipboard, !clipboardActivity.busy else { return }
        let action = ClipboardActivity(words: "Copying…")
        clipboardActivity = action
        let before = UIPasteboard.general.changeCount
        link.copy { [weak self] r in
            DispatchQueue.main.async {
                guard let self, self.clipboardActivity.id == action.id else { return }
                self.resetClipboardActivity()
                guard !r.isEmpty else {
                    self.say(r.problem ?? "Nothing was copied. Select \(self.state.clipboardImages ? "something" : "some text") there first.")
                    return
                }
                guard UIPasteboard.general.changeCount == before else {
                    self.say("The clipboard changed. Glide kept the newer item.")
                    return
                }
                // As it came: nothing here unpacks the picture.
                var item: [String: Any] = [:]
                if let t = r.text { item[UTType.utf8PlainText.identifier] = t }
                if let p = r.png { item[UTType.png.identifier] = p }
                // A secret: not to other devices, and not for long.
                UIPasteboard.general.setItems([item], options: r.isPrivate ? [.localOnly: true, .expirationDate: Date().addingTimeInterval(120)] : [:])
                self.say("Copied\(r.text == nil ? " the picture" : "") to this \(AppModel.shared.words.device).", seconds: 2)
            }
        }
    }

    func setMonitor(_ pixels: CGSize?) {
        isOnMonitor = pixels != nil
        if !isOnMonitor { second?.close() }
        controls.isRemote = isOnMonitor
        if UIDevice.current.userInterfaceIdiom == .pad {
            link.setIPadWindow(isOnMonitor ? nil : controls.viewport.whole.size)
        }
        link.setScreen(pixels ?? UIScreen.main.nativeBounds.size)
        laidOut()
    }

    /// The monitor keeps its display, and this screen shows another one instead of being a trackpad. nil: a trackpad again.
    func showHere(_ display: UInt32?) {
        second?.close()
        guard let display, isOnMonitor else { return }
        let m = ExtraDisplayModel(self, display: display)
        m.onClose = { [weak self, weak m] in if let self, self.second === m { self.second = nil } }
        m.controls.onKeyboard = { [weak self] in self?.showsKeyboard.toggle() }
        second = m
    }

    /// The list shows this computer as it was.
    func keepPicture() {
        guard Preferences.keepsPicture else { return }
        let layer = picture.picture
        DispatchQueue.global(qos: .userInitiated).async {
            guard let p = layer.kept() else { return }
            DispatchQueue.main.async { AppModel.shared.keep(p.jpeg, of: p.key) }
        }
    }

    override func close() {
        keepPicture()
        controls.releaseAll()
        release()
        network.stop()
        preparing?.work.isOver = true
        preparing = nil
        link.stopBrowsing()
        link.close()
        onClose()
    }
}
