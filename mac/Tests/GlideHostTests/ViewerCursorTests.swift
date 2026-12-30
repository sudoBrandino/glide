import Foundation
@testable import glide_host
import Testing

@Suite struct ViewerCursorTests {
    private let ink = HostCursorShape(w: 2, h: 1, hotX: 1, hotY: 0, bgra: Data([0, 0, 0, 0, 0, 0, 0, 1]))
    private let clear = HostCursorShape(w: 2, h: 1, hotX: 1, hotY: 0, bgra: Data([1, 2, 3, 0, 4, 5, 6, 0]))

    @Test func returnRestoresTheArrowWithoutForgettingReferences() {
        var c = ViewerCursor()
        c.receive(ink, id: 4)
        #expect(c.recover(relative: false, blocked: false) == false)
        #expect(c.shape?.bgra == ink.bgra)
        c.visible = false
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.visible && c.shape == nil)
        c.receive(clear, id: 5)
        #expect(c.shape?.bgra == clear.bgra)
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.visible && c.shape == nil)
        c.reference(4)
        #expect(c.shape?.bgra == ink.bgra)
        c.reference(5)
        #expect(c.shape?.bgra == clear.bgra)
        c.visible = false
        c.reference(4)
        #expect(!c.visible && c.shape?.bgra == ink.bgra)
        c.reference(99)
        #expect(c.visible && c.shape == nil)
    }

    @Test func pairingRecoveryKeepsTheSameIDAndHonorsTheNextHostPosition() {
        var cursor = ViewerCursor()
        cursor.receive(clear, id: 42)
        cursor.visible = false
        #expect(!cursor.recover(relative: false, blocked: true))
        #expect(cursor.recover(relative: false, blocked: false))
        #expect(cursor.visible && cursor.shape == nil)
        cursor.reference(42)
        #expect(cursor.shape?.bgra == clear.bgra)
        #expect(cursor.recover(relative: false, blocked: false))
        cursor.visible = false
        cursor.receive(ink, id: 42)
        #expect(!cursor.visible && cursor.shape?.bgra == ink.bgra)
        cursor.visible = true
        #expect(!cursor.recover(relative: false, blocked: false))
    }

    @Test func noRecoveryWhileLockedOrOnAProtectedScreen() {
        var c = ViewerCursor()
        c.receive(clear, id: 6)
        c.visible = false
        #expect(c.recover(relative: true, blocked: false) == false)
        #expect(c.recover(relative: false, blocked: true) == false)
        #expect(!c.visible && c.shape?.bgra == clear.bgra)
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.recover(relative: false, blocked: false) == false)
    }
}
