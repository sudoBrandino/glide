import AppKit
import Carbon
import CoreGraphics
import GlideCore

/// Injects remote mouse/keyboard input as CGEvents. Every method must run on `queue`.
final class InputInjector {
    /// The serial queue all input runs on (Session dispatches onto it; the scroll-gesture timer
    /// fires on it too).
    let queue = DispatchQueue(label: "glide.input", qos: .userInteractive)
    private let source = CGEventSource(stateID: .hidSystemState)
    /// The display being captured (Session sets it on every VideoConfig); nil or offline -> ActiveDisplay.
    private var displayID: CGDirectDisplayID?
    /// Cached bounds of the active display; refreshed on `setDisplay` and display configuration changes.
    private var cachedBounds: CGRect?
    /// The display the pointer was last moved on, if it isn't that one (§13), and the bounds of such
    /// displays, cached as well.
    private var pointerDisplay: CGDirectDisplayID?
    private var otherBounds: [CGDirectDisplayID: CGRect] = [:]
    private var heldButtons = Set<UInt8>()
    private var heldKeys = Set<UInt16>()      // mac key codes
    private var heldSystemKeys = Set<Int32>()  // NX key types (media keys)
    private var flags: CGEventFlags = []
    private var capsOn = false
    /// The viewer sends its Caps Lock state (§3.6 LockState): Caps Lock follows it, not key presses.
    private var locksFromViewer = false
    /// Where the last injected event put the pointer (nil: ask the window server).
    private var lastPos: CGPoint?
    private var clicks = ClickCounter(interval: NSEvent.doubleClickInterval)
    private var deltas = DeltaAccumulator()
    private var scroller = ScrollConverter()
    private var scrollTimer: DispatchSourceTimer?
    private var hostPen = HostPen()
    /// The display the pen is on, if it isn't the main stream's (§13).
    private var penDisplay: CGDirectDisplayID?
    private var penTimer: DispatchSourceTimer?
    /// GLIDE_KEYBOARD_TYPE=ansi|iso|jis: present injected keys as that keyboard type instead of
    /// the Mac's current one (decides the ISO key swap, see HIDKeymap).
    private var iso: Bool?
    /// Set by the final `releaseAll` (session ended, host quitting): later input is ignored, so
    /// nothing can be pressed again after everything was let go.
    private var closed = false

    /// Every live injector (weak), so shutdown can release what each session holds.
    private static let liveLock = NSLock()
    private static let live = NSHashTable<InputInjector>.weakObjects()
    /// Marks each injector's `queue` with that injector, so `releaseEverywhere` can tell when it
    /// runs on one (and must release that one inline rather than wait for its own queue).
    private static let queueKey = DispatchSpecificKey<ObjectIdentifier>()

    init() {
        source?.localEventsSuppressionInterval = 0
        switch ProcessInfo.processInfo.environment["GLIDE_KEYBOARD_TYPE"]?.lowercased() {
        case "ansi": source?.keyboardType = 40; iso = false
        case "iso": source?.keyboardType = 41; iso = true
        case "jis": source?.keyboardType = 42; iso = false
        default: iso = nil
        }
        // Tuning without a rebuild: GLIDE_SCROLL_LINES (lines per wheel notch, default 3) and
        // GLIDE_SCROLL_PIXELS (pixels per notch of touchpad / hi-res scrolling, default 48).
        let env = ProcessInfo.processInfo.environment
        if let v = env["GLIDE_SCROLL_LINES"].flatMap(Double.init), v > 0, v <= 50 { scroller.linesPerNotch = v }
        if let v = env["GLIDE_SCROLL_PIXELS"].flatMap(Double.init), v > 0, v <= 1000 { scroller.pixelsPerNotch = v }
        queue.setSpecific(key: Self.queueKey, value: ObjectIdentifier(self))
        Self.liveLock.withLock { Self.live.add(self) }
    }

    /// Host shutdown: runs the final `releaseAll` on every live injector, each on its own queue,
    /// waiting at most `timeout` in all. Never deadlocks: an injector whose queue is the calling
    /// one is released inline, and the wait is bounded. Returns false if some didn't finish.
    static func releaseEverywhere(timeout: TimeInterval) -> Bool {
        let all = liveLock.withLock { live.allObjects }
        let current = DispatchQueue.getSpecific(key: queueKey)
        let group = DispatchGroup()
        for injector in all {
            if current == ObjectIdentifier(injector) { injector.releaseAll(final: true); continue }
            group.enter()
            injector.queue.async { injector.releaseAll(final: true); group.leave() }
        }
        return group.wait(timeout: .now() + timeout) == .success
    }

    func setViewerKeyboardType(_ type: UInt32?) {
        guard iso == nil, let type else { return } // explicit host override takes precedence
        source?.keyboardType = type
        iso = type == 41
    }

    func setDisplay(_ id: CGDirectDisplayID) {
        // The last position belongs to the old display's rectangle; relative motion would continue
        // from there (off the new display, or clamped to its edge).
        if displayID != id {
            leave(nil)  // its contact belongs to the old display, too
            pointerDisplay = nil
            lastPos = nil
        }
        displayID = id
        refreshDisplayBounds()
    }

    /// Refreshes the cached display bounds on `queue` (called on `setDisplay` and display changes).
    func refreshDisplayBounds() {
        let id = displayID.flatMap { ActiveDisplay.isOnline($0) ? $0 : nil } ?? ActiveDisplay.current()
        let b = CGDisplayBounds(id)
        // The pen's display is another one now, or in another place: lifted while the old place is known.
        if let p = penDisplay {
            if !ActiveDisplay.isOnline(p) || otherBounds[p].map({ $0 != CGDisplayBounds(p) }) ?? false { leave(p) }
        } else if cachedBounds != nil, cachedBounds != b {
            leave(nil)
        }
        if cachedBounds != b || pointerDisplay != nil { lastPos = nil }
        cachedBounds = b
        otherBounds = [:]
        if let p = pointerDisplay, !ActiveDisplay.isOnline(p) { pointerDisplay = nil }
    }

    private var bounds: CGRect {
        if let b = cachedBounds { return b }
        refreshDisplayBounds()
        return cachedBounds!
    }

    /// Of the display the pointer was last moved on.
    private var pointerBounds: CGRect { bounds(of: pointerDisplay) }

    /// nil: the main stream's display.
    private func bounds(of display: CGDirectDisplayID?) -> CGRect {
        guard let id = display else { return bounds }
        if let b = otherBounds[id] { return b }
        let b = CGDisplayBounds(id)
        otherBounds[id] = b
        return b
    }

    private var currentPos: CGPoint {
        if let p = lastPos { return p }
        return CGEvent(source: nil)?.location ?? CGPoint(x: pointerBounds.midX, y: pointerBounds.midY)
    }

    private func post(_ e: CGEvent?) {
        guard let e else { return }
        e.flags = flags.union(e.flags)
        e.post(tap: .cghidEventTap)
    }

    // MARK: Mouse

    /// `display`: another one than the main stream's (§13).
    func mouseMove(x: Float, y: Float, on display: CGDirectDisplayID? = nil) {
        guard !closed else { return }
        pointerDisplay = display
        let p = PointerMapping.point(x: x, y: y, in: pointerBounds)
        let from = currentPos
        movePointer(to: p, dx: Double(p.x - from.x), dy: Double(p.y - from.y))
    }

    /// §3.6 relative motion (pointer-lock mode): the pointer moves by the raw counts (clamped to the
    /// display) while the event's delta carries the full motion, so games keep turning at the edge.
    func mouseDelta(dx: Int16, dy: Int16) {
        guard !closed else { return }
        let p = PointerMapping.offset(currentPos, dx: CGFloat(dx), dy: CGFloat(dy), in: pointerBounds)
        movePointer(to: p, dx: Double(dx), dy: Double(dy))
    }

    private func movePointer(to p: CGPoint, dx: Double, dy: Double) {
        lastPos = p
        let type: CGEventType, button: CGMouseButton, held: UInt8?
        if heldButtons.contains(0) { (type, button, held) = (.leftMouseDragged, .left, 0) }
        else if heldButtons.contains(1) { (type, button, held) = (.rightMouseDragged, .right, 1) }
        else if let b = heldButtons.min() { (type, button, held) = (.otherMouseDragged, Self.cgButton(b), b) }
        else { (type, button, held) = (.mouseMoved, .left, nil) }
        guard let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: button) else { return }
        // Synthesized events carry no delta unless we set it; apps that read deltas (3D views,
        // games, some sliders) otherwise see the pointer jump without moving.
        let d = deltas.add(dx: dx, dy: dy)
        e.setIntegerValueField(.mouseEventDeltaX, value: d.dx)
        e.setIntegerValueField(.mouseEventDeltaY, value: d.dy)
        if let b = held {
            e.setIntegerValueField(.mouseEventClickState, value: clicks.count(button: b))
            if b >= 2 { e.setIntegerValueField(.mouseEventButtonNumber, value: Int64(b)) }
        }
        post(e)
    }

    private static func cgButton(_ b: UInt8) -> CGMouseButton {
        CGMouseButton(rawValue: UInt32(b)) ?? .center  // 3 back / 4 forward: .center + button number
    }

    func mouseButton(_ button: UInt8, down: Bool) {
        guard !closed else { return }
        let cgButton: CGMouseButton
        let type: CGEventType
        switch button {
        case 0: cgButton = .left; type = down ? .leftMouseDown : .leftMouseUp
        case 1: cgButton = .right; type = down ? .rightMouseDown : .rightMouseUp
        default: cgButton = Self.cgButton(button); type = down ? .otherMouseDown : .otherMouseUp
        }
        if !down && !heldButtons.contains(button) { return }  // up without a down (e.g. after ReleaseAll)
        let pos = currentPos
        let count: Int64
        if down {
            clicks.interval = NSEvent.doubleClickInterval
            count = clicks.down(button: button, at: pos, time: ProcessInfo.processInfo.systemUptime)
            heldButtons.insert(button)
        } else {
            count = clicks.count(button: button)
            heldButtons.remove(button)
        }
        let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: pos, mouseButton: cgButton)
        e?.setIntegerValueField(.mouseEventClickState, value: count)
        if button >= 2 { e?.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button)) }
        post(e)
    }

    /// Legacy MouseWheel (0x12): the source is inferred from the deltas.
    func wheel(dx: Float, dy: Float) {
        guard !closed else { return }
        scroll(precise: scroller.inferPrecise(dx: dx, dy: dy), dx: dx, dy: dy)
    }

    /// §3.6 Scroll.
    func scroll(precise: Bool, dx: Float, dy: Float) {
        guard !closed else { return }
        for o in scroller.scroll(precise: precise, dx: dx, dy: dy, now: ProcessInfo.processInfo.systemUptime) { postScroll(o) }
        if scroller.inGesture { armScrollTimer() }
    }

    private func armScrollTimer() {
        guard scrollTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + scroller.gestureTimeout / 2, repeating: scroller.gestureTimeout / 2)
        t.setEventHandler { [weak self] in
            guard let self else { return }
            if let o = self.scroller.tick(now: ProcessInfo.processInfo.systemUptime) { self.postScroll(o) }
            if !self.scroller.inGesture { self.scrollTimer?.cancel(); self.scrollTimer = nil }
        }
        scrollTimer = t
        t.resume()
    }

    private func endScrollGesture() {
        if let o = scroller.end() { postScroll(o) }
        scrollTimer?.cancel()
        scrollTimer = nil
    }

    private func postScroll(_ o: ScrollConverter.Output) {
        switch o {
        case let .lines(w1, w2):
            post(CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2, wheel1: w1, wheel2: w2, wheel3: 0))
        case let .pixels(w1, w2, phase):
            let e = CGEvent(scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2, wheel1: w1, wheel2: w2, wheel3: 0)
            e?.setIntegerValueField(.scrollWheelEventScrollPhase, value: phase.rawValue)
            e?.setIntegerValueField(.scrollWheelEventMomentumPhase, value: 0)
            post(e)
        }
    }

    // MARK: Pen (§3.10)

    /// The driver of a tablet makes mouse events that also say what the pen does, and one event when it comes near
    /// and one when it leaves. So does this: programs without a use for a pen see a mouse.
    /// `display`: another one than the main stream's (§13).
    func pen(_ p: PenState, on display: CGDirectDisplayID? = nil) {
        guard !closed else { return }
        switch hostPen.place(p, is: penDisplay, new: display) {
        case .overtaken: return
        case .elsewhere: liftPen()
        case .here: break
        }
        penDisplay = display
        post(hostPen.pen(p, at: ProcessInfo.processInfo.systemUptime))
        guard hostPen.inRange else { liftPen(); return }
        guard penTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.25, repeating: 0.25)
        t.setEventHandler { [weak self] in
            guard let self else { return }
            self.post(self.hostPen.expire(at: ProcessInfo.processInfo.systemUptime))
            if !self.hostPen.inRange { self.liftPen() }
        }
        penTimer = t
        t.resume()
    }

    /// This display isn't sent any more, or is about to have another place. nil: the main stream's.
    func leave(_ display: CGDirectDisplayID?) {
        if penDisplay == display { liftPen() }
        // Relative movement stays on the display the pointer was moved on last.
        if display != nil, pointerDisplay == display { pointerDisplay = nil }
    }

    private func liftPen() {
        post(hostPen.lift())
        penTimer?.cancel()
        penTimer = nil
    }

    /// Any number that no real tablet has: it ties the events of the pen together.
    private static let penDevice: Int64 = 0x474C

    private func post(_ steps: [HostPen.Step]) {
        for s in steps {
            switch s {
            case let .near(eraser): Self.proximity(entering: true, eraser: eraser, at: currentPos, source)?.post(tap: .cghidEventTap)
            case let .away(eraser): Self.proximity(entering: false, eraser: eraser, at: currentPos, source)?.post(tap: .cghidEventTap)
            case let .hovers(p): postPen(p, .mouseMoved, nil)
            case let .down(p, b):
                clicks.interval = NSEvent.doubleClickInterval
                _ = clicks.down(button: b, at: PointerMapping.point(x: p.x, y: p.y, in: bounds(of: penDisplay)), time: ProcessInfo.processInfo.systemUptime)
                postPen(p, b == 0 ? .leftMouseDown : b == 1 ? .rightMouseDown : .otherMouseDown, b)
            case let .dragged(p, b): postPen(p, b == 0 ? .leftMouseDragged : b == 1 ? .rightMouseDragged : .otherMouseDragged, b)
            case let .up(p, b): postPen(p, b == 0 ? .leftMouseUp : b == 1 ? .rightMouseUp : .otherMouseUp, b)
            }
        }
    }

    private func postPen(_ p: PenState, _ type: CGEventType, _ button: UInt8?) {
        pointerDisplay = penDisplay
        let at = PointerMapping.point(x: p.x, y: p.y, in: pointerBounds), from = currentPos
        lastPos = at
        guard let e = Self.penEvent(p, type, button, at: at, source) else { return }
        let d = deltas.add(dx: at.x - from.x, dy: at.y - from.y)
        e.setIntegerValueField(.mouseEventDeltaX, value: d.dx)
        e.setIntegerValueField(.mouseEventDeltaY, value: d.dy)
        if let button {
            e.setIntegerValueField(.mouseEventClickState, value: clicks.count(button: button))
            if button >= 2 { e.setIntegerValueField(.mouseEventButtonNumber, value: Int64(button)) }
        }
        post(e)
    }

    /// A mouse event with what the pen says.
    static func penEvent(_ p: PenState, _ type: CGEventType, _ button: UInt8?, at: CGPoint, _ source: CGEventSource?) -> CGEvent? {
        guard let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: at, mouseButton: cgButton(button ?? 0)) else { return nil }
        let pressure = Double(p.pressure) / 65535
        e.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletPoint.rawValue))
        e.setDoubleValueField(.mouseEventPressure, value: pressure)
        e.setIntegerValueField(.tabletEventDeviceID, value: penDevice)
        e.setIntegerValueField(.tabletEventPointX, value: Int64(p.x * 65535))
        e.setIntegerValueField(.tabletEventPointY, value: Int64(p.y * 65535))
        // As NSEvent.ButtonMask: the tip, the lower and the upper barrel button.
        let buttons: Int64 = (p.touches ? 1 : 0) | (p.flags.contains(.barrel) ? 2 : 0) | (p.flags.contains(.barrel2) ? 4 : 0)
        e.setIntegerValueField(.tabletEventPointButtons, value: buttons)
        e.setDoubleValueField(.tabletEventPointPressure, value: pressure)
        // Up is positive here.
        e.setDoubleValueField(.tabletEventTiltX, value: Double(p.tiltX) / 90)
        e.setDoubleValueField(.tabletEventTiltY, value: Double(p.tiltY) / -90)
        e.setDoubleValueField(.tabletEventRotation, value: p.rotation == PenState.noRotation ? 0 : Double(p.rotation))
        return e
    }

    static func proximity(entering: Bool, eraser: Bool, at: CGPoint, _ source: CGEventSource?) -> CGEvent? {
        guard let e = CGEvent(source: source) else { return nil }
        e.type = .tabletProximity
        e.location = at
        // Buttons, tilt, pressure and rotation (NX_TABLET_CAPABILITY_…MASK), besides the position and the numbers.
        e.setIntegerValueField(.tabletProximityEventCapabilityMask, value: 0x7 | 0x40 | 0x80 | 0x100 | 0x400 | 0x2000)
        e.setIntegerValueField(.tabletProximityEventDeviceID, value: penDevice)
        e.setIntegerValueField(.tabletProximityEventPointerID, value: eraser ? 2 : 1)
        e.setIntegerValueField(.tabletProximityEventSystemTabletID, value: 1)
        e.setIntegerValueField(.tabletProximityEventPointerType, value: Int64(eraser ? NSEvent.PointingDeviceType.eraser.rawValue : NSEvent.PointingDeviceType.pen.rawValue))
        // "An ordinary pen": what programs that look at the maker's own numbers expect.
        e.setIntegerValueField(.tabletProximityEventVendorPointerType, value: eraser ? 0x080A : 0x0802)
        e.setIntegerValueField(.tabletProximityEventEnterProximity, value: entering ? 1 : 0)
        return e
    }

    // MARK: Keyboard

    private func flag(for m: HIDKeymap.Modifier) -> CGEventFlags {
        switch m {
        case .shift: return .maskShift
        case .control: return .maskControl
        case .option: return .maskAlternate
        case .command: return .maskCommand
        case .capsLock: return .maskAlphaShift
        }
    }

    private func recomputeFlags() {
        var f: CGEventFlags = capsOn ? .maskAlphaShift : []
        for k in heldKeys {
            guard let m = HIDKeymap.modifier(forMacKeyCode: k), m != .capsLock else { continue }
            f.insert(flag(for: m))
            let side: Int32
            switch Int(k) {
            case kVK_Shift: side = NX_DEVICELSHIFTKEYMASK
            case kVK_RightShift: side = NX_DEVICERSHIFTKEYMASK
            case kVK_Control: side = NX_DEVICELCTLKEYMASK
            case kVK_RightControl: side = NX_DEVICERCTLKEYMASK
            case kVK_Option: side = NX_DEVICELALTKEYMASK
            case kVK_RightOption: side = NX_DEVICERALTKEYMASK
            case kVK_Command: side = NX_DEVICELCMDKEYMASK
            case kVK_RightCommand: side = NX_DEVICERCMDKEYMASK
            default: continue
            }
            f.insert(CGEventFlags(rawValue: UInt64(side)))
        }
        flags = f
    }

    private var isISO: Bool {
        if let iso { return iso }
        let type = source?.keyboardType ?? UInt32(LMGetKbdType())
        return KBGetLayoutType(Int16(truncatingIfNeeded: type)) == OSType(kKeyboardISO)
    }

    func key(usage: UInt16, down: Bool) {
        guard !closed else { return }
        if let sys = HIDKeymap.systemKey(forKeyboardUsage: usage) { systemKey(sys, down: down); return }
        guard let code = HIDKeymap.macKeyCode(forUsage: usage, iso: isISO) else { return }
        // A down for a key that's already held is the viewer's autorepeat. The Mac doesn't repeat
        // injected keys itself, so the viewer's typematic repeat is the only one.
        let isRepeat = down && heldKeys.contains(code)
        if !down && !heldKeys.contains(code) { return }  // up without a down (e.g. after ReleaseAll)
        if down { heldKeys.insert(code) } else { heldKeys.remove(code) }
        if let m = HIDKeymap.modifier(forMacKeyCode: code) {
            if isRepeat { return }  // modifiers don't repeat
            if m == .capsLock, down, !locksFromViewer { capsOn.toggle() }
            recomputeFlags()
            postFlagsChanged(code)
            return
        }
        let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
        e?.flags = flags
        if isRepeat { e?.setIntegerValueField(.keyboardEventAutorepeat, value: 1) }
        e?.post(tap: .cghidEventTap)
    }

    private func postFlagsChanged(_ code: UInt16) {
        let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true)
        e?.type = .flagsChanged
        e?.flags = flags
        e?.post(tap: .cghidEventTap)
    }

    /// §3.6 KeyExtra.
    func keyExtra(_ k: KeyExtra) {
        guard !closed else { return }
        switch k {
        case let .lockState(l):
            locksFromViewer = true
            let on = l & KeyExtra.capsLock != 0
            guard on != capsOn else { return }
            capsOn = on
            recomputeFlags()
            postFlagsChanged(0x39)  // kVK_CapsLock
        case let .consumerKey(usage, down):
            if let sys = HIDKeymap.systemKey(forConsumerUsage: usage) { systemKey(sys, down: down) }
        case let .text(t):
            type(t)
        case .unknown:
            break
        }
    }

    /// Types characters, whatever this Mac's keyboard layout. Never logged.
    private func type(_ t: InputText) {
        // With one of these held it would be a shortcut (§3.6).
        guard flags.isDisjoint(with: [.maskControl, .maskAlternate, .maskCommand]) else { return }
        for part in TextInput.events(t.string) {
            for down in [true, false] {
                let e = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down)
                e?.flags = []  // the text says what is meant: neither Shift nor Caps Lock changes it
                e?.keyboardSetUnicodeString(stringLength: part.count, unicodeString: part)
                e?.post(tap: .cghidEventTap)
            }
        }
    }

    /// Media keys as system-defined events (what the Mac's own keyboard produces for them).
    private func systemKey(_ k: HIDKeymap.SystemKey, down: Bool) {
        let isRepeat = down && heldSystemKeys.contains(k.rawValue)
        if !down && !heldSystemKeys.contains(k.rawValue) { return }
        if down { heldSystemKeys.insert(k.rawValue) } else { heldSystemKeys.remove(k.rawValue) }
        let state = down ? 0xA : 0xB
        let data1 = (Int(k.rawValue) << 16) | (state << 8) | (isRepeat ? 1 : 0)
        let ev = NSEvent.otherEvent(with: .systemDefined, location: .zero, modifierFlags: NSEvent.ModifierFlags(rawValue: UInt(state) << 8),
                                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil,
                                    subtype: 8, data1: data1, data2: -1)
        ev?.cgEvent?.post(tap: .cghidEventTap)
    }

    /// The order `releaseAll` lets go of held keys: ordinary keys first (their key-ups still carry
    /// the modifiers they were pressed with), then modifiers; each group by key code.
    static func releaseOrder(_ keys: Set<UInt16>) -> [UInt16] {
        keys.sorted { a, b in
            let (ma, mb) = (HIDKeymap.modifier(forMacKeyCode: a) != nil, HIDKeymap.modifier(forMacKeyCode: b) != nil)
            return ma != mb ? mb : a < b
        }
    }

    /// Lets go of every held button, media key and key (ReleaseAll). `final` (the session ended or
    /// the host is quitting) also turns injected Caps Lock off, so the Mac isn't left typing
    /// capitals, and ignores any later input.
    func releaseAll(final: Bool = false) {
        endScrollGesture()
        // Drop fractional wheel movement without changing the configured notch sizes.
        var fresh = ScrollConverter()
        fresh.linesPerNotch = scroller.linesPerNotch
        fresh.pixelsPerNotch = scroller.pixelsPerNotch
        scroller = fresh
        liftPen()
        for b in heldButtons.sorted() { mouseButton(b, down: false) }
        // The next capture starts a new click sequence, with no fractional motion left over.
        clicks.reset()
        deltas.reset()
        for k in heldSystemKeys.sorted() { if let s = HIDKeymap.SystemKey(rawValue: k) { systemKey(s, down: false) } }
        // Before the key-ups, so a held Caps Lock key's flagsChanged doesn't post it on again.
        let capsOff = final && capsOn
        if capsOff { capsOn = false }
        for k in Self.releaseOrder(heldKeys) {
            heldKeys.remove(k)
            recomputeFlags()
            let e = CGEvent(keyboardEventSource: source, virtualKey: k, keyDown: false)
            if HIDKeymap.modifier(forMacKeyCode: k) != nil { e?.type = .flagsChanged }
            e?.flags = flags
            e?.post(tap: .cghidEventTap)
        }
        heldKeys.removeAll()
        recomputeFlags()
        if capsOff { postFlagsChanged(0x39) }  // kVK_CapsLock, with Caps Lock clear
        if final { closed = true }
    }
}
