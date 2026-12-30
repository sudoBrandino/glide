import CoreGraphics
import Foundation

/// What a finger or the Pencil means.
public enum TouchMode: String, CaseIterable, Codable, Sendable {
    /// The picture is touched where it is.
    case direct
    /// The whole screen is a trackpad for the pointer.
    case trackpad
    /// A tap clicks where the finger is, a moving finger moves the pointer. Right after that, a tap clicks at the pointer.
    case pointer
}

/// What to do on the other computer, or with the picture.
public enum TouchAction: Equatable, Sendable {
    /// The pointer to this point of the view.
    case pointTo(CGPoint)
    /// The pointer by this much (trackpad mode), `seconds` after the last time.
    case moveBy(dx: CGFloat, dy: CGFloat, seconds: TimeInterval)
    /// Button 0 = left, 1 = right.
    case button(UInt8, down: Bool)
    /// The content under the pointer follows the fingers by this many points.
    case scroll(dx: CGFloat, dy: CGFloat)
    case pan(dx: CGFloat, dy: CGFloat)
    case zoom(factor: CGFloat, at: CGPoint)
    /// The fingers left with this speed in points per second.
    case flingScroll(vx: CGFloat, vy: CGFloat)
    case flingPan(vx: CGFloat, vy: CGFloat)
    /// A finger came down: whatever still rolls on stops.
    case stopFling
    /// The hold was long enough: a right-click on lifting, a drag on moving.
    case holdRecognized
    case toggleKeyboard
}

/// Turns touches into actions. No UIKit, no timer of its own: call `tick` at `deadline`.
public struct TouchEngine: Sendable {
    public enum Kind: Sendable { case finger, pencil }
    public struct Touch: Sendable {
        public var id: Int, point: CGPoint, kind: Kind
        public init(id: Int, point: CGPoint, kind: Kind = .finger) { self.id = id; self.point = point; self.kind = kind }
    }

    public var mode: TouchMode
    /// One finger moves the picture instead of scrolling (direct touch).
    public var zoomed = false
    /// With only the sides out of view, a vertical swipe can still scroll the remote app.
    var scrollVertically = false
    private var pansPicture = false

    /// How far a finger may slip and still tap or hold.
    static let slop: CGFloat = 9
    /// Once clicks go to the pointer, allow smaller corrections without lifting and trying again.
    static let pointerSlop: CGFloat = 5
    static let tapTime = 0.3
    static let holdTime = 0.45
    /// At the pointer: after a tap the button stays down this long, so that a second touch can drag.
    static let tapDragTime = 0.16
    /// How much the distance of two fingers changes until it is a pinch.
    static let pinchSlop: CGFloat = 14

    private enum State: Equatable {
        case idle
        /// One finger, meaning not known yet. `pressed`: the button is still down from the tap before.
        case one(id: Int, start: CGPoint, at: TimeInterval, pressed: Bool)
        /// One finger scrolls, moves the picture or moves the pointer.
        case moving(id: Int)
        /// Held long enough, not moved.
        case held(id: Int, start: CGPoint)
        case dragging(id: Int)
        /// Trackpad: tapped, the button is still down.
        case tapped(until: TimeInterval)
        case two(Int, Int, start: CGPoint, distance: CGFloat, tapAt: TimeInterval?)
        case scrolling(Int, Int)
        case pinching(Int, Int)
        case three(at: TimeInterval)
        case pencil(id: Int)
        /// Done; wait until every finger is up.
        case over
    }

    private var state = State.idle
    private var points: [Int: CGPoint] = [:]
    private var starts: [Int: CGPoint] = [:]
    /// When the displacement sent to moveBy began, including motion inside the tap tolerance.
    private var motionStart: TimeInterval = 0
    private var speed = SpeedMeter()
    /// How long after moving the pointer a tap still belongs to it.
    static let aimTime = 2.0
    private var aimedUntil: TimeInterval?
    /// This touch began while the pointer was aimed.
    private var isAimed = false

    /// What is clicked or dragged is under the finger, not at the pointer.
    private var isAtFinger: Bool { mode == .direct || mode == .pointer && !isAimed }

    /// A tap now clicks at the pointer, though another time it would click under the finger.
    public func isAiming(_ now: TimeInterval) -> Bool {
        guard mode == .pointer else { return false }
        if case .moving = state { return true }
        return isAimed && !points.isEmpty || aimedUntil.map { now < $0 } ?? false
    }

    public init(mode: TouchMode) { self.mode = mode }

    /// When `tick` is due.
    public var deadline: TimeInterval? {
        switch state {
        case let .one(_, _, at, pressed): return pressed ? nil : at + Self.holdTime
        case let .tapped(until): return until
        default: return nil
        }
    }

    /// Whether a button is down because of a touch.
    public var isPressing: Bool {
        switch state {
        case .dragging, .pencil, .tapped: return true
        case let .one(_, _, _, pressed): return pressed
        default: return false
        }
    }

    public var isPinching: Bool { if case .pinching = state { true } else { false } }

    public mutating func tick(_ now: TimeInterval) -> [TouchAction] {
        switch state {
        case let .one(id, start, at, false) where now >= at + Self.holdTime:
            state = .held(id: id, start: start)
            motionStart = at + Self.holdTime
            return [.holdRecognized]
        case let .tapped(until) where now >= until:
            state = .idle
            return [.button(0, down: false)]
        default: return []
        }
    }

    public mutating func began(_ touches: [Touch], _ now: TimeInterval) -> [TouchAction] {
        var out = tick(now)
        if points.isEmpty {
            out.append(.stopFling)
            isAimed = isAiming(now)
        }
        for t in touches {
            if t.kind == .pencil {
                out += beganPencil(t)
                continue
            }
            if case .pencil = state { continue }  // the hand that holds it
            points[t.id] = t.point
            starts[t.id] = t.point
            switch state {
            case .idle, .tapped:
                motionStart = now
                state = .one(id: t.id, start: t.point, at: now, pressed: isPressing)
            case let .one(first, _, at, pressed):
                if pressed { out.append(.button(0, down: false)) }
                state = two(first, t.id, at)
            case let .moving(first):
                // The second finger came a moment later: the gesture starts over with both.
                isAimed = mode == .pointer
                state = two(first, t.id, nil)
            case let .two(_, _, _, _, at): state = at.map { .three(at: $0) } ?? .over
            case .three: state = .over
            case .scrolling, .pinching, .held, .dragging, .pencil, .over: break
            }
        }
        return out
    }

    private func two(_ a: Int, _ b: Int, _ at: TimeInterval?) -> State {
        .two(a, b, start: middle(a, b), distance: distance(a, b), tapAt: at)
    }

    private mutating func beganPencil(_ t: Touch) -> [TouchAction] {
        var out: [TouchAction] = []
        if isPressing { out.append(.button(0, down: false)) }
        points = [t.id: t.point]
        starts = points
        state = .pencil(id: t.id)
        return out + [.pointTo(t.point), .button(0, down: true)]
    }

    public mutating func moved(_ touches: [Touch], _ now: TimeInterval) -> [TouchAction] {
        var out = tick(now)
        let before = points
        for t in touches where points[t.id] != nil { points[t.id] = t.point }

        switch state {
        case let .one(id, start, _, pressed):
            guard let p = points[id], movedOne(p, start) else { break }
            speed.reset()
            if pressed {
                state = .dragging(id: id)
                out += drag(from: start, to: p, now)
            } else {
                state = .moving(id: id)
                // Decide once for the whole swipe, including its momentum.
                pansPicture = zoomed && !(scrollVertically && abs(p.y - start.y) > abs(p.x - start.x))
                if mode == .direct, !pansPicture { out.append(.pointTo(start)) }
                out += moveOne(from: start, to: p, now)
            }
        case let .moving(id):
            guard let p = points[id], let old = before[id], p != old else { break }
            out += moveOne(from: old, to: p, now)
        case let .held(id, start):
            guard let p = points[id], movedOne(p, start) else { break }
            state = .dragging(id: id)
            if isAtFinger { out.append(.pointTo(start)) }
            out.append(.button(0, down: true))
            out += drag(from: start, to: p, now)
        case let .dragging(id):
            guard let p = points[id], let old = before[id], p != old else { break }
            out += drag(from: old, to: p, now)
        case let .pencil(id):
            guard let p = points[id], p != before[id] else { break }
            out.append(.pointTo(p))
        case let .two(a, b, start, d0, tapAt):
            let d = distance(a, b), m = middle(a, b)
            let spread = abs(d - d0), travel = hypot(m.x - start.x, m.y - start.y)
            if spread > Self.pinchSlop, spread > travel {
                state = .pinching(a, b)
                out += pinch(from: start, distance: d0, to: m, distance: d)
            } else if travel > Self.slop {
                state = .scrolling(a, b)
                speed.reset()
                if isAtFinger { out.append(.pointTo(start)) }
                out += scroll(from: start, to: m, now)
            } else if tapAt != nil, slipped {
                state = .two(a, b, start: start, distance: d0, tapAt: nil)
            }
        case let .scrolling(a, b):
            let m = middle(a, b), old = middle(a, b, before)
            if m != old { out += scroll(from: old, to: m, now) }
        case let .pinching(a, b):
            out += pinch(from: middle(a, b, before), distance: distance(a, b, before), to: middle(a, b), distance: distance(a, b))
        case .three: if slipped { state = .over }
        case .idle, .tapped, .over: break
        }
        return out
    }

    public mutating func ended(_ ids: [Int], _ now: TimeInterval) -> [TouchAction] {
        var out = tick(now)
        for id in ids where points[id] != nil {
            let wasMoving = if case .moving = state { true } else { false }
            out += endedOne(id, now)
            if points.isEmpty { aimedUntil = mode == .pointer && (isAimed || wasMoving) ? now + Self.aimTime : nil }
        }
        return out
    }

    private mutating func endedOne(_ id: Int, _ now: TimeInterval) -> [TouchAction] {
        var out: [TouchAction] = []
        switch state {
        case let .one(one, start, at, pressed) where one == id:
            state = .idle
            if pressed {
                // A second tap right after the first: let go, and tap again.
                out.append(.button(0, down: false))
                if now - at <= Self.tapTime { out += tap(start, now) }
            } else { out += tap(start, now) }
        case let .moving(one) where one == id:
            state = .idle
            if mode == .direct {
                let v = speed.velocity(at: now)
                if v != .zero { out.append(pansPicture ? .flingPan(vx: v.x, vy: v.y) : .flingScroll(vx: v.x, vy: v.y)) }
            }
        case let .held(one, start) where one == id:
            state = .idle
            if isAtFinger { out.append(.pointTo(start)) }
            out += [.button(1, down: true), .button(1, down: false)]
        case let .dragging(one) where one == id:
            state = .idle
            out.append(.button(0, down: false))
        case let .pencil(one) where one == id:
            state = .idle
            out.append(.button(0, down: false))
        case let .two(a, _, _, _, at):
            state = .over
            if let at, now - at <= Self.tapTime {
                if isAtFinger, let p = starts[a] { out.append(.pointTo(p)) }
                out += [.button(1, down: true), .button(1, down: false)]
            }
        case let .scrolling(a, b) where id == a || id == b:
            state = .over
            let v = speed.velocity(at: now)
            if v != .zero { out.append(.flingScroll(vx: v.x, vy: v.y)) }
        case let .pinching(a, b) where id == a || id == b: state = .over
        case let .three(at):
            state = .over
            if now - at <= Self.tapTime + 0.1 { out.append(.toggleKeyboard) }
        default: break
        }
        points[id] = nil
        starts[id] = nil
        if points.isEmpty, case .over = state { state = .idle }
        return out
    }

    /// The system took the touches (a call, a system gesture), or the session ends: nothing is clicked, nothing stays down.
    public mutating func cancel() -> [TouchAction] {
        let pressing = isPressing
        state = .idle
        points = [:]
        starts = [:]
        (aimedUntil, isAimed) = (nil, false)
        return pressing ? [.button(0, down: false)] : []
    }

    // MARK: Parts

    private mutating func tap(_ p: CGPoint, _ now: TimeInterval) -> [TouchAction] {
        if isAtFinger { return [.pointTo(p), .button(0, down: true), .button(0, down: false)] }
        state = .tapped(until: now + Self.tapDragTime)
        return [.button(0, down: true)]
    }

    private mutating func moveOne(from a: CGPoint, to b: CGPoint, _ now: TimeInterval) -> [TouchAction] {
        if mode != .direct { return movePointer(from: a, to: b, now) }
        let dx = b.x - a.x, dy = b.y - a.y
        speed.add(dx, dy, now)
        return [pansPicture ? .pan(dx: dx, dy: dy) : .scroll(dx: dx, dy: dy)]
    }

    private mutating func drag(from a: CGPoint, to b: CGPoint, _ now: TimeInterval) -> [TouchAction] {
        isAtFinger ? [.pointTo(b)] : movePointer(from: a, to: b, now)
    }

    private mutating func movePointer(from a: CGPoint, to b: CGPoint, _ now: TimeInterval) -> [TouchAction] {
        let dt = max(now - motionStart, 0.001)
        motionStart = now
        return [.moveBy(dx: b.x - a.x, dy: b.y - a.y, seconds: dt)]
    }

    private mutating func scroll(from a: CGPoint, to b: CGPoint, _ now: TimeInterval) -> [TouchAction] {
        speed.add(b.x - a.x, b.y - a.y, now)
        return [.scroll(dx: b.x - a.x, dy: b.y - a.y)]
    }

    private func pinch(from was: CGPoint, distance old: CGFloat, to m: CGPoint, distance d: CGFloat) -> [TouchAction] {
        var out: [TouchAction] = []
        // Zoom first: a fitted picture cannot pan until it has grown.
        if d != old, old > 1, d > 1 { out.append(.zoom(factor: d / old, at: was)) }
        if m != was { out.append(.pan(dx: m.x - was.x, dy: m.y - was.y)) }
        return out
    }

    private func movedOne(_ a: CGPoint, _ b: CGPoint) -> Bool {
        hypot(a.x - b.x, a.y - b.y) > (isAtFinger ? Self.slop : Self.pointerSlop)
    }

    /// Two fingers can move apart or turn without moving their midpoint.
    private var slipped: Bool {
        points.contains { id, p in
            guard let s = starts[id] else { return false }
            return hypot(p.x - s.x, p.y - s.y) > Self.slop
        }
    }

    private func middle(_ a: Int, _ b: Int, _ at: [Int: CGPoint]? = nil) -> CGPoint {
        let at = at ?? points
        guard let p = at[a], let q = at[b] else { return .zero }
        return CGPoint(x: (p.x + q.x) / 2, y: (p.y + q.y) / 2)
    }

    private func distance(_ a: Int, _ b: Int, _ at: [Int: CGPoint]? = nil) -> CGFloat {
        let at = at ?? points
        guard let p = at[a], let q = at[b] else { return 0 }
        return hypot(p.x - q.x, p.y - q.y)
    }
}

/// How fast the fingers were during the last tenth of a second.
struct SpeedMeter: Equatable, Sendable {
    private var steps: [(t: TimeInterval, dx: CGFloat, dy: CGFloat)] = []
    static let window = 0.1

    mutating func reset() { steps = [] }
    mutating func add(_ dx: CGFloat, _ dy: CGFloat, _ t: TimeInterval) {
        steps.append((t, dx, dy))
        steps.removeAll { t - $0.t > Self.window }
    }

    /// Zero when they stood still before they left.
    func velocity(at now: TimeInterval) -> CGPoint {
        let s = steps.filter { now - $0.t <= Self.window }
        guard let first = s.first, let last = s.last, now - last.t < 0.05, s.count > 1 else { return .zero }
        let dt = CGFloat(max(last.t - first.t, 0.016))
        let rest = s.dropFirst()
        let v = CGPoint(x: rest.reduce(0) { $0 + $1.dx } / dt, y: rest.reduce(0) { $0 + $1.dy } / dt)
        return hypot(v.x, v.y) > 120 ? v : .zero
    }

    static func == (a: SpeedMeter, b: SpeedMeter) -> Bool {
        a.steps.count == b.steps.count && zip(a.steps, b.steps).allSatisfy { $0 == $1 }
    }
}

/// Rolling on after the fingers left, as iOS does it.
public struct Fling: Equatable, Sendable {
    public private(set) var velocity: CGPoint
    /// What is left of the speed after one second.
    static let decay = 0.135  // 0.998 per millisecond

    public init(vx: CGFloat, vy: CGFloat) {
        let limit: CGFloat = 6000, v = hypot(vx, vy), k = v > limit ? limit / v : 1
        velocity = CGPoint(x: vx * k, y: vy * k)
    }

    /// The way in the next `dt` seconds; nil when it has come to rest.
    public mutating func step(_ dt: TimeInterval) -> (dx: CGFloat, dy: CGFloat)? {
        guard hypot(velocity.x, velocity.y) > 15 else { return nil }
        let k = CGFloat(pow(Self.decay, dt)), way = (1 - k) / CGFloat(-log(Self.decay))
        let d = (velocity.x * way, velocity.y * way)
        velocity = CGPoint(x: velocity.x * k, y: velocity.y * k)
        return d
    }
}
