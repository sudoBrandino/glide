import CoreGraphics
import Foundation
import GlideCore
import XCTest
@testable import GlideKit

/// Where the picture of another display goes, instead of a window.
private final class Screen: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0, made = 0, shapes: [SessionLink.Cursor] = [], at: [CGPoint] = [], from: [CGPoint] = [], over: [ExtraOutput.End] = [], pause = 0.0

    var frames: Int { lock.withLock { count } }
    var decoders: Int { lock.withLock { made } }
    var cursors: [SessionLink.Cursor] { lock.withLock { shapes } }
    var pointers: [CGPoint] { lock.withLock { at } }
    var drags: [CGPoint] { lock.withLock { from } }
    var ends: [ExtraOutput.End] { lock.withLock { over } }
    /// The next picture takes this long.
    func stall(_ seconds: Double) { lock.withLock { pause = seconds } }

    var output: ExtraOutput {
        var o = ExtraOutput()
        o.makeVideo = { [self] failed in
            lock.withLock { made += 1 }
            return Client.Video({ [self] _ in
                let s = lock.withLock { count += 1; defer { pause = 0 }; return pause }
                if s > 0 { Thread.sleep(forTimeInterval: s) }
            }, failed: failed)
        }
        o.onCursor = { [self] c in lock.withLock { shapes.append(c) } }
        o.onHostPointer = { [self] p in lock.withLock { at.append(p) } }
        o.onDragged = { [self] p in lock.withLock { from.append(p) } }
        o.onEnd = { [self] e in lock.withLock { over.append(e) } }
        return o
    }
}

/// Several displays at the same time (PROTOCOL.md §13) against the mock host: 1 is built in, 5 is a display to its right, 6 the
/// one to the right of that, 9 is below the first.
final class MultiDisplayTests: XCTestCase {
    private var hosts: [MockHost] = []
    private let window = CGSize(width: 1600, height: 1000)

    override func tearDown() { hosts = [] }

    private func session(_ options: [String] = ["--displays", "3"], offers: Bool = true) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--no-audio"] + options)
        hosts.append(host)
        let c = Client(host)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.displays != nil && c.state.caps.contains(.scroll) }, "\(c.state)")
        if offers { XCTAssertTrue(until(5) { c.state.offersExtraDisplays }, host.log) }
        return (host, c)
    }

    /// Its picture is there.
    private func open(_ c: Client, _ display: UInt32, _ s: Screen, file: StaticString = #filePath, line: UInt = #line) -> Int {
        let id = c.link.openExtraDisplay(display, pixels: window, s.output)
        XCTAssertTrue(until(5) { s.frames > 2 && self.extra(c, id)?.video != nil }, "\(c.state.extras) \(c.log)", file: file, line: line)
        return id
    }
    private func extra(_ c: Client, _ id: Int) -> ExtraDisplay? { c.state.extras.first { $0.id == id } }
    private func hears(_ h: MockHost, _ words: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(until(5) { h.log.contains(words) }, "\(words)\n\(h.log)", file: file, line: line)
    }
    private func count(_ h: MockHost, _ words: String) -> Int { h.log.components(separatedBy: words).count - 1 }

    // MARK: What is said

    func testAnnouncesStreamsOnly() throws {
        let (host, c) = try session()
        let said = try XCTUnwrap(host.log.components(separatedBy: "caps=0b").dropFirst().first?.prefix { "01".contains($0) })
        let caps = CodecCaps(rawValue: try XCTUnwrap(UInt32(said, radix: 2)))
        XCTAssertTrue(caps.isSuperset(of: [.streams, .displays]))
        XCTAssertTrue(caps.isDisjoint(with: [.secureScreens, .viewerFileClip]))
        XCTAssertEqual(c.state.streamCapsMax, 3)
        XCTAssertEqual(c.state.otherDisplays.map(\.id), [5, 6])
    }

    /// Nothing but what somebody asks for.
    func testOpensNothingByItself() throws {
        let (host, c) = try session()
        c.link.focusStream(nil)  // as every window that comes to the front
        Thread.sleep(forTimeInterval: 2.5)
        XCTAssertFalse(host.log.contains("StreamOpen"))
        XCTAssertFalse(host.log.contains("StreamFocus"))
        XCTAssertEqual(c.state.extras, [])
    }

    func testHostsWithoutIt() throws {
        for options in [["--displays", "3", "--max-streams", "0"], ["--displays", "1"]] {
            let (host, c) = try session(options, offers: false)
            Thread.sleep(forTimeInterval: 0.3)
            XCTAssertFalse(c.state.offersExtraDisplays)
            XCTAssertFalse(c.state.hasRoomForExtraDisplay)
            let s = Screen()
            c.link.openExtraDisplay(5, pixels: window, s.output)
            XCTAssertTrue(until(2) { s.ends == [.refused] })
            XCTAssertFalse(host.log.contains("StreamOpen"))
        }
    }

    // MARK: One more display

    func testSavedLimitsReachTheHostOnBothDisplays() throws {
        let suite = "glide-limits-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("1920", forKey: SessionPreferences.resolutionKey)
        defaults.set(30, forKey: SessionPreferences.frameRateKey)
        defaults.set(false, forKey: SessionPreferences.udpKey)
        defaults.set(true, forKey: SessionPreferences.mutedKey)
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--displays", "3"])
        hosts.append(host)
        let prefs = SessionPreferences(isPad: true, defaults: defaults)
        let c = Client(host, screen: CGSize(width: 3840, height: 2160), preferences: prefs)
        XCTAssertTrue(c.pair(), host.log)
        hears(host, "view=1920x1080 mode=0 max_fps=30")
        let said = try XCTUnwrap(host.log.components(separatedBy: "caps=0b").dropFirst().first?.prefix { "01".contains($0) })
        XCTAssertFalse(CodecCaps(rawValue: try XCTUnwrap(UInt32(said, radix: 2))).contains(.udpVideo))
        XCTAssertTrue(c.state.muted)
        XCTAssertTrue(until(5) { c.state.offersExtraDisplays }, host.log)
        let s = Screen(), id = open(c, 5, s)
        c.link.zoomExtraDisplay(id, 2)
        hears(host, "stream 1: ViewSize 1920x1200")
    }

    func testCursorChangesWithoutMotion() throws {
        let streams = LinkStreams(queue: .main, resolution: .display)
        var updates: [SessionLink.Cursor] = []
        streams.onMainCursor = { updates.append($0) }
        var cache = ViewerCursorCache()
        let shape = try XCTUnwrap(cache.define(1, w: 1, h: 1, hotX: 4, hotY: 5, bgra: Data([255, 100, 0, 128])))
        streams.hostPointer(.zero, visible: false)
        streams.cursor(shape)
        streams.hostPointer(CGPoint(x: 0.5, y: 0.5), visible: false)
        streams.hostPointer(nil, visible: true)
        XCTAssertEqual(updates, [.visible(false), .shape(w: 1, h: 1, hotX: 0, hotY: 0, bgra: Data([128, 50, 0, 128])), .visible(true)])
    }

    func testShowsAnotherDisplay() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s), was = c.frames
        let e = try XCTUnwrap(extra(c, id))
        XCTAssertEqual([e.display], [5])
        XCTAssertEqual(e.name, c.state.displays?.shortName(5))
        XCTAssertNil(e.trouble)
        XCTAssertEqual(c.state.extra(showing: 5)?.id, id)
        XCTAssertNil(c.state.extra(showing: 6))
        XCTAssertTrue(until(5) { c.frames > was + 5 }, "the main one goes on")
        XCTAssertTrue(s.cursors.contains { if case .shape = $0 { true } else { false } }, "the shape from before")
        XCTAssertTrue(s.cursors.contains(.visible(false)), "the pointer starts on the main display")
        // As many pixels as the window has, which is less than the display.
        hears(host, "StreamOpen {'stream': 1, 'display_id': 5, 'view_w': 1600, 'view_h': 1000}")
        XCTAssertEqual(s.decoders, 1)
    }

    func testPointerGoesToTheDisplayOfTheWindow() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.focusStream(id)
        hears(host, "StreamFocus {'stream': 1}")
        c.link.send(.move(x: 0.5, y: 0.25), in: id)
        c.link.send(.button(0, down: true), in: id)
        c.link.send(.button(0, down: false), in: id)
        c.link.send(.key(0x04, down: true), in: id)
        c.link.send(.key(0x04, down: false), in: id)
        hears(host, "stream 1: MouseMove x=0.5000 y=0.2500 on display 5")
        hears(host, "MouseButton L up")
        hears(host, "Key usage=0x04 up")
        // It is drawn where the other computer has it, and nowhere else.
        XCTAssertTrue(until(5) { s.pointers == [CGPoint(x: 0.5, y: 0.25)] && s.cursors.last == .visible(true) && c.cursors.last == .visible(false) }, "\(s.cursors) \(c.cursors)")

        c.link.focusStream(nil)
        hears(host, "StreamFocus {'stream': 0}")
        c.link.send(.move(x: 0.75, y: 0.5))
        hears(host, "MouseMove x=0.7500 y=0.5000")
        XCTAssertTrue(until(5) { s.cursors.last == .visible(false) && c.cursors.last == .visible(true) }, "\(s.cursors) \(c.cursors)")
        XCTAssertEqual(count(host, "StreamFocus"), 2)
    }

    /// With two fingers on a trackpad nothing says where: the pointer first comes to that window's display.
    func testScrollsInTheWindow() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.send(.move(x: 0.5, y: 0.5))
        hears(host, "MouseMove x=0.5000 y=0.5000")
        c.link.send(.scroll(dx: 0, dy: 1, precise: false), in: id)
        hears(host, "Scroll discrete")
        let before = try XCTUnwrap(host.log.components(separatedBy: "Scroll discrete").first)
        XCTAssertTrue(before.contains("stream 1: MouseMove x=0.5000 y=0.5000 on display 5"), host.log)
        c.link.send(.scroll(dx: 0, dy: 1, precise: false), in: id)
        XCTAssertTrue(until(5) { self.count(host, "Scroll discrete") == 2 })
        XCTAssertEqual(count(host, "on display 5"), 1, "it is there already")
    }

    /// As on the real desk (`DisplayDesk.cross`).
    func testADragGoesOnInTheNextWindow() throws {
        let (host, c) = try session()
        let s = Screen()
        _ = open(c, 5, s)
        // Display 1 is 1512 points wide, 5 begins right of it and 300 points higher.
        c.link.send(.move(x: 1.6, y: 0.5))
        let x = (1.6 * 1512 - 1512) / 1920, y = (0.5 * 982 + 300) / 1080
        XCTAssertTrue(until(5) { s.drags.count == 1 })
        XCTAssertEqual(s.drags[0].x, x, accuracy: 1e-6)
        XCTAssertEqual(s.drags[0].y, y, accuracy: 1e-6)
        hears(host, String(format: "stream 1: MouseMove x=%.4f y=%.4f on display 5", x, y))
        // Nothing is on the left: it stays at the edge.
        c.link.send(.move(x: -0.5, y: 0.5))
        XCTAssertTrue(until(5) { c.cursors.last == .visible(true) && s.cursors.last == .visible(false) })
        XCTAssertEqual(s.drags.count, 1)
    }

    func testPenInTheWindow() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        XCTAssertTrue(until(5) { c.state.takesPen })
        let p = PenState(flags: [.inRange, .touches], x: 0.5, y: 0.5, pressure: 1000)
        c.link.send(.pen(p), in: id)
        XCTAssertTrue(until(5) { host.log.contains("stream 1: pen") }, host.log)
        // It leaves one display before it is on another.
        c.link.send(.pen(PenState(flags: .inRange, x: 0.25, y: 0.5)))
        XCTAssertTrue(until(5) { self.count(host, "stream 1: pen") >= 2 && self.count(host, ": pen") > self.count(host, "stream 1: pen") }, host.log)
    }

    func testSizeFollowsWindowAndZoom() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.resizeExtraDisplay(id, pixels: CGSize(width: 2000, height: 1200))
        hears(host, "stream 1: ViewSize 2000x1200")
        c.link.zoomExtraDisplay(id, 1.5)
        hears(host, "stream 1: ViewSize 3000x1800")
        c.link.zoomExtraDisplay(id, 4)
        hears(host, "stream 1: ViewSize 3840x")
        XCTAssertFalse(host.log.contains("stream 1: ViewSize 2000x1200\n") && host.log.contains(": ViewSize 2000x1200\n") && count(host, ": ViewSize 2000x1200") > 1, "only that window's")
    }

    // MARK: The end

    func testClose() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.focusStream(id)
        c.link.closeExtraDisplay(id)
        hears(host, "StreamClose {'stream': 1}")
        hears(host, "stream 1: ended, reason 0")
        XCTAssertTrue(until(5) { c.state.extras.isEmpty && s.ends == [.closed] })
        hears(host, "StreamFocus {'stream': 0}")
        let last = s.frames, main = c.frames
        XCTAssertTrue(until(5) { c.frames > main + 5 })
        XCTAssertEqual(s.frames, last)
        XCTAssertEqual(c.state.phase, .streaming)
        // Again, with a new number.
        let again = Screen()
        XCTAssertNotEqual(open(c, 5, again), id)
        XCTAssertEqual(s.ends, [.closed])
    }

    func testTheHostRefuses() throws {
        let (host, c) = try session(["--displays", "4", "--max-streams", "1"])
        let a = Screen(), b = Screen(), main = Screen(), none = Screen()
        _ = open(c, 5, a)
        XCTAssertFalse(c.state.hasRoomForExtraDisplay)
        c.link.openExtraDisplay(6, pixels: window, b.output)
        c.link.openExtraDisplay(1, pixels: window, main.output)
        c.link.openExtraDisplay(99, pixels: window, none.output)
        XCTAssertTrue(until(5) { [b, main, none].allSatisfy { $0.ends == [.refused] } })
        XCTAssertEqual(count(host, "StreamOpen"), 1)
        XCTAssertEqual(a.ends, [])
    }

    func testUnplugged() throws {
        let (host, c) = try session(["--displays", "3", "--display-unplug-after", "3"])
        let s = Screen()
        _ = open(c, 5, s)
        XCTAssertTrue(until(8) { s.ends == [.unplugged] }, host.log)
        XCTAssertTrue(until(2) { c.state.extras.isEmpty && c.state.otherDisplays.map(\.id) == [6] })
        XCTAssertTrue(c.notices.contains { $0.contains("went away") }, "\(c.notices)")
        XCTAssertEqual(c.state.phase, .streaming)
    }

    func testLastVisibleDisplayUnpluggedWhileMainWindowIsHidden() throws {
        let (host, c) = try session(["--displays", "3", "--display-unplug-after", "3"])
        let s = Screen()
        _ = open(c, 5, s)
        c.link.enterBackground()
        hears(host, "StreamClose {'stream': 0}")
        XCTAssertTrue(until(8) { s.ends == [.unplugged] && !c.state.hasVisibleWindow }, host.log)
        c.link.enterForeground()
        XCTAssertTrue(until(5) { c.state.hasVisibleWindow && c.state.phase == .streaming }, host.log)
    }

    /// The main window goes to a display that another one shows: that window closes, and all others stay.
    func testMainWindowTakesTheDisplay() throws {
        let (host, c) = try session()
        let a = Screen(), b = Screen()
        _ = open(c, 5, a)
        let id = open(c, 6, b)
        c.link.selectDisplay(5)
        XCTAssertTrue(until(5) { a.ends == [.taken] && c.state.displays?.streamed == 5 }, host.log)
        XCTAssertEqual(c.state.extras.map(\.id), [id])
        XCTAssertEqual(b.ends, [])
        XCTAssertFalse(c.notices.contains { $0.contains("went away") })
        // The one from before can now have a window.
        let first = Screen()
        _ = open(c, 1, first)
        let main = c.frames, other = b.frames
        XCTAssertTrue(until(5) { c.frames > main + 3 && b.frames > other + 3 })
    }

    func testLeavingEndsAll() throws {
        let (host, c) = try session()
        let a = Screen(), b = Screen()
        _ = open(c, 5, a)
        _ = open(c, 6, b)
        c.link.close()
        XCTAssertTrue(until(5) { a.ends == [.over] && b.ends == [.over] })
        hears(host, "session ended")
        let last = a.frames + b.frames
        Thread.sleep(forTimeInterval: 0.3)
        XCTAssertEqual(a.frames + b.frames, last)
    }

    // MARK: Interruptions

    /// The window waits for the next connection and goes on there, also when the host begins with the display it shows.
    func testComesBackAfterALostConnection() throws {
        let (host, c) = try session()
        c.link.selectDisplay(6)
        XCTAssertTrue(until(5) { c.state.displays?.streamed == 6 })
        let s = Screen(), id = open(c, 1, s)
        host.stop()
        XCTAssertTrue(until(5) { c.state.phase != .streaming })
        XCTAssertEqual(c.state.extras.map(\.id), [id])
        XCTAssertNil(extra(c, id)?.video)
        XCTAssertEqual(extra(c, id)?.display, 0)
        XCTAssertEqual(c.state.streamCapsMax, 0)
        let was = s.frames
        try host.run()
        XCTAssertTrue(until(15) { c.state.phase == .streaming && s.frames > was + 2 && self.extra(c, id)?.video != nil }, host.log)
        XCTAssertEqual(extra(c, id)?.display, 1)
        XCTAssertEqual(c.state.displays?.streamed, 6)
        XCTAssertEqual(s.ends, [])
        XCTAssertEqual(s.decoders, 2)
    }

    /// A window that nobody sees costs nothing.
    func testHiddenWindow() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.showExtraDisplay(id, false)
        hears(host, "StreamClose {'stream': 1}")
        XCTAssertTrue(until(5) { self.extra(c, id) != nil && self.extra(c, id)?.video == nil })
        let last = s.frames
        Thread.sleep(forTimeInterval: 1.5)
        XCTAssertEqual(s.frames, last)
        XCTAssertEqual(count(host, "StreamOpen"), 1)
        c.link.showExtraDisplay(id, true)
        XCTAssertTrue(until(5) { s.frames > last + 2 }, host.log)
        XCTAssertEqual(s.ends, [])
    }

    /// Only the main window leaves the screen: its picture stops, and the session goes on for the other.
    func testMainWindowHidden() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.enterBackground()
        hears(host, "StreamClose {'stream': 0}")
        let left = expectation(description: "left")
        c.link.leaveNow { left.fulfill() }
        wait(for: [left], timeout: 5)
        XCTAssertEqual(c.state.phase, .streaming, "somebody still looks at it")
        XCTAssertTrue(c.state.hasVisibleWindow)
        let main = c.frames, other = s.frames
        XCTAssertTrue(until(5) { s.frames > other + 5 })
        XCTAssertEqual(c.frames, main)
        c.link.enterForeground()
        hears(host, "StreamOpen {'stream': 0")
        XCTAssertTrue(until(5) { c.frames > main + 3 }, host.log)
        XCTAssertEqual(c.state.displays?.streamed, 1)

        // Both leave: it is as with one window.
        c.link.enterBackground()
        c.link.showExtraDisplay(id, false)
        let gone = expectation(description: "gone")
        c.link.leaveNow { gone.fulfill() }
        wait(for: [gone], timeout: 5)
        XCTAssertEqual(c.state.phase, .paused)
        XCTAssertFalse(c.state.hasVisibleWindow)
        // The other window alone brings it back.
        let last = s.frames
        c.link.showExtraDisplay(id, true)
        XCTAssertTrue(until(10) { c.state.phase == .streaming && s.frames > last + 3 }, host.log)
        XCTAssertTrue(c.state.hasVisibleWindow)
        XCTAssertEqual(s.ends, [])
    }

    /// The last window that somebody saw is closed while the main one is hidden.
    func testClosedWhileTheMainWindowIsHidden() throws {
        let (host, c) = try session()
        let s = Screen(), id = open(c, 5, s)
        c.link.enterBackground()
        hears(host, "StreamClose {'stream': 0}")
        c.link.closeExtraDisplay(id)
        XCTAssertTrue(until(5) { s.ends == [.closed] })
        let left = expectation(description: "left")
        c.link.leaveNow { left.fulfill() }
        wait(for: [left], timeout: 5)
        XCTAssertEqual(c.state.phase, .paused)
        let main = c.frames
        c.link.enterForeground()
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.frames > main })
    }

    // MARK: Apart from each other

    /// A decoder that stands still holds up neither the other pictures nor the connection.
    func testAStalledDecoderHoldsUpNothing() throws {
        let (host, c) = try session()
        let a = Screen(), b = Screen()
        let id = open(c, 5, a)
        _ = open(c, 6, b)
        a.stall(3)
        let stood = a.frames
        XCTAssertTrue(until(2) { a.frames > stood })
        let still = a.frames, main = c.frames, other = b.frames, from = Date()
        XCTAssertTrue(until(2) { c.frames > main + 40 && b.frames > other + 40 }, "\(c.frames - main) \(b.frames - other)")
        c.link.send(.key(0x05, down: true), in: id)
        c.link.send(.key(0x05, down: false), in: id)
        XCTAssertTrue(until(1) { host.log.contains("Key usage=0x05 up") })
        XCTAssertLessThan(Date().timeIntervalSince(from), 2.9)
        XCTAssertEqual(a.frames, still, "it stood still all the time")
        // It left pictures out, and asks for a whole new one itself.
        hears(host, "stream 1: RequestKeyframe")
        XCTAssertTrue(until(5) { a.frames > still + 20 })
        XCTAssertEqual(c.state.phase, .streaming)
    }

    /// And the main one doesn't hold up the others.
    func testAStalledMainDecoder() throws {
        let (_, c) = try session()
        let s = Screen()
        _ = open(c, 5, s)
        c.stall(2.5)
        let main = c.frames
        XCTAssertTrue(until(2) { c.frames > main })
        let other = s.frames
        XCTAssertTrue(until(2) { s.frames > other + 40 }, "\(s.frames - other)")
    }
}

/// Several windows of one session: what they share.
final class SeveralWindowsTests: XCTestCase {
    private var sent: [LinkInput] = []

    private func controls(_ m: HeldModifiers, _ mode: TouchMode = .direct) -> SessionControls {
        let c = SessionControls(mode: mode, modifiers: m)
        c.setContent(CGSize(width: 1000, height: 500))
        c.setBounds(CGRect(x: 0, y: 0, width: 1000, height: 500))
        c.send = { [unowned self] in sent.append($0) }
        return c
    }
    private func finger(_ x: CGFloat, _ y: CGFloat) -> TouchEngine.Touch { .init(id: 1, point: CGPoint(x: x, y: y)) }

    /// ⌘ held in one window counts for a tap in another.
    func testHeldModifiersAreShared() {
        let m = HeldModifiers(), a = controls(m), b = controls(m)
        var told = 0
        b.onLatch = { told += 1 }
        a.tapModifier(.command)
        XCTAssertEqual(b.latch[.command], .once)
        XCTAssertEqual(told, 1)
        b.began([finger(500, 250)], 1)
        b.ended([1], 1.1)
        XCTAssertEqual(sent, [.key(0xE3, down: true), .move(x: 0.5, y: 0.5), .button(0, down: true), .button(0, down: false), .key(0xE3, down: false)])
        XCTAssertEqual(a.latch[.command], .off)
        XCTAssertEqual(told, 2)
        XCTAssertEqual(controls(HeldModifiers()).latch, ModifierLatch())
    }

    /// Only a drag says that it is outside, and only with other windows.
    func testOnlyADragLeavesThePicture() {
        for crosses in [false, true] {
            let c = controls(HeldModifiers())
            c.crosses = crosses
            c.hover(CGPoint(x: 1100, y: 250))
            c.mouse(buttons: 1)
            c.hover(CGPoint(x: 1100, y: 250))
            c.mouse(buttons: 0)
            XCTAssertEqual(sent.filter { if case .move = $0 { true } else { false } }, [.move(x: 1, y: 0.5), .move(x: crosses ? 1.1 : 1, y: 0.5)])
            XCTAssertEqual(c.pointer.position, CGPoint(x: 1, y: 0.5))
            sent = []
        }
    }
}
