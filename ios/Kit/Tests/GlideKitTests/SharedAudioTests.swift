import Foundation
@testable import GlideKit
import XCTest

final class SharedAudioTests: XCTestCase {
    private let a = UUID(), b = UUID()
    private var said: [String] = [], works = true

    private func audio() -> SharedAudio {
        SharedAudio(activate: { on in self.said.append(on ? "on" : "off"); return self.works || !on }, restart: { self.said.append("restart") }, retry: { self.said.append("retry") })
    }
    private func seen() -> [String] { defer { said = [] }; return said }

    func testOneOfTwoWindowsCloses() {
        let s = audio()
        s.use(a, true)
        s.use(a, true)
        s.use(b, true)
        XCTAssertEqual(seen(), ["on"])
        s.use(a, false)
        XCTAssertEqual(seen(), [], "the other one still plays")
        s.use(b, false)
        XCTAssertEqual(seen(), ["off"])
    }

    func testComesBackAfterACall() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.use(b, true)
        XCTAssertEqual(seen(), ["on"], "not while the call goes on")
        s.over()
        XCTAssertEqual(seen(), ["on", "restart"])
        s.over()
        XCTAssertEqual(seen(), [], "nothing was taken: the sound isn't cut")
    }

    func testAMissingEndDoesNotKeepLaterSessionsSilent() {
        let s = audio()
        s.use(a, true)
        s.taken()
        s.use(a, false)
        XCTAssertEqual(seen(), ["on"], "iOS has switched it off already")
        s.use(b, true)
        XCTAssertEqual(seen(), ["on"])
    }

    func testConnectsDuringACall() {
        let s = audio()
        works = false
        s.use(a, true)
        s.again()
        XCTAssertEqual(seen(), ["on", "retry", "on", "retry"])
        works = true
        s.again()
        s.again()
        XCTAssertEqual(seen(), ["on", "restart"])
    }

    func testAfterAReset() {
        let s = audio()
        s.reset()
        XCTAssertEqual(seen(), [], "nobody plays")
        s.use(a, true)
        s.taken()
        s.reset()
        XCTAssertEqual(seen(), ["on", "on", "restart"])
    }
}
