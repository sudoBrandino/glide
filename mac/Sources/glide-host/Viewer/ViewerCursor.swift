import Foundation
import GlideCore

private extension ViewerCursorCache.Shape {
    /// A PC can hide the pointer with an empty image even while reporting it as visible.
    var transparent: Bool {
        bgra.withUnsafeBytes { (pixels: UnsafeRawBufferPointer) in
            !stride(from: 3, to: pixels.count, by: 4).contains { pixels[$0] != 0 }
        }
    }
}

/// One ordinary pointer for all displays. Recovery is local to the Mac viewer.
struct ViewerCursor {
    var shapes = ViewerCursorCache()
    private var hasKeyboard: Bool
    private var hostVisible = true
    private var recovered = false
    var visible: Bool { recovered || hostVisible }

    init(hasKeyboard: Bool = true) {
        self.hasKeyboard = hasKeyboard
    }

    /// Only a return from outside the session warrants recovery. Moving between
    /// its displays can make another window key without the keyboard leaving.
    @discardableResult
    mutating func keyboard(here: Bool) -> Bool {
        defer { hasKeyboard = here }
        return here && !hasKeyboard
    }

    /// Even a repeat of the last host value supersedes the local override.
    mutating func move(visible: Bool) -> Bool {
        let previous = self.visible
        recovered = false
        hostVisible = visible
        return previous != visible
    }

    mutating func recover(relative: Bool, blocked: Bool) -> Bool {
        guard !relative, !blocked, !visible || shapes.current?.transparent == true else { return false }
        shapes.clearSelection()
        recovered = true
        return true
    }
}
