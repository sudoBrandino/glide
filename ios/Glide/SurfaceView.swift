import GameController
import GlideCore
import GlideKit
import UIKit

/// The picture and every kind of input for it: fingers, Pencil, mouse, trackpad, keyboards.
@MainActor
final class SurfaceView: UIView {
    let model: PictureModel
    private let typing: TypingView
    private var link: CADisplayLink?
    private var hoverAt: CGPoint?
    private var pencilAt: Pencil?
    /// false: the keys go to another picture in the same window.
    var takesKeys = true
    /// Somebody uses this one, and no other window.
    var onTouch: () -> Void = {}
    private var escapeAt: TimeInterval = 0
    /// What the keyboard on the screen covers, from below.
    var covered: CGFloat = 0 { didSet { if covered != oldValue { setNeedsLayout() } } }

    init(_ model: PictureModel) {
        self.model = model
        typing = TypingView(model)
        super.init(frame: .zero)
        backgroundColor = .black
        isMultipleTouchEnabled = true
        addSubview(model.picture)
        addSubview(typing)
        model.onLayout = { [weak self] in self?.place() }
        model.controls.onStay = { [weak self] in self?.goBack() }

        for (kind, action) in [(UITouch.TouchType.indirectPointer, #selector(hovered)), (.pencil, #selector(pencilHovered))] {
            let hover = UIHoverGestureRecognizer(target: self, action: action)
            hover.allowedTouchTypes = [NSNumber(value: kind.rawValue)]
            addGestureRecognizer(hover)
        }
        let kinds: [(UIScrollTypeMask, Selector)] = [(.continuous, #selector(scrolled)), (.discrete, #selector(wheeled))]
        for (mask, action) in kinds {
            let pan = UIPanGestureRecognizer(target: self, action: action)
            pan.allowedScrollTypesMask = mask
            pan.delegate = self
            addGestureRecognizer(pan)
        }
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(pinched))
        pinch.delegate = self
        addGestureRecognizer(pinch)
        addInteraction(UIPointerInteraction(delegate: self))

        isAccessibilityElement = true
        accessibilityTraits = [.allowsDirectInteraction, .updatesFrequently]
        accessibilityIdentifier = "surface"
    }

    required init?(coder: NSCoder) { nil }

    override var accessibilityLabel: String? {
        get { model.screenName }
        set {}
    }

    override var accessibilityValue: String? {
        get {
            switch model.controls.mode {
            case .direct: return "Direct touch"
            case .pointer: return "Pointer mode"
            case .trackpad: return "Trackpad mode"
            }
        }
        set {}
    }

    // MARK: Layout

    override func layoutSubviews() {
        super.layoutSubviews()
        if model.picture.superview == self { model.picture.frame = bounds }
        let whole = bounds.inset(by: safeAreaInsets)
        var free = whole
        free.size.height -= max(covered - safeAreaInsets.bottom, 0)
        model.controls.setBounds(free, whole: whole)
        if window != nil { model.sized(CGSize(width: bounds.width * traitCollection.displayScale, height: bounds.height * traitCollection.displayScale)) }
        place()
    }

    override func safeAreaInsetsDidChange() { setNeedsLayout() }

    private func place() {
        let c = model.controls
        guard model.picture.superview == self else { (model.picture.superview as? MonitorView)?.setNeedsLayout(); return }
        // Under the finger nobody needs a second pointer.
        model.picture.place(c.leaving?.rect ?? c.viewport.rect, content: c.viewport.content, ring: c.isAiming, pointer: c.leaving != nil || c.pointerIsUnderFinger || model.isCaptured || !model.isLive ? nil : c.pointer.position)
    }

    /// Let go before it was small enough to leave: the picture returns to its place.
    private func goBack() {
        guard !UIAccessibility.isReduceMotionEnabled, model.picture.superview == self else { return place() }
        model.picture.glides = true
        place()
        model.picture.glides = false
    }

    /// The picture comes back from the monitor.
    func takePicture() {
        insertSubview(model.picture, at: 0)
        setNeedsLayout()
    }

    // MARK: Frames, only while something moves by itself

    private func wake() {
        guard link == nil, model.controls.needsFrames else { return }
        let l = CADisplayLink(target: self, selector: #selector(frameDue))
        l.add(to: .main, forMode: .common)
        link = l
    }

    @objc private func frameDue(_ l: CADisplayLink) {
        model.controls.frame(ProcessInfo.processInfo.systemUptime)
        if !model.controls.needsFrames { stopFrames() }
    }

    func stopFrames() {
        link?.invalidate()
        link = nil
    }

    // MARK: Touches

    private func id(_ t: UITouch) -> Int { ObjectIdentifier(t).hashValue }

    /// The Pencil, where the other computer takes a pen. All else goes to `engine`.
    private func isPen(_ t: UITouch, _ take: (Int, UITouch) -> Bool) -> Bool { t.type == .pencil && take(id(t), t) }

    private func engine(_ touches: Set<UITouch>) -> [TouchEngine.Touch] {
        var input = touches.compactMap { $0.type == .indirectPointer ? nil : $0 }
        // A two-finger tap clicks under the first finger. A Set has no arrival order.
        if input.count > 1, input.first?.phase == .began {
            input.sort {
                if $0.timestamp != $1.timestamp { return $0.timestamp < $1.timestamp }
                let a = $0.preciseLocation(in: self), b = $1.preciseLocation(in: self)
                return (a.x, a.y) < (b.x, b.y)
            }
        }
        return input.map {
            TouchEngine.Touch(id: id($0), point: $0.preciseLocation(in: self), kind: $0.type == .pencil ? .pencil : .finger)
        }
    }

    /// A click of a mouse or trackpad comes as a touch, too.
    private func mouse(_ touches: Set<UITouch>, _ event: UIEvent?, up: Bool) {
        guard let t = touches.first(where: { $0.type == .indirectPointer }) else { return }
        if !model.isCaptured { model.controls.hover(t.preciseLocation(in: self)) }
        model.controls.mouse(buttons: up ? 0 : event?.buttonMask.rawValue ?? 1)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        takeKeys()
        onTouch()
        model.pictureTouched()
        // A finger on the screen takes the pointer back.
        if model.isCaptured, touches.contains(where: { $0.type == .direct }) { model.isCaptured = false }
        mouse(touches, event, up: false)
        let t = engine(touches.filter { !isPen($0) { model.controls.penBegan($0, Pencil($1, in: self)) } })
        if !t.isEmpty { model.controls.began(t, event?.timestamp ?? touches.first!.timestamp) }
        wake()
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        mouse(touches, event, up: false)
        let t = engine(touches.filter {
            !isPen($0) { id, last in
                // Every point of a line, not only one for each frame of this screen.
                (event?.coalescedTouches(for: last) ?? [last]).reduce(false) { model.controls.penMoved(id, Pencil($1, in: self)) || $0 }
            }
        })
        if !t.isEmpty { model.controls.moved(t, event?.timestamp ?? touches.first!.timestamp) }
        wake()
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        mouse(touches, event, up: true)
        let t = engine(touches.filter { !isPen($0) { model.controls.penEnded($0, Pencil($1, in: self)) } })
        if !t.isEmpty { model.controls.ended(at: t, event?.timestamp ?? touches.first!.timestamp) }
        wake()
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        mouse(touches, event, up: true)
        if !engine(touches.filter { !isPen($0) { id, _ in model.controls.penCancelled(id) } }).isEmpty { model.controls.cancelled() }
    }

    /// iOS's own three-finger gestures (undo, copy) stay away.
    override var editingInteractionConfiguration: UIEditingInteractionConfiguration { .none }

    @objc private func pencilHovered(_ g: UIHoverGestureRecognizer) {
        guard g.state == .began || g.state == .changed else {
            pencilAt = nil
            return model.controls.penHoverEnded()
        }
        let p = Pencil(g, in: self)
        guard !model.isCaptured, p != pencilAt else { return }
        pencilAt = p
        model.controls.penHovers(p)
    }

    // MARK: Mouse and trackpad

    @objc private func hovered(_ g: UIHoverGestureRecognizer) {
        guard !model.isCaptured, g.state == .began || g.state == .changed else { return }
        let p = g.location(in: self)
        guard p != hoverAt else { return }
        hoverAt = p
        model.controls.hover(p)
    }

    @objc private func scrolled(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        if d != .zero { model.controls.wheel(dx: d.x, dy: d.y, precise: true) }
    }

    @objc private func wheeled(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        // One notch of a wheel arrives as about ten points.
        if d != .zero { model.controls.wheel(dx: d.x / 10, dy: d.y / 10, precise: false) }
    }

    @objc private func pinched(_ g: UIPinchGestureRecognizer) {
        switch g.state {
        case .began, .changed:
            if g.state == .began { model.controls.pinchBegan() }
            model.controls.pinch(by: g.scale, at: g.location(in: self))
        case .ended: model.controls.pinchEnded()
        default: model.controls.stay()
        }
        g.scale = 1
    }

    // MARK: Keyboards

    override var canBecomeFirstResponder: Bool { true }

    func takeKeys() {
        guard takesKeys, !typing.isFirstResponder, !isFirstResponder, !model.isCovered, model.state.asks == nil else { return }
        becomeFirstResponder()
    }

    func showKeyboard(_ on: Bool) {
        if on {
            if takesKeys, model.acceptsKeys, typing.becomeFirstResponder() { return }
            typing.checkFocus()
        } else if typing.isFirstResponder {
            if model.isCovered || model.state.asks != nil { typing.resignFirstResponder() } else { becomeFirstResponder() }
        }
    }

    var typesSecret: Bool { get { typing.isSecret } set { typing.isSecret = newValue } }

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if !keys(presses, down: true) { super.pressesBegan(presses, with: event) } }
    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if !keys(presses, down: false) { super.pressesEnded(presses, with: event) } }
    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if !keys(presses, down: false) { super.pressesCancelled(presses, with: event) } }

    /// false: these weren't keys.
    func keys(_ presses: Set<UIPress>, down: Bool) -> Bool {
        guard takesKeys, model.acceptsKeys else { return false }
        let usages = presses.sorted { $0.timestamp < $1.timestamp }.compactMap { press -> UInt16? in
            guard let key = press.key, let usage = UInt16(exactly: key.keyCode.rawValue), usage > 3 else { return nil }
            return usage
        }
        guard !usages.isEmpty else { return false }
        for usage in HardwareKeys.ordered(usages, down: down) {
            model.controls.hardwareKey(usage, down: down)
            if down, model.isCaptured, usage == Key.escape {
                let now = ProcessInfo.processInfo.systemUptime
                if now - escapeAt < 0.5 { model.isCaptured = false }
                escapeAt = now
            }
        }
        wake()
        return true
    }

    /// ⌘C and the like belong to the other computer: none of iOS's own commands is available here.
    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool { false }
}

private extension Pencil {
    @MainActor init(_ t: UITouch, in v: UIView) {
        let a = t.azimuthUnitVector(in: v)
        self.init(point: t.preciseLocation(in: v), force: t.force, maxForce: t.maximumPossibleForce, altitude: t.altitudeAngle, lean: CGPoint(x: a.dx, y: a.dy))
        if #available(iOS 17.5, *) { roll = t.rollAngle }
    }

    /// Over the screen.
    @MainActor init(_ g: UIHoverGestureRecognizer, in v: UIView) {
        let a = g.azimuthUnitVector(in: v)
        self.init(point: g.location(in: v), altitude: g.altitudeAngle, lean: CGPoint(x: a.dx, y: a.dy))
        if #available(iOS 17.5, *) { roll = g.rollAngle }
    }
}

extension SurfaceView: UIGestureRecognizerDelegate {
    // Scrolling and pinching with a mouse or trackpad only. Fingers go to `touchesBegan`.
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool { false }
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldReceive event: UIEvent) -> Bool { event.type == .scroll || event.type == .transform }
}

extension SurfaceView: UIPointerInteractionDelegate {
    /// The other computer's pointer is drawn instead of the iPad's.
    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        model.isLive && !model.isOnMonitor ? .hidden() : nil
    }
}

/// Takes the text of the keyboard on the screen.
@MainActor
final class TypingView: UIView, UIKeyInput {
    private let model: PictureModel
    private lazy var row = KeyRowView(model)

    init(_ model: PictureModel) {
        self.model = model
        super.init(frame: .zero)
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { nil }

    override var canBecomeFirstResponder: Bool { true }
    override var inputAccessoryView: UIView? { row }

    /// The system can dismiss the row without changing the keyboard frame. Let a responder
    /// switch (including a reload for secure input) finish before updating the button.
    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned { checkFocus() }
        return resigned
    }

    func checkFocus() {
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.isFirstResponder, self.model.showsKeyboard else { return }
            self.model.showsKeyboard = false
        }
    }

    var hasText: Bool { true }
    func insertText(_ text: String) { if isFirstResponder { model.type(text) } }
    func deleteBackward() {
        guard isFirstResponder, model.acceptsKeys else { return }
        model.controls.press(KeyStroke.chord([], Key.backspace))
    }

    // What is typed is for another computer: nothing is corrected, suggested or learned.
    var autocorrectionType: UITextAutocorrectionType { get { .no } set {} }
    var autocapitalizationType: UITextAutocapitalizationType { get { .none } set {} }
    var spellCheckingType: UITextSpellCheckingType { get { .no } set {} }
    var smartQuotesType: UITextSmartQuotesType { get { .no } set {} }
    var smartDashesType: UITextSmartDashesType { get { .no } set {} }
    var smartInsertDeleteType: UITextSmartInsertDeleteType { get { .no } set {} }
    var keyboardAppearance: UIKeyboardAppearance { get { .default } set {} }

    /// While the other computer asks for a password, iOS shows its own keyboard only: one from another
    /// maker could read along.
    var isSecret = false { didSet { if isSecret != oldValue, isFirstResponder { reloadInputViews() } } }
    var isSecureTextEntry: Bool { get { isSecret } set {} }

    private var surface: SurfaceView? { superview as? SurfaceView }
    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if surface?.keys(presses, down: true) != true { super.pressesBegan(presses, with: event) } }
    override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if surface?.keys(presses, down: false) != true { super.pressesEnded(presses, with: event) } }
    override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) { if surface?.keys(presses, down: false) != true { super.pressesCancelled(presses, with: event) } }
    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool { false }
}
