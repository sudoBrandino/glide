import Foundation
import os

/// One sign-in attempt's outcome, settled once between the user's Cancel and the poller's
/// success (docs/ENTERPRISE.md §5.2): a single atomic transition from "running" to either
/// "cancelled" or "committed". Whichever comes first wins and the other side learns it lost, so
/// a Cancel can never dismiss the window while the sign-in still goes through, and a token the
/// cloud issues after a Cancel is revoked instead of installed. The state sits behind a lock,
/// so the poll (any task or thread) and the window (main thread) share it safely. The Windows
/// viewer has the same gate (windows/src/cloud/devauth.rs).
public final class SignInGate: Sendable {
    private enum State: Sendable { case running, cancelled, committed }
    private let state = OSAllocatedUnfairLock(initialState: State.running)

    public init() {}

    /// The user cancelled. `true`: cancellation won (now or earlier), nothing will be signed
    /// in. `false`: the sign-in was already committed and completes.
    @discardableResult
    public func cancel() -> Bool {
        state.withLock { s in
            if s == .running { s = .cancelled }
            return s == .cancelled
        }
    }

    /// The poll got a token. `true`: install it (nothing can cancel any more). `false`:
    /// cancelled first, so the token must be revoked, not installed.
    public func commit() -> Bool {
        state.withLock { s in
            if s == .running { s = .committed }
            return s == .committed
        }
    }

    public var isCancelled: Bool { state.withLock { $0 == .cancelled } }
}

/// How a sign-in ended once the poll and a Cancel are settled (`DeviceAuthPoll.finish`).
public enum SignInOutcome {
    /// The commit won: install the token (a later Cancel loses).
    case signedIn(DeviceTokenResponse)
    /// Cancelled; a token issued meanwhile was revoked.
    case cancelled
    case failed(CloudError)
}

extension DeviceAuthPoll {
    /// Polls (`run`) and settles the result with `gate` exactly once. A token the cloud issued
    /// after a Cancel (the last poll was in flight) is revoked with that very token, best effort
    /// and before this returns, and is never handed back.
    public static func finish(client: CloudClient, start: DeviceAuthStart, gate: SignInGate,
                              now: @escaping () -> Date = Date.init,
                              sleep: @escaping (TimeInterval) async -> Void = { try? await Task.sleep(nanoseconds: UInt64($0 * 1e9)) }) async -> SignInOutcome {
        let r = await run(client: client, start: start, isCancelled: { gate.isCancelled }, now: now, sleep: sleep)
        switch r {
        case let .success(t):
            guard gate.commit() else {
                let discard = CloudClient(baseURL: client.baseURL, deviceToken: client.deviceToken, userToken: t.userToken, transport: client.transport)
                _ = try? await discard.signOut()
                return .cancelled
            }
            return .signedIn(t)
        case let .failure(e):
            return gate.isCancelled ? .cancelled : .failed(e)
        }
    }
}
