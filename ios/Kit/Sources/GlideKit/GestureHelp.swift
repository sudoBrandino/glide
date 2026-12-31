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
            case .keyboard: return "Show or hide the keyboard"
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

    public static func about(_ mode: TouchMode) -> String {
        switch mode {
        case .direct: return "Tap where you want to click. Slide one finger to scroll or to move a zoomed picture."
        case .trackpad: return "Slide one finger to move the pointer. Tap anywhere to click at the pointer. To drag, tap twice and slide on the second tap."
        case .pointer: return "Tap where you want to click. Slide one finger to move the pointer, then tap while the ring is visible to click there."
        }
    }
}

/// A monitor can turn this screen into a trackpad or leave it showing a second display.
public struct GestureHelp {
    public enum Picture { case local, monitor, secondDisplay }
    public let mode: TouchMode
    private let picture: Picture

    public init(mode: TouchMode, picture: Picture = .local) {
        self.mode = picture == .monitor ? .trackpad : mode
        self.picture = picture
    }

    public var gestures: [TouchGesture] {
        TouchGesture.allCases.filter { picture != .monitor || $0 != .pinch }
    }

    public func action(for gesture: TouchGesture) -> String {
        let meaning = gesture.meaning(mode)
        switch meaning {
        case .click:
            switch mode {
            case .direct: return "Click where you tap"
            case .trackpad: return "Click at the pointer"
            case .pointer: return "Click where you tap or at the ring"
            }
        case .rightClick:
            if mode == .trackpad { return "Right-click at the pointer" }
            if mode == .direct && gesture == .twoTap { return "Right-click under the first finger" }
            return meaning.title
        case .drag:
            return mode == .trackpad ? "Drag from the pointer" : meaning.title
        case .zoom:
            return mode == .trackpad ? "Zoom at the pointer" : "Zoom between your fingers"
        case .scroll, .movePointer, .keyboard:
            return meaning.title
        }
    }

    /// Shown below the action and read as a hint by VoiceOver.
    public func hint(for gesture: TouchGesture) -> String? {
        switch gesture {
        case .tap where mode == .trackpad:
            return "Tap anywhere without moving the pointer."
        case .tap where mode == .pointer:
            return "After moving the pointer, tap anywhere while the ring is visible to click there."
        case .move where mode == .direct:
            return "When zoomed in, slide to move the picture. Use two fingers to scroll."
        case .holdAndMove where mode == .trackpad:
            return "Or tap twice and slide on the second tap."
        case .pinch where picture == .local:
            return "With the whole picture visible, pinch inward until you see “Let go to leave.”"
        case .pinch where picture == .secondDisplay:
            return "To close just this display, pinch the whole picture inward until you see “Let go to close.”"
        case .threeTap:
            return "You can also use the Keyboard button in Session controls."
        default:
            return nil
        }
    }

    public var controls: String {
        if picture == .monitor {
            return "This screen controls the pointer on the monitor. To leave, tap the edge handle and choose Leave."
        }
        // Settings shows this page, too, where there is no handle.
        return "In a session, tap the handle at the screen edge to open Session controls. To switch modes there, choose More, then Touch mode."
    }
}
