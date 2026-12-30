import Combine
import GameController
import GlideKit
import SwiftUI
import UIKit

/// A window with a picture of another computer: what the session's own (`SessionController`) and those with its other
/// displays (`ExtraDisplayController`) have in common.
@MainActor
class PictureController: UIViewController {
    private let shown: PictureModel
    private let overlay: UIViewController
    private(set) lazy var surface = SurfaceView(shown)
    private lazy var holder = OverlayHolder(overlay.view) { [weak self] in self?.touchable ?? [] }
    var changes: Set<AnyCancellable> = []
    private var background = UIBackgroundTaskIdentifier.invalid
    private var padTimer: Timer?
    /// The window that was used last: with several the game controllers play only there.
    private static weak var front: PictureController?

    init(_ model: PictureModel, overlay: UIViewController) {
        (shown, self.overlay) = (model, overlay)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    /// Where the overlay takes touches; everything else is the picture's.
    var touchable: [CGRect] { [] }
    /// Tells the other computer which display is used now.
    func focus() {}
    func showWindow(_ on: Bool) {}

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        for v in [surface, holder] as [UIView] {
            v.frame = view.bounds
            v.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            view.addSubview(v)
        }
        surface.onTouch = { [weak self] in self?.comesToFront() }
        // A controller's buttons are for the other computer, not for this screen.
        if #available(iOS 18.0, *) {
            let pads = GCEventInteraction()
            pads.handledEventTypes = .gamepad
            view.addInteraction(pads)
        }
        addChild(overlay)
        overlay.view.backgroundColor = .clear
        overlay.didMove(toParent: self)

        // A full-page prompt covers both the main picture and any second display behind it.
        if shown is SessionModel {
            shown.$state.map(\.showsSessionPage).removeDuplicates().sink { [weak self] covered in
                self?.holder.accessibilityViewIsModal = covered
            }.store(in: &changes)
        }
        shown.$showsKeyboard.removeDuplicates().sink { [weak self] on in self?.surface.showKeyboard(on) }.store(in: &changes)
        shown.$state.map(\.asksForPassword).removeDuplicates().sink { [weak self] on in self?.surface.typesSecret = on }.store(in: &changes)
        shown.$showsBar.removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.barChanged() } }.store(in: &changes)
        shown.$state.map(\.phase).removeDuplicates().sink { [weak self] p in if p == .paused || p == .stopped { self?.endBackground() } }.store(in: &changes)

        let n = NotificationCenter.default
        n.publisher(for: .GCKeyboardDidConnect).receive(on: DispatchQueue.main).sink { [weak self] _ in
            guard let self, self.viewIfLoaded?.window?.isKeyWindow == true, self.shown.acceptsKeys else { return }
            self.surface.takeKeys()
        }.store(in: &changes)
        n.publisher(for: .GCKeyboardDidDisconnect).receive(on: DispatchQueue.main).sink { [weak self] _ in
            self?.shown.controls.releaseHardwareKeys()
        }.store(in: &changes)
        n.addObserver(self, selector: #selector(lostKeys), name: UIWindow.didResignKeyNotification, object: nil)
        n.addObserver(self, selector: #selector(keyboardMoves), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        n.addObserver(self, selector: #selector(resigns), name: UIScene.willDeactivateNotification, object: nil)
        n.addObserver(self, selector: #selector(leaves), name: UIScene.didEnterBackgroundNotification, object: nil)
        n.addObserver(self, selector: #selector(returns), name: UIScene.willEnterForegroundNotification, object: nil)
        n.addObserver(self, selector: #selector(activated), name: UIScene.didActivateNotification, object: nil)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        surface.takeKeys()
        comesToFront()
        // Said again: a screen that hangs doesn't keep a car driving.
        padTimer?.invalidate()
        let t = Timer(timeInterval: 0.4, repeats: true) { [weak self] _ in MainActor.assumeIsolated { self?.lookAtPads() } }
        RunLoop.main.add(t, forMode: .common)
        padTimer = t
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        surface.stopFrames()
        stopPads()
    }

    /// Its window is over, or its picture is.
    func stopPads() {
        padTimer?.invalidate()
        padTimer = nil
        if speaksForPads { Controllers.shared.play(false, in: shown.link) }
        if Self.front === self { Self.front = nil }
    }

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    /// A swipe from the edge first belongs to the other computer.
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }
    override var supportedInterfaceOrientations: UIInterfaceOrientationMask { .all }

    /// The list behind the session doesn't get its shortcuts: ⌘N belongs to the other computer.
    override var next: UIResponder? { viewIfLoaded?.window ?? super.next }

    // MARK: The keyboard on the screen

    /// A menu of the bar brought up iOS's keyboard when the picture had the keys (seen on iOS 27.2). With a real
    /// keyboard none comes up, and its keys go on reaching the other computer.
    private func barChanged() {
        if !shown.showsBar { if !shown.isCovered { surface.takeKeys() } } else if !hasRealKeyboard, surface.isFirstResponder { surface.resignFirstResponder() }
    }

    private var hasRealKeyboard: Bool {
        #if targetEnvironment(simulator)
        false  // it reports the Mac's
        #else
        GCKeyboard.coalesced != nil
        #endif
    }

    /// The keyboard takes so much from below.
    func keyboardCovers(_ height: CGFloat) { surface.covered = height }

    @objc private func keyboardMoves(_ n: Notification) {
        guard let end = n.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect, let w = view.window else { return }
        if let screen = n.object as? UIScreen, screen !== w.screen { return }
        let f = view.bounds.intersection(view.convert(w.convert(end, from: w.screen.coordinateSpace), from: w))
        // A floating keyboard covers what it covers; one at the bottom takes the space.
        let atBottom = !f.isEmpty && f.maxY >= view.bounds.maxY - 1 && f.width >= view.bounds.width - 1
        keyboardCovers(atBottom ? f.height : 0)
    }

    // MARK: Leaving and coming back

    private func isMine(_ n: Notification) -> Bool { (n.object as? UIScene) === viewIfLoaded?.window?.windowScene }

    @objc private func lostKeys(_ n: Notification) {
        guard let window = n.object as? UIWindow, window === viewIfLoaded?.window else { return }
        shown.controls.releaseHardwareKeys()
    }

    @objc private func resigns(_ n: Notification) {
        guard isMine(n) else { return }
        if speaksForPads { Controllers.shared.play(false, in: shown.link) }
        shown.controls.releaseAll()
    }

    @objc private func leaves(_ n: Notification) {
        guard isMine(n) else { return }
        // Until the session has said goodbye, or this window is back. While another one is still looked at, it stays.
        if background == .invalid {
            background = UIApplication.shared.beginBackgroundTask(withName: "session") { [weak self] in
                self?.shown.link.leaveNow { DispatchQueue.main.async { self?.endBackground() } }
            }
        }
        showWindow(false)
    }

    @objc private func returns(_ n: Notification) {
        guard isMine(n) else { return }
        showWindow(true)
        endBackground()
    }

    @objc private func activated(_ n: Notification) {
        guard isMine(n) else { return }
        surface.takeKeys()
        comesToFront()
    }

    func endBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    // MARK: Used last

    private var isInFront: Bool { viewIfLoaded?.window?.windowScene?.activationState == .foregroundActive }

    func comesToFront() {
        Self.front = self
        focus()
        lookAtPads()
    }

    /// Of several windows with the same session, only the one in front says whether controllers play in it.
    private var speaksForPads: Bool { Self.front === self || Self.front?.shown.link !== shown.link }

    /// They play there while this window is in front and nothing of Glide's own is over it: a sheet or a question.
    private func lookAtPads() {
        if isInFront, Self.front?.isInFront != true {
            Self.front = self
            focus()
        }
        guard speaksForPads else { return }
        let on = isInFront && Self.front === self && presentedViewController == nil && overlay.presentedViewController == nil
        Controllers.shared.play(on, in: shown.link)
    }
}

/// Lets touches through to the picture wherever SwiftUI shows nothing to touch.
@MainActor
private final class OverlayHolder: UIView {
    private let areas: () -> [CGRect]

    init(_ content: UIView, areas: @escaping () -> [CGRect]) {
        self.areas = areas
        super.init(frame: .zero)
        content.frame = bounds
        content.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(content)
    }

    required init?(coder: NSCoder) { nil }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool { areas().contains { $0.contains(point) } }
}
