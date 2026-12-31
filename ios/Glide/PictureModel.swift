import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// The picture of one display and the input for it, as a window has it: the session's own (`SessionModel`), or one with
/// another display of the same computer (`ExtraDisplayModel`).
@MainActor
class PictureModel: ObservableObject {
    let link: SessionLink
    let controls: SessionControls
    let picture = PictureView()

    @Published private(set) var state = LinkState()
    @Published private(set) var notice: String?
    @Published private(set) var latch: ModifierLatch
    @Published private(set) var mode: TouchMode
    @Published private(set) var isZoomed = false
    /// The picture is pinched so small that letting go leaves.
    @Published private(set) var isLeaving = false
    /// The bar is out of its handle.
    @Published var showsBar = false { didSet { barEnds?.cancel() } }
    @Published var showsKeyboard = false {
        didSet {
            if showsKeyboard { showsBar = false }
            else if oldValue { controls.releaseModifiers() }
        }
    }
    /// The mouse belongs to the other computer (iPad).
    @Published var isCaptured = false
    @Published var isOnMonitor = false

    /// Where the handle or the bar is, in the window. The same for the shortcuts above the keyboard.
    var controlFrame = CGRect.zero
    var hintFrame = CGRect.zero
    var barEnds: DispatchWorkItem?
    /// The screen lays out again.
    var onLayout: () -> Void = {}
    var onClose: () -> Void = {}
    private var noticeEnds: DispatchWorkItem?
    private var sentZoom: CGFloat = 1
    private var pendingZoom: CGFloat?
    private var zoomLater: DispatchWorkItem?

    init(_ link: SessionLink, _ controls: SessionControls) {
        (self.link, self.controls) = (link, controls)
        (mode, latch) = (controls.mode, controls.latch)
        controls.remap = Preferences.swap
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

    /// A picture is there, and input reaches it.
    var isLive: Bool { state.phase == .streaming }
    /// One of Glide's own pages is over it.
    var isCovered: Bool { false }
    var acceptsKeys: Bool { isLive && !isCovered && state.asks == nil && state.inputReaches }
    /// For VoiceOver.
    var screenName: String { "Screen of \(state.name)" }
    /// Shortcuts for the modifiers that are held in the key row.
    var hints: [NamedKeys] { showsKeyboard && acceptsKeys ? KeyNames.hints(state.host, latch) : [] }

    func close() {}
    func sendZoom(_ z: CGFloat) {}
    /// The window has so many pixels.
    func sized(_ pixels: CGSize) {}

    func follow(_ s: LinkState) {
        let couldType = state.inputReaches
        state = s
        if showsKeyboard, !acceptsKeys { showsKeyboard = false }
        if couldType, !s.inputReaches { controls.releaseHardwareKeys() }
        controls.host = s.host
        controls.takesText = s.caps.contains(.text)
        controls.hostTakesPen = s.takesPen
        controls.crosses = !s.extras.isEmpty
    }

    func setMode(_ m: TouchMode) {
        controls.setMode(m)
        mode = m
    }

    func laidOut() {
        // Also called while the screen lays out: only what changed.
        if isZoomed != controls.viewport.isZoomed { isZoomed.toggle() }
        onLayout()
        // A monitor shows the whole picture.
        let z = isOnMonitor ? 1 : controls.viewport.zoom
        // Panning mustn't postpone the sharper stream. Cancel a pending resize on a quick return to fit.
        if let pendingZoom, abs(z - pendingZoom) <= 0.01 { return }
        zoomLater?.cancel()
        pendingZoom = nil
        guard abs(z - sentZoom) > 0.01 else { return }
        pendingZoom = z
        let w = DispatchWorkItem { [weak self] in
            self?.pendingZoom = nil
            self?.sentZoom = z
            self?.sendZoom(z)
        }
        zoomLater = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: w)
    }

    func say(_ text: String, seconds: Double = 4) {
        notice = text
        UIAccessibility.post(notification: .announcement, argument: text)
        noticeEnds?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.notice = nil }
        noticeEnds = w
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: w)
    }

    func type(_ text: String) {
        guard acceptsKeys else { return }
        let missing = controls.type(text)
        if missing.isEmpty {
            // Another keyboard layout there makes other letters of them.
            if !controls.takesText, state.clipboard, !state.asksForPassword, !Preferences.usLettersSaid, text.contains(where: \.isLetter) {
                Preferences.usLettersSaid = true
                var duration = 6.0
                #if targetEnvironment(simulator)
                // A single XCTest keyboard snapshot can take longer than the notice.
                if ProcessInfo.processInfo.arguments.contains("-holdKeyboardNotice") { duration = 30 }
                #endif
                say("Letters go to \(state.host.theOther) as on a US keyboard. If one comes out wrong, use Paste.", seconds: duration)
            }
            return
        }
        // A password field on the remote desktop can look like any other field to Glide.
        if controls.takesText, missing.allSatisfy({ $0.unicodeScalars.allSatisfy(InputText.allows) }) {
            say("Some characters can't be used in a shortcut. Release the modifiers and try again.")
        } else if state.clipboard, !state.asksForPassword, !controls.takesText {
            say("Some characters aren't on a US keyboard. Use Paste for those characters.")
        } else { say("Some characters can't be typed on \(state.host.theOther).") }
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
}
