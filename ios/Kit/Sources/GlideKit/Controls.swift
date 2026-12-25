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
    case releaseAll
}

/// Touches, keys and the zoom of one session on the screen. Main thread.
public final class SessionControls {
    public private(set) var viewport = Viewport()
    public private(set) var pointer = RemotePointer()
    public private(set) var latch = ModifierLatch()
    public private(set) var touch: TouchEngine
    /// The other computer's system: names, and whether ⌘ and ⌃ change places.
    public var host = HostType.unknown
    /// The host takes characters (`InputCaps.text`), not only keys of a US keyboard.
    public var takesText = false
    public var remap = true
    /// Whether the picture is on another screen: then this one is only a trackpad, without zoom.
    public var isRemote = false { didSet { touch.zoomed = !isRemote && viewport.overflows } }

    public var send: (LinkInput) -> Void = { _ in }
    /// The picture has to be drawn at another place, or the pointer.
    public var onLayout: () -> Void = {}
    public var onLatch: () -> Void = {}
    public var onKeyboard: () -> Void = {}
    public var onHold: () -> Void = {}

    private enum Rolling { case scroll(Fling), pan(Fling) }
    private var rolling: Rolling?
    private var rolledAt: TimeInterval = 0
    /// Whether a touch last put the pointer where it is: then it isn't drawn.
    public private(set) var pointerIsUnderFinger = false
    private var hardwareKeys: [UInt16: UInt16] = [:]
    /// The key that is held on a real keyboard: iOS doesn't repeat it, and neither does the other computer.
    private var held: (key: UInt16, next: TimeInterval)?
    static let repeatAfter = 0.4, repeatEvery = 0.045
    private var mouseButtons = 0
    /// This device has moved the pointer.
    private var hasPointed = false

    public init(mode: TouchMode) { touch = TouchEngine(mode: mode) }

    public var mode: TouchMode { touch.mode }
    public func setMode(_ m: TouchMode) {
        perform(touch.cancel())
        touch.mode = m
        pointerIsUnderFinger = m == .direct
        isAiming = false
        onLayout()
    }

    // MARK: Layout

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
    public func toggleZoom() { change { $0.toggleZoom(at: mode != .direct ? $0.point(pointer.position) : CGPoint(x: $0.bounds.midX, y: $0.bounds.midY)) } }
    public func zoom(by k: CGFloat, at p: CGPoint) { change { $0.zoom(by: k, at: p) } }

    private func change(_ body: (inout Viewport) -> Void) {
        let old = viewport
        body(&viewport)
        touch.zoomed = !isRemote && viewport.overflows
        if viewport != old { onLayout() }
    }

    // MARK: Touches

    public func began(_ t: [TouchEngine.Touch], _ now: TimeInterval) { perform(touch.began(t, now)); aim(now) }
    public func moved(_ t: [TouchEngine.Touch], _ now: TimeInterval) { perform(touch.moved(t, now)); aim(now) }
    public func ended(_ ids: [Int], _ now: TimeInterval) { perform(touch.ended(ids, now)); aim(now) }
    public func cancelled() { perform(touch.cancel()); rolling = nil; aim(0) }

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
        if let h = held, now >= h.next, let u = hardwareKeys[h.key] {
            held = (h.key, now + Self.repeatEvery)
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

    public var needsFrames: Bool { rolling != nil || touch.deadline != nil || held != nil || isAiming }

    private func perform(_ actions: [TouchAction]) {
        for a in actions {
            switch a {
            case let .pointTo(p):
                guard !isRemote else { break }
                pointerIsUnderFinger = mode != .pointer
                point(to: viewport.normalized(p))
            case let .moveBy(dx, dy, seconds):
                pointerIsUnderFinger = false
                pointer.move(dx: dx, dy: dy, seconds: seconds, in: viewport.rect)
                if !isRemote { change { $0.reveal(pointer.position) } }
                sendPointer()
            case let .button(b, down):
                // The pointer may never have moved: say where the click is.
                if mode != .direct, down { sendPointer() }
                send(.button(b, down: down))
                if !down { keyUsed() }
            case let .scroll(dx, dy): send(.scroll(dx: Double(dx), dy: Double(dy), precise: true))
            case let .pan(dx, dy): if !isRemote { change { $0.pan(dx: dx, dy: dy) } }
            case let .zoom(k, at):
                guard !isRemote else { break }
                change { $0.zoom(by: k, at: mode == .trackpad ? $0.point(pointer.position) : at) }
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

    private func point(to n: CGPoint) {
        pointer.set(n)
        sendPointer()
    }

    private func sendPointer() {
        hasPointed = true
        send(.move(x: Float(pointer.position.x), y: Float(pointer.position.y)))
        onLayout()
    }

    // MARK: A mouse or trackpad on the iPad, and a hovering Pencil

    public func hover(_ p: CGPoint) {
        guard !isRemote else { return }
        pointerIsUnderFinger = false
        point(to: viewport.normalized(p))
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
        send(latch.tap(m))
        onLatch()
    }

    public func press(_ strokes: [KeyStroke]) {
        send(strokes)
        keyUsed()
    }

    /// Types text from the keyboard on the screen. Returns the characters that couldn't be typed.
    public func type(_ text: String) -> [Character] {
        // With Ctrl, Alt or Cmd held it is a shortcut, and those are keys.
        let asText = takesText && [.control, .option, .command].allSatisfy { latch[$0] == .off }
        var missing: [Character] = [], typed = ""
        func flush() {
            guard !typed.isEmpty else { return }
            send(.text(typed))
            typed = ""
            keyUsed()
        }
        for c in text {
            let isText = asText && c.unicodeScalars.allSatisfy(InputText.allows)
            // Shift from the key row belongs to the next key.
            if isText, latch[.shift] == .off || TypedText.strokes(for: c) == nil { typed.append(c); continue }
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
            if usage < 0xE0, usage != Key.capsLock { held = (usage, now + Self.repeatAfter) }
            let u = HardwareKeys.usage(usage, host: host, remap: remap)
            hardwareKeys[usage] = u
            send(.key(u, down: true))
        } else {
            if held?.key == usage { held = nil }
            // The one that went down, whatever was changed in between.
            send(.key(hardwareKeys.removeValue(forKey: usage) ?? HardwareKeys.usage(usage, host: host, remap: remap), down: false))
            if usage < 0xE0 { keyUsed() }
        }
    }

    /// Nothing stays down: the session lost the keyboard, a panel opened, the app left the screen.
    public func releaseAll() {
        rolling = nil
        _ = touch.cancel()
        aim(0)
        hardwareKeys = [:]
        held = nil
        mouseButtons = 0
        if !latch.releaseAll().isEmpty { onLatch() }
        send(.releaseAll)
    }

    private func keyUsed() {
        let up = latch.used()
        guard !up.isEmpty else { return }
        send(up)
        onLatch()
    }

    private func send(_ strokes: [KeyStroke]) { for s in strokes { send(.key(s.usage, down: s.down)) } }
}
