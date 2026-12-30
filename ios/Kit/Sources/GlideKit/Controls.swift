import CoreGraphics
import Foundation
import GlideCore

/// Input for the other computer, before the protocol's rules (`SessionLink` applies them).
public enum LinkInput: Equatable, Sendable {
    /// 0...1 of the picture.
    case move(x: Float, y: Float)
    /// Relative motion, with the pointer captured.
    case delta(dx: Double, dy: Double)
    case button(UInt8, down: Bool)
    /// Points that the content moves by (`precise`), or notches of a wheel.
    case scroll(dx: Double, dy: Double, precise: Bool)
    case key(UInt16, down: Bool)
    case capsLock(Bool)
    /// Characters, for a host that takes them.
    case text(String)
    /// The Pencil as a pen, for a host that takes one (`InputCaps.pen`).
    case pen(PenState)
    /// It is away from the screen.
    case penLeft
    case releaseAll
}

/// Keys held on the other computer, shared by all windows of a session.
/// Main thread.
public final class HeldModifiers {
    fileprivate(set) public var latch = ModifierLatch() { didSet { if latch != oldValue { for u in users { u.tell() } } } }
    /// Physical usage to the key that went down, even if the mapping changes before it comes up.
    fileprivate var hardware: [UInt16: UInt16] = [:]
    fileprivate var repeating: (key: UInt16, next: TimeInterval)?
    private var users: [(owner: () -> AnyObject?, tell: () -> Void)] = []
    public init() {}

    fileprivate func add(_ c: SessionControls) {
        users.removeAll { $0.owner() == nil }
        users.append(({ [weak c] in c }, { [weak c] in c?.onLatch() }))
    }
}

/// Touches, keys and the zoom of one picture on the screen. Main thread.
public final class SessionControls {
    public private(set) var viewport: Viewport
    public private(set) var pointer = RemotePointer()
    private let modifiers: HeldModifiers
    public private(set) var latch: ModifierLatch { get { modifiers.latch } set { modifiers.latch = newValue } }
    public private(set) var touch: TouchEngine
    /// The other computer's system: names, and whether ⌘ and ⌃ change places.
    public var host = HostType.unknown
    /// The host takes characters (`InputCaps.text`), not only keys of a US keyboard.
    public var takesText = false
    /// The host takes a pen now, with pressure and tilt (`LinkState.takesPen`).
    public var hostTakesPen = false
    /// The Pencil is a pen there. Otherwise it is a mouse, and on a trackpad a finger.
    public var takesPen: Bool { hostTakesPen && !isRemote }
    /// The touch of the Pencil that is a pen there. It stays one until it is lifted.
    private var penTouch: Int?
    /// The host was told that the pen is there.
    private var penIsNear = false
    public var remap = true
    /// Whether the picture is on another screen: then this one is only a trackpad, without zoom.
    public var isRemote = false { didSet { if isRemote != oldValue { modeChanged() } } }
    /// What the user chose. `mode` is what counts now.
    private var chosen: TouchMode

    public var send: (LinkInput) -> Void = { _ in }
    /// The picture has to be drawn at another place, or the pointer.
    public var onLayout: () -> Void = {}
    public var onLatch: () -> Void = {}
    public var onKeyboard: () -> Void = {}
    public var onHold: () -> Void = {}
    /// `leaving` got ready, or not ready any more.
    public var onLeaveReady: (Bool) -> Void = { _ in }
    /// The fingers let go of a picture that didn't leave: it goes back to its place.
    public var onStay: () -> Void = {}
    /// The fingers let go of a picture that was ready to leave.
    public var onLeave: () -> Void = {}

    /// A picture that was already whole is pinched smaller: it follows the fingers.
    public struct Leaving: Equatable, Sendable {
        /// Where the picture is meanwhile.
        public fileprivate(set) var rect: CGRect
        /// How far the fingers are together, 1 = as they began.
        public fileprivate(set) var scale: CGFloat = 1
        /// Letting go now leaves.
        public fileprivate(set) var isReady = false

        /// Ready below the first, not any more above the second: a finger that trembles doesn't switch it to and fro.
        static let ready: CGFloat = 0.6, notReady: CGFloat = 0.7
        /// The picture doesn't get smaller than this.
        static let least: CGFloat = 0.35
    }
    public private(set) var leaving: Leaving?
    /// The picture was whole when this pinch began, and wasn't zoomed in since.
    private var mayLeave = false
    private var hasLeft = false

    private enum Rolling { case scroll(Fling), pan(Fling) }
    private var rolling: Rolling?
    private var rolledAt: TimeInterval = 0
    /// Whether a touch last put the pointer where it is: then it isn't drawn.
    public private(set) var pointerIsUnderFinger = false
    static let repeatAfter = 0.4, repeatEvery = 0.045
    private var mouseButtons = 0
    private var touchHolds = false
    /// Other displays have windows, too: a drag that leaves this picture says where it is, and can go on there.
    public var crosses = false
    /// This device has moved the pointer.
    private var hasPointed = false

    public init(mode: TouchMode, modifiers: HeldModifiers = HeldModifiers(), fillHeight: Bool? = nil) {
        viewport = Viewport(fillHeight: fillHeight)
        (chosen, touch, self.modifiers) = (mode, TouchEngine(mode: mode), modifiers)
        modifiers.add(self)
    }

    public var mode: TouchMode { touch.mode }
    public func setMode(_ m: TouchMode) {
        chosen = m
        modeChanged()
    }
    private func modeChanged() {
        rolling = nil
        perform(touch.cancel())
        stay()
        penLeft()
        touch.mode = isRemote ? .trackpad : chosen
        updateTouchLayout()
        pointerIsUnderFinger = mode == .direct
        isAiming = false
        onLayout()
    }

    // MARK: Layout

    public func fitDesktop(_ on: Bool) { change { $0.fitDesktop(on) } }
    public func setContent(_ size: CGSize) { change { place(&$0) { $0.setContent(size) } } }
    /// `whole`: the same without the keyboard.
    public func setBounds(_ r: CGRect, whole: CGRect? = nil) { change { place(&$0) { $0.setBounds(r, whole: whole) } } }

    /// The part around the pointer stays in sight; with a zoom that the app chose, it is in the middle.
    private func place(_ v: inout Viewport, _ body: (inout Viewport) -> Void) {
        let old = v
        body(&v)
        guard v != old, v.overflows else { return }
        if v.isStart, v.zoom != old.zoom { v.show(pointer.position); return }
        // With direct touch the picture stays where the fingers put it; only a keyboard mustn't cover what was touched.
        if mode != .direct || v.bounds.height < old.bounds.height { v.reveal(pointer.position) }
    }

    /// One tap is worth offering: it leads to the whole picture, or to a size to read.
    public var offersZoom: Bool { !isRemote && (viewport.isZoomed || viewport.startZoom > 1.2) }

    /// Where the other computer's pointer is. Counts until this device moves it.
    public func hostPointer(_ p: CGPoint) {
        guard !hasPointed else { return }
        pointer.set(p)
        change { if $0.isStart, $0.overflows { $0.show(pointer.position) } }
        onLayout()
    }
    /// A drag that began in another window goes on here.
    public func dragged(to p: CGPoint) {
        (hasPointed, pointerIsUnderFinger) = (true, false)
        pointer.set(p)
        onLayout()
    }
    public func toggleZoom() { change { $0.toggleZoom(at: mode != .direct ? $0.point(pointer.position) : CGPoint(x: $0.bounds.midX, y: $0.bounds.midY)) } }

    private func change(_ body: (inout Viewport) -> Void) {
        let old = viewport
        body(&viewport)
        updateTouchLayout()
        if viewport != old { onLayout() }
    }

    private func updateTouchLayout() {
        touch.zoomed = !isRemote && viewport.overflows
        touch.scrollVertically = viewport.isStart && viewport.canFillHeight && viewport.bounds == viewport.whole
    }

    // MARK: Touches

    public func began(_ t: [TouchEngine.Touch], _ now: TimeInterval) {
        guard penTouch == nil else { return }  // the hand that holds it
        // On a trackpad the Pencil is a finger: there is nothing under it to draw on.
        perform(touch.began(isRemote ? t.map { .init(id: $0.id, point: $0.point) } : t, now))
        aim(now)
    }
    public func moved(_ t: [TouchEngine.Touch], _ now: TimeInterval) {
        let was = touch.isPinching, actions = touch.moved(t, now)
        if touch.isPinching, !was { pinchBegan() }
        perform(actions)
        aim(now)
    }
    /// UIKit can report the last part of a swipe or drag only as the finger lifts.
    public func ended(at touches: [TouchEngine.Touch], _ now: TimeInterval) {
        moved(touches, now)
        ended(touches.map(\.id), now)
    }
    public func ended(_ ids: [Int], _ now: TimeInterval) {
        let was = touch.isPinching
        perform(touch.ended(ids, now))
        aim(now)
        if was, !touch.isPinching { pinchEnded() }
    }
    public func cancelled() { perform(touch.cancel()); rolling = nil; aim(0); stay() }

    // MARK: Pinching: zoom, and leaving

    public func pinchBegan() { mayLeave = !isRemote && !viewport.isZoomed }

    /// `p`: between the fingers. In trackpad mode the picture grows around the pointer instead.
    public func pinch(by k: CGFloat, at p: CGPoint) {
        guard !isRemote, k.isFinite, k > 0 else { return }
        guard mayLeave, leaving != nil || k < 1 && !viewport.isZoomed else {
            change { $0.zoom(by: k, at: mode == .trackpad ? $0.point(pointer.position) : p) }
            // A trembling finger doesn't count as zooming in.
            if viewport.zoom > 1.05 { mayLeave = false }
            return
        }
        var l = leaving ?? Leaving(rect: viewport.rect)
        let before = max(l.scale, Leaving.least)
        l.scale = min(l.scale * k, 1)
        let step = max(l.scale, Leaving.least) / before, was = l.isReady
        l.rect = CGRect(x: p.x + (l.rect.minX - p.x) * step, y: p.y + (l.rect.minY - p.y) * step, width: l.rect.width * step, height: l.rect.height * step)
        l.isReady = l.scale < (was ? Leaving.notReady : Leaving.ready)
        leaving = l
        onLayout()
        if l.isReady != was { onLeaveReady(l.isReady) }
        // Whole again: from here the same fingers zoom in.
        if l.scale >= 1 {
            stay()
            mayLeave = true
        }
    }

    public func pinchEnded() {
        guard !hasLeft, let l = leaving, l.isReady else { return stay() }
        // The picture stays where the fingers left it, while the screen closes.
        (mayLeave, hasLeft) = (false, true)
        onLeave()
    }

    /// The pinch is over, or the system took the fingers.
    public func stay() {
        mayLeave = false
        guard let l = leaving, !hasLeft else { return }
        leaving = nil
        if l.isReady { onLeaveReady(false) }
        onStay()
    }

    /// The pointer has a ring: a tap now clicks there, not under the finger (`TouchMode.pointer`).
    public private(set) var isAiming = false
    private func aim(_ now: TimeInterval) {
        guard isAiming != touch.isAiming(now) else { return }
        isAiming.toggle()
        onLayout()
    }

    /// Call once a frame while `needsFrames`.
    public func frame(_ now: TimeInterval) {
        perform(touch.tick(now))
        aim(now)
        if let h = modifiers.repeating, now >= h.next, let u = modifiers.hardware[h.key] {
            modifiers.repeating = (h.key, now + Self.repeatEvery)
            send(.key(u, down: true))
        }
        guard let r = rolling else { return }
        let dt = min(max(now - rolledAt, 0), 0.1)
        rolledAt = now
        switch r {
        case var .scroll(f):
            guard let d = f.step(dt) else { rolling = nil; return }
            rolling = .scroll(f)
            send(.scroll(dx: Double(d.dx), dy: Double(d.dy), precise: true))
        case var .pan(f):
            guard let d = f.step(dt) else { rolling = nil; return }
            rolling = .pan(f)
            let before = viewport
            change { $0.pan(dx: d.dx, dy: d.dy) }
            if viewport == before, dt > 0 { rolling = nil }  // at the edge
        }
    }

    public var needsFrames: Bool { rolling != nil || touch.deadline != nil || modifiers.repeating != nil || isAiming }

    private func perform(_ actions: [TouchAction]) {
        var positioned = false
        for a in actions {
            switch a {
            case let .pointTo(p):
                guard !isRemote else { break }
                pointerIsUnderFinger = mode != .pointer
                point(to: spot(p))
                positioned = true
            case let .moveBy(dx, dy, seconds):
                pointerIsUnderFinger = false
                pointer.move(dx: dx, dy: dy, seconds: seconds, in: viewport.rect)
                if !isRemote { change { $0.reveal(pointer.position) } }
                sendPointer()
            case let .button(b, down):
                // The pointer may never have moved: say where the click is.
                if mode != .direct, down, !positioned { sendPointer() }
                send(.button(b, down: down))
                touchHolds = down
                if !down { keyUsed() }
            case let .scroll(dx, dy): send(.scroll(dx: Double(dx), dy: Double(dy), precise: true))
            case let .pan(dx, dy):
                if leaving != nil {
                    leaving!.rect = leaving!.rect.offsetBy(dx: dx, dy: dy)
                    onLayout()
                } else if !isRemote { change { $0.pan(dx: dx, dy: dy) } }
            case let .zoom(k, at): pinch(by: k, at: at)
            case let .flingScroll(vx, vy): roll(.scroll(Fling(vx: vx, vy: vy)))
            case let .flingPan(vx, vy): roll(.pan(Fling(vx: vx, vy: vy)))
            case .stopFling: rolling = nil
            case .holdRecognized: onHold()
            case .toggleKeyboard: onKeyboard()
            }
        }
    }

    private func roll(_ r: Rolling) {
        rolling = r
        rolledAt = ProcessInfo.processInfo.systemUptime
    }
    /// For tests: the clock that `frame` uses.
    func rollFrom(_ now: TimeInterval) { rolledAt = now }

    private func spot(_ p: CGPoint) -> CGPoint { crosses && (touchHolds || mouseButtons != 0) ? viewport.unclamped(p) : viewport.normalized(p) }

    private func point(to n: CGPoint) {
        pointer.set(n)
        hasPointed = true
        send(.move(x: Float(n.x), y: Float(n.y)))
        onLayout()
    }

    private func sendPointer() {
        hasPointed = true
        send(.move(x: Float(pointer.position.x), y: Float(pointer.position.y)))
        onLayout()
    }

    // MARK: The Pencil as a pen (§3.10)

    /// It touches the screen. false: it is a mouse or a finger here, for `began`.
    public func penBegan(_ id: Int, _ p: Pencil) -> Bool {
        guard takesPen else {
            penLeft()
            return false
        }
        guard penTouch == nil else { return true }
        // The hand that holds it may have been there first.
        cancelled()
        penTouch = id
        pen(p, touches: true)
        return true
    }

    /// false: that touch isn't a pen's.
    public func penMoved(_ id: Int, _ p: Pencil) -> Bool {
        guard id == penTouch else { return false }
        pen(p, touches: true)
        return true
    }

    public func penEnded(_ id: Int, _ p: Pencil) -> Bool {
        guard id == penTouch else { return false }
        pen(p, touches: false)
        // Whether it is still over the screen, only some of them can tell: `penHovers` then follows.
        penLeft()
        keyUsed()
        return true
    }

    /// The system took the touch.
    public func penCancelled(_ id: Int) -> Bool {
        guard id == penTouch else { return false }
        penLeft()
        return true
    }

    /// It is over the screen without touching it.
    public func penHovers(_ p: Pencil) {
        guard penTouch == nil else { return }
        if takesPen { return pen(p, touches: false) }
        penLeft()
        hover(p.point)
    }

    /// It went away from over the screen.
    public func penHoverEnded() { if penTouch == nil { penLeft() } }

    private func penLeft() {
        penTouch = nil
        guard penIsNear else { return }
        penIsNear = false
        send(.penLeft)
    }

    private func pen(_ p: Pencil, touches: Bool) {
        let n = viewport.normalized(p.point)
        penIsNear = true
        (pointerIsUnderFinger, hasPointed) = (touches, true)
        pointer.set(n)
        send(.pen(p.state(at: n, touches: touches)))
        onLayout()
    }

    // MARK: A mouse or trackpad on the iPad, and a hovering Pencil where it is no pen

    public func hover(_ p: CGPoint) {
        pointerIsUnderFinger = false
        // A hardware pointer stops at the glass. Reveal the hidden sides as it nears either edge,
        // then map its position against the moved picture, just as a tap would.
        if !isRemote, viewport.isStart, viewport.canFillHeight, viewport.isZoomed {
            let b = viewport.bounds, r = viewport.rect
            let margin = min(64, b.width / 4)
            let extra = r.width - b.width
            let left = max(0, p.x - b.minX) / margin * extra
            let right = max(0, b.maxX - p.x) / margin * extra
            if b.minX - r.minX > left { change { $0.pan(dx: b.minX - r.minX - left, dy: 0) } }
            else if r.maxX - b.maxX > right { change { $0.pan(dx: b.maxX - r.maxX + right, dy: 0) } }
        }
        guard isRemote else { return point(to: spot(p)) }
        // This screen stands for the whole monitor, so the mouse reaches every corner there.
        let b = viewport.bounds
        guard b.width > 0, b.height > 0 else { return }
        point(to: CGPoint(x: (p.x - b.minX) / b.width, y: (p.y - b.minY) / b.height))
    }

    /// `mask`: `UIEvent.buttonMask`, 0 when all are up.
    public func mouse(buttons mask: Int) {
        for c in MouseButtons.changes(from: mouseButtons, to: mask) {
            send(.button(c.button, down: c.down))
            if !c.down { keyUsed() }
        }
        mouseButtons = mask
    }

    public func wheel(dx: Double, dy: Double, precise: Bool) { send(.scroll(dx: dx, dy: dy, precise: precise)) }

    public func captured(dx: Double, dy: Double) { send(.delta(dx: dx, dy: dy)) }

    // MARK: Keys

    public func tapModifier(_ m: ModifierLatch.Modifier) {
        sendLatchChanges(latch.tap(m))
    }

    /// Closing the row lets go of its keys, including locked ones. Physical keys stay down.
    public func releaseModifiers() {
        sendLatchChanges(latch.releaseAll())
    }

    public func press(_ strokes: [KeyStroke]) {
        // A temporary Shift for "?" or Ctrl for a shortcut mustn't lift a key the user is holding.
        for s in strokes where !latched(s.usage) && !modifiers.hardware.values.contains(s.usage) {
            send(.key(s.usage, down: s.down))
        }
        keyUsed()
    }

    private func latched(_ usage: UInt16) -> Bool {
        guard let m = ModifierLatch.Modifier(rawValue: usage) else { return false }
        return latch[m] != .off
    }

    /// The host drops text under Ctrl, Alt or Cmd. Either side of a physical keyboard counts.
    private func held(_ m: ModifierLatch.Modifier) -> Bool {
        latch[m] != .off || modifiers.hardware.values.contains(m.rawValue) || modifiers.hardware.values.contains(m.rawValue + 4)
    }

    /// Types text from the keyboard on the screen. Returns the characters that couldn't be typed.
    public func type(_ text: String) -> [Character] {
        var missing: [Character] = [], typed = ""
        func flush() {
            guard !typed.isEmpty else { return }
            send(.text(typed))
            typed = ""
        }
        for c in text {
            // One insertion can contain a shortcut followed by ordinary text in any language.
            if takesText, !held(.control), !held(.option), !held(.command), c.unicodeScalars.allSatisfy(InputText.allows),
               !held(.shift) || TypedText.strokes(for: c) == nil {
                typed.append(c)
                if latch[.shift] == .once { flush(); keyUsed() }
                continue
            }
            flush()
            guard let s = TypedText.strokes(for: c) else { missing.append(c); continue }
            press(s)
        }
        flush()
        return missing
    }

    /// A key of a real keyboard.
    public func hardwareKey(_ usage: UInt16, down: Bool, _ now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        if down {
            // Repeats come from frame(), never from a second begin or a lock key.
            guard modifiers.hardware[usage] == nil else { return }
            if usage < 0xE0, ![Key.capsLock, Key.scrollLock, Key.numLock].contains(usage) {
                modifiers.repeating = (usage, now + Self.repeatAfter)
            }
            let u = HardwareKeys.usage(usage, host: host, remap: remap)
            modifiers.hardware[usage] = u
            if !latched(u) { send(.key(u, down: true)) }
        } else {
            // Ignore late releases after losing focus. They don't consume a newly latched key.
            guard let u = modifiers.hardware.removeValue(forKey: usage) else { return }
            if modifiers.repeating?.key == usage { modifiers.repeating = nil }
            if !latched(u) { send(.key(u, down: false)) }
            if usage < 0xE0 { keyUsed() }
        }
    }

    /// A disconnected keyboard won't send key-up events. Leave the mouse and the row alone.
    public func releaseHardwareKeys() {
        for u in HardwareKeys.ordered(Array(modifiers.hardware.keys), down: false) { hardwareKey(u, down: false) }
    }

    /// Nothing stays down: the session lost the keyboard, a panel opened, the app left the screen.
    public func releaseAll() {
        rolling = nil
        _ = touch.cancel()
        aim(0)
        stay()
        modifiers.hardware = [:]
        modifiers.repeating = nil
        mouseButtons = 0
        touchHolds = false
        _ = latch.releaseAll()
        send(.releaseAll)
    }

    private func keyUsed() {
        sendLatchChanges(latch.used())
    }

    private func sendLatchChanges(_ changes: [KeyStroke]) {
        for s in changes where !modifiers.hardware.values.contains(s.usage) { send(.key(s.usage, down: s.down)) }
    }
}
