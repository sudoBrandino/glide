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
    private var changes: Set<AnyCancellable> = []
    private var background = UIBackgroundTaskIdentifier.invalid
    private var mouse: GCMouse?
    private var refusal: DispatchWorkItem?
    private var question: (prompt: PowerPrompt, alert: UIAlertController)?
    private var asksLater: DispatchWorkItem?
    private var padTimer: Timer?
    /// The session that was used last: with several windows the game controllers play only there.
    private static weak var front: SessionController?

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
        surface.onTouch = { [weak self] in self?.comesToFront() }
        // A controller's buttons are for the other computer, not for this screen.
        if #available(iOS 18.0, *) {
            let pads = GCEventInteraction()
            pads.handledEventTypes = .gamepad
            view.addInteraction(pads)
        }
        addChild(top)
        top.view.backgroundColor = .clear
        top.didMove(toParent: self)

        model.$showsKeyboard.removeDuplicates().sink { [weak self] on in self?.surface.showKeyboard(on) }.store(in: &changes)
        model.$state.map(\.asksForPassword).removeDuplicates().sink { [weak self] on in self?.surface.typesSecret = on }.store(in: &changes)
        model.$isCaptured.removeDuplicates().sink { [weak self] on in DispatchQueue.main.async { self?.captureChanged(on) } }.store(in: &changes)
        model.$showsBar.removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.barChanged() } }.store(in: &changes)
        Publishers.CombineLatest3(model.$showsHelp, model.$filesPage.map { $0 != nil }, model.$filesPick.map { $0 != nil }).map { $0 || $1 || $2 }.removeDuplicates().sink { [weak self] on in
            // The sheet gets the keys, then the picture again.
            DispatchQueue.main.async { if on { self?.view.endEditing(true) } else { self?.surface.takeKeys() } }
        }.store(in: &changes)
        model.$state.map(\.asks).removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.ask() } }.store(in: &changes)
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
        padTimer?.invalidate()
        padTimer = nil
        Controllers.shared.play(false, in: model.link)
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
        if !model.showsBar { if !model.isCovered { surface.takeKeys() } } else if !hasRealKeyboard, surface.isFirstResponder { surface.resignFirstResponder() }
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
        // Dismissed with the system's own key.
        DispatchQueue.main.async { if self.model.showsKeyboard, !self.surface.keyboardIsShown { self.model.showsKeyboard = false } }
    }

    // MARK: Leaving and coming back

    private func isMine(_ n: Notification) -> Bool { (n.object as? UIScene) === view.window?.windowScene }

    @objc private func resigns(_ n: Notification) {
        guard isMine(n) else { return }
        Controllers.shared.play(false, in: model.link)
        model.controls.releaseAll()
    }

    @objc private func leaves(_ n: Notification) {
        guard isMine(n) else { return }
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
        surface.takeKeys()
        comesToFront()
    }

    // MARK: Game controllers

    private var isInFront: Bool { viewIfLoaded?.window?.windowScene?.activationState == .foregroundActive }

    private func comesToFront() {
        Self.front = self
        lookAtPads()
    }

    /// They play there while this session is in front and nothing of Glide's own is over it: a sheet or a question.
    private func lookAtPads() {
        if isInFront, Self.front?.isInFront != true { Self.front = self }
        let on = isInFront && Self.front === self && presentedViewController == nil && top.presentedViewController == nil
        Controllers.shared.play(on, in: model.link)
    }

    private func endBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    // MARK: Before something happens there

    /// Shows the question of the session, or takes it away when it doesn't apply any more. It waits while something else
    /// is open: a sheet, a menu, another question.
    private func ask() {
        asksLater?.cancel()
        if let q = question {
            guard q.prompt != model.state.asks else { return }
            question = nil
            if q.alert.presentingViewController != nil, !q.alert.isBeingDismissed { q.alert.dismiss(animated: true) }
        }
        guard let p = model.state.asks else { surface.takeKeys(); return }
        guard top.presentedViewController == nil else {
            let w = DispatchWorkItem { [weak self] in self?.ask() }
            asksLater = w
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.3, execute: w)
            return
        }
        guard view.window != nil else { return }
        let link = model.link, a = UIAlertController(title: p.question.title, message: p.question.text, preferredStyle: .alert)
        let yes = UIAlertAction(title: p.question.yes, style: p.question.danger ? .destructive : .default) { _ in link.confirmPower(p.chosen) }
        a.addAction(yes)
        a.addAction(UIAlertAction(title: "Cancel", style: .cancel) { _ in link.declinePower(p.chosen) })
        // Return, meant for the other computer, must not say yes.
        if !p.question.danger, !p.byComputer { a.preferredAction = yes }
        if p.byComputer {
            // Nor a tap that was on its way when this came up.
            yes.isEnabled = false
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { yes.isEnabled = true }
        }
        model.willAsk()
        view.endEditing(true)
        question = (p, a)
        present(a, animated: true)
    }

    // MARK: Monitor

    @objc private func monitorChanged(_ n: Notification? = nil) {
        if Monitor.shared.take(model) { return }
        if model.picture.superview !== surface { surface.takePicture() }
        if model.isOnMonitor { model.setMonitor(nil) }
    }

    // MARK: The mouse belongs to the other computer

    /// iPadOS gives the mouse away only to an app that fills the screen, and doesn't say no.
    private func captureChanged(_ on: Bool) {
        setNeedsUpdateOfPrefersPointerLocked()
        refusal?.cancel()
        guard on else { return }
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.model.isCaptured, !self.isLocked else { return }
            self.model.isCaptured = false
            self.model.say("Make Glide fill the screen to capture the pointer.")
        }
        refusal = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.7, execute: w)
    }

    private var isLocked: Bool { view.window?.windowScene?.pointerLockState?.isLocked ?? false }

    @objc private func lockChanged(_ n: Notification) {
        if isLocked { captureMouse() } else {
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
