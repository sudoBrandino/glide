import GlideCore
import XCTest
@testable import GlideKit

/// What iOS says about the Pencil, as the other computer hears it (PROTOCOL.md §3.10).
final class PencilTests: XCTestCase {
    private func tilt(_ altitude: Double, _ azimuth: Double) -> [Int8] {
        let s = Pencil(point: .zero, altitude: altitude * .pi / 180, lean: CGPoint(x: cos(azimuth * .pi / 180), y: sin(azimuth * .pi / 180))).state(at: .zero, touches: true)
        return [s.tiltX, s.tiltY]
    }

    /// The azimuth goes clockwise from the right, to where the upper end is.
    func testTilt() {
        XCTAssertEqual(tilt(90, 0), [0, 0], "upright")
        XCTAssertEqual(tilt(60, 0), [30, 0], "to the right")
        XCTAssertEqual(tilt(60, 180), [-30, 0], "to the left")
        XCTAssertEqual(tilt(60, 90), [0, 30], "towards the user")
        XCTAssertEqual(tilt(60, 270), [0, -30], "away from the user")
        XCTAssertEqual(tilt(45, 45), [35, 35], "each axis as seen from the side")
        XCTAssertEqual(tilt(45, 225), [-35, -35])
        XCTAssertEqual(tilt(0, 0), [90, 0], "flat")
        XCTAssertEqual(tilt(0, 90), [0, 90], "flat, and the cosine isn't quite 0")
        XCTAssertEqual(tilt(-5, 180), [-90, 0])
        XCTAssertEqual(tilt(.nan, 0), [0, 0])
        for altitude in stride(from: -10.0, through: 100, by: 5) {
            for azimuth in stride(from: 0.0, to: 360, by: 5) { for t in tilt(altitude, azimuth) { XCTAssertTrue((-90...90).contains(t)) } }
        }
        // One that can't tell: iOS then says 0 for the angle, and no direction.
        let blind = Pencil(point: .zero, altitude: 0, lean: .zero).state(at: .zero, touches: false)
        XCTAssertEqual([blind.tiltX, blind.tiltY], [0, 0])
    }

    func testPressure() {
        func pressure(_ force: CGFloat, of most: CGFloat, touches: Bool = true) -> UInt16 { Pencil(point: .zero, force: force, maxForce: most).state(at: .zero, touches: touches).pressure }
        XCTAssertEqual(pressure(4, of: 4), 65535)
        XCTAssertEqual(pressure(2, of: 4), 32768)
        XCTAssertEqual(pressure(9, of: 4), 65535)
        XCTAssertEqual(pressure(0, of: 4), 1, "it touches, though nothing is measured yet")
        XCTAssertEqual(pressure(0, of: 0), 65535, "one without pressure")
        XCTAssertEqual(pressure(2, of: 4, touches: false), 0)
    }

    func testRotation() {
        func rotation(_ degrees: Double) -> UInt16 { Pencil(point: .zero, roll: degrees * .pi / 180).state(at: .zero, touches: true).rotation }
        XCTAssertEqual(rotation(0), PenState.noRotation, "what one says that doesn't know")
        XCTAssertEqual(rotation(90), 90)
        XCTAssertEqual(rotation(-90), 270)
        XCTAssertEqual(rotation(-0.2), 0)
        XCTAssertEqual(rotation(359.8), 0)
        XCTAssertEqual(rotation(-540), 180)
        XCTAssertEqual(rotation(.infinity), PenState.noRotation)
    }

    func testFlags() {
        let p = Pencil(point: CGPoint(x: 700, y: 9), force: 1, maxForce: 2)
        XCTAssertEqual(p.state(at: CGPoint(x: 0.5, y: 0.25), touches: true), PenState(flags: [.inRange, .touches], x: 0.5, y: 0.25, pressure: 32768))
        XCTAssertEqual(p.state(at: CGPoint(x: 0.5, y: 0.25), touches: false), PenState(flags: .inRange, x: 0.5, y: 0.25))
    }
}

/// The Pencil, a pen where the host takes one and a mouse or finger elsewhere.
final class PenControlsTests: XCTestCase {
    private var sent: [LinkInput] = []

    private func controls(_ mode: TouchMode = .direct, takesPen: Bool = true) -> SessionControls {
        let c = SessionControls(mode: mode)
        c.setContent(CGSize(width: 1000, height: 500))
        c.setBounds(CGRect(x: 0, y: 0, width: 1000, height: 700))  // the picture is from 100 to 600
        c.hostTakesPen = takesPen
        c.send = { [unowned self] in sent.append($0) }
        sent = []
        return c
    }
    private func at(_ x: CGFloat, _ y: CGFloat) -> Pencil { Pencil(point: CGPoint(x: x, y: y), force: 1, maxForce: 2) }
    private func finger(_ id: Int, _ x: CGFloat, _ y: CGFloat) -> TouchEngine.Touch { .init(id: id, point: CGPoint(x: x, y: y)) }
    private func draws(_ x: Float, _ y: Float) -> LinkInput { .pen(PenState(flags: [.inRange, .touches], x: x, y: y, pressure: 32768)) }
    private func hovers(_ x: Float, _ y: Float) -> LinkInput { .pen(PenState(flags: .inRange, x: x, y: y)) }

    func testDraws() {
        for mode in TouchMode.allCases {
            let c = controls(mode)
            c.penHovers(at(250, 225))
            XCTAssertFalse(c.pointerIsUnderFinger)
            XCTAssertTrue(c.penBegan(1, at(250, 225)))
            XCTAssertTrue(c.pointerIsUnderFinger, "nobody needs a second pointer there")
            c.penHoverEnded()  // iOS may say so while it touches
            c.penHovers(at(0, 0))
            XCTAssertTrue(c.penMoved(1, at(500, 350)))
            XCTAssertTrue(c.penMoved(1, at(1200, 0)))
            XCTAssertTrue(c.penEnded(1, at(750, 475)))
            XCTAssertEqual(sent, [hovers(0.25, 0.25), draws(0.25, 0.25), draws(0.5, 0.5), draws(1, 0), hovers(0.75, 0.75), .penLeft], "\(mode): no mouse in between")
            XCTAssertEqual(c.pointer.position, CGPoint(x: 0.75, y: 0.75))
            XCTAssertFalse(c.penMoved(1, at(0, 0)))
            c.penHoverEnded()
            XCTAssertEqual(sent.count, 6, "it is gone already")
        }
    }

    func testIsAMouseWhereTheHostTakesNoPen() {
        let c = controls(takesPen: false)
        c.penHovers(at(250, 225))
        XCTAssertFalse(c.penBegan(1, at(250, 225)))
        XCTAssertFalse(c.penMoved(1, at(250, 225)))
        XCTAssertFalse(c.penEnded(1, at(250, 225)))
        XCTAssertFalse(c.penCancelled(1))
        c.penHoverEnded()
        XCTAssertEqual(sent, [.move(x: 0.25, y: 0.25)])
        c.began([.init(id: 1, point: CGPoint(x: 500, y: 350), kind: .pencil)], 1)
        c.ended([1], 1.1)
        XCTAssertEqual(sent.dropFirst(), [.move(x: 0.5, y: 0.5), .button(0, down: true), .button(0, down: false)])
    }

    func testIsAFingerOnATrackpad() {
        let c = controls()
        c.isRemote = true
        XCTAssertFalse(c.takesPen)
        sent = []
        XCTAssertFalse(c.penBegan(1, at(250, 225)))
        XCTAssertEqual(sent, [])
        c.isRemote = false
        XCTAssertTrue(c.takesPen)
        // The monitor comes in the middle of a line.
        XCTAssertTrue(c.penBegan(2, at(250, 225)))
        c.isRemote = true
        XCTAssertFalse(c.penMoved(2, at(260, 225)))
        XCTAssertEqual(sent, [draws(0.25, 0.25), .penLeft])
    }

    /// It stays what it was until it is lifted.
    func testTheHostChangesItsMind() {
        let c = controls()
        XCTAssertTrue(c.penBegan(1, at(250, 225)))
        c.hostTakesPen = false
        XCTAssertTrue(c.penMoved(1, at(500, 350)))
        XCTAssertTrue(c.penEnded(1, at(500, 350)))
        XCTAssertFalse(sent.contains { if case .button = $0 { true } else { false } })
        c.hostTakesPen = true
        c.penHovers(at(250, 225))
        c.hostTakesPen = false
        sent = []
        c.penHovers(at(500, 350))
        XCTAssertEqual(sent, [.penLeft, .move(x: 0.5, y: 0.5)])
    }

    func testIsTakenAway() {
        let c = controls()
        XCTAssertTrue(c.penBegan(1, at(250, 225)))
        XCTAssertTrue(c.penCancelled(1))
        XCTAssertEqual(sent, [draws(0.25, 0.25), .penLeft])
        XCTAssertTrue(c.penBegan(2, at(250, 225)))
        c.releaseAll()
        XCTAssertEqual(sent.last, .releaseAll)
        XCTAssertTrue(c.penEnded(2, at(250, 225)), "the link knows that it was let go of")
        XCTAssertEqual(sent.last, .penLeft)
    }

    /// The hand that holds it lies on the screen, before and after it touches.
    func testTheHandDoesNothing() {
        let c = controls()
        c.began([finger(1, 600, 400)], 1)
        c.frame(1.6)
        c.moved([finger(1, 640, 400)], 1.7)
        XCTAssertEqual(sent.last, .move(x: 0.64, y: 0.6))
        sent = []
        XCTAssertTrue(c.penBegan(2, at(250, 225)))
        XCTAssertEqual(sent, [.button(0, down: false), draws(0.25, 0.25)], "a drag of the hand ends first")
        c.began([finger(3, 620, 420)], 1.8)
        c.moved([finger(1, 700, 500), finger(3, 700, 520)], 1.9)
        c.ended([1, 3], 2)
        c.frame(3)
        XCTAssertEqual(sent.count, 2, "\(sent)")
        XCTAssertTrue(c.penEnded(2, at(250, 225)))
        sent = []
        c.began([finger(4, 500, 350)], 4)
        c.ended([4], 4.1)
        XCTAssertEqual(sent, [.move(x: 0.5, y: 0.5), .button(0, down: true), .button(0, down: false)], "then a finger is a finger again")
    }

    func testAKeyOfTheRowGoesWithOneLine() {
        let c = controls()
        c.tapModifier(.shift)
        XCTAssertTrue(c.penBegan(1, at(250, 225)))
        XCTAssertNotEqual(c.latch[.shift], .off)
        XCTAssertTrue(c.penEnded(1, at(250, 225)))
        XCTAssertEqual(c.latch[.shift], .off)
    }
}

/// Pen and game controllers against the mock host. It takes four controllers, and the south button shakes them.
final class PenPadTests: XCTestCase {
    private var hosts: [MockHost] = []
    override func tearDown() { hosts = [] }

    private func session(_ options: [String] = []) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"] + options)
        hosts.append(host)
        let c = Client(host)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.host != .unknown && c.state.caps.contains(.scroll) && c.state.padCaps != nil }, "\(c.state)")
        return (host, c)
    }

    /// What the host heard of one kind, one line each.
    private func heard(_ host: MockHost, _ kind: String) -> [String] {
        host.log.split(separator: "\n").compactMap { l in l.range(of: ": \(kind) {").map { String(l[$0.lowerBound...]) } }
    }
    private func hears(_ host: MockHost, _ kind: String, _ part: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(until(5) { heard(host, kind).last?.contains(part) == true }, "\(kind) \(part): \(heard(host, kind).suffix(3))", file: file, line: line)
    }
    private func pen(_ flags: PenState.Flags, _ x: Float = 0.5) -> LinkInput { .pen(PenState(flags: flags, x: x, y: 0.25, pressure: flags.contains(.touches) ? 32768 : 0, tiltX: 30, tiltY: -10, rotation: 90)) }
    private func pressed(_ b: PadButtons, _ x: Int16 = 0) -> PadState {
        var s = PadState()
        s.buttons = b
        s.leftX = x
        return s
    }

    func testAnnouncesBoth() throws {
        let (host, c) = try session()
        let said = try XCTUnwrap(host.log.components(separatedBy: "caps=0b").dropFirst().first?.prefix { "01".contains($0) })
        let caps = CodecCaps(rawValue: try XCTUnwrap(UInt32(said, radix: 2)))
        XCTAssertTrue(caps.isSuperset(of: [.pointerInput, .gamepads, .inputExt]))
        XCTAssertTrue(caps.isDisjoint(with: [.streams, .secureScreens]))
        XCTAssertTrue(c.state.takesPen)
        XCTAssertEqual(c.state.padCaps, .caps(status: 0, maxPads: 4, features: 1))
        XCTAssertFalse(c.state.padsActive)
    }

    // MARK: Pen

    func testThePenArrives() throws {
        let (host, c) = try session()
        c.link.send(pen(.inRange))
        hears(host, "pen", "{'flags': 1, 'x': 0.5, 'y': 0.25, 'pressure': 0, 'tilt_x': 30, 'tilt_y': -10, 'rotation': 90}")
        c.link.send(pen([.inRange, .touches]))
        hears(host, "pen", "'flags': 3, 'x': 0.5, 'y': 0.25, 'pressure': 32768")
        // It stands still: said again every half second, before the host's 2 seconds are over.
        XCTAssertTrue(until(3) { self.heard(host, "pen").count >= 5 }, "\(heard(host, "pen"))")
        c.link.send(.penLeft)
        hears(host, "pen", "'flags': 0")
        let n = heard(host, "pen").count
        XCTAssertFalse(until(1) { self.heard(host, "pen").count > n }, "nothing more about one that is gone")
    }

    func testLetsGoOfThePen() throws {
        let (host, c) = try session()
        c.link.send(pen([.inRange, .touches]))
        hears(host, "pen", "'flags': 3")
        c.link.send(.releaseAll)
        c.link.send(pen([.inRange, .touches], 0.75))
        XCTAssertTrue(until(5) { host.log.contains("ReleaseAll") })
        XCTAssertFalse(until(1) { self.heard(host, "pen").count > 1 }, "it has to be lifted first: \(heard(host, "pen"))")
        c.link.send(pen(.inRange, 0.75))
        c.link.send(pen([.inRange, .touches], 0.75))
        hears(host, "pen", "'flags': 3, 'x': 0.75")
    }

    func testAPenFromBeforeTheConnectionDoesNotDraw() throws {
        let (host, c) = try session()
        c.link.send(pen([.inRange, .touches]))
        hears(host, "pen", "'flags': 3")
        host.clearLog()
        c.link.reconnect()
        XCTAssertTrue(until(10) { c.phases.filter { $0 == .streaming }.count == 2 && c.state.takesPen }, host.log)
        c.link.send(pen([.inRange, .touches], 0.75))
        XCTAssertFalse(until(0.7) { !self.heard(host, "pen").isEmpty })
        c.link.send(.penLeft)
        c.link.send(pen([.inRange, .touches], 0.25))
        hears(host, "pen", "'flags': 3, 'x': 0.25")
    }

    func testAHostWithoutPen() throws {
        let (host, c) = try session(["--no-pen"])
        XCTAssertFalse(c.state.takesPen)
        c.link.send(pen([.inRange, .touches]))
        c.link.send(.button(0, down: true))
        XCTAssertTrue(until(5) { host.log.contains("MouseButton") }, host.log)
        XCTAssertEqual(heard(host, "pen"), [])
    }

    func testThePenStopsTyping() throws {
        let (host, c) = try session()
        c.link.type(try ClipboardTyping.Text(String(repeating: "a line of text\n", count: 200)))
        XCTAssertTrue(until(5) { c.notices.contains(ClipboardTyping.started) && host.log.contains("Text ") }, host.log)
        c.link.send(pen([.inRange, .touches]))
        XCTAssertTrue(until(5) { c.notices.contains(ClipboardTyping.stopped) })
        c.link.send(pen(.inRange))
        c.link.send(pen([.inRange, .touches], 0.75))
        hears(host, "pen", "'flags': 3, 'x': 0.75")
        XCTAssertEqual(heard(host, "pen").count, 1, "the touch that stopped it does nothing else")
    }

    // MARK: Game controllers

    func testAController() throws {
        let (host, c) = try session()
        c.link.padPlugged(7, .playStation, rumble: true)
        hears(host, "attach", "{'pad': 0, 'kind': 2, 'features': 1}")
        XCTAssertTrue(until(5) { c.notices.contains("Controller connected to the Mac") }, "\(c.notices)")
        // Not in front: it stays here.
        c.link.padState(7, pressed(.east))
        XCTAssertFalse(until(0.3) { !self.heard(host, "state").isEmpty })
        c.link.setPadsActive(true)
        XCTAssertTrue(until(5) { c.state.padsActive })
        hears(host, "state", "'held': 0,")
        c.link.padState(7, pressed([.east, .south], -5))
        hears(host, "state", "'held': 1, 'lt': 0, 'rt': 0, 'lx': -5")  // east was held since before
        XCTAssertTrue(until(5) { c.rumbles == [[7, 65535, 0]] }, "\(c.rumbles)")
        c.link.padState(7, pressed([]))
        XCTAssertTrue(until(5) { c.rumbles == [[7, 65535, 0], [7, 0, 0]] }, "\(c.rumbles)")
        c.link.padGone(7)
        hears(host, "detach", "{'pad': 0}")
    }

    func testLetsGoWhenTheScreenHangs() throws {
        let (host, c) = try session()
        c.link.padPlugged(1, .xbox, rumble: true)
        XCTAssertTrue(until(5) { !c.notices.isEmpty })
        c.link.setPadsActive(true)
        c.link.padState(1, pressed(.south))
        hears(host, "state", "'held': 1,")
        XCTAssertTrue(until(1.5) { self.heard(host, "state").filter { $0.contains("'held': 1,") }.count >= 2 }, "said again while it is held")
        XCTAssertTrue(until(3) { !c.state.padsActive })
        XCTAssertTrue(until(2) { host.log.contains("ReleaseAll") })
        XCTAssertEqual(c.rumbles.last, [1, 0, 0])
    }

    func testTheAppLeavesAndComesBack() throws {
        let (host, c) = try session()
        c.link.padPlugged(1, .xbox, rumble: true)
        XCTAssertTrue(until(5) { !c.notices.isEmpty })
        c.link.setPadsActive(true)
        c.link.padState(1, pressed(.south))
        XCTAssertTrue(until(5) { c.rumbles == [[1, 65535, 0]] })
        c.link.enterBackground()
        XCTAssertTrue(until(5) { !c.state.padsActive && host.log.contains("ReleaseAll") })
        XCTAssertEqual(c.rumbles, [[1, 65535, 0], [1, 0, 0]])
        let n = heard(host, "state").count
        c.link.padState(1, pressed([.south, .north]))
        XCTAssertFalse(until(0.7) { self.heard(host, "state").count > n })
        c.link.enterForeground()
        XCTAssertFalse(until(0.3) { c.state.padsActive }, "the app says when")
        c.link.setPadsActive(true)
        XCTAssertTrue(until(5) { self.heard(host, "state").count > n })
        hears(host, "state", "'held': 0,")
        XCTAssertEqual(heard(host, "attach").count, 1, "it was connected all the time")

        // Gone for longer: the connection ends, and the host unplugs it.
        c.link.padState(1, pressed([]))
        c.link.padState(1, pressed(.south))
        XCTAssertTrue(until(5) { c.rumbles.last == [1, 65535, 0] })
        c.link.enterBackground()
        c.link.leaveNow {}
        XCTAssertTrue(until(5) { c.state.phase == .paused && c.rumbles.last == [1, 0, 0] })
        XCTAssertNil(c.state.padCaps)
        c.link.enterForeground()
        XCTAssertTrue(until(10) { self.heard(host, "attach").count == 2 }, "and is there again in the next one")
    }

    func testTheEndStopsTheMotors() throws {
        let (host, c) = try session()
        c.link.padPlugged(1, .xbox, rumble: true)
        XCTAssertTrue(until(5) { !c.notices.isEmpty })
        c.link.setPadsActive(true)
        c.link.padState(1, pressed(.south))
        XCTAssertTrue(until(5) { c.rumbles == [[1, 65535, 0]] })
        host.stop()
        XCTAssertTrue(until(5) { c.rumbles.last == [1, 0, 0] && !c.state.padsActive })
    }

    func testTheSetting() throws {
        let (host, c) = try session()
        c.link.setPadsEnabled(false)
        c.link.padPlugged(1, .xbox, rumble: false)
        XCTAssertFalse(until(0.3) { !self.heard(host, "attach").isEmpty })
        c.link.setPadsEnabled(true)
        hears(host, "attach", "{'pad': 0, 'kind': 1, 'features': 0}")
        c.link.setPadsEnabled(false)
        hears(host, "detach", "{'pad': 0}")
    }

    func testSaysOnceWhyNothingHappens() throws {
        let (host, c) = try session(["--pad-status", "3"])
        XCTAssertEqual(c.state.padCaps, .caps(status: 3, maxPads: 0, features: 0))
        c.link.padPlugged(1, .xbox, rumble: true)
        c.link.setPadsActive(true)
        XCTAssertFalse(until(0.3) { !c.notices.isEmpty }, "not before somebody plays")
        for _ in 0..<3 { for b in [PadButtons.south, []] { c.link.padState(1, pressed(b)) } }
        XCTAssertTrue(until(5) { !c.notices.isEmpty })
        XCTAssertFalse(until(0.3) { c.notices != ["Game controllers are turned off on the Mac"] }, "\(c.notices)")
        XCTAssertEqual(heard(host, "attach") + heard(host, "state"), [])
    }

    func testNoRoom() throws {
        let (host, c) = try session()
        for id in 1...5 { c.link.padPlugged(UInt64(id), .xbox, rumble: false) }
        XCTAssertTrue(until(5) { self.heard(host, "attach").count == 4 })
        XCTAssertFalse(until(0.3) { self.heard(host, "attach").count > 4 }, "never more than the host takes")
        c.link.padGone(2)
        XCTAssertTrue(until(5) { self.heard(host, "attach").count == 5 }, "the fifth gets the place")
    }
}
