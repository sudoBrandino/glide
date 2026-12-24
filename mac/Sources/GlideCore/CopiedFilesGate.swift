import Foundation

/// When the other computer is told about files copied on this Mac. The host tells its viewer right
/// away (PROTOCOL.md §6.7). The viewer tells the computer it controls only while its session window has
/// the keyboard (§6.8): files copied while another window is in front wait until the user comes back,
/// and are never announced if the clipboard has changed by then.
///
/// `marker` is the pasteboard's `changeCount`.
public struct CopiedFilesGate {
    public enum Step: Equatable {
        case none
        case announce([URL])
        /// The announced files are no longer on the clipboard.
        case withdraw
    }

    private var waiting: (urls: [URL], marker: Int)?
    /// The other computer was told about files that are still on the clipboard.
    public private(set) var announced = false

    public init() {}

    /// Files were copied. `keyboard`: the other computer may be told now.
    public mutating func copied(_ urls: [URL], marker: Int, keyboard: Bool) -> Step {
        if keyboard {
            waiting = nil
            announced = true
            return .announce(urls)
        }
        waiting = (urls, marker)
        return withdraw()
    }

    /// Something other than files is on the clipboard, or sync ended.
    public mutating func replaced() -> Step {
        waiting = nil
        return withdraw()
    }

    /// Call often: the keyboard may have come back.
    public mutating func look(marker: Int, keyboard: Bool) -> Step {
        guard let w = waiting else { return .none }
        guard w.marker == marker else { waiting = nil; return .none }
        return keyboard ? copied(w.urls, marker: marker, keyboard: true) : .none
    }

    private mutating func withdraw() -> Step {
        defer { announced = false }
        return announced ? .withdraw : .none
    }
}
