import XCTest
@testable import GlideCore
@testable import GlideKit

final class TypingTests: XCTestCase {
    private let here = ClipboardTyping.Now(window: 7, takes: true, connection: 3, host: .mac)

    private func steps(_ s: String) throws -> [String] {
        try ClipboardTyping.Text(s).steps.map {
            switch $0 {
            case let .text(t): return t.string
            case let .key(u): return u == 0x28 ? "⏎" : "⇥"
            }
        }
    }

    private func refused(_ s: String) -> String? {
        do { _ = try ClipboardTyping.Text(s); return nil } catch { return (error as? ClipboardTyping.Refused)?.why }
    }

    /// The names of the messages, and what is typed.
    private func sent(_ n: ClipboardTyping.Next) -> [String]? {
        guard case let .send(m) = n else { return nil }
        return m.map {
            switch $0 {
            case .releaseAll: return "release"
            case let .keyExtra(.text(t)): return t.string
            case let .key(u, down): return "\(u) \(down)"
            default: return "?"
            }
        }
    }

    func testWhatIsTyped() throws {
        XCTAssertEqual(try steps("a\r\nb\rc\u{2028}d\u{B}e"), ["a", "⏎", "b", "⏎", "c", "⏎", "d", "⏎", "e"])
        XCTAssertEqual(try steps("\n\ta\t\tb\n\n"), ["⏎", "⇥", "a", "⇥", "⇥", "b"], "no Return at the end")
        XCTAssertEqual(try steps("a\0\u{1B}[31m\u{F700}b"), ["a[31mb"], "no control characters")
        XCTAssertEqual(try steps(String(repeating: "0123456789", count: 5)).map(\.count), [20, 20, 10])
        let family = String(repeating: "👩‍👩‍👧‍👦", count: 60)
        XCTAssertEqual(try steps(family).joined(), family)
        XCTAssertTrue(try steps(family).allSatisfy { $0.utf8.count <= 256 && $0.hasPrefix("👩‍👩‍👧‍👦") })
        for nothing in ["", "\r\n\n", "\0\u{7F}"] { XCTAssertEqual(refused(nothing), "There is no text on the clipboard.") }
        XCTAssertNil(refused(String(repeating: "é", count: 5000) + "\n"))
        XCTAssertEqual(refused(String(repeating: "é", count: 5001)), "The clipboard has 5001 characters. That is too much to type: 5000 is the most.")
    }

    func testAsksOnlyBeforeKeys() throws {
        let q = { (s: String) in try ClipboardTyping.Text(s).question(on: "STUDIO") }
        XCTAssertNil(try q("only text\n"))
        XCTAssertEqual(try q("a\nb"), .init(title: "Type the clipboard on “STUDIO”?",
                                            text: "It has 1 line break. Glide presses Return for each. That can send a message or run a command.\n\nAny key or click stops it.", yes: "Type It"))
        XCTAssertTrue(try XCTUnwrap(q("a\tb\nc\nd")).text.hasPrefix("It has 2 line breaks and 1 tab. Glide presses Return and Tab for them."))
        XCTAssertEqual("\(try ClipboardTyping.Text("hunter2"))", "text")
    }

    func testTypesWithPauses() throws {
        var t = ClipboardTyping()
        t.start(try .init(String(repeating: "x", count: 25) + "\ny"), window: 7, connection: 3, at: 10)
        XCTAssertEqual(sent(t.step(here, at: 10)), ["release", String(repeating: "x", count: 20)])
        XCTAssertNil(sent(t.step(here, at: 10.02)))
        XCTAssertEqual(sent(t.step(here, at: 15)), ["xxxxx"])
        XCTAssertNil(sent(t.step(here, at: 15)), "a pause isn't caught up on")
        XCTAssertEqual(sent(t.step(here, at: 15.05)), ["40 true", "40 false"])
        XCTAssertTrue(t.isOn)
        XCTAssertEqual(sent(t.step(here, at: 15.1)), ["y"])
        XCTAssertFalse(t.isOn || t.stop())
        XCTAssertEqual(t.press(1, down: true, at: 15.2), .passes)
    }

    func testAPCGetsAsMuchTimeAsItNeeds() throws {
        for host in [HostType.windows, .unknown] {
            var t = ClipboardTyping(), now = here
            now.host = host
            t.start(try .init(String(repeating: "x", count: 25)), window: 7, connection: 3, at: 10)
            XCTAssertNotNil(sent(t.step(now, at: 10)))
            XCTAssertNil(sent(t.step(now, at: 10.42)))
            XCTAssertEqual(sent(t.step(now, at: 10.44)), ["xxxxx"])
        }
    }

    func testAKeyStopsItAndDoesNothingElse() throws {
        var t = ClipboardTyping()
        let text = try ClipboardTyping.Text(String(repeating: "x", count: 100))
        t.start(text, window: 7, connection: 3, at: 10)
        _ = t.step(here, at: 10)
        XCTAssertEqual(t.press(9, down: false, at: 10), .passes, "the key that chose it")
        XCTAssertEqual(t.press(0xE0, down: true, at: 10), .stops)
        XCTAssertNil(sent(t.step(here, at: 11)))
        XCTAssertEqual([t.press(6, down: true, at: 11), t.press(6, down: false, at: 11), t.press(0xE0, down: false, at: 11)], [.swallowed, .swallowed, .swallowed], "Ctrl+C")
        XCTAssertEqual(t.press(6, down: true, at: 11), .passes)
        t.start(text, window: 7, connection: 3, at: 10)
        XCTAssertEqual(t.press(1, down: true, at: 12), .stops)
        XCTAssertEqual(t.press(2, down: true, at: 18), .passes, "its release was lost")
    }

    func testWhatIsMissingIsSaidOnceWhenItIsOver() throws {
        var t = ClipboardTyping()
        let text = try ClipboardTyping.Text(String(repeating: "x", count: 30))
        t.start(text, window: 7, connection: 3, at: 10)
        _ = t.step(here, at: 10)
        XCTAssertFalse(t.missed(), "still typing")
        XCTAssertFalse(t.isOverWithGaps())
        _ = t.step(here, at: 11)
        XCTAssertFalse(t.isOn)
        XCTAssertTrue(t.isOverWithGaps())
        XCTAssertFalse(t.isOverWithGaps())
        XCTAssertTrue(t.missed(), "typed on the phone's keyboard")
        t.start(text, window: 7, connection: 3, at: 20)
        _ = t.missed()
        _ = t.press(1, down: true, at: 20)
        XCTAssertFalse(t.isOverWithGaps(), "stopped: that says enough")
    }

    func testEndsWithTheWindowTheDesktopAndTheConnection() throws {
        let text = try ClipboardTyping.Text(String(repeating: "x", count: 100))
        for gone in [ClipboardTyping.Now(window: nil, takes: true, connection: 3, host: .mac), .init(window: 8, takes: true, connection: 3, host: .mac), .init(window: 7, takes: false, connection: 3, host: .mac)] {
            var t = ClipboardTyping()
            t.start(text, window: 7, connection: 3, at: 10)
            guard case .wait = t.step(gone, at: 10) else { return XCTFail("the menu may still be closing") }
            XCTAssertNotNil(sent(t.step(here, at: 10.1)))
            guard case .stopped = t.step(gone, at: 10.1) else { return XCTFail("at once: \(gone)") }
            XCTAssertNil(sent(t.step(here, at: 11)), "it doesn't go on")
            t.start(text, window: 7, connection: 3, at: 10)
            guard case .stopped = t.step(gone, at: 11) else { return XCTFail("the keyboard didn't come") }
        }
        var t = ClipboardTyping()
        t.start(text, window: 7, connection: 3, at: 10)
        guard case .wait = t.step(.init(window: 7, takes: true, connection: 4, host: .mac), at: 10) else { return XCTFail("another connection") }
        XCTAssertFalse(t.isOn)
    }
}
