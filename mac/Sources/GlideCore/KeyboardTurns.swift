import Foundation

/// Who may take the keyboard while a person types on a PC's protected screen (docs/PROTOCOL.md §10.5): nothing that
/// another computer causes. A question of the ordinary Glide there would get the end of their password, and its Return
/// would answer it. So it waits until that screen is gone. What the person chooses here themselves doesn't wait.
///
/// One for all sessions. Main thread only.
public final class KeyboardTurns<Session: Hashable> {
    private struct Waiting {
        let session: Session
        let what: String
        let work: () -> Void
    }

    private struct Protected {
        /// The keyboard is there.
        var keys: Bool
        /// The connection is lost, so nobody knows what the PC shows.
        var lost = false
    }

    /// The sessions that show a protected screen.
    private var protected: [Session: Protected] = [:]
    private var waiting: [Waiting] = []
    private var running = false

    public init() {}

    /// In a session that shows a protected screen nothing comes up, and in the others not while somebody types there.
    public func isFree(for s: Session) -> Bool { protected[s] == nil && !protected.values.contains { $0.keys } }

    /// Does it now, or as soon as it may. The latest of the same kind counts. `work` has to look again whether it still
    /// applies.
    public func ask(_ s: Session, _ what: String, _ work: @escaping () -> Void) {
        waiting.removeAll { $0.session == s && $0.what == what }
        waiting.append(Waiting(session: s, what: what, work: work))
        run()
    }

    /// `shown`: the session shows a protected screen, or doesn't know yet whether the PC does. `keys`: one of its windows
    /// has the keyboard. `settled`: that is known again after `lost`.
    public func set(_ s: Session, shown: Bool, keys: Bool, settled: Bool = false) {
        let lost = !shown && !settled && protected[s]?.lost == true
        protected[s] = shown || lost ? Protected(keys: keys, lost: lost) : nil
        run()
    }

    /// The connection ended. That doesn't take a protected screen away: the person may still be typing, and a computer
    /// could end it on purpose.
    public func lost(_ s: Session) { protected[s]?.lost = true }

    /// The session is over, and what it wanted to ask too.
    public func forget(_ s: Session) {
        waiting.removeAll { $0.session == s }
        set(s, shown: false, keys: false, settled: true)
    }

    private func run() {
        // What is done here can change whose turn it is.
        guard !running else { return }
        running = true
        defer { running = false }
        while let i = waiting.firstIndex(where: { isFree(for: $0.session) }) { waiting.remove(at: i).work() }
    }
}
