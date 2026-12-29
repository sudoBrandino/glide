import Combine
import GlideCore
import GlideKit
import UIKit

/// Another display of a session's computer, in a window of its own or beside a monitor. Its picture is asked for when it
/// has a place on the screen, and ends with it.
@MainActor
final class ExtraDisplayModel: PictureModel {
    /// Whose display it is. That window holds the session: without it this one closes.
    private(set) weak var session: SessionModel?
    /// Through a lost connection the other computer may give it another number.
    private(set) var display: UInt32
    /// As the other computer sends it; nil: not asked for yet.
    @Published private(set) var extra: ExtraDisplay?
    /// In the session's link. nil: not asked for yet, or over.
    private(set) var pane: Int?

    private var pixels = CGSize.zero
    private var resizeLater: DispatchWorkItem?
    private var isVisible = true
    /// Somebody used it since it is there.
    private var isUsed = false
    private var isOver = false
    private var changes: Set<AnyCancellable> = []

    init(_ session: SessionModel, display: UInt32) {
        (self.session, self.display) = (session, display)
        super.init(session.link, SessionControls(mode: session.mode, modifiers: session.modifiers, fillHeight: Preferences.fillHeight))
        controls.send = { [weak self] i in if let self, let p = self.pane { self.link.send(i, in: p) } }
        session.$state.sink { [weak self] s in self?.apply(s) }.store(in: &changes)
        session.$mode.dropFirst().removeDuplicates().sink { [weak self] m in self?.setMode(m) }.store(in: &changes)
    }

    deinit { if let pane { link.closeExtraDisplay(pane) } }

    var name: String { extra?.name ?? state.displays?.shortName(display) ?? "Display" }
    override var isLive: Bool { state.phase == .streaming && extra?.video != nil }
    override var screenName: String { "\(name) of \(state.name)" }

    /// Why there is no picture.
    var words: (title: String, detail: String?)? {
        guard state.phase == .streaming else { return ("Waiting for \(state.name)…", nil) }
        if let t = extra?.trouble { return (t.title, t.detail) }
        return extra?.video == nil ? ("Opening \(name)…", nil) : nil
    }

    // MARK: The other computer

    private func apply(_ s: LinkState) {
        guard !isOver else { return }
        let was = (live: isLive, video: extra?.video)
        extra = pane.flatMap { p in s.extras.first { $0.id == p } }
        follow(s)
        if let e = extra, e.display != 0 { display = e.display }
        if let v = extra?.video, v != was.video { controls.setContent(CGSize(width: Int(v.width), height: Int(v.height))) }
        if was.live, !isLive { controls.releaseAll() }
        // An old picture would look like one that is still true.
        if words?.detail != nil || s.phase != .streaming { picture.picture.clear() }
        open()
        onLayout()
    }

    private func open() {
        guard pane == nil, !isOver, isVisible, pixels.width > 0, state.phase == .streaming else { return }
        let layer = picture.picture
        var o = ExtraOutput()
        o.makeVideo = { failed in
            let d = VideoDecoder()
            d.onFrame = { pb, _, _ in layer.show(pb) }
            d.onError = failed
            return d
        }
        o.onCursor = { [weak self] c in
            DispatchQueue.main.async {
                self?.picture.setPointer(c)
                self?.onLayout()
            }
        }
        o.onHostPointer = { [weak self] p in DispatchQueue.main.async { self?.controls.hostPointer(p) } }
        o.onDragged = { [weak self] p in DispatchQueue.main.async { self?.controls.dragged(to: p) } }
        o.onEnd = { [weak self] e in DispatchQueue.main.async { self?.ended(e) } }
        pane = link.openExtraDisplay(display, pixels: pixels, o)
        if isUsed { focus() }
    }

    private func ended(_ e: ExtraOutput.End) {
        guard !isOver else { return }
        (isOver, pane) = (true, nil)
        if e == .refused { session?.say("\(name) can't be shown in another window now.") }
        onClose()
    }

    // MARK: The window

    override func sized(_ p: CGSize) {
        guard p.width >= 1, p.height >= 1, p != pixels else { return }
        pixels = p
        guard let pane else { return open() }
        resizeLater?.cancel()
        // Not for every step while somebody pulls at the window.
        let w = DispatchWorkItem { [link] in link.resizeExtraDisplay(pane, pixels: p) }
        resizeLater = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: w)
    }

    override func sendZoom(_ z: CGFloat) { if let pane { link.zoomExtraDisplay(pane, z) } }

    /// Its window is used now.
    func focus() {
        isUsed = true
        if let pane { link.focusStream(pane) }
    }

    /// Nothing is sent for a window that nobody sees.
    func setVisible(_ on: Bool) {
        guard isVisible != on else { return }
        isVisible = on
        guard let pane else { return open() }
        link.showExtraDisplay(pane, on)
        if on { picture.picture.showAgain() }
    }

    override func close() {
        guard !isOver else { return }
        controls.releaseAll()
        isOver = true
        if let pane { link.closeExtraDisplay(pane) }
        pane = nil
        onClose()
    }
}
