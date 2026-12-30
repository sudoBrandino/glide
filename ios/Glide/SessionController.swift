import Combine
import GameController
import GlideKit
import SwiftUI
import UIKit

/// The full-screen session: the picture, and SwiftUI on top for everything else.
@MainActor
final class SessionController: PictureController {
    private let model: SessionModel
    private let top: UIHostingController<SessionOverlay>
    /// Another display on this screen, while a monitor shows the session's.
    private var beside: SurfaceView?
    private var mouse: GCMouse?
    private var refusal: DispatchWorkItem?
    private var question: (prompt: PowerPrompt, alert: UIAlertController)?
    private var asksLater: DispatchWorkItem?

    init(_ model: SessionModel) {
        self.model = model
        top = UIHostingController(rootView: SessionOverlay(model: model))
        super.init(model, overlay: top)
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
        model.$isCaptured.removeDuplicates().sink { [weak self] on in DispatchQueue.main.async { self?.captureChanged(on) } }.store(in: &changes)
        Publishers.CombineLatest3(model.$showsHelp, model.$filesPage.map { $0 != nil }, model.$filesPick.map { $0 != nil }).map { $0 || $1 || $2 }.removeDuplicates().sink { [weak self] on in
            // The sheet gets the keys, then the picture again.
            DispatchQueue.main.async { if on { self?.view.endEditing(true) } else { self?.surface.takeKeys() } }
        }.store(in: &changes)
        model.$state.map(\.asks).removeDuplicates().sink { [weak self] _ in DispatchQueue.main.async { self?.ask() } }.store(in: &changes)
        model.$second.sink { [weak self] m in self?.showBeside(m) }.store(in: &changes)

        let n = NotificationCenter.default
        n.addObserver(self, selector: #selector(lockChanged), name: UIPointerLockState.didChangeNotification, object: nil)
        n.addObserver(self, selector: #selector(monitorChanged), name: Monitor.changed, object: nil)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        monitorChanged()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        beside?.stopFrames()
        Monitor.shared.release(model)
        releaseMouse()
    }

    override var prefersPointerLocked: Bool { model.isCaptured }
    override var touchable: [CGRect] { model.touchable }

    override func focus() { if let m = model.second { m.focus() } else { model.link.focusStream(nil) } }

    override func keyboardCovers(_ height: CGFloat) {
        super.keyboardCovers(height)
        beside?.covered = height
    }

    override func showWindow(_ on: Bool) {
        // First: as long as one is looked at, the session stays.
        model.second?.setVisible(on)
        if on {
            model.link.enterForeground()
            model.picture.picture.showAgain()
        } else {
            model.isCaptured = false
            model.resetClipboardActivity()
            model.keepPicture()
            model.link.enterBackground()
        }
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
        }
        model.willAsk()
        view.endEditing(true)
        question = (p, a)
        present(a, animated: true) {
            if p.byComputer {
                DispatchQueue.main.asyncAfter(deadline: .now() + 1) { yes.isEnabled = true }
            }
        }
    }

    // MARK: Monitor

    /// Its picture takes the whole screen. The keys stay with the session's own.
    private func showBeside(_ m: ExtraDisplayModel?) {
        beside?.stopFrames()
        beside?.removeFromSuperview()
        beside = nil
        // VoiceOver doesn't find the one behind it.
        surface.isAccessibilityElement = m == nil
        guard let m else { return model.link.focusStream(nil) }
        let v = SurfaceView(m)
        v.takesKeys = false
        v.covered = surface.covered
        v.frame = view.bounds
        v.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        v.onTouch = { [weak self] in
            self?.surface.takeKeys()
            self?.model.pictureTouched()
            self?.comesToFront()
        }
        view.insertSubview(v, aboveSubview: surface)
        beside = v
        m.focus()
    }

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
