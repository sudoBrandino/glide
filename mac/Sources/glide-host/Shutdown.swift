import Foundation
import GlideCore

/// The one way out of a running host. Every exit path runs the same steps, once: menu Quit and
/// Restart, Cmd-Q / logout / shutdown (`applicationShouldTerminate`), SIGTERM / SIGINT / SIGHUP /
/// SIGQUIT (launchd, install.sh, the pkg and Homebrew stop the host with SIGTERM), the instance
/// `quit` / `handoff` commands, relaunching, and finishing an install that moved this host:
/// 0. if a viewer made the screens black (PrivacyHost.swift), lock this Mac, then show them (at most 6 s), and
///    leave that viewer 0.4 s to hear it. Let go of every key and mouse button sessions hold (at most `inputReleaseTimeout`; from the
///    calling thread, before the hop to the main thread, so a caller on an input queue can't wait
///    on itself), so nothing stays pressed on this Mac after the host is gone,
/// 1. stop listening and remove the control socket (a new copy can start right away, and gets the port), and take
///    passwords that sessions synced off the clipboard,
/// 2. end the file transfers of every session and Files window, in both directions (at most `filesTimeout`; a
///    folder that arrived only in part is called "(incomplete)"), and delete the half files of those that wait for
///    their connection, unless in test mode,
/// 3. give the displays back (virtual display removed, monitor modes restored; waits up to 1.5 s
///    for the monitor to settle), unless in test mode,
/// 4. end managed sessions at the cloud, those this Mac controls included, and send queued audit events
///    (at most 2 s), unless in test mode.
/// A wedged step still exits: `backstop` after the first call, `_exit` (launchd's ExitTimeOut,
/// after which it sends SIGKILL, is 20 s). Callers that refuse to quit while an install is in
/// progress (menu, Cmd-Q, signals) check `Instance.installing` before calling.
enum HostShutdown {
    static let backstop: TimeInterval = 10
    static let inputReleaseTimeout: TimeInterval = 0.5
    static let filesTimeout: TimeInterval = 2
    static let managedTimeout: TimeInterval = 2

    struct Steps {
        var armBackstop: () -> Void
        var unlinkSocket: () -> Void
        var restoreDisplays: (String) -> Void
        var endManaged: () -> Void
        var releaseInput: () -> Void = {}
        var removeSecrets: () -> Void = { ClipboardSync.removeSecrets() }
        var showScreens: () -> Void = {}
        var endFiles: () -> Void = {}
        var stopListening: () -> Void = {}
    }

    static let real = Steps(
        armBackstop: { DispatchQueue.global().asyncAfter(deadline: .now() + backstop) { _exit(0) } },
        unlinkSocket: { unlink(PairingController.socketPath); SSHAgentForwarding.shared.shutdown() },
        restoreDisplays: { restoreDisplaysBeforeExit(reason: $0) },
        endManaged: {
            let start = ProcessInfo.processInfo.systemUptime
            ManagedHost.shared.prepareToExit(timeout: managedTimeout)
            endViewing(timeout: managedTimeout - (ProcessInfo.processInfo.systemUptime - start))
        },
        releaseInput: {
            if !InputInjector.releaseEverywhere(timeout: inputReleaseTimeout) {
                log("exit: releasing held input timed out after \(inputReleaseTimeout) s")
            }
        },
        showScreens: { PrivacyHost.shared.quit() },
        endFiles: { endAllFiles() },
        stopListening: { Hosting.shared.server?.stopListeningForGood() })

    /// Only for a process that controls other computers and never this one (main.swift).
    static let viewerOnly = Steps(armBackstop: real.armBackstop, unlinkSocket: {}, restoreDisplays: { _ in },
                                  endManaged: { endViewing(timeout: managedTimeout) }, endFiles: real.endFiles)

    /// Main thread.
    private static func endAllFiles() {
        let all = DispatchGroup(), over = DispatchSemaphore(value: 0)
        for s in Hosting.shared.server?.sessions.all ?? [] { all.enter(); s.endFiles { all.leave() } }
        GlideAppDelegate.shared?.endFiles(all)
        all.notify(queue: .global()) { over.signal() }
        if !MainWork.shared.wait(for: over, limit: filesTimeout) { log("exit: ending file transfers timed out after \(filesTimeout) s") }
        SessionFiles.forgetKept()
    }

    /// The managed sessions in which this Mac controls another computer. Main thread.
    private static func endViewing(timeout: TimeInterval) {
        ManagedViewer.shared.prepareToExit(active: GlideAppDelegate.shared?.managedSessions ?? [], timeout: max(0, timeout))
    }

    private static let lock = NSLock()
    private static var stepsValue = real
    private static var backstopArmed = false
    private static var inputReleased = false
    private static var screensShown = false
    /// Tests swap these (never the real socket / displays / cloud); the installer role (no
    /// socket, displays or cloud of its own) keeps only the backstop.
    static var steps: Steps {
        get { lock.lock(); defer { lock.unlock() }; return stepsValue }
        set { lock.lock(); stepsValue = newValue; lock.unlock() }
    }
    /// GLIDE_HOST_TEST_MODE: protocol only, so no display changes and no cloud (set at launch).
    static var testMode = false
    /// The exit steps have begun (main thread only): nothing that they took away may come back.
    private(set) static var done = false

    /// Runs the exit steps on the main thread, once (later calls return at once). For
    /// `applicationShouldTerminate`, which lets AppKit exit; everything else calls `shutdown`.
    /// The backstop is armed first, from the calling thread: a caller off the main thread whose
    /// `main.sync` never runs (a wedged main queue) still exits.
    static func prepare(reason: String) {
        armBackstopOnce()
        showScreensOnce()
        releaseInputOnce()
        guard Thread.isMainThread else { DispatchQueue.main.sync { prepare(reason: reason) }; return }
        guard !done else { return }
        done = true
        steps.stopListening()  // first: the next copy listens as soon as the socket is gone
        steps.unlinkSocket()
        steps.removeSecrets()
        guard !testMode else { return }
        steps.endFiles()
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

    /// Arms the backstop once per process, from any thread.
    private static func armBackstopOnce() {
        lock.lock(); let first = !backstopArmed; backstopArmed = true; let arm = stepsValue.armBackstop; lock.unlock()
        if first { arm() }
    }

    /// Ends the privacy screen once per process, from the calling thread.
    private static func showScreensOnce() {
        lock.lock(); let first = !screensShown; screensShown = true; let show = stepsValue.showScreens; lock.unlock()
        if first { show() }
    }

    /// Releases held input once per process, from the calling thread.
    private static func releaseInputOnce() {
        lock.lock(); let first = !inputReleased; inputReleased = true; let release = stepsValue.releaseInput; lock.unlock()
        if first { release() }
    }

    /// Graceful signals (SIGTERM from launchd, install.sh, the pkg, Homebrew; SIGINT, SIGHUP,
    /// SIGQUIT): the usual exit steps, handled on the main queue (where the display state lives),
    /// plus a backstop on a global queue so a wedged main queue still exits after `backstop`
    /// (launchd's ExitTimeOut, after which it sends SIGKILL, is 20 s). While this process is
    /// installing, the signal is deferred (and the backstop not armed): a successful install
    /// exits by itself, a failed one returns and then runs the deferred shutdown
    /// (`runDeferredSignal`). Main thread; once.
    static func installSignalHandlers() {
        guard signalSources.isEmpty else { return }
        for (sig, name) in [(SIGINT, "SIGINT"), (SIGTERM, "SIGTERM"), (SIGHUP, "SIGHUP"), (SIGQUIT, "SIGQUIT")] {
            signal(sig, SIG_IGN)
            let src = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            src.setEventHandler {
                if Instance.installing.isSet {
                    log("\(name): installing; exiting once the install is done")
                    deferredSignal = name  // a failed install returns: runDeferredSignal
                    return
                }
                shutdown(reason: name)
            }
            src.resume()
            signalSources.append(src)
            // Not while installing: an install can take longer than the backstop.
            let backstopSource = DispatchSource.makeSignalSource(signal: sig, queue: .global())
            backstopSource.setEventHandler {
                guard !Instance.installing.isSet else { return }
                DispatchQueue.global().asyncAfter(deadline: .now() + backstop) {
                    guard !Instance.installing.isSet else { return }
                    _exit(0)
                }
            }
            backstopSource.resume()
            signalSources.append(backstopSource)
        }
    }
    private static var signalSources: [DispatchSourceSignal] = []

    /// Tests only.
    static func reset() { done = false; deferredSignal = nil; lock.lock(); backstopArmed = false; inputReleased = false; screensShown = false; lock.unlock() }
}

/// `HostShutdown.prepare`, then exit.
func shutdown(reason: String, code: Int32 = 0) -> Never {
    HostShutdown.prepare(reason: reason)
    exit(code)
}
