import Foundation

/// The device's audio session belongs to the whole app: it is on while any session plays, and comes back after iOS took
/// it away for a call, an alarm or Siri. Main thread.
public final class SharedAudio {
    private let activate: (Bool) -> Bool
    private let restart: () -> Void
    private let retry: () -> Void
    private var users: Set<UUID> = []
    private var isActive = false
    /// iOS stopped the outputs, or they started without an audio session: they have to be opened again.
    private var isLost = false
    /// iOS has it, and says when that is over.
    private var isTaken = false

    /// `activate`: false = iOS refused. `restart`: open every output again. `retry`: call `again` in a few seconds.
    public init(activate: @escaping (Bool) -> Bool, restart: @escaping () -> Void, retry: @escaping () -> Void) {
        (self.activate, self.restart, self.retry) = (activate, restart, retry)
    }

    /// Whether this session plays.
    public func use(_ id: UUID, _ on: Bool) {
        guard on != users.contains(id) else { return }
        if on { users.insert(id) } else { users.remove(id) }
        guard users.isEmpty else { return again() }
        if isActive { _ = activate(false) }
        (isActive, isLost, isTaken) = (false, false, false)
    }

    public func again() { if !isTaken { start() } }

    /// A call, an alarm or Siri begins.
    public func taken() {
        guard isActive else { return }
        (isActive, isLost, isTaken) = (false, true, true)
    }

    /// It is over. iOS doesn't always say so: the app being in front again counts, too.
    public func over() {
        isTaken = false
        start()
    }

    /// iOS's audio service started anew: nothing from before works.
    public func reset() {
        (isActive, isLost) = (false, !users.isEmpty)
        over()
    }

    private func start() {
        guard !users.isEmpty, !isActive else { return }
        guard activate(true) else {
            isLost = true
            return retry()
        }
        isActive = true
        guard isLost else { return }
        isLost = false
        restart()
    }
}
