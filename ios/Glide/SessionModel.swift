import Combine
import GlideCore
import GlideKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// One session as the screen sees it.
@MainActor
final class SessionModel: ObservableObject {
    let link: SessionLink
    let controls: SessionControls
    let picture = PictureView()
    let target: ViewerTarget
    /// The picture that the list shows of this computer.
    let kept: UIImage?
    private let entry: String?

    @Published private(set) var state = LinkState()
    @Published private(set) var stats: SessionStats?
    @Published private(set) var notice: String?
    @Published private(set) var latch = ModifierLatch()
    @Published private(set) var mode: TouchMode
    @Published private(set) var isZoomed = false
    @Published private(set) var isBusyCopying = false
    /// The clipboard, to be typed there after a yes.
    @Published var toType: (text: ClipboardTyping.Text, question: ClipboardTyping.Question)?
    @Published var showsStats = false
    /// The bar is out of its handle.
    @Published var showsBar = false { didSet { barEnds?.cancel() } }
    @Published var showsKeyboard = false { didSet { if showsKeyboard { showsBar = false } } }
    /// The last picture of a session that is interrupted.
    @Published private(set) var still: UIImage?
    /// The picture is pinched so small that letting go leaves.
    @Published private(set) var isLeaving = false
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
    /// The mouse belongs to the other computer (iPad).
    @Published var isCaptured = false
    @Published private(set) var isOnMonitor = false

    /// Where the handle or the bar is, in the window. The same for the line with a button at the top and the
    /// shortcuts above the keyboard.
    var controlFrame = CGRect.zero
    var unlockFrame = CGRect.zero
    var hintFrame = CGRect.zero
    var transferFrame = CGRect.zero
    var receivedFrame = CGRect.zero
    private var receivedEnds: DispatchWorkItem?
    private var barEnds: DispatchWorkItem?
    /// The screen lays out again.
    var onLayout: () -> Void = {}
    var onClose: () -> Void = {}
    private var noticeEnds: DispatchWorkItem?
    private var sentZoom: CGFloat = 1
    private var zoomLater: DispatchWorkItem?
    private let id = UUID()
    private var isOver = false
    private let network: NetworkMonitor

    init(_ setup: SessionLink.Setup, store: ComputerStore, kept: UIImage?) {
        self.kept = kept
        entry = setup.connectionID
        mode = Preferences.touchMode
        controls = SessionControls(mode: Preferences.touchMode)
        controls.host = setup.host
        target = setup.target
        controls.remap = Preferences.swap
        link = SessionLink(setup, store: store, screen: UIScreen.main.nativeBounds.size)
        network = NetworkMonitor(self.link)
        let link = self.link, layer = picture.picture
        link.log = { viewerLog($0) }
        link.makeVideo = { [weak link] failed in
            let d = VideoDecoder()
            d.onFrame = { pb, took, arrival in
                layer.show(pb)
                link?.shown(decodeUs: took, arrival)
            }
            d.onError = failed
            return d
        }
        link.makeSound = { SoundPlayer(muted: $0) }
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
        Controllers.shared.join(link)
        controls.send = { [weak link] in link?.send($0) }
        controls.onLayout = { [weak self] in self?.laidOut() }
        controls.onLatch = { [weak self] in if let self { self.latch = self.controls.latch } }
        controls.onKeyboard = { [weak self] in self?.showsKeyboard.toggle() }
        controls.onLeaveReady = { [weak self] on in
            self?.isLeaving = on
            // One can feel where letting go begins to leave, and a little less that it doesn't any more.
            UIImpactFeedbackGenerator(style: on ? .medium : .light).impactOccurred()
        }
        controls.onLeave = { [weak self] in self?.close() }
        controls.onHold = { UIImpactFeedbackGenerator(style: .medium).impactOccurred() }
    }

    /// A window that iOS closes takes its session with it.
    deinit {
        let id = id
        Controllers.shared.leave(link)
        DispatchQueue.main.async { Self.release(id) }
    }

    private func release() {
        isOver = true
        Controllers.shared.leave(link)
        Self.release(id)
    }
    private static func release(_ id: UUID) {
        AppSound.shared.plays(id, nil)
        AppModel.shared.streams(id, false)
    }

    func start() {
        link.start()
        network.start()
    }

    private func apply(_ s: LinkState) {
        guard !isOver else { return }
        let was = state
        state = s
        controls.host = s.host
        controls.takesText = s.caps.contains(.text)
        controls.hostTakesPen = s.takesPen
        if let v = s.video, v != was.video { controls.setContent(CGSize(width: Int(v.width), height: Int(v.height))) }
        if s.overlay.card.isVisible, still == nil, s.hasStreamed { takeStill() } else if !s.overlay.card.isVisible, still != nil { still = nil }
        AppModel.shared.streams(id, s.phase == .streaming)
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
        AppSound.shared.plays(id, s.phase == .streaming && s.soundOffered && !s.muted ? link : nil)
        onLayout()
    }

    private func laidOut() {
        // Also called while the screen lays out: only what changed.
        if isZoomed != controls.viewport.isZoomed { isZoomed.toggle() }
        onLayout()
        // A monitor shows the whole picture.
        let z = isOnMonitor ? 1 : controls.viewport.zoom
        guard abs(z - sentZoom) > 0.01 else { return }
        zoomLater?.cancel()
        let w = DispatchWorkItem { [weak self] in
            self?.sentZoom = z
            self?.link.setZoom(z)
        }
        zoomLater = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: w)
    }

    // MARK: What the buttons do

    func say(_ text: String, seconds: Double = 4) {
        notice = text
        UIAccessibility.post(notification: .announcement, argument: text)
        noticeEnds?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.notice = nil }
        noticeEnds = w
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: w)
    }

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

    /// A menu of the bar opens: the bar doesn't slide away under it.
    func keepBar() {
        guard let w = barEnds else { return }
        w.cancel()
        barEnds = nil
        Preferences.barShown = true
    }

    /// The picture is touched: the bar isn't needed any more.
    func pictureTouched() {
        guard showsBar else { return }
        Preferences.barShown = true
        showsBar = false
    }

    private func takeStill() {
        let layer = picture.picture
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let image = layer.still() else { return }
            DispatchQueue.main.async { if let self, self.state.overlay.card.isVisible { self.still = UIImage(cgImage: image) } }
        }
    }

    func setMode(_ m: TouchMode) {
        controls.setMode(m)
        mode = m
        Preferences.touchMode = m
    }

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
        Preferences.muted = !state.muted
    }

    func type(_ text: String) {
        let missing = controls.type(text)
        guard let c = missing.first else {
            // Another keyboard layout there makes other letters of them.
            if !controls.takesText, state.clipboard, !Preferences.usLettersSaid, text.contains(where: \.isLetter) {
                Preferences.usLettersSaid = true
                say("Letters go to \(state.host.theOther) as on a US keyboard. If one comes out wrong, use Paste.", seconds: 6)
            }
            return
        }
        say("“\(c)” can't be typed on \(state.host.theOther) yet. Copy it and use Paste.")
    }

    func paste(_ text: String) {
        guard state.clipboard else { return }
        link.paste(text)
    }

    func paste(_ p: Pasted) {
        if let t = p.text, !t.isEmpty { paste(t); return }
        guard state.clipboardImages, let image = p.image else { return }
        let most = state.clipboardMaxBytes, link = link
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            // A photo becomes a PNG, and smaller if it has to.
            if let png = ClipboardImage.png(from: image, maxBytes: most) { link.paste(ClipboardPayload(png: png)); return }
            DispatchQueue.main.async { self?.say("That picture can't be pasted.") }
        }
    }

    /// iOS asks whether Glide may read the clipboard: a menu can't have the system's own paste button.
    func typeClipboard() {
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

    func typeOut(_ text: ClipboardTyping.Text) {
        toType = nil
        link.type(text)
    }

    func copy() {
        guard !isBusyCopying else { return }
        isBusyCopying = true
        link.copy { [weak self] r in
            DispatchQueue.main.async {
                guard let self else { return }
                self.isBusyCopying = false
                guard !r.isEmpty else {
                    self.say(r.problem ?? "Nothing was copied. Select \(self.state.clipboardImages ? "something" : "some text") there first.")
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
        controls.isRemote = isOnMonitor
        link.setScreen(pixels ?? UIScreen.main.nativeBounds.size)
        laidOut()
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

    func close() {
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
