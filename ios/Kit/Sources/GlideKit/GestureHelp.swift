/// What the fingers do, in words. The tests try every line with `TouchEngine`.
public enum TouchGesture: CaseIterable, Sendable {
    case tap, move, hold, holdAndMove, twoTap, twoMove, pinch, threeTap

    public var title: String {
        switch self {
        case .tap: return "Tap"
        case .move: return "Move one finger"
        case .hold: return "Hold, then lift"
        case .holdAndMove: return "Hold, then move"
        case .twoTap: return "Tap with two fingers"
        case .twoMove: return "Move two fingers"
        case .pinch: return "Pinch"
        case .threeTap: return "Tap with three fingers"
        }
    }

    public enum Meaning: Sendable {
        case click, scroll, movePointer, rightClick, drag, zoom, keyboard

        public var title: String {
            switch self {
            case .click: return "Click"
            case .scroll: return "Scroll"
            case .movePointer: return "Move the pointer"
            case .rightClick: return "Right-click"
            case .drag: return "Drag"
            case .zoom: return "Zoom"
            case .keyboard: return "Keyboard"
            }
        }
    }

    public func meaning(_ mode: TouchMode) -> Meaning {
        switch self {
        case .tap: return .click
        case .move: return mode == .direct ? .scroll : .movePointer
        case .hold, .twoTap: return .rightClick
        case .holdAndMove: return .drag
        case .twoMove: return .scroll
        case .pinch: return .zoom
        case .threeTap: return .keyboard
        }
    }

    /// One line under the list.
    public static func note(_ mode: TouchMode) -> String { about(mode) + " Pinch the whole picture small to leave." }

    private static func about(_ mode: TouchMode) -> String {
        switch mode {
        case .direct: return "The picture is touched where your finger is. Zoomed in, one finger moves the picture."
        case .trackpad: return "The whole screen is a trackpad. Tap twice and keep the second tap down to drag."
        case .pointer: return "A tap clicks where your finger is. After you moved the pointer it has a ring: while you see it, a tap clicks at the pointer."
        }
    }
}
