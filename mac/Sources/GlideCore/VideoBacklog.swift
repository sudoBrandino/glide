import Foundation

/// The pictures that wait for a video decoder. They are handed over on the queue that also reads the
/// network, so that queue must not stand still for long: the answers to the viewer's pings come
/// through it, and without them the viewer gives the connection up.
///
/// - A decoder that is only slow holds the network up as soon as `steady` pictures wait. That slows the
///   sender down, and the pictures don't get old.
/// - A decoder that stands still (nothing finished for `patience`) doesn't. Up to `most` pictures wait
///   then; further ones are left out until a keyframe comes that has room.
/// - Where several displays share the connection (`mayWait` false), none holds it up: with twice `steady`
///   waiting, a display's further ones are left out, also when its decoder is only slow.
///
/// Thread safe.
public final class VideoBacklog: @unchecked Sendable {
    private let most: Int, steady: Int, patience: TimeInterval
    private let changed = NSCondition()
    // Under `changed`:
    private var waiting = 0
    private var leavesOut = false
    private var closed = false
    private var waits = true
    /// When the decoder last finished a picture, or got one after it had nothing to do.
    private var movedAt = 0.0

    public init(most: Int = 30, steady: Int = 8, patience: TimeInterval = 0.25) {
        (self.most, self.steady, self.patience) = (most, min(steady, most), patience)
    }

    private func locked<T>(_ body: () -> T) -> T {
        changed.lock()
        defer { changed.unlock() }
        return body()
    }

    private static var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    public var mayWait: Bool {
        get { locked { waits } }
        set {
            locked {
                waits = newValue
                changed.broadcast()
            }
        }
    }

    /// A picture came in. True: give it to the decoder and call `done` when it is finished with it.
    /// False: leave it out. Waits while the decoder is slow, but not for one that stands still.
    public func take(keyframe: Bool) -> Bool {
        locked {
            guard !closed, keyframe || !leavesOut else { return false }
            if waiting == 0 { movedAt = Self.now }
            while waits, waiting >= steady, !closed {
                let left = movedAt + patience - Self.now
                guard left > 0 else { break }
                _ = changed.wait(until: Date(timeIntervalSinceNow: left))
            }
            guard !closed else { return false }
            leavesOut = waiting >= (waits ? most : min(2 * steady, most))
            if !leavesOut { waiting += 1 }
            return !leavesOut
        }
    }

    /// The decoder is finished with a picture. True: it has caught up and some were left out, so ask
    /// for a keyframe.
    public func done() -> Bool {
        locked {
            waiting -= 1
            movedAt = Self.now
            changed.signal()
            return needs
        }
    }

    private var needs: Bool { leavesOut && waiting == 0 && !closed }

    /// Still true a while after `done` said so: the keyframe hasn't come, ask again.
    public var needsKeyframe: Bool { locked { needs } }

    /// A new stream, which begins with a keyframe. Pictures handed over before still count until
    /// they are done.
    public func reset() { locked { leavesOut = false } }

    /// The connection is over: nothing is taken any more, and nobody asked for anything.
    public func close() {
        locked {
            closed = true
            changed.broadcast()
        }
    }
}
