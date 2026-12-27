import AppKit
import GlideCore
import ScreenCaptureKit

// The privacy screen on the Mac (docs/PROTOCOL.md §12.4): a black window on every display that captures
// leave out, and an event tap that drops what this Mac's own keyboard and mouse do. When it starts and
// ends is decided in GlideCore/PrivacyScreen.swift.

/// The one privacy screen of this Mac, for all sessions. Everything runs on its own queue.
final class PrivacyHost {
    static let shared: PrivacyHost = {
        let host = PrivacyHost(curtain: MacCurtain(), startGuard: startGuard)
        // macOS waits up to 30 seconds for this before it sleeps. `quit` takes far less, and nothing while no
        // screen is black.
        _ = NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.willSleepNotification, object: nil, queue: nil) { _ in host.quit() }
        return host
    }()

    private let queue = DispatchQueue(label: "glide.privacy", qos: .userInteractive)
    private var machine: PrivacyMachine
    private var timer: DispatchSourceTimer?
    /// Told when the machine is in that state.
    private var waiting: [(over: DispatchSemaphore, state: KeyPath<PrivacyMachine, Bool>)] = []

    init(curtain: PrivacyCurtain, startGuard: @escaping () -> PrivacyWatcher?) {
        machine = PrivacyMachine(curtain: curtain, startGuard: startGuard, die: { abort() }, log: { log($0) })
    }

    func turnOn(viewer: Data) { run { m, now in m.turnOn(viewer: viewer, now: now) } }
    func turnOff() { run { m, now in m.turnOff(now: now) } }
    /// Its owner doesn't allow it any more. What was hidden is locked before it shows.
    func forbid() { run { m, now in m.forbid(now: now) } }
    func began(viewer: Data, session: Int, note: @escaping PrivacyMachine.Note, tell: @escaping PrivacyMachine.Tell) {
        run { m, now in m.began(viewer: viewer, session: session, now: now, note: note, tell: tell) }
    }
    func ended(session: Int) { run { m, now in m.ended(session: session, now: now) } }

    /// Before a session of `viewer` captures anything or takes input. If the screens are black for somebody
    /// else, or this viewer can't switch that off (`able`), the Mac is locked first. If it can't be, the
    /// session starts all the same: the desktop is in plain sight then, and every viewer was let in by the
    /// Mac's owner. Blocks for a bounded time, and only while the screens are black.
    func claim(viewer: Data, able: Bool) {
        wait(for: \.isOver) { m, now in m.claim(viewer: viewer, able: able, now: now) }
    }

    /// Glide quits, or the Mac goes to sleep: nobody finds an unlocked desktop. The viewer hears why its screen isn't
    /// hidden any more: `send` only hands that to macOS, and the network goes with this process.
    func quit() {
        if finish() { _ = MainWork.shared.wait(for: DispatchSemaphore(value: 0), limit: SessionPower.flush) }
    }

    /// Bounded, like `claim`. Also waits until the black is gone and everybody was told. The main thread closes the
    /// windows meanwhile, also if it is the one that waits here. False: no screen was hidden.
    @discardableResult func finish() -> Bool {
        let hidden = Locked(false)
        wait(for: \.isOff) { m, now in
            hidden.value = !m.isOff
            m.finish(now: now)
            return m.isOff
        }
        return hidden.value
    }

    private func wait(for state: KeyPath<PrivacyMachine, Bool>, _ done: @escaping (inout PrivacyMachine, TimeInterval) -> Bool) {
        let over = DispatchSemaphore(value: 0)
        run { [self] m, now in
            if done(&m, now) { over.signal() } else { waiting.append((over, state)) }
        }
        _ = MainWork.shared.wait(for: over, limit: PrivacyMachine.lockLimit + 1)
    }

    private func run(_ f: @escaping (inout PrivacyMachine, TimeInterval) -> Void) {
        queue.async { [self] in
            f(&machine, ProcessInfo.processInfo.systemUptime)
            step()
        }
    }

    private func step() {
        machine.tick(now: ProcessInfo.processInfo.systemUptime)
        waiting.removeAll { w in
            guard machine[keyPath: w.state] else { return false }
            w.over.signal()
            return true
        }
        if machine.isOff {
            timer?.cancel()
            timer = nil
        } else if timer == nil {
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now() + PrivacyMachine.tick, repeating: PrivacyMachine.tick)
            t.setEventHandler { [weak self] in self?.step() }
            t.resume()
            timer = t
        }
    }

    /// The second process (`Glide --privacy-guard`). It locks the Mac if this one dies, and ends this one if
    /// it hangs or its black doesn't go away.
    private static func startGuard() -> PrivacyWatcher? {
        do { return try SecondProcess() } catch {
            log("privacy screen: the second process didn't start (\(error.localizedDescription))")
            return nil
        }
    }

    /// That second process. Quitting signals mean the host, which then ends this one.
    static func guardMain() -> Never {
        let host = getppid()
        _ = setsid()  // launchd ends what is left of a job's process group
        for s in [SIGTERM, SIGINT, SIGHUP, SIGQUIT, SIGPIPE] { signal(s, SIG_IGN) }
        guard host > 1, (try? FileHandle.standardOutput.write(contentsOf: Data([PrivacyGuard.ready]))) != nil else { exit(1) }
        let end = PrivacyGuard.listen { (try? FileHandle.standardInput.read(upToCount: 1))?.first }
        if end != .over {
            // Locked first, then the black goes: also when it is this process that takes it away.
            PrivacyGuard.lock(isLocked: { LockNow.isLocked }, shows: end == .hangs ? { ScreenLock.isDrawn } : nil) { _ = LockNow.lock(again: $0) }
            // An orphan has another parent, so this is still the host.
            if end == .hangs, getppid() == host { kill(host, SIGKILL) }
        }
        exit(0)
    }
}

/// That process, for the host.
private final class SecondProcess: PrivacyWatcher {
    private struct Silent: LocalizedError { var errorDescription: String? { "it doesn't answer" } }
    private let process = Process(), pipe = Pipe()
    /// A full pipe must not hold up the privacy screen.
    private let say = DispatchQueue(label: "glide.privacy.guard", qos: .userInteractive)

    init() throws {
        guard let me = Bundle.main.executableURL else { throw Silent() }
        let answer = Pipe()
        process.executableURL = me
        process.arguments = [PrivacyGuard.argument]
        process.standardInput = pipe
        process.standardOutput = answer
        process.standardError = FileHandle.nullDevice
        let to = pipe.fileHandleForWriting.fileDescriptor
        // Another program that Glide starts must not keep it open.
        _ = fcntl(to, F_SETFD, FD_CLOEXEC)
        _ = fcntl(to, F_SETNOSIGPIPE, 1)  // it may be gone already
        try process.run()
        // It ends when that process does, at the latest.
        let ready = DispatchSemaphore(value: 0), works = Locked(false)
        DispatchQueue.global(qos: .userInteractive).async {
            works.value = (try? answer.fileHandleForReading.read(upToCount: 1)) == Data([PrivacyGuard.ready])
            ready.signal()
        }
        guard ready.wait(timeout: .now() + 2) == .success, works.value else {
            kill(process.processIdentifier, SIGKILL)
            throw Silent()
        }
    }

    var isAlive: Bool { process.isRunning }
    func beat() { tell(PrivacyGuard.beats) }
    func going() { tell(PrivacyGuard.going) }
    func over() {
        tell(PrivacyGuard.over)
        say.async { [pipe] in try? pipe.fileHandleForWriting.close() }
    }

    private func tell(_ b: UInt8) { say.async { [pipe] in try? pipe.fileHandleForWriting.write(contentsOf: Data([b])) } }
}

/// Black windows, the capture that doesn't see them, and the ignored keyboard and mouse.
private final class MacCurtain: PrivacyCurtain {
    private let screens = BlackScreens()
    private var input: LocalInput?
    private var cover_: Int?
    /// Set on the main thread, which closes the windows.
    private let gone = Locked(true)
    var isGone: Bool { gone.value }

    var refusal: UInt8? { LockNow.passwordAfterLock() == .never ? PrivacyReason.noPassword : nil }

    func cover() -> String? {
        let text = LockNow.protection.contains(.locks) ? "Press Esc or double-click to take it back. You’ll need to sign in." : "Press Esc or double-click to take it back."
        // Not visible yet. The capture leaves out the whole app, which it only finds with a window.
        guard onMain({ self.screens.open(text) }) else { return undo("the black windows didn't open") }
        let turn = CaptureCover.begin()
        cover_ = turn
        if let why = CaptureCover.apply(within: 5) { return undo("the viewer would see the black: \(why)") }
        let i = LocalInput()
        guard i.start() else { return undo("this Mac's keyboard and mouse can't be ignored") }
        input = i
        // Pictures taken before the change are still on their way.
        Thread.sleep(forTimeInterval: 0.1)
        guard onMain({ self.screens.show() }) else { return undo("a display can't be covered") }
        CaptureCover.refresh()
        return nil
    }

    private func undo(_ why: String) -> String {
        uncover()
        return why
    }

    func uncover() {
        input?.stop()
        input = nil
        let turn = cover_
        cover_ = nil
        // Not waited for: the main thread may hang.
        gone.value = false
        MainWork.shared.add { [screens, gone] in
            screens.close()
            CATransaction.flush()  // the main thread may not come back to its run loop: Glide quits
            gone.value = true
            guard let turn else { return }
            DispatchQueue.global().asyncAfter(deadline: .now() + 0.2) { CaptureCover.end(turn) }
        }
    }

    func event() -> PrivacyEvent? {
        guard let input else { return .broken("this Mac's keyboard and mouse aren't ignored any more") }
        if input.takenBack { return .takenBack }
        if !input.works { return .broken("macOS doesn't let Glide ignore the keyboard and mouse any more") }
        return screens.isBroken ? .broken("a display isn't covered") : nil
    }

    /// Not waited for: if macOS took its time, nothing would end the black after `lockLimit`.
    func lock(again: Int) {
        DispatchQueue.global(qos: .userInteractive).async {
            if let why = LockNow.lock(again: again) { log("privacy screen: this Mac couldn't be locked: \(why)") }
        }
    }
    var isLocked: Bool { LockNow.isLocked }
    var lockShows: Bool { ScreenLock.isDrawn }

    /// False also if the main thread is busy for too long; what it does then later is undone by `uncover`.
    private func onMain(_ f: @escaping () -> Bool) -> Bool {
        let done = DispatchSemaphore(value: 0)
        let result = Locked(false)
        MainWork.shared.add {
            result.value = f()
            done.signal()
        }
        return done.wait(timeout: .now() + 3) == .success && result.value
    }
}

private final class Locked<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var stored: T
    init(_ v: T) { stored = v }
    var value: T {
        get { lock.withLock { stored } }
        set { lock.withLock { stored = newValue } }
    }
}

/// Black windows above everything, two per display: one with the text, and behind it one that reaches past the edges.
/// macOS makes all windows a tenth smaller while the lock screen comes, and the desktop would show around the first.
/// Main thread, except `isBroken`.
private final class BlackScreens: NSObject {
    private struct Cover {
        let display: NSRect
        let front, behind: NSWindow
        var all: [NSWindow] { [front, behind] }
        var isThere: Bool { front.isVisible && front.frame == display && behind.isVisible && behind.frame == BlackScreens.past(display) }
    }
    private var covers: [Cover] = []
    private var text = ""
    private var visible = false
    private var timer: Timer?
    private var observer: NSObjectProtocol?
    private let broken = Locked(false)
    var isBroken: Bool { broken.value }

    func open(_ text: String) -> Bool {
        close()
        self.text = text
        broken.value = false
        observer = NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) { [weak self] _ in _ = self?.place() }
        return place()
    }

    func show() -> Bool {
        guard !covers.isEmpty else { return false }
        visible = true
        for w in covers.flatMap(\.all) { w.alphaValue = 1 }
        let t = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
            guard let self, !self.place() else { return }
            self.broken.value = true
        }
        RunLoop.main.add(t, forMode: .common)
        timer = t
        return place()
    }

    func close() {
        timer?.invalidate()
        timer = nil
        if let o = observer { NotificationCenter.default.removeObserver(o) }
        observer = nil
        visible = false
        covers.forEach(drop)
        covers = []
    }

    private func drop(_ c: Cover) {
        for w in c.all {
            let id = CGWindowID(max(0, w.windowNumber))
            w.orderOut(nil)
            CaptureCover.forget(id)
            w.close()
        }
    }

    /// The black for every display there is now. False if one of them isn't covered.
    private func place() -> Bool {
        let frames = NSScreen.screens.map(\.frame)
        // New ones first: a display that changed is never without.
        for f in frames where !covers.contains(where: { $0.display == f && $0.isThere }) {
            covers.append(Cover(display: f, front: window(f, behind: false), behind: window(Self.past(f), behind: true)))
        }
        let old = covers.filter { !frames.contains($0.display) || !$0.isThere }
        covers.removeAll { !frames.contains($0.display) || !$0.isThere }
        old.forEach(drop)
        return !frames.isEmpty && frames.allSatisfy { f in covers.contains { $0.display == f } }
    }

    private static func past(_ display: NSRect) -> NSRect {
        display.insetBy(dx: -(display.width * 0.15).rounded(), dy: -(display.height * 0.15).rounded())
    }

    /// macOS may not move it back onto the display.
    private final class Black: NSWindow {
        override func constrainFrameRect(_ frame: NSRect, to screen: NSScreen?) -> NSRect { frame }
    }

    private func window(_ frame: NSRect, behind: Bool) -> NSWindow {
        let w = Black(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        // Before anything can see it.
        CaptureCover.leaveOut(CGWindowID(max(0, w.windowNumber)))
        w.isReleasedWhenClosed = false
        // The one behind also reaches over the next display. It must not hide the text there.
        w.level = NSWindow.Level(rawValue: Int(CGShieldingWindowLevel()) - (behind ? 1 : 0))
        w.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary, .ignoresCycle]
        w.backgroundColor = .black
        w.isOpaque = true
        w.hasShadow = false
        w.animationBehavior = .none
        w.canHide = false
        w.hidesOnDeactivate = false
        // The viewer's clicks go through it; this Mac's own don't get that far.
        w.ignoresMouseEvents = true
        w.sharingType = .none
        w.alphaValue = visible ? 1 : 0
        if behind {
            w.orderFrontRegardless()
            return w
        }
        let title = NSTextField(labelWithString: "In use from another computer")
        title.font = .systemFont(ofSize: 24, weight: .medium)
        title.textColor = NSColor(white: 0.75, alpha: 1)
        let how = NSTextField(labelWithString: text)
        how.font = .systemFont(ofSize: 15)
        how.textColor = NSColor(white: 0.55, alpha: 1)
        let stack = NSStackView(views: [title, how])
        stack.orientation = .vertical
        stack.spacing = 10
        stack.translatesAutoresizingMaskIntoConstraints = false
        let view = NSView(frame: NSRect(origin: .zero, size: frame.size))
        view.addSubview(stack)
        NSLayoutConstraint.activate([stack.centerXAnchor.constraint(equalTo: view.centerXAnchor), stack.centerYAnchor.constraint(equalTo: view.centerYAnchor)])
        w.contentView = view
        w.setFrame(frame, display: true)
        w.orderFrontRegardless()
        return w
    }
}

/// Keeps the black windows out of what the viewer gets. Glide's other windows stay in it.
enum CaptureCover {
    private static let lock = NSLock()
    /// Counts the privacy screens. A late end of an older one changes nothing.
    private static var turn = 0
    private static var on = false
    private static var windows: Set<CGWindowID> = []
    private static let pipelines = NSHashTable<VideoPipeline>.weakObjects()

    static func register(_ p: VideoPipeline) { lock.withLock { pipelines.add(p) } }
    private static var running: [VideoPipeline] { lock.withLock { pipelines.allObjects } }

    static func leaveOut(_ id: CGWindowID) { lock.withLock { _ = windows.insert(id) } }
    static func forget(_ id: CGWindowID) { lock.withLock { _ = windows.remove(id) } }

    static func begin() -> Int {
        lock.withLock {
            turn += 1
            on = true
            return turn
        }
    }

    static func end(_ t: Int) {
        let mine = lock.withLock { () -> Bool in
            guard t == turn else { return false }
            on = false
            return true
        }
        guard mine else { return }
        for p in running { Task { try? await p.coverChanged() } }
    }

    /// Changes the captures that run now, all at once: there can be one for every display. Says why not all
    /// of them could be.
    static func apply(within limit: TimeInterval) -> String? {
        let done = DispatchSemaphore(value: 0)
        let problem = Locked<String?>(nil)
        let all = running
        Task {
            await withTaskGroup(of: Void.self) { group in
                for p in all {
                    group.addTask { do { try await p.coverChanged() } catch { problem.value = error.localizedDescription } }
                }
            }
            done.signal()
        }
        return done.wait(timeout: .now() + limit) == .success ? problem.value : "the capture didn't answer"
    }

    /// A still picture from before the change may have the black in it.
    static func refresh() { for p in running { p.requestKeyframe() } }

    static func filter(_ display: SCDisplay, _ content: SCShareableContent) throws -> SCContentFilter {
        let (hidden, black) = lock.withLock { (on, windows) }
        guard hidden else { return SCContentFilter(display: display, excludingWindows: []) }
        let me = getpid()
        guard let glide = content.applications.first(where: { $0.processID == me }) else {
            throw NSError(domain: "Glide", code: 2, userInfo: [NSLocalizedDescriptionKey: "macOS doesn't list Glide's windows"])
        }
        let others = content.windows.filter { $0.owningApplication?.processID == me && !black.contains($0.windowID) }
        let f = SCContentFilter(display: display, excludingApplications: [glide], exceptingWindows: others)
        if #available(macOS 14.2, *) { f.includeMenuBar = true }
        return f
    }
}

/// Drops what this Mac's own keyboard and mouse do, except the way out.
private final class LocalInput {
    private let lock = NSLock()
    private var filter = LocalInputFilter(doubleClick: NSEvent.doubleClickInterval, glide: Int64(getpid()),
                                          held: CGEventSource.flagsState(.hidSystemState).rawValue)
    private var out = false
    private var tap: CFMachPort?
    private var loop: CFRunLoop?

    var takenBack: Bool { lock.withLock { out } }

    /// macOS turns a tap off when it was slow, or for good without the permission.
    var works: Bool {
        guard let tap = lock.withLock({ tap }) else { return false }
        if !CGEvent.tapIsEnabled(tap: tap) { CGEvent.tapEnable(tap: tap, enable: true) }
        return CGEvent.tapIsEnabled(tap: tap)
    }

    func start() -> Bool {
        let ready = DispatchSemaphore(value: 0)
        let t = Thread { [self] in
            let me = Unmanaged.passUnretained(self).toOpaque()
            let made = [CGEventTapLocation.cghidEventTap, .cgSessionEventTap].lazy.compactMap {
                CGEvent.tapCreate(tap: $0, place: .headInsertEventTap, options: .defaultTap, eventsOfInterest: ~0, callback: localInput, userInfo: me)
            }.first
            guard let made, let source = CFMachPortCreateRunLoopSource(nil, made, 0) else {
                ready.signal()
                return
            }
            lock.withLock { tap = made; loop = CFRunLoopGetCurrent() }
            CFRunLoopAddSource(CFRunLoopGetCurrent(), source, .commonModes)
            ready.signal()
            CFRunLoopRun()  // `self` lives until `stop`
        }
        t.name = "glide.local-input"
        t.qualityOfService = .userInteractive
        t.start()
        ready.wait()
        return lock.withLock { tap != nil }
    }

    func stop() {
        let (t, l) = lock.withLock { () -> (CFMachPort?, CFRunLoop?) in
            defer { tap = nil; loop = nil }
            return (tap, loop)
        }
        if let t {
            CGEvent.tapEnable(tap: t, enable: false)
            CFMachPortInvalidate(t)
        }
        if let l {
            // As a block: the loop may not have begun yet.
            CFRunLoopPerformBlock(l, CFRunLoopMode.commonModes.rawValue) { CFRunLoopStop(CFRunLoopGetCurrent()) }
            CFRunLoopWakeUp(l)
        }
    }

    /// Whether the event goes on to the Mac.
    fileprivate func passes(_ type: CGEventType, _ e: CGEvent) -> Bool {
        let kind: LocalInputFilter.Kind
        switch type {
        case .tapDisabledByTimeout, .tapDisabledByUserInput:
            if let t = lock.withLock({ tap }) { CGEvent.tapEnable(tap: t, enable: true) }
            return true
        case .keyDown:
            let code = e.getIntegerValueField(.keyboardEventKeycode)
            kind = e.getIntegerValueField(.keyboardEventAutorepeat) != 0 ? .keyRepeat : .keyDown(code: code)
        case .keyUp: kind = .keyUp(code: e.getIntegerValueField(.keyboardEventKeycode))
        case .flagsChanged: kind = .modifiers(e.flags.rawValue)
        case .leftMouseDown: kind = .buttonDown(0)
        case .leftMouseUp: kind = .buttonUp(0)
        case .rightMouseDown: kind = .buttonDown(1)
        case .rightMouseUp: kind = .buttonUp(1)
        case .otherMouseDown: kind = .buttonDown(e.getIntegerValueField(.mouseEventButtonNumber))
        case .otherMouseUp: kind = .buttonUp(e.getIntegerValueField(.mouseEventButtonNumber))
        default: kind = .other
        }
        let sender = e.getIntegerValueField(.eventSourceUnixProcessID), now = ProcessInfo.processInfo.systemUptime
        return lock.withLock {
            switch filter.see(kind, sender: sender, at: now) {
            case .pass: return true
            case .drop: return false
            case .takenBack:
                out = true
                return false
            }
        }
    }
}

private func localInput(_: CGEventTapProxy, _ type: CGEventType, _ event: CGEvent, _ me: UnsafeMutableRawPointer?) -> Unmanaged<CGEvent>? {
    guard let me else { return Unmanaged.passUnretained(event) }
    return Unmanaged<LocalInput>.fromOpaque(me).takeUnretainedValue().passes(type, event) ? Unmanaged.passUnretained(event) : nil
}
