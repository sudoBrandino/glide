import AppKit
import ApplicationServices
import Carbon
import CoreGraphics
import GlideCore

/// Where captured keys go (main thread).
protocol KeySink: AnyObject {
    /// True while keys should go to the host (streaming, and the viewer window is key).
    var capturingKeys: Bool { get }
    /// Any key (its Mac key code), before it does anything. True: it only stopped the typing of the clipboard.
    func stopsTyping(_ key: UInt16, down: Bool) -> Bool
    /// `capsLetter`: Caps Lock is on here, and this key gives a letter in this Mac's layout. `happened`: the
    /// time of the key event (`NSEvent.timestamp`); nil: now.
    func sendKey(usage: UInt16, down: Bool, capsLetter: Bool, happened: TimeInterval?)
    /// Caps Lock was switched on or off.
    func capsLock(_ on: Bool)
    /// A media key (HID Consumer usage). False: it stays with this Mac.
    func mediaKey(usage: UInt16, down: Bool) -> Bool
    /// A session shortcut (⌃⌥⇧+key) was pressed while capturing. Called from inside the event
    /// tap or the local monitor: defer anything that tears down windows or the capture.
    func shortcut(_ s: ViewerShortcut)
}

/// Keyboard capture while the viewer window is focused: NSEvent key events through a local
/// monitor (before menus see them), and, with Accessibility permission, a CGEventTap that also
/// takes system shortcuts (⌘Tab, ⌘Space, …) and the media keys before macOS acts on them. Without
/// the permission those stay with this Mac.
///
/// Both paths go through `ShortcutKeyFilter`: the session shortcuts (⌃⌥⇧Q, F, K, … ; `ViewerShortcut`) are
/// taken here and never reach the PC, and the Control/Option/Shift presses that make them up are
/// held back until they turn out not to be one.
final class KeyCapture {
    weak var sink: KeySink?
    var remap: Bool
    /// System shortcuts stay here. Clear the message if the user fixes access during a session.
    var onShortcutIssue: ((String?) -> Void)?
    /// What this Mac allows, and whether that has to be asked again to be sure. For the tests.
    var access: () -> (now: MacPermission.Access, unsure: Bool) = { (ControlAccess.now, ControlAccess.unsure) }
    private var monitor: Any?
    private var tap: CFMachPort?
    private var tapSource: CFRunLoopSource?
    private var filter = ShortcutKeyFilter()
    private var layoutObserver: NSObjectProtocol?
    /// The key codes that give a letter in the current layout.
    private var letters = Set<UInt16>()

    init(remap: Bool) { self.remap = remap }

    deinit { stop() }

    /// The current shortcut keys for this keyboard layout (menus use the same characters).
    static func currentBindings() -> ShortcutBindings { withCurrentLayout { ShortcutBindings.resolve(character: $0) } ?? .ansi }

    /// The codes of the keys that type a letter, which Caps Lock changes.
    private static func currentLetters() -> Set<UInt16> {
        withCurrentLayout { character in
            Set((0 ..< 0x40).filter { code in character(code).map { $0.count == 1 && $0.first!.isLetter } ?? false })
        } ?? []
    }

    /// `use` gets what a key types in the current layout without modifiers. nil: macOS doesn't say.
    private static func withCurrentLayout<T>(_ use: (_ character: (UInt16) -> String?) -> T) -> T? {
        guard let src = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
              let ptr = TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData) else { return nil }
        let data = Unmanaged<CFData>.fromOpaque(ptr).takeUnretainedValue() as Data
        let kbType = UInt32(LMGetKbdType())
        return data.withUnsafeBytes { raw -> T? in
            guard let layout = raw.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self) else { return nil }
            return use { code in
                var dead: UInt32 = 0
                var chars = [UniChar](repeating: 0, count: 4)
                var n = 0
                let st = UCKeyTranslate(layout, code, UInt16(kUCKeyActionDown), 0, kbType, OptionBits(kUCKeyTranslateNoDeadKeysBit),
                                        &dead, chars.count, &n, &chars)
                guard st == noErr, n > 0 else { return nil }
                return String(utf16CodeUnits: chars, count: n)
            }
        }
    }

    func start() {
        filter.bindings = KeyCapture.currentBindings()
        letters = KeyCapture.currentLetters()
        if layoutObserver == nil {
            layoutObserver = DistributedNotificationCenter.default().addObserver(
                forName: NSNotification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String), object: nil, queue: .main) { [weak self] _ in
                self?.filter.bindings = KeyCapture.currentBindings()
                self?.letters = KeyCapture.currentLetters()
            }
        }
        if monitor == nil {
            monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged]) { [weak self] e in
                guard let self else { return e }
                return self.handle(e) ? nil : e
            }
        }
        startTap()
    }

    func stop() {
        if let o = layoutObserver { DistributedNotificationCenter.default().removeObserver(o); layoutObserver = nil }
        if let m = monitor { NSEvent.removeMonitor(m); monitor = nil }
        stopTap()
    }

    private func stopTap() {
        if let t = tap { CGEvent.tapEnable(tap: t, enable: false); CFMachPortInvalidate(t) }
        if let s = tapSource { CFRunLoopRemoveSource(CFRunLoopGetMain(), s, .commonModes) }
        tap = nil
        tapSource = nil
    }

    /// When the session gets focus back after a Settings visit, retry without reconnecting.
    /// The local monitor keeps ordinary typing working even when the tap is unavailable.
    func startTap() {
        guard monitor != nil else { return }
        guard AXIsProcessTrusted() else {
            stopTap()
            onShortcutIssue?(MacPermission.missingKeys)
            return
        }
        if let tap, CFMachPortIsValid(tap), CGEvent.tapIsEnabled(tap: tap) {
            checkAccess()
            return
        }
        stopTap()
        let types = [CGEventType.keyDown.rawValue, CGEventType.keyUp.rawValue, CGEventType.flagsChanged.rawValue, systemDefinedEvent]
        var mask: CGEventMask = 0
        for t in types { mask |= CGEventMask(1) << CGEventMask(t) }
        let me = Unmanaged.passUnretained(self).toOpaque()
        guard let t = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap, eventsOfInterest: mask,
                                        callback: keyTapCallback, userInfo: me) else {
            viewerLog("could not install the keyboard event tap; system shortcuts stay with this Mac")
            onShortcutIssue?("System shortcuts stay on this Mac. Check Keyboard permissions in Glide → Settings → General, then switch back to the session.")
            return
        }
        let src = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, t, 0)
        CFRunLoopAddSource(CFRunLoopGetMain(), src, .commonModes)
        CGEvent.tapEnable(tap: t, enable: true)
        tap = t
        tapSource = src
        viewerLog("keyboard event tap installed")
        checkAccess()
    }

    /// Check whether the tap gets system shortcuts. It never waits: one refusal is
    /// asked about again a moment later (`again`: how much later).
    func checkAccess(again: TimeInterval? = 1.1) {
        let a = access()
        if a.unsure, let again {
            DispatchQueue.main.asyncAfter(deadline: .now() + again) { [weak self] in self?.checkAccess(again: nil) }
            return
        }
        switch a.now {
        case .all: onShortcutIssue?(nil)
        case .missing: onShortcutIssue?(MacPermission.missingKeys)
        case .someApps: onShortcutIssue?(MacPermission.someAppsKeys)
        }
    }

    private var isISO: Bool {
        KBGetLayoutType(Int16(truncatingIfNeeded: UInt32(LMGetKbdType()))) == OSType(kKeyboardISO)
    }

    /// Capture stopped or the PC was told to release everything: forget held and held-back keys.
    func reset() { filter.reset() }

    /// Sends the held-back Control/Option/Shift presses before a click or scroll they apply to.
    func flushModifiers() { deliver(filter.flush()) }

    func screenChanged() { filter.screenChanged() }

    /// Modifiers that are down right now, e.g. when the window becomes key: fed to the filter as
    /// presses (duplicates are ignored there). Per-key state, so only the side really held is
    /// pressed and its later release clears it.
    func modifiersHeld() {
        guard let sink, sink.capturingKeys else { return }
        for code in MacKeymap.modifiersDown({ CGEventSource.keyState(.combinedSessionState, key: CGKeyCode($0)) }) {
            deliver(filter.modifier(code, down: true))
        }
    }

    /// A click in the session: sends held-back modifiers first, and tracks drags (modifiers
    /// pressed during one go straight through).
    func mouseButton(_ button: UInt8, down: Bool) { deliver(filter.pointerButton(button, down: down)) }

    /// One key event. Returns true when it was consumed here (sent to the host, or a shortcut).
    func handleKey(code: UInt16, type: CGEventType, flags: UInt64, isRepeat: Bool, happened: TimeInterval?) -> Bool {
        guard let sink else { return false }
        guard sink.capturingKeys else {
            // Whatever was held back or swallowed is moot once keys stay on this Mac.
            filter.reset()
            return false
        }
        let caps = flags & CGEventFlags.maskAlphaShift.rawValue != 0
        switch type {
        case .keyDown:
            if sink.stopsTyping(code, down: true) { return true }
            deliver(filter.keyDown(code, flags: flags, isRepeat: isRepeat), caps: caps, happened: happened)
            return true
        case .keyUp:
            if sink.stopsTyping(code, down: false) { return true }
            deliver(filter.keyUp(code), caps: caps, happened: happened)
            return true
        case .flagsChanged:
            if code == MacKeymap.capsLockKeyCode {
                // macOS reports Caps Lock once per press, with its new state, which the PC has to know in any case.
                for down in [true, false] { _ = sink.stopsTyping(code, down: down) }
                deliver(filter.flush(), happened: happened)
                sink.capsLock(caps)
                return true
            }
            guard let down = MacKeymap.modifierIsDown(keyCode: code, flags: flags) else { return true }
            if sink.stopsTyping(code, down: down) { return true }
            deliver(filter.modifier(code, down: down), caps: caps, happened: happened)
            return true
        default:
            return false
        }
    }

    private func deliver(_ out: [ShortcutKeyFilter.Output], caps: Bool = false, happened: TimeInterval? = nil) {
        guard let sink else { return }
        for o in out {
            switch o {
            case let .send(code, down):
                // Modifiers have no ISO variant.
                let iso = HIDKeymap.modifier(forMacKeyCode: code) == nil && isISO
                if let u = MacKeymap.hidUsage(forMacKeyCode: code, iso: iso, remap: remap) {
                    sink.sendKey(usage: u, down: down, capsLetter: caps && letters.contains(code), happened: happened)
                }
            case let .shortcut(s):
                sink.shortcut(s)
            }
        }
    }

    private func handle(_ e: NSEvent) -> Bool {
        let type: CGEventType
        switch e.type {
        case .keyDown: type = .keyDown
        case .keyUp: type = .keyUp
        case .flagsChanged: type = .flagsChanged
        default: return false
        }
        return handleKey(code: e.keyCode, type: type, flags: UInt64(e.modifierFlags.rawValue),
                         isRepeat: type == .keyDown && e.isARepeat, happened: e.timestamp)
    }

    /// From the tap callback (main run loop).
    fileprivate func handleTap(type: CGEventType, event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let t = tap { CGEvent.tapEnable(tap: t, enable: true) }
            return false
        }
        if type.rawValue == systemDefinedEvent {
            guard let sink, sink.capturingKeys, let e = NSEvent(cgEvent: event), e.type == .systemDefined,
                  let k = ViewerInput.mediaKey(subtype: e.subtype.rawValue, data1: e.data1) else { return false }
            return sink.mediaKey(usage: k.usage, down: k.down)
        }
        let code = UInt16(truncatingIfNeeded: event.getIntegerValueField(.keyboardEventKeycode))
        // NSEvent knows the unit of the event's time.
        return handleKey(code: code, type: type, flags: event.flags.rawValue,
                         isRepeat: type == .keyDown && event.getIntegerValueField(.keyboardEventAutorepeat) != 0,
                         happened: NSEvent(cgEvent: event)?.timestamp)
    }
}

/// NX_SYSDEFINED, which `CGEventType` has no name for: media keys, among others.
private let systemDefinedEvent: UInt32 = 14

private func keyTapCallback(proxy: CGEventTapProxy, type: CGEventType, event: CGEvent, refcon: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    guard let refcon else { return Unmanaged.passUnretained(event) }
    let capture = Unmanaged<KeyCapture>.fromOpaque(refcon).takeUnretainedValue()
    return capture.handleTap(type: type, event: event) ? nil : Unmanaged.passUnretained(event)
}
