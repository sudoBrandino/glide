import Foundation
import GlideCore
@testable import glide_host
import Testing

@Suite struct ViewerCursorTests {
    private let ink = Data([0, 0, 0, 0, 0, 0, 0, 1])
    private let clear = Data([1, 2, 3, 0, 4, 5, 6, 0])

    @Test func pairingInTheBackgroundRecoversOnceOnReturn() {
        var cursor = ViewerCursor(hasKeyboard: false)
        #expect(cursor.move(visible: false) == true)
        #expect(cursor.keyboard(here: true) == true)
        #expect(cursor.recover(relative: false, blocked: false) == true)
        #expect(cursor.visible)

        // A new hide wins even if another display of this session becomes key.
        #expect(cursor.move(visible: false) == true)
        #expect(cursor.keyboard(here: true) == false)
        #expect(!cursor.visible)
    }

    @Test func foregroundStreamWaitsForAnActualReturn() {
        var cursor = ViewerCursor(hasKeyboard: true)
        let empty = cursor.shapes.define(8, w: 2, h: 1, hotX: 0, hotY: 0, bgra: clear)
        #expect(empty != nil)
        #expect(cursor.keyboard(here: true) == false)
        #expect(cursor.keyboard(here: false) == false)
        #expect(cursor.keyboard(here: true) == true)
        #expect(cursor.recover(relative: false, blocked: false) == true)
        #expect(cursor.visible && cursor.shapes.current == nil)
        #expect(cursor.shapes.select(8) == empty)
    }

    @Test func returnRestoresTheArrowWithoutForgettingReferences() {
        var c = ViewerCursor()
        let first = c.shapes.define(4, w: 2, h: 1, hotX: 1, hotY: 0, bgra: ink)
        #expect(first?.bgra == ink)
        #expect(c.recover(relative: false, blocked: false) == false)
        #expect(c.move(visible: false) == true)
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.visible && c.shapes.current == nil)
        #expect(c.shapes.select(4) == first)
        #expect(c.visible && c.shapes.current == first)
        // A second hidden position must win even though the host never sent "visible".
        #expect(c.move(visible: false) == true)
        let second = c.shapes.define(5, w: 2, h: 1, hotX: 1, hotY: 0, bgra: clear)
        #expect(second?.bgra == Data(repeating: 0, count: 8))
        #expect(!c.visible && c.shapes.current == second)
        #expect(c.move(visible: true) == true)
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.visible && c.shapes.current == nil)
        #expect(c.shapes.select(5) == second)
        #expect(c.shapes.select(4) == first)
        #expect(c.move(visible: false) == true)
        #expect(c.shapes.select(99) == nil)
        #expect(!c.visible && c.shapes.current == first)
    }

    @Test func invalidReplacementCannotEraseACachedPointer() {
        var c = ViewerCursor()
        let first = c.shapes.define(7, w: 2, h: 1, hotX: 1, hotY: 0, bgra: ink)
        #expect(first != nil)
        #expect(c.shapes.define(7, w: 1, h: 1, hotX: 0, hotY: 0, bgra: clear) == nil)
        #expect(c.shapes.current == first)
        c.shapes.clearSelection()
        #expect(c.shapes.select(7) == first)
    }

    @Test func pairingRecoveryKeepsTheSameIDAndHonorsTheNextHostPosition() {
        var cursor = ViewerCursor()
        let empty = cursor.shapes.define(42, w: 2, h: 1, hotX: 0, hotY: 0, bgra: clear)
        #expect(empty != nil)
        #expect(cursor.move(visible: false) == true)
        #expect(cursor.recover(relative: false, blocked: true) == false)
        #expect(cursor.recover(relative: false, blocked: false) == true)
        #expect(cursor.visible && cursor.shapes.current == nil)
        #expect(cursor.shapes.select(42) == empty)
        #expect(cursor.recover(relative: false, blocked: false) == true)
        #expect(cursor.move(visible: false) == true)
        let replacement = cursor.shapes.define(42, w: 2, h: 1, hotX: 1, hotY: 0, bgra: ink)
        #expect(replacement?.bgra == ink)
        #expect(!cursor.visible && cursor.shapes.current == replacement)
        #expect(cursor.move(visible: true) == true)
        #expect(cursor.recover(relative: false, blocked: false) == false)
    }

    @Test func noRecoveryWhileLockedOrOnAProtectedScreen() {
        var c = ViewerCursor()
        let shape = c.shapes.define(6, w: 2, h: 1, hotX: 1, hotY: 0, bgra: clear)
        #expect(c.move(visible: false) == true)
        #expect(c.recover(relative: true, blocked: false) == false)
        #expect(c.recover(relative: false, blocked: true) == false)
        #expect(!c.visible && c.shapes.current == shape)
        #expect(c.recover(relative: false, blocked: false) == true)
        #expect(c.recover(relative: false, blocked: false) == false)
    }

    @Test func replacingAtCapacityKeepsOtherReferencesUntilEviction() {
        var c = ViewerCursor()
        for id in 0..<UInt32(ViewerCursorCache.maxShapes) {
            _ = c.shapes.define(id, w: 2, h: 1, hotX: 0, hotY: 0, bgra: ink)
        }
        _ = c.shapes.define(0, w: 2, h: 1, hotX: 1, hotY: 0, bgra: ink)
        #expect(c.shapes.select(1) != nil)
        _ = c.shapes.define(.max, w: 2, h: 1, hotX: 0, hotY: 0, bgra: ink)
        #expect(c.shapes.select(1) == nil)
        #expect(c.shapes.current?.bgra == ink)
    }
}
