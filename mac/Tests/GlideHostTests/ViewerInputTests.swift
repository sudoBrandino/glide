import Foundation
import GlideCore
import Testing

// MARK: The Mac viewer's input extensions (PROTOCOL.md §3.6)

@Suite struct ViewerInputTests {
    private func input(_ caps: InputCaps = .all) -> ViewerInput {
        var i = ViewerInput()
        i.caps = caps
        return i
    }

    /// Messages are compared by their bytes.
    private func same(_ a: [ClientMessage], _ b: [ClientMessage]) -> Bool { a.map(\.encoded) == b.map(\.encoded) }

    @Test func scrollingKeepsItsSourceWhenThePCTakesIt() {
        #expect(same([input().scroll(dx: 0, dy: 0.25, precise: true)], [.scroll(precise: true, dx: 0, dy: 0.25)]))
        #expect(same([input().scroll(dx: 0, dy: 1, precise: false)], [.scroll(precise: false, dx: 0, dy: 1)]))
        #expect(same([ViewerInput().scroll(dx: 0, dy: 0.25, precise: true)], [.mouseWheel(dx: 0, dy: 0.25)]), "an older Glide")
    }

    /// What `i` sends for each motion in turn.
    private func moves(_ i: ViewerInput, _ m: [(Double, Double)]) -> [ClientMessage] {
        var i = i
        return m.flatMap { i.motion(dx: $0.0, dy: $0.1) }
    }

    @Test func slowMotionAddsUp() {
        #expect(moves(input(), [(0.4, -0.6), (0, 0)]).isEmpty)
        #expect(same(moves(input(), [(0.4, -0.6), (0.4, -0.6), (0.4, 0)]), [.mouseDelta(dx: 0, dy: -1), .mouseDelta(dx: 1, dy: 0)]))
    }

    @Test func largeMotionIsSplit() {
        #expect(same(moves(input(), [(40_000, -5)]), [.mouseDelta(dx: 32_767, dy: -5), .mouseDelta(dx: 7_233, dy: 0)]))
        #expect(moves(input(), [(.infinity, 1), (0, .nan)]).isEmpty)
        #expect(moves(input(), [(1e300, 0)]).count == 7)
        #expect(moves(ViewerInput(), [(5, 5)]).isEmpty, "an older Glide")
    }

    @Test func theKeypadTypesDigitsUntilClearIsPressed() {
        func locks(_ i: ViewerInput, caps: Bool = false) -> Data? { i.locks(capsLock: caps)?.encoded }
        func state(_ l: UInt8) -> Data { ClientMessage.keyExtra(.lockState(l)).encoded }
        var i = input()
        #expect(locks(i) == state(KeyExtra.numLock))
        #expect(locks(i, caps: true) == state(KeyExtra.numLock | KeyExtra.capsLock))
        // Pressed, held, released, pressed again.
        let changed = [true, true, false].map { i.numLockKey(down: $0) }
        #expect(changed == [true, false, false])
        #expect(locks(i) == state(0))
        let again = i.numLockKey(down: true)
        #expect(again && i.numLock)
        #expect(locks(input([.scroll, .relative]), caps: true) == nil)
    }

    @Test func mediaKeys() {
        func key(_ code: Int, _ state: Int) -> (usage: UInt16, down: Bool)? { ViewerInput.mediaKey(subtype: 8, data1: code << 16 | state << 8) }
        #expect(key(16, 0x0A)?.usage == 0xCD && key(16, 0x0A)?.down == true)
        #expect(key(16, 0x0B)?.down == false)
        #expect(key(19, 0x0A)?.usage == 0xB5 && key(20, 0x0A)?.usage == 0xB6)
        #expect([0, 1, 2, 3, 7].allSatisfy { key($0, 0x0A) == nil }, "volume and brightness stay on this Mac")
        #expect(ViewerInput.mediaKey(subtype: 7, data1: 16 << 16 | 0x0A00) == nil)
    }

    @Test func theMenuOffersTypingOnlyWhereItWorks() {
        var s = SessionMenuState(computer: "Gaming PC", streaming: true)
        func offered() -> SessionMenuItem? {
            SessionMenu.build(s).first { if case .command(.typeClipboard, _, _, _) = $0 { return true } else { return false } }
        }
        #expect(offered() == nil, "an older Glide, or not allowed")
        for now in [true, false] {
            s.typesClipboard = now
            #expect(offered() == .command(.typeClipboard, "Type the Clipboard", enabled: now))
        }
        s.control = false
        #expect(offered() == nil)
    }

    @Test func theMenuOffersTheRelativeMouseOnlyWhereItWorks() {
        var s = SessionMenuState(computer: "Gaming PC", streaming: true)
        func offered() -> SessionMenuItem? {
            SessionMenu.submenu(.input, s)?.first { if case .command(.toggleRelativeMouse, _, _, _) = $0 { return true } else { return false } }
        }
        #expect(offered() == nil, "an older Glide")
        s.relativeMouse = true
        #expect(offered() == .command(.toggleRelativeMouse, "Relative Mouse (Games, 3D)", checked: true))
        s.inputReachesScreen = false
        #expect(offered() == .command(.toggleRelativeMouse, "Relative Mouse (Games, 3D)", checked: true, enabled: false))
        s.control = false
        #expect(offered() == nil)
    }
}
