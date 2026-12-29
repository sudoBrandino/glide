import Foundation

/// Who may take the keyboard while a person types on a PC's protected screen (docs/PROTOCOL.md §10.5): nothing that
/// another computer causes. A question of the ordinary Glide there would get the end of their password, and its Return
/// would answer it. So it waits until that screen is gone. What the person chooses here themselves doesn't wait.
///
/// They don't notice at once that the screen has gone. So it also waits until no key was pressed for a second (`look`), or
/// until they click in Glide (`clicked`). That has no limit: a computer could wait for one.
///
/// One for all sessions. Main thread only. The times are the clock of `NSEvent.timestamp`.
public final class KeyboardTurns<Session: Hashable> {
    private struct Waiting {
        let session: Session
        let what: String
        let work: () -> Void
    }

    private struct Pause {
        let since: TimeInterval
        /// When a key was last pressed or down.
        var typed: TimeInterval
    }

    /// The sessions that show a protected screen, and whether that holds the others up while the keyboard is there.
    private var protected: [Session: Bool] = [:]
    /// The session that has the keyboard, or had it when the person went to another program.
    private var last: Session?
    private var pause: Pause?
    private var waiting: [Waiting] = []
    private var running = false

    public init() {}

    private var held: Bool { last.map { protected[$0] == true } ?? false }

    /// A session shows a protected screen that the others wait for.
    public var isAnyProtected: Bool { protected.values.contains(true) }

    /// The person may still be typing: `look` has to be called, about ten times a second.
    public var isPausing: Bool { pause != nil }

    /// In a session that shows a protected screen nothing comes up, and in the others not while somebody types there.
    public func isFree(for s: Session) -> Bool { protected[s] == nil && !held && pause == nil }

    /// Does it now, or as soon as it may. The latest of the same kind counts. `work` has to look again whether it still
    /// applies.
    public func ask(_ s: Session, _ what: String, _ work: @escaping () -> Void) {
        waiting.removeAll { $0.session == s && $0.what == what }
        waiting.append(Waiting(session: s, what: what, work: work))
        run()
    }

    /// `shown`: the session shows a protected screen, or doesn't know yet whether the PC does. `holds`: it holds the others
    /// up as well. `keys`: one of its windows has the keyboard; nil: Glide isn't in front, so nobody knows whose turn is next.
    public func set(_ s: Session, shown: Bool, holds: Bool = true, keys: Bool?, now: TimeInterval) {
        let before = held
        protected[s] = shown ? holds : nil
        if keys == true { last = s } else if keys == false, last == s { last = nil }
        if held { pause = nil } else if before { pause = Pause(since: now, typed: now) }
        run()
    }

    /// `typed`: a key is down, or was pressed since the last look.
    public func look(_ now: TimeInterval, typed: Bool) {
        guard let p = pause else { return }
        if typed { pause?.typed = now } else if now - p.typed >= SecureInputGate.quiet { pause = nil }
        run()
    }

    /// The person clicked in Glide at that time. One from before the screen went was meant for something else.
    public func clicked(at event: TimeInterval) {
        guard let p = pause, event > p.since else { return }
        pause = nil
        run()
    }

    /// The session is over, and what it wanted to ask too.
    public func forget(_ s: Session, now: TimeInterval) {
        waiting.removeAll { $0.session == s }
        set(s, shown: false, keys: false, now: now)
    }

    private func run() {
        // What is done here can change whose turn it is.
        guard !running else { return }
        running = true
        defer { running = false }
        while let i = waiting.firstIndex(where: { isFree(for: $0.session) }) { waiting.remove(at: i).work() }
    }
}

/// Whether a protected screen is up in any session, for the clipboard of all of them (docs/PROTOCOL.md §10.5). Each looks at
/// the clipboard only a few times a second, so one that comes and goes in between could be missed, and what was copied
/// meanwhile would be sent. So all of them look when it comes and when it goes, both times while it counts as there.
public final class ProtectedScreens: @unchecked Sendable {
    private let lock = NSLock()
    private var shown = false
    private var changing = false

    public init() {}

    /// Any thread.
    public var isAny: Bool { lock.withLock { shown } }

    /// Main thread, whenever `now` can have changed. `look`: every session looks at the clipboard.
    public func follow(_ now: () -> Bool, look: () -> Void) {
        // To look can end a session, which calls this again. The loop below sees what came of it.
        guard !changing else { return }
        changing = true
        defer { changing = false }
        while now() != isAny {
            if isAny {
                look()
                if !now() { lock.withLock { shown = false } }
            } else {
                lock.withLock { shown = true }
                look()
            }
        }
    }
}
