import Combine
import GameController
import GlideKit
import SwiftUI
import UIKit

/// The full-screen session: the picture, and SwiftUI on top for everything else.
@MainActor
final class SessionController: UIViewController {
    private let model: SessionModel
    private lazy var surface = SurfaceView(model)
    private lazy var top = UIHostingController(rootView: SessionOverlay(model: model))
    private lazy var holder = OverlayHolder(top.view) { [weak self] in self?.model.touchable ?? [] }
    private let cover = UIHostingController(rootView: Cover())
    private var changes: Set<AnyCancellable> = []
    private var background = UIBackgroundTaskIdentifier.invalid
    private var mouse: GCMouse?

    init(_ model: SessionModel) {
        self.model = model
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .fullScreen
        modalTransitionStyle = .crossDissolve
    }

    required init?(coder: NSCoder) { nil }

    /// Opens a session over what the window shows now. The form it was started from is still closing: only
    /// when that has gone can the window show something else.
    static func open(_ model: SessionModel, in window: UIWindow?, tries: Int = 30) {
        guard let root = window?.rootViewController else { return }
        if let shown = root.presentedViewController {
            if shown is SessionController { return }
            guard tries > 0 else { viewerLog("the session couldn't open: something else is on the screen"); return }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { open(model, in: window, tries: tries - 1) }
            return
        }
        let c = SessionController(model)
        model.onClose = { [weak c] in
            c?.view.endEditing(true)
            // Together with a sheet that may be open over it.
            c?.presentingViewController?.dismiss(animated: true)
            AppModel.shared.reload()
        }
        root.present(c, animated: !UIAccessibility.isReduceMotionEnabled)
        model.start()
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        for v in [surface, holder] as [UIView] {
            v.frame = view.bounds
            v.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            view.addSubview(v)
        }
        addChild(top)
        top.view.backgroundColor = .clear
        top.didMove(toParent: self)

        model.$showsKeyboard.removeDuplicates().sink { [weak self] on in self?.surface.showKeyboard(on) }.store(in: &changes)
        model.$state.map(\.asksForPassword).removeDuplicates().sink { [weak self] on in self?.surface.typesSecret = on }.store(in: &changes)
        model.$isCaptured.removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.setNeedsUpdateOfPrefersPointerLocked() } }.store(in: &changes)
        model.$showsBar.removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.barChanged() } }.store(in: &changes)
        model.$showsHelp.removeDuplicates().sink { [weak self] on in
            // The sheet gets the keys, then the picture again.
            DispatchQueue.main.async { if on { self?.view.endEditing(true) } else { self?.surface.takeKeys() } }
        }.store(in: &changes)
        model.$state.map(\.phase).removeDuplicates().sink { [weak self] p in if p == .paused { self?.endBackground() } }.store(in: &changes)

        let n = NotificationCenter.default
        n.addObserver(self, selector: #selector(keyboardMoves), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        n.addObserver(self, selector: #selector(resigns), name: UIScene.willDeactivateNotification, object: nil)
        n.addObserver(self, selector: #selector(leaves), name: UIScene.didEnterBackgroundNotification, object: nil)
        n.addObserver(self, selector: #selector(returns), name: UIScene.willEnterForegroundNotification, object: nil)
        n.addObserver(self, selector: #selector(activated), name: UIScene.didActivateNotification, object: nil)
        n.addObserver(self, selector: #selector(lockChanged), name: UIPointerLockState.didChangeNotification, object: nil)
        n.addObserver(self, selector: #selector(monitorChanged), name: Monitor.changed, object: nil)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        surface.takeKeys()
        monitorChanged()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        surface.stopFrames()
        Monitor.shared.release(model)
        releaseMouse()
    }

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    /// A swipe from the edge first belongs to the other computer.
    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge { .all }
    override var prefersPointerLocked: Bool { model.isCaptured }
    override var supportedInterfaceOrientations: UIInterfaceOrientationMask { .all }

    /// The list behind the session doesn't get its shortcuts: ⌘N belongs to the other computer.
    override var next: UIResponder? { viewIfLoaded?.window ?? super.next }

    // MARK: The keyboard on the screen

    /// A menu of the bar brought up iOS's keyboard when the picture had the keys (seen on iOS 27.2). With a real
    /// keyboard none comes up, and its keys go on reaching the other computer.
    private func barChanged() {
        if !model.showsBar { if !model.showsHelp { surface.takeKeys() } } else if !hasRealKeyboard, surface.isFirstResponder { surface.resignFirstResponder() }
    }

    private var hasRealKeyboard: Bool {
        #if targetEnvironment(simulator)
        false  // it reports the Mac's
        #else
        GCKeyboard.coalesced != nil
        #endif
    }

    @objc private func keyboardMoves(_ n: Notification) {
        guard let end = n.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect, let w = view.window else { return }
        let f = view.convert(w.convert(end, from: w.screen.coordinateSpace), from: w)
        // A floating keyboard covers what it covers; one at the bottom takes the space.
        let atBottom = f.maxY >= view.bounds.maxY - 1 && f.width >= view.bounds.width - 1
        surface.covered = atBottom ? max(view.bounds.maxY - f.minY, 0) : 0
        if !model.showsKeyboard, f.minY < view.bounds.maxY - 1 {
            FirstResponder.found = nil
            UIApplication.shared.sendAction(#selector(UIResponder.glideIsFirst), to: nil, from: nil, for: nil)
            viewerLog("TEST keyboard without being asked for: \(FirstResponder.found.map { String(describing: type(of: $0)) } ?? "nobody") bar=\(model.showsBar) picture=\(surface.isFirstResponder) typing=\(surface.keyboardIsShown)")
        }
        // Dismissed with the system's own key.
        DispatchQueue.main.async { if self.model.showsKeyboard, !self.surface.keyboardIsShown { self.model.showsKeyboard = false } }
    }

    // MARK: Leaving and coming back

    private func isMine(_ n: Notification) -> Bool { (n.object as? UIScene) === view.window?.windowScene }

    @objc private func resigns(_ n: Notification) { if isMine(n) { model.controls.releaseAll() } }

    @objc private func leaves(_ n: Notification) {
        guard isMine(n) else { return }
        // iOS photographs the app now, for the app switcher.
        cover.view.frame = view.bounds
        view.addSubview(cover.view)
        model.isCaptured = false
        if background == .invalid {
            background = UIApplication.shared.beginBackgroundTask(withName: "session") { [weak self] in
                self?.model.link.leaveNow { DispatchQueue.main.async { self?.endBackground() } }
            }
        }
        model.keepPicture()
        model.link.enterBackground()
    }

    @objc private func returns(_ n: Notification) {
        guard isMine(n) else { return }
        model.link.enterForeground()
        model.picture.picture.showAgain()
        endBackground()
    }

    @objc private func activated(_ n: Notification) {
        guard isMine(n) else { return }
        cover.view.removeFromSuperview()
        surface.takeKeys()
    }

    private func endBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    // MARK: Monitor

    @objc private func monitorChanged(_ n: Notification? = nil) {
        if Monitor.shared.take(model) { return }
        if model.picture.superview !== surface { surface.takePicture() }
        if model.isOnMonitor { model.setMonitor(nil) }
    }

    // MARK: The mouse belongs to the other computer

    @objc private func lockChanged(_ n: Notification) {
        let locked = view.window?.windowScene?.pointerLockState?.isLocked ?? false
        if locked { captureMouse() } else {
            releaseMouse()
            if model.isCaptured { model.isCaptured = false }
        }
    }

    private func captureMouse() {
        guard let m = GCMouse.current, let input = m.mouseInput else { return }
        mouse = m
        let c = model.controls
        var held = 0
        func button(_ b: GCControllerButtonInput?, _ bit: Int) {
            b?.pressedChangedHandler = { _, _, down in
                held = down ? held | bit : held & ~bit
                c.mouse(buttons: held)
            }
        }
        input.mouseMovedHandler = { _, dx, dy in c.captured(dx: Double(dx), dy: Double(-dy)) }
        button(input.leftButton, 1)
        button(input.rightButton, 2)
        button(input.middleButton, 4)
        for (i, b) in (input.auxiliaryButtons ?? []).prefix(2).enumerated() { button(b, 8 << i) }
        input.scroll.valueChangedHandler = { _, x, y in c.wheel(dx: Double(x), dy: Double(y), precise: true) }
        model.say("The mouse moves only the other pointer now. Touch the screen or press Esc twice to get it back.", seconds: 4)
    }

    private func releaseMouse() {
        guard let input = mouse?.mouseInput else { return }
        input.mouseMovedHandler = nil
        for b in [input.leftButton, input.rightButton, input.middleButton] + (input.auxiliaryButtons ?? []) { b?.pressedChangedHandler = nil }
        input.scroll.valueChangedHandler = nil
        mouse = nil
        model.controls.mouse(buttons: 0)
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

/// What the app switcher shows instead of the other computer's screen.
private struct Cover: View {
    var body: some View {
        ZStack {
            Theme.page.ignoresSafeArea()
            Ribbons().aspectRatio(ScreenRows.unseen, contentMode: .fit)
        }
    }
}

@MainActor
private enum FirstResponder { static weak var found: UIResponder? }

private extension UIResponder {
    @objc func glideIsFirst() { FirstResponder.found = self }
}
