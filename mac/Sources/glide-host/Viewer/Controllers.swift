import CoreHaptics
import Foundation
import GameController
import GlideCore

/// This Mac's game controllers, for all session windows (PROTOCOL.md §11). Nothing here is on the main thread:
/// a slow window doesn't delay a controller. macOS hands out states only while Glide is the active app.
final class Controllers {
    static let shared = Controllers()

    /// Everything about controllers happens on it.
    let queue = DispatchQueue(label: "glide.controllers", qos: .userInteractive)

    private final class Device {
        let id: ViewerPads.ID
        let controller: GCController
        let gamepad: GCExtendedGamepad
        let kind: PadKind
        let motors: Motors?

        init(id: ViewerPads.ID, controller: GCController, gamepad: GCExtendedGamepad) {
            self.id = id
            self.controller = controller
            self.gamepad = gamepad
            kind = PadReading.kind(gamepad, category: controller.productCategory)
            motors = controller.haptics.map(Motors.init)
        }

        var state: PadState { PadReading.state(gamepad, labels: PadReading.goesByLabels(controller.productCategory)) }
    }

    private var devices: [Device] = []
    private var sessions: [SessionPads] = []
    private var observers: [NSObjectProtocol] = []
    private var lastID: ViewerPads.ID = 0
    /// When macOS was last asked whether this Mac is locked, and what it said.
    private var locked = (at: 0.0, yes: false)

    private init() {}

    fileprivate func join(_ s: SessionPads) {
        for d in devices { s.plugged(d.id, d.kind, rumble: d.motors != nil) }
        sessions.append(s)
        look()
    }

    fileprivate func leave(_ s: SessionPads) {
        sessions.removeAll { $0 === s }
        look()
    }

    /// Follows the controllers while a session wants them, and otherwise doesn't touch any.
    fileprivate func look() {
        let wanted = sessions.contains(where: \.isOn)
        guard wanted == observers.isEmpty else { return }
        if wanted {
            for (name, came) in [(Notification.Name.GCControllerDidConnect, true), (.GCControllerDidDisconnect, false)] {
                observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { [weak self] n in
                    guard let self, let c = n.object as? GCController else { return }
                    self.queue.async { came ? self.connected(c) : self.disconnected(c) }
                })
            }
            for c in GCController.controllers() { connected(c) }
        } else {
            for o in observers { NotificationCenter.default.removeObserver(o) }
            observers = []
            for d in devices { disconnected(d.controller) }
        }
    }

    private func connected(_ c: GCController) {
        guard !observers.isEmpty, !devices.contains(where: { $0.controller === c }), let g = c.extendedGamepad else { return }
        lastID += 1
        let d = Device(id: lastID, controller: c, gamepad: g)
        devices.append(d)
        c.handlerQueue = queue
        // The PS and Xbox buttons are for the game; here macOS would open its own windows with them.
        g.buttonHome?.preferredSystemGestureState = .disabled
        g.valueChangedHandler = { [weak self, weak d] _, _ in
            guard let self, let d else { return }
            let s = d.state
            for session in self.sessions { session.state(d.id, s) }
        }
        viewerLog("controller connected: \(d.kind), rumble \(d.motors != nil)")
        for s in sessions { s.plugged(d.id, d.kind, rumble: d.motors != nil) }
    }

    private func disconnected(_ c: GCController) {
        guard let i = devices.firstIndex(where: { $0.controller === c }) else { return }
        let d = devices.remove(at: i)
        d.gamepad.valueChangedHandler = nil
        d.gamepad.buttonHome?.preferredSystemGestureState = .enabled
        d.motors?.stop()
        for s in sessions { s.gone(d.id) }
    }

    /// What is pressed at this moment.
    fileprivate var states: [(ViewerPads.ID, PadState)] { devices.map { ($0.id, $0.state) } }

    fileprivate func run(_ id: ViewerPads.ID, strong: UInt16, weak: UInt16) {
        devices.first { $0.id == id }?.motors?.run(strong: strong, weak: weak)
    }

    /// The window isn't always told that this Mac was locked.
    fileprivate func isLocked(_ now: Double) -> Bool {
        if now - locked.at >= 0.05 { locked = (now, ScreenLock.isLocked) }
        return locked.yes
    }
}

/// What a controller says, in the protocol's terms.
enum PadReading {
    static func kind(_ g: GCExtendedGamepad, category: String) -> PadKind {
        if g is GCXboxGamepad { return .xbox }
        if g is GCDualShockGamepad || g is GCDualSenseGamepad { return .playStation }
        return isNintendo(category) ? .nintendo : .unknown
    }

    private static func isNintendo(_ category: String) -> Bool { category.contains("Switch") || category.contains("Joy-Con") }

    /// macOS names Nintendo's buttons by their labels, where A is on the right; all others by place.
    static func goesByLabels(_ category: String) -> Bool { isNintendo(category) }

    static func state(_ g: GCExtendedGamepad, labels: Bool) -> PadState {
        var s = PadState()
        func add(_ b: GCControllerButtonInput?, _ to: PadButtons) { if b?.isPressed == true { s.buttons.insert(to) } }
        add(g.buttonA, labels ? .east : .south)
        add(g.buttonB, labels ? .south : .east)
        add(g.buttonX, labels ? .north : .west)
        add(g.buttonY, labels ? .west : .north)
        add(g.leftShoulder, .leftShoulder)
        add(g.rightShoulder, .rightShoulder)
        add(g.buttonOptions, .back)
        add(g.buttonMenu, .start)
        add(g.buttonHome, .guide)
        add(g.leftThumbstickButton, .leftStick)
        add(g.rightThumbstickButton, .rightStick)
        add(g.dpad.up, .up)
        add(g.dpad.down, .down)
        add(g.dpad.left, .left)
        add(g.dpad.right, .right)
        if let x = g as? GCXboxGamepad {
            add(x.buttonShare, .share)
            for (i, b) in [x.paddleButton1, x.paddleButton2, x.paddleButton3, x.paddleButton4].enumerated() {
                add(b, PadButtons(rawValue: PadButtons.paddle1.rawValue << UInt32(i)))
            }
        }
        add((g as? GCDualShockGamepad)?.touchpadButton, .touchpad)
        add((g as? GCDualSenseGamepad)?.touchpadButton, .touchpad)
        s.leftTrigger = PadState.part(g.leftTrigger.value)
        s.rightTrigger = PadState.part(g.rightTrigger.value)
        // Up is positive here.
        s.leftX = PadState.axis(g.leftThumbstick.xAxis.value)
        s.leftY = PadState.axis(-g.leftThumbstick.yAxis.value)
        s.rightX = PadState.axis(g.rightThumbstick.xAxis.value)
        s.rightY = PadState.axis(-g.rightThumbstick.yAxis.value)
        return s
    }
}

/// The two motors of a controller. Their engines start with the first rumble.
private final class Motors {
    private final class Motor {
        private let engine: CHHapticEngine
        private var player: CHHapticPatternPlayer?
        private var runs = false
        private(set) var isDead = false

        init?(_ haptics: GCDeviceHaptics, _ side: GCHapticsLocality) {
            guard let e = haptics.createEngine(withLocality: haptics.supportedLocalities.contains(side) ? side : .default) else { return nil }
            engine = e
            let queue = Controllers.shared.queue
            // Made anew with the next rumble.
            e.stoppedHandler = { [weak self] _ in queue.async { self?.isDead = true } }
            e.resetHandler = { [weak self] in queue.async { self?.isDead = true } }
            do { try e.start() } catch { return nil }
        }

        func run(_ v: UInt16) {
            do {
                guard v != 0 else {
                    if runs { try player?.stop(atTime: CHHapticTimeImmediate) }
                    runs = false
                    return
                }
                if player == nil {
                    let on = CHHapticEvent(eventType: .hapticContinuous, parameters: [CHHapticEventParameter(parameterID: .hapticIntensity, value: 1)],
                                           relativeTime: 0, duration: TimeInterval(GCHapticDurationInfinite))
                    player = try engine.makePlayer(with: CHHapticPattern(events: [on], parameters: []))
                }
                let strength = CHHapticDynamicParameter(parameterID: .hapticIntensityControl, value: Float(v) / 65535, relativeTime: 0)
                try player?.sendParameters([strength], atTime: CHHapticTimeImmediate)
                if !runs { try player?.start(atTime: CHHapticTimeImmediate) }
                runs = true
            } catch {
                isDead = true
            }
        }

        func stop() {
            try? player?.cancel()
            engine.stop()
        }
    }

    private let haptics: GCDeviceHaptics
    private var strong: Motor?
    private var weak: Motor?

    init(_ haptics: GCDeviceHaptics) { self.haptics = haptics }

    func run(strong s: UInt16, weak w: UInt16) {
        run(&strong, .leftHandle, s)
        run(&weak, .rightHandle, w)
    }

    private func run(_ m: inout Motor?, _ side: GCHapticsLocality, _ v: UInt16) {
        if m?.isDead == true { m = nil }
        if m == nil, v != 0 { m = Motor(haptics, side) }
        m?.run(v)
    }

    func stop() {
        strong?.stop()
        weak?.stop()
        strong = nil
        weak = nil
    }
}

/// The controllers of one session: `ViewerPads` with this Mac's controllers and a clock. Call it from any thread.
final class SessionPads {
    private var pads: ViewerPads
    private var send: ((ClientMessage) -> Void)?
    /// Lines for the user, on the controllers' queue. Set before the first connection.
    var note: (String) -> Void = { _ in }
    private let timer: DispatchSourceTimer
    private let all = Controllers.shared
    private var stopped = false

    init(on: Bool) {
        pads = ViewerPads(on: on)
        timer = DispatchSource.makeTimerSource(queue: Controllers.shared.queue)
        timer.setEventHandler { [weak self] in self?.now { $0.tick($1, &$2) } }
        timer.schedule(deadline: .distantFuture)
        timer.resume()
        all.queue.async { self.all.join(self) }
    }

    fileprivate var isOn: Bool { pads.on }

    /// On the queue.
    private func now(_ change: (inout ViewerPads, Double, inout [ViewerPads.Out]) -> Void) {
        guard !stopped else { return }
        let time = ProcessInfo.processInfo.systemUptime
        var out: [ViewerPads.Out] = []
        if pads.active, all.isLocked(time) { pads.focus(false, time, &out) }
        change(&pads, time, &out)
        for o in out {
            switch o {
            case let .send(m): send?(.pad(m))
            case .releaseAll: send?(.releaseAll)
            case let .motors(id, strong, weak): all.run(id, strong: strong, weak: weak)
            case let .note(text): note(text)
            }
        }
        timer.schedule(deadline: pads.dueIn(time).map { .now() + max($0, 0.001) } ?? .distantFuture, leeway: .milliseconds(1))
    }

    private func soon(_ change: @escaping (inout ViewerPads, Double, inout [ViewerPads.Out]) -> Void) {
        all.queue.async { self.now(change) }
    }

    fileprivate func plugged(_ id: ViewerPads.ID, _ kind: PadKind, rumble: Bool) { now { p, _, out in p.plugged(id, kind, rumble: rumble, &out) } }
    fileprivate func gone(_ id: ViewerPads.ID) { now { p, _, out in p.gone(id, &out) } }
    fileprivate func state(_ id: ViewerPads.ID, _ s: PadState) { now { $0.state(id, s, $1, &$2) } }

    /// A connection starts, or ends (nil). `sending` is called on the controllers' queue.
    func restart(sending: ((ClientMessage) -> Void)?) {
        all.queue.async {
            self.send = nil
            self.now { p, _, out in p.restart(&out) }
            self.send = sending
        }
    }
    func host(_ m: PadMessage) { soon { $0.hostSays(m, $1, &$2) } }
    func hostType(_ t: HostType) { soon { p, _, _ in p.host = t } }

    /// The window has the keyboard, and nothing of Glide's own has taken it. Again every half second.
    func focus(_ on: Bool) {
        all.queue.async {
            // Pressed before this moment, maybe in another app: that isn't for the host.
            if on, !self.pads.active { for (id, s) in self.all.states { self.state(id, s) } }
            self.now { p, t, out in p.focus(on && !self.all.isLocked(t), t, &out) }
        }
    }

    func turn(_ on: Bool) {
        all.queue.async {
            guard on != self.pads.on else { return }
            self.now { p, _, out in p.turn(on, &out) }
            self.all.look()
        }
    }

    /// The window is gone. Lets go of the controllers.
    func stop() {
        all.queue.async {
            self.now { p, t, out in p.focus(false, t, &out); p.turn(false, &out) }
            self.stopped = true
            self.timer.cancel()
            self.all.leave(self)
        }
    }
}
