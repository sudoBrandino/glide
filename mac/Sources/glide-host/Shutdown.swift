import Foundation

/// The one way out of a running host. Every exit path runs the same steps, once: menu Quit and
/// Restart, Cmd-Q / logout / shutdown (`applicationShouldTerminate`), SIGTERM / SIGINT / SIGHUP /
/// SIGQUIT (launchd, install.sh, the pkg and Homebrew stop the host with SIGTERM), the instance
/// `quit` / `handoff` commands, relaunching, and finishing an install that moved this host:
/// 1. remove the control socket (a new copy can start right away),
/// 2. give the displays back (virtual display removed, monitor modes restored; waits up to 1.5 s
///    for the monitor to settle), unless in test mode,
/// 3. end managed sessions at the cloud and send queued audit events (at most 2 s), unless in
///    test mode.
/// A wedged step still exits: `backstop` after the first call, `_exit` (launchd's ExitTimeOut,
/// after which it sends SIGKILL, is 20 s). Callers that refuse to quit while an install is in
/// progress (menu, Cmd-Q, signals) check `Instance.installing` before calling.
enum HostShutdown {
    static let backstop: TimeInterval = 10

    struct Steps {
        var armBackstop: () -> Void
        var unlinkSocket: () -> Void
        var restoreDisplays: (String) -> Void
        var endManaged: () -> Void
    }

    static let real = Steps(
        armBackstop: { DispatchQueue.global().asyncAfter(deadline: .now() + backstop) { _exit(0) } },
        unlinkSocket: { unlink(PairingController.socketPath) },
        restoreDisplays: { restoreDisplaysBeforeExit(reason: $0) },
        endManaged: { ManagedHost.shared.prepareToExit() })

    /// Main thread only. Tests swap these (never the real socket / displays / cloud).
    static var steps = real
    /// GLIDE_HOST_TEST_MODE: protocol only, so no display changes and no cloud (set at launch).
    static var testMode = false
    private static var done = false

    /// Runs the exit steps on the main thread, once (later calls return at once). For
    /// `applicationShouldTerminate`, which lets AppKit exit; everything else calls `shutdown`.
    static func prepare(reason: String) {
        guard Thread.isMainThread else { DispatchQueue.main.sync { prepare(reason: reason) }; return }
        guard !done else { return }
        done = true
        steps.armBackstop()
        steps.unlinkSocket()
        guard !testMode else { return }
        steps.restoreDisplays(reason)
        steps.endManaged()
    }

    /// A signal that arrived while installing (main thread only); run once the install is over.
    static var deferredSignal: String?

    /// The install returned (it failed: a successful one exits): quit now if a signal came
    /// meanwhile. Safe from any thread; the check runs on the main queue after the signal handler.
    static func runDeferredSignal() {
        DispatchQueue.main.async {
            guard let name = deferredSignal else { return }
            log("\(name): the install is over; exiting now")
            shutdown(reason: name)
        }
    }

    /// Tests only.
    static func reset() { done = false; deferredSignal = nil }
}

/// `HostShutdown.prepare`, then exit.
func shutdown(reason: String, code: Int32 = 0) -> Never {
    HostShutdown.prepare(reason: reason)
    exit(code)
}
