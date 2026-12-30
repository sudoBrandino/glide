import Foundation

/// One iOS audio session for all the windows. Called on the main thread.
public final class SharedAudio {
    public enum Output: Sendable {
        /// The next live frame can play. Reopen an existing output on the new route.
        case play
        /// Drop buffered and incoming sound, keeping the stream's format.
        case pause
        /// Wait for the user to unmute this session.
        case mute
    }

    private enum State { case idle, active, waitingForRoute, interrupted }
    private var state = State.idle
    private var servicesLost = false
    private var users: Set<UUID> = []
    // A hidden or reconnecting session still needs to hear about a denial or a lost headset.
    private var suspended: Set<UUID> = []
    // Muting goes through the session's queue. Don't start it again before it reports the mute.
    private var muting: Set<UUID> = []
    private let activate: (Bool) -> Bool
    private let output: (UUID, Output) -> Void
    private let retry: () -> Void

    public init(activate: @escaping (Bool) -> Bool, output: @escaping (UUID, Output) -> Void, retry: @escaping () -> Void) {
        (self.activate, self.output, self.retry) = (activate, output, retry)
    }

    /// Whether a session is streaming, offers sound and isn't muted.
    public func use(_ id: UUID, _ on: Bool) {
        if on {
            suspended.remove(id)
            guard !muting.contains(id), users.insert(id).inserted else { return }
            if state == .active { output(id, .play) } else { again() }
        } else {
            muting.remove(id)
            suspended.remove(id)
            if users.remove(id) != nil, state == .active { output(id, .pause) }
            if users.isEmpty { stop() }
        }
    }

    public func suspend(_ id: UUID) {
        guard users.remove(id) != nil else { return }
        suspended.insert(id)
        if state == .active { output(id, .pause) }
        if users.isEmpty { stop() }
    }

    private func stop() {
        if state == .interrupted, !suspended.isEmpty { return }
        let active = state == .active || state == .waitingForRoute
        state = .idle
        if active { _ = activate(false) }
    }

    public func again() {
        guard state == .idle, !servicesLost, !users.isEmpty else { return }
        guard activate(true) else { return retry() }
        state = .active
        for id in users { output(id, .play) }
    }

    public func taken() {
        guard !users.isEmpty || !suspended.isEmpty else { return }
        if state == .active { for id in users { output(id, .pause) } }
        state = .interrupted
    }

    /// Only an interruption end can authorize playback. Foregrounding can precede a denial.
    public func over(resume: Bool) {
        guard state == .interrupted else { return }
        state = .idle
        if resume { again() } else { mute() }
    }

    /// Keep the audio session while iOS has nowhere to send its sound.
    public func routeUnavailable() {
        guard state == .active else { return }
        state = .waitingForRoute
        for id in users { output(id, .pause) }
    }

    public func routeChanged() {
        if state == .waitingForRoute { state = .active }
        guard state == .active else { return again() }
        for id in users { output(id, .play) }
    }

    /// A private output went away, or iOS asked us to wait for user input.
    public func mute() {
        let affected = users.union(suspended)
        muting.formUnion(affected)
        for id in affected { output(id, .mute) }
        users.removeAll()
        suspended.removeAll()
        stop()
    }

    public func lost() {
        servicesLost = true
        if state == .active { for id in users { output(id, .pause) } }
        if state != .interrupted { state = .idle }
    }

    /// A reset can arrive without a matching loss. All existing outputs are invalid.
    public func reset() {
        lost()
        servicesLost = false
        again()
    }
}
