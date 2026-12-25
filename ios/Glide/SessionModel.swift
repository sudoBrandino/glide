import AVFoundation
import Combine
import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// One session as the screen sees it.
@MainActor
final class SessionModel: ObservableObject {
    let link: SessionLink
    let controls: SessionControls
    let picture = PictureView()

    @Published private(set) var state = LinkState()
    @Published private(set) var stats: SessionStats?
    @Published private(set) var notice: String?
    @Published private(set) var latch = ModifierLatch()
    @Published private(set) var mode: TouchMode
    @Published private(set) var isZoomed = false
    /// There is something to gain by zooming with one tap: an upright iPhone, or a zoomed picture.
    @Published private(set) var offersZoom = false
    @Published private(set) var isBusyCopying = false
    /// The clipboard, to be typed there after a yes.
    @Published var toType: (text: ClipboardTyping.Text, question: ClipboardTyping.Question)?
    @Published var showsStats = false
    @Published var showsPanel = false { didSet { if showsPanel, !oldValue { controls.releaseAll() } } }
    @Published var showsKeyboard = false
    /// What the fingers do. Comes by itself the first time.
    @Published var showsHelp = false { didSet { if showsHelp, !oldValue { controls.releaseAll() } } }
    /// The mouse belongs to the other computer (iPad).
    @Published var isCaptured = false
    @Published private(set) var isOnMonitor = false

    /// Where the button for the panel is, in the window.
    var buttonFrame = CGRect.zero
    /// The same for the zoom button and for the line with a button at the top; empty without them.
    var zoomFrame = CGRect.zero
    var barFrame = CGRect.zero
    /// The screen lays out again.
    var onLayout: () -> Void = {}
    var onClose: () -> Void = {}
    private var noticeEnds: DispatchWorkItem?
    private var sentZoom: CGFloat = 1
    private var zoomLater: DispatchWorkItem?
    private var playing = false
    private let network: NetworkMonitor

    init(_ setup: SessionLink.Setup, store: ComputerStore) {
        mode = Preferences.touchMode
        controls = SessionControls(mode: Preferences.touchMode)
        controls.host = setup.host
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
        link.onNotice = { [weak self] t in DispatchQueue.main.async { self?.say(t) } }
        link.onStats = { [weak self] s in DispatchQueue.main.async { if self?.showsStats == true { self?.stats = s } } }
        link.onCursor = { [weak self] c in
            DispatchQueue.main.async {
                self?.picture.setPointer(c)
                self?.onLayout()
            }
        }
        link.onHostPointer = { [weak self] p in DispatchQueue.main.async { self?.controls.hostPointer(p) } }
        controls.send = { [weak link] in link?.send($0) }
        controls.onLayout = { [weak self] in self?.laidOut() }
        controls.onLatch = { [weak self] in if let self { self.latch = self.controls.latch } }
        controls.onKeyboard = { [weak self] in self?.showsKeyboard.toggle() }
        controls.onHold = { UIImpactFeedbackGenerator(style: .medium).impactOccurred() }
    }

    func start() {
        link.start()
        network.start()
    }

    private func apply(_ s: LinkState) {
        let was = state
        state = s
        controls.host = s.host
        controls.takesText = s.caps.contains(.text)
        if let v = s.video, v != was.video { controls.setContent(CGSize(width: Int(v.width), height: Int(v.height))) }
        picture.isDimmed = s.overlay.dimsLastFrame || s.overlay.dimsStoppedPicture
        UIApplication.shared.isIdleTimerDisabled = s.phase == .streaming
        if s.phase != .streaming {
            stats = nil
            isCaptured = false
            showsHelp = false
            if was.phase == .streaming { controls.releaseAll() }
        } else if was.phase != .streaming {
            AppModel.shared.reload()
            UIAccessibility.post(notification: .announcement, argument: "Connected to \(s.name)")
            if !Preferences.hintShown {
                // Until it was read: a connection that breaks in the first seconds takes it away.
                showsHelp = true
            }
        }
        if s.pairing != nil, was.pairing == nil { UIAccessibility.post(notification: .screenChanged, argument: nil) }
        setPlaying(s.phase == .streaming && s.soundOffered && !s.muted)
        onLayout()
    }

    /// Sound plays next to other apps' sound, also with the ringer off: it was asked for by connecting.
    private func setPlaying(_ on: Bool) {
        guard on != playing else { return }
        playing = on
        let a = AVAudioSession.sharedInstance()
        do {
            if on { try a.setCategory(.playback, mode: .default, options: [.mixWithOthers]) }
            try a.setActive(on, options: on ? [] : [.notifyOthersOnDeactivation])
        } catch { viewerLog("audio session: \(error)") }
    }

    private func laidOut() {
        // Also called while the screen lays out: only what changed.
        if isZoomed != controls.viewport.isZoomed { isZoomed.toggle() }
        if offersZoom != controls.offersZoom { offersZoom.toggle() }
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

    func closeHelp() {
        Preferences.hintShown = true
        showsHelp = false
    }

    func setMode(_ m: TouchMode) {
        controls.setMode(m)
        mode = m
        Preferences.touchMode = m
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
        showsPanel = false
        link.paste(text)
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
        showsPanel = false
        link.type(text)
    }

    func copy() {
        guard !isBusyCopying else { return }
        showsPanel = false
        isBusyCopying = true
        link.copy { [weak self] text, isPrivate in
            DispatchQueue.main.async {
                guard let self else { return }
                self.isBusyCopying = false
                guard let text, !text.isEmpty else { self.say("Nothing was copied. Select some text there first."); return }
                if isPrivate {
                    // A secret: not to other devices, and not for long.
                    UIPasteboard.general.setItems([["public.utf8-plain-text": text]], options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(120)])
                } else { UIPasteboard.general.string = text }
                self.say("Copied to this \(AppModel.shared.words.device).", seconds: 2)
            }
        }
    }

    func setMonitor(_ pixels: CGSize?) {
        isOnMonitor = pixels != nil
        controls.isRemote = isOnMonitor
        link.setScreen(pixels ?? UIScreen.main.nativeBounds.size)
        laidOut()
    }

    func close() {
        controls.releaseAll()
        setPlaying(false)
        UIApplication.shared.isIdleTimerDisabled = false
        network.stop()
        link.close()
        onClose()
    }
}
