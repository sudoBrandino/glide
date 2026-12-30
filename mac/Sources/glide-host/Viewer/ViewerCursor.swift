import Foundation

/// One cursor image from the host (CursorShape, PROTOCOL.md §3), kept so it can be rebuilt at
/// another scale.
struct HostCursorShape {
    let w: Int, h: Int, hotX: Int, hotY: Int
    let bgra: Data

    /// A PC can hide the pointer with an empty image even while reporting it as visible.
    var transparent: Bool {
        bgra.withUnsafeBytes { (pixels: UnsafeRawBufferPointer) in
            !stride(from: 3, to: pixels.count, by: 4).contains { pixels[$0] != 0 }
        }
    }
}

/// The ordinary pointer is shared by all displays. The host sends a shape only when it changes.
struct ViewerCursor {
    private var shapes: [UInt32: HostCursorShape] = [:]
    private var bytes = 0
    private(set) var shape: HostCursorShape?
    var visible = true

    mutating func receive(_ s: HostCursorShape, id: UInt32) {
        if let old = shapes.removeValue(forKey: id) { bytes -= old.bgra.count }
        if shapes.count >= 1024 || bytes + s.bgra.count > 64 << 20 { shapes.removeAll(); bytes = 0 }
        shapes[id] = s
        bytes += s.bgra.count
        shape = s
    }

    mutating func reference(_ id: UInt32) {
        shape = shapes[id]
        if shape == nil { visible = true }
    }

    /// Only on returning to the ordinary desktop. A new position, shape or reference takes
    /// effect as usual, including a game hiding the mouse again. Keep every cached reference.
    mutating func recover(relative: Bool, blocked: Bool) -> Bool {
        guard !relative, !blocked, !visible || shape?.transparent == true else { return false }
        shape = nil
        visible = true
        return true
    }
}
