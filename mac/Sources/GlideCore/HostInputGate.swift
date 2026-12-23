import Foundation

/// Holds a session's input back while it doesn't reach the host's screen (PROTOCOL.md §3.7), so
/// that nothing typed at a stopped picture arrives in another window later. Once input is back,
/// only new presses go through: what was already down is neither pressed again (auto-repeat) nor
/// released on the host, which released everything when the gate closed.
///
/// Sits after the shortcut filter: the viewer's own shortcuts keep working while it is closed.
public struct HostInputGate: Equatable, Sendable {
    public private(set) var isOpen = true
    /// Down on the host.
    private var keys = Set<UInt16>()
    private var buttons = Set<UInt8>()
    /// Down since before the gate opened: their remaining events are dropped.
    private var staleKeys = Set<UInt16>()
    private var staleButtons = Set<UInt8>()

    public init() {}

    /// Returns true when the gate just closed: send one `ReleaseAll`.
    public mutating func setOpen(_ open: Bool) -> Bool {
        guard open != isOpen else { return false }
        isOpen = open
        guard !open else { return false }
        staleKeys.formUnion(keys)
        staleButtons.formUnion(buttons)
        keys.removeAll()
        buttons.removeAll()
        return true
    }

    /// Whether to send this key event.
    public mutating func key(_ usage: UInt16, down: Bool) -> Bool {
        guard isOpen else {
            if down { staleKeys.insert(usage) } else { staleKeys.remove(usage) }
            return false
        }
        if staleKeys.contains(usage) {
            if !down { staleKeys.remove(usage) }
            return false
        }
        if down { keys.insert(usage) } else { keys.remove(usage) }
        return true
    }

    /// Whether to send this button event. Buttons don't repeat, so a press is always a new one
    /// (the view may not have seen the old one's release while the message was up).
    public mutating func button(_ b: UInt8, down: Bool) -> Bool {
        guard isOpen else {
            if down { staleButtons.insert(b) } else { staleButtons.remove(b) }
            return false
        }
        if staleButtons.remove(b) != nil, !down { return false }
        if down { buttons.insert(b) } else { buttons.remove(b) }
        return true
    }

    /// The viewer stopped following the keyboard and mouse (another window, a menu) and had the
    /// host release everything: releases may go unseen, so nothing counts as held any more.
    public mutating func forgetHeld() {
        keys.removeAll()
        buttons.removeAll()
        staleKeys.removeAll()
        staleButtons.removeAll()
    }
}
