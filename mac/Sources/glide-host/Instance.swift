import AppKit
import Foundation
import GlideCore
import ServiceManagement

/// One Glide per user, whichever way it was started (Finder/Launch Services, the login item, the
/// install script's LaunchAgent, `glide-viewer HOST`), plus the pieces the setup window needs to
/// install, start at login and relaunch without Terminal.
///
/// Rules when Glide is already running (it answers on the control socket):
/// - Started by launchd (login item / LaunchAgent) and the running one wasn't: ask it to hand off
///   (it quits, and the new one shows the main window if it had windows open), then take over. A
///   launchd job must win, or KeepAlive would relaunch it forever. A copy with viewer sessions
///   open refuses (quitting would end them): the launchd copy waits and exits, and tries again.
/// - Opened by hand, same app and version: bring up the running app's main window (or hand it the
///   connection asked for: `glide-viewer HOST`) and quit.
/// - Opened by hand, another version or location (a new download): run as the installer only
///   (no server), so the setup window can replace the running copy. When this copy already sits
///   where the running host's app is (dragged over it in Applications), installing restarts into
///   this version instead of copying (`installAndRelaunch`).
/// The decisions themselves are in GlideCore (HostInstance), where glide-selftest checks them.
enum Instance {
    enum Role: Equatable {
        case primary
        /// Another copy of Glide is running and will show its window; quit.
        case defer_
        /// Replace the running host (`version` at `path`, nil when it's too old to say).
        case installer(version: String?, path: String?)
    }

    /// The launchd label when started as a login item or LaunchAgent (KeepAlive relaunches us).
    static let launchdLabel: String? = HostInstance.launchdLabel(xpcServiceName: ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"])

    static var bundlePath: String { Bundle.main.bundlePath }
    static var bundleID: String { Bundle.main.bundleIdentifier ?? "dev.brandino.glide.host" }
    /// True when running from an .app bundle (not a bare `swift build` binary).
    static var isAppBundle: Bool { bundlePath.hasSuffix(".app") }

    // MARK: Role

    /// Asks whoever listens on the control socket what it is. `answered` false: no host runs.
    static func queryRunning() -> (answered: Bool, info: HostInstance.Info?) {
        guard let c = try? ControlClient(path: PairingController.socketPath) else { return (false, nil) }
        c.send("instance")
        let reply = c.readLine() ?? ""
        c.close()
        return (true, HostInstance.parse(reply))
    }

    /// A launchd copy that took over from one with windows open shows the main window.
    private(set) static var showWindowAfterHandoff = false

    static func resolveRole() -> Role {
        let (answered, theirs) = queryRunning()
        switch HostInstance.decide(launchd: launchdLabel != nil, answered: answered, running: theirs,
                                   version: GlideVersion.display, path: bundlePath,
                                   copyOf: MoveToApplications.isNeeded && theirs.map { isInApplications($0.path) } ?? false) {
        case .primary:
            return .primary
        case .askHandoff:
            log("instance: a host opened by hand is running (\(theirs?.path ?? "?")); asking it to hand over")
            if let r = send("handoff"), r.hasPrefix("ok handoff"), waitUntilGone(seconds: 8) {
                showWindowAfterHandoff = r == "ok handoff show"
                return .primary
            }
            fallthrough
        case .waitThenExit:
            // Another launchd job (an old LaunchAgent under another label) or an old host: wait
            // a while before exiting, so KeepAlive doesn't relaunch us every few seconds.
            log("instance: another Glide is running (\(theirs?.path ?? "an older version")); exiting in 60 s")
            Thread.sleep(forTimeInterval: 60)
            exit(0)
        case .showRunning:
            return .defer_
        case .installer:
            return .installer(version: theirs.map { HostInstance.displayed(token: $0.version) }, path: theirs?.path)
        }
    }

    /// `glide-viewer` with no Glide running (main.swift): start Glide.app through Launch Services,
    /// so it runs as Glide and not as part of the terminal, with the connection asked for
    /// (`--open-viewer`). The GLIDE_* variables (config folder, control socket) go along. False if
    /// `open` failed.
    static func openApp(viewer options: ViewerOptions) -> Bool {
        var a = ["-n", "-a", bundlePath]
        for (k, v) in ProcessInfo.processInfo.environment.sorted(by: { $0.key < $1.key }) where k.hasPrefix("GLIDE_") {
            a += ["--env", "\(k)=\(v)"]
        }
        if options != ViewerOptions(), let line = options.command {
            a += ["--args", "--open-viewer", String(line.dropFirst("open-viewer ".count))]
        }
        log("instance: Glide isn't running; opening \(bundlePath)\(options.target.map { " to connect to \($0)" } ?? "")")
        let r = run("/usr/bin/open", a)
        if r.status != 0 { log("instance: open failed (\(r.status)): \(r.output.trimmingCharacters(in: .whitespacesAndNewlines))") }
        return r.status == 0
    }

    /// One command to the running host; its first reply line.
    @discardableResult
    static func send(_ line: String) -> String? {
        guard let c = try? ControlClient(path: PairingController.socketPath) else { return nil }
        defer { c.close() }
        c.send(line)
        return c.readLine()
    }

    /// Waits until no host answers on the control socket.
    static func waitUntilGone(seconds: Double) -> Bool {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end {
            guard let c = try? ControlClient(path: PairingController.socketPath) else { return true }
            c.close()
            Thread.sleep(forTimeInterval: 0.25)
        }
        return (try? ControlClient(path: PairingController.socketPath)) == nil
    }

    /// Some Glide window is open / a viewer session runs (main thread writes, the control socket
    /// reads: `handoff`, `live`).
    static let windowsOpen = AtomicBool()
    static let viewerSessionsOpen = AtomicBool()

    private static let useLock = NSLock()
    private static var hostUse: () -> (screen: HostInstance.HostSession, files: Bool) = { (.none, false) }
    private static var filesWindows: [() -> Bool] = []
    /// How to ask the running host who uses this Mac. `f` is called on any thread.
    static func setHostUse(_ f: @escaping () -> (screen: HostInstance.HostSession, files: Bool)) { useLock.withLock { hostUse = f } }
    /// The open windows with another computer's files (GlideApp): each says whether files are on their way in it,
    /// on any thread.
    static func setFilesWindows(_ w: [() -> Bool]) { useLock.withLock { filesWindows = w } }

    /// What stopping this Glide would interrupt now. Whatever asks whether Glide is in use asks this: installers
    /// (`sessions`), the login item (`handoff`), the switch and the login item's renewal (Hosting), updates. Any thread.
    static var live: HostInstance.LiveSessions {
        let (host, windows) = useLock.withLock { (hostUse, filesWindows) }
        let h = host()
        return .init(screen: h.screen, hostFiles: h.files, session: viewerSessionsOpen.isSet, viewerFiles: windows.contains { $0() })
    }

    /// Glide has a window to another computer, also one that only shows its files and copies none.
    static var windowsToOthers: Bool { viewerSessionsOpen.isSet || useLock.withLock { !filesWindows.isEmpty } }

    /// The primary copy's answers (PairingController.instanceCommand). `showSetup`: the main
    /// window (`show-setup` is what earlier releases send).
    static func handle(_ line: String, showSetup: @escaping () -> Void, quit: @escaping (String) -> Void) -> String? {
        switch line {
        case "instance":
            return HostInstance.reply(version: GlideVersion.display, agent: launchdLabel != nil, path: bundlePath)
        case "sessions":
            return HostInstance.sessionsReply(live)
        case "viewer-sessions":
            return "viewer-sessions \(live.viewer ? "open" : "none")"
        case "health":  // the update's helper (UpdateMac.swift)
            return AppUpdates.standing().reply
        case "show-setup":
            DispatchQueue.main.async(execute: showSetup)
            return "ok"
        case "handoff":
            guard launchdLabel == nil else { return "error this host is the login item" }
            // Halfway through installing (moving itself), quitting could leave no host at all.
            guard !installing.isSet else { return "error installing" }
            // Quitting would end the viewer sessions, or cut off files: the login item waits instead (and retries).
            guard !live.delaysHandoff else { return "error busy" }
            let show = windowsOpen.isSet
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                guard !installing.isSet else { log("instance: handoff ignored while installing"); return }
                quit("handoff to the login item")
            }
            return show ? "ok handoff show" : "ok handoff"
        case "quit":
            guard !installing.isSet else { return "error installing" }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
                guard !installing.isSet else { log("instance: quit ignored while installing"); return }
                quit("asked to quit (installer)")
            }
            return "ok quit"
        default:
            return nil
        }
    }

    // MARK: Log

    /// Opened from Finder or as a login item, stderr is /dev/null: log to the usual file instead
    /// (HostLog.standardURL: in $GLIDE_HOST_CONFIG_DIR when set). A GLIDE_HOST_TEST_MODE=1
    /// instance never logs to a file.
    static func redirectLogIfNeeded() {
        guard ProcessInfo.processInfo.environment["GLIDE_HOST_TEST_MODE"] != "1" else { return }
        var st = stat(), null = stat()
        guard fstat(2, &st) == 0, stat("/dev/null", &null) == 0, st.st_rdev == null.st_rdev, (st.st_mode & S_IFMT) == S_IFCHR else { return }
        let file = HostLog.standardURL
        try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        let fd = open(file.path, O_WRONLY | O_CREAT | O_APPEND, 0o644)
        if fd >= 0 { dup2(fd, 2); dup2(fd, 1); close(fd) }
    }

    // MARK: Relaunch

    /// Start again (a new Screen Recording grant only applies to a new process). Under launchd,
    /// exiting is enough (KeepAlive); otherwise reopen the app once this process is gone.
    static func relaunch(reason: String) {
        log("relaunch: \(reason)")
        if launchdLabel == nil {
            spawnDetached("/bin/sh", ["-c", "while kill -0 \(getpid()) 2>/dev/null; do sleep 0.2; done; /usr/bin/open -n \"$0\"", bundlePath])
        }
        shutdown(reason: reason)
    }

    static func spawnDetached(_ tool: String, _ args: [String]) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try? p.run()
    }

    @discardableResult
    static func run(_ tool: String, _ args: [String]) -> (status: Int32, output: String) {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: tool)
        p.arguments = args
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = pipe
        do { try p.run() } catch { return (-1, "\(error)") }
        let out = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return (p.terminationStatus, String(decoding: out, as: UTF8.self))
    }

    // MARK: Start at login

    typealias LoginItem = StartAtLogin.Item

    /// `/Library/LaunchAgents/<bundle id>.plist`, installed by the organization's .pkg.
    /// `$GLIDE_SYSTEM_AGENTS_DIR` overrides the folder (tests).
    static var systemAgentURL: URL {
        let dir = ProcessInfo.processInfo.environment["GLIDE_SYSTEM_AGENTS_DIR"].flatMap { $0.isEmpty ? nil : $0 } ?? "/Library/LaunchAgents"
        return URL(fileURLWithPath: dir, isDirectory: true).appendingPathComponent("\(bundleID).plist")
    }

    static var hasSystemAgent: Bool { FileManager.default.fileExists(atPath: systemAgentURL.path) }

    struct ManagedLoginItem: LocalizedError {
        var errorDescription: String? { "Glide is started at login by your organization (\(Instance.systemAgentURL.path)); its login item can't be changed here." }
    }

    /// launchd's label of the app's own login item. Up to 1.0's release candidates it was the bundle id,
    /// which the LaunchAgents of install.sh and the .pkg still have (StartAtLogin, "After an update").
    static var loginLabel: String { StartAtLogin.ownLabel(bundleID: bundleID) }
    /// Every label Glide may run under now.
    static var jobLabels: [String] { [loginLabel, bundleID] }

    static var loginService: SMAppService { SMAppService.agent(plistName: "\(loginLabel).plist") }
    /// The same under its earlier label. Never registered any more; it's in the app so that it can be turned off.
    /// macOS says the same of it as of a LaunchAgent with that label.
    static var earlierLoginService: SMAppService { SMAppService.agent(plistName: "\(bundleID).plist") }
    static var scriptAgentURL: URL {
        FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/LaunchAgents/\(bundleID).plist")
    }

    static var hasScriptAgent: Bool { FileManager.default.fileExists(atPath: scriptAgentURL.path) }

    private static func record(_ s: SMAppService.Status) -> StartAtLogin.Record {
        switch s {
        case .enabled: return .on
        case .requiresApproval: return .turnedOffByUser
        case .notRegistered: return .off
        case .notFound: return .unknown
        @unknown default: return .unknown
        }
    }

    /// macOS's records, as `StartAtLogin` takes them.
    private static var loginRecords: (system: StartAtLogin.Record?, script: StartAtLogin.Record?, own: StartAtLogin.Record) {
        (hasSystemAgent ? record(SMAppService.statusForLegacyPlist(at: systemAgentURL)) : nil,
         hasScriptAgent ? record(SMAppService.statusForLegacyPlist(at: scriptAgentURL)) : nil,
         StartAtLogin.own(now: record(loginService.status), earlier: record(earlierLoginService.status)))
    }

    /// What starts Glide at login, and whether macOS will.
    static var loginItem: LoginItem {
        let r = loginRecords
        return StartAtLogin.item(systemAgent: r.system, scriptAgent: r.script, own: r.own)
    }

    /// The same, for the log.
    static var loginItemSummary: String {
        let r = loginRecords
        return StartAtLogin.summary(systemAgent: r.system, scriptAgent: r.script, own: r.own)
    }

    /// The app's own registration (SMAppService) as macOS reports it, whatever else starts the
    /// host: `--login-item status` prints it as `app-login-item=` for install.sh and the .pkg. That can
    /// be about their LaunchAgent; `own-login-item=` never is, but doesn't know the earlier label.
    static var appLoginItemStatus: String { word(isRegistered(loginService) ? loginService.status : earlierLoginService.status) }
    static var ownLoginItemStatus: String { word(loginService.status) }

    private static func isRegistered(_ s: SMAppService) -> Bool { s.status == .enabled || s.status == .requiresApproval }

    private static func word(_ s: SMAppService.Status) -> String {
        switch s {
        case .enabled: return "enabled"
        case .requiresApproval: return "requiresApproval"
        case .notRegistered: return "notRegistered"
        case .notFound: return "notFound"
        @unknown default: return "unknown"
        }
    }

    struct LoginItemRefused: LocalizedError {
        let errorDescription: String?
    }

    /// Register the bundled LaunchAgent (Contents/Library/LaunchAgents). launchd starts it right
    /// away; that instance takes over from this one (see `resolveRole`).
    static func enableLoginItem() throws {
        guard !hasSystemAgent else { throw ManagedLoginItem() }
        // Two jobs with one label: launchd loads one of them, and which is undefined.
        guard !hasScriptAgent else {
            throw LoginItemRefused(errorDescription: "Glide already starts at login through the install script's LaunchAgent (\(scriptAgentURL.path)).")
        }
        // Registered from Downloads or a translocated copy, the login item would point at a copy
        // that moves or disappears.
        if isAppBundle, !isInApplications || isTranslocated {
            throw LoginItemRefused(errorDescription: "Move Glide to Applications first, so it can start at login.")
        }
        try registerOwnItem()
        log("login item: registered (\(loginService.status.rawValue))")
    }

    /// Turns the app's own item on, also when it was on already: launchd starts Glide then. Nothing may be
    /// left under the earlier label: it would start a second Glide at login.
    private static func registerOwnItem() throws {
        if earlierLoginService.status == .enabled {
            do {
                try earlierLoginService.unregister()
                log("login item: turned off the one of an earlier Glide")
            } catch {
                // After a LaunchAgent with that label macOS can refuse, and turn it off all the same.
                guard earlierLoginService.status != .enabled else { throw error }
            }
        }
        if loginService.status == .enabled { try loginService.unregister() }
        try loginService.register()
    }

    /// Stop starting at login, however it's set up for this user: the app's own login item and the
    /// install script's LaunchAgent. An organization's system-wide agent stays (only its admin
    /// removes it), but a login item left over next to it is still removed: it would be a second
    /// job with the same label.
    static func disableLoginItem() throws {
        let removedScript = removeScriptAgent()
        do {
            // This copy's own job last: that ends it.
            let items = [loginService, earlierLoginService]
            for s in launchdLabel == loginLabel ? items.reversed() : items where isRegistered(s) {
                try s.unregister()
                log("login item: unregistered")
            }
        } catch {
            // macOS can report the script's LaunchAgent as this app's login item, and then refuse
            // to unregister what the app never registered ("Requestor lacks required entitlement").
            guard removedScript else { throw error }
            log("login item: \(error.localizedDescription) (ignored: the LaunchAgent was what started it)")
        }
    }

    /// Unregister the app's own login item only (SMAppService); nothing when it isn't registered.
    /// `--login-item unregister`: install.sh and the .pkg, which keep their own LaunchAgent. What is there
    /// under the earlier label can be that LaunchAgent, so it's left alone when the app has its own item.
    static func unregisterAppLoginItem() throws {
        guard let s = [loginService, earlierLoginService].first(where: isRegistered) else { return }
        try s.unregister()
        log("login item: unregistered")
    }

    /// A LaunchAgent starts Glide, the organization's or install.sh's: an own item from before would start a
    /// second one. Not from the Glide that runs as that item (it would end); the next one does it.
    static func removeOwnItemNextToAgent() {
        guard hasSystemAgent || (hasScriptAgent && launchdLabel == bundleID), launchdLabel != loginLabel,
              loginService.status == .enabled else { return }
        do { try loginService.unregister(); log("login item: turned the app's own off, a LaunchAgent starts Glide") } catch {
            log("login item: \(error.localizedDescription)")
        }
    }

    /// Deletes ~/Library/LaunchAgents/<bundle id>.plist and stops its job, but only when launchd
    /// loaded that job from this plist (the same label may belong to the organization's agent or
    /// to the login item). True if there was a plist.
    @discardableResult
    static func removeScriptAgent() -> Bool {
        let url = scriptAgentURL
        guard hasScriptAgent else { return false }
        let loadedFromIt = loadedJobPath(bundleID).map { HostInstance.samePath($0, url.path) } ?? false
        do { try FileManager.default.removeItem(at: url) } catch {
            log("login item: couldn't remove \(url.path): \(error.localizedDescription)")
            return false
        }
        log("login item: removed the install script's LaunchAgent \(url.path)")
        if loadedFromIt { run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(bundleID)"]) }
        return true
    }

    /// The plist launchd loaded the job `label` from (`launchctl print`'s `path = …`), if loaded.
    static func loadedJobPath(_ label: String) -> String? {
        let r = run("/bin/launchctl", ["print", "gui/\(getuid())/\(label)"])
        guard r.status == 0 else { return nil }
        return HostInstance.launchctlPath(r.output)
    }

    /// What launchd has under this app's labels.
    static var loginJob: StartAtLogin.Job {
        let jobs = jobLabels.map { label in
            let r = run("/bin/launchctl", ["print", "gui/\(getuid())/\(label)"])
            return StartAtLogin.job(r.status == 0 ? r.output : nil)
        }
        return jobs.first { $0 == .running } ?? jobs.first { $0 != .none } ?? .none
    }

    /// Registers the app's own login item again (StartAtLogin.renewal says when): launchd starts it at
    /// once, and it takes over from this copy (handoff). Call once this host's control socket is up.
    /// Not when a LaunchAgent starts the host (registering would add a second job), and not from a copy
    /// outside Applications (the login item would then point at a download or a translocated copy).
    /// False when macOS refused it: the login item is off then.
    static func registerLoginItemAgain() -> Bool {
        guard launchdLabel == nil, isAppBundle, isInApplications, !isTranslocated, !hasSystemAgent, !hasScriptAgent,
              loginItem == .on else { return true }
        log("login item: on, but launchd doesn't run it; registering it again (it starts and takes over from this copy)")
        do {
            try registerOwnItem()
            return true
        } catch {
            log("login item: re-registering failed: \(error.localizedDescription)")
            return isRegistered(loginService) || isRegistered(earlierLoginService)
        }
    }

    /// The LaunchAgent under this app's label, if it starts this app.
    private static var ownScriptAgent: ScriptAgent? {
        scriptAgents().first { a in
            HostInstance.samePath(a.url.path, scriptAgentURL.path) && a.label == bundleID
                && a.program.map { GlideAppBundle.startsApp(program: $0, app: bundlePath) } == true
        }
    }

    /// install.sh runs in a terminal and has questions there. It leaves its process number beside host.json until it ends;
    /// after an hour that no longer counts (it was killed, and another program has the number).
    static func scriptIsAsking(_ dir: URL = HostConfig.dir, now: Date = Date()) -> Bool {
        let file = dir.appendingPathComponent("installer-asks")
        guard let text = try? String(contentsOf: file, encoding: .utf8), let pid = pid_t(text.trimmingCharacters(in: .whitespacesAndNewlines)), pid > 1,
              let since = (try? FileManager.default.attributesOfItem(atPath: file.path))?[.modificationDate] as? Date,
              now.timeIntervalSince(since) < 3600 else { return false }
        return kill(pid, 0) == 0
    }

    /// The LaunchAgent's file was last written before this app's program was put in its place.
    static var scriptAgentIsOlder: Bool {
        func changed(_ path: String) -> Double? {
            var s = stat()
            return stat(path, &s) == 0 ? Double(s.st_ctimespec.tv_sec) + Double(s.st_ctimespec.tv_nsec) / 1e9 : nil
        }
        guard let a = ownScriptAgent, let program = Bundle.main.executablePath,
              let file = changed(a.url.path), let app = changed(program) else { return false }
        return file < app
    }

    /// Writes the LaunchAgent's file again, as it is: macOS then looks at the program it starts. With
    /// `start`, launchd starts Glide from it, and that takes over from this copy.
    static func renewScriptAgent(start: Bool) {
        guard let a = ownScriptAgent else { return }
        do { try Data(contentsOf: a.url).write(to: a.url, options: .atomic) } catch {
            log("login item: couldn't write \(a.url.path) again: \(error.localizedDescription)")
            return
        }
        log("login item: another build of Glide; wrote \(a.url.path) again, so macOS starts this one at login")
        if start { load(a) }
    }

    /// Takes the LaunchAgent's file away and registers the app's own item. True when macOS took that: it
    /// starts Glide at login from now on. Otherwise the file is back.
    static func ownItemInsteadOfScriptAgent() -> Bool {
        guard launchdLabel == nil, isAppBundle, isInApplications, !isTranslocated, !hasSystemAgent,
              let a = ownScriptAgent, let data = try? Data(contentsOf: a.url), removeScriptAgent() else { return false }
        do {
            try registerOwnItem()
            if loginService.status == .enabled {
                log("login item: the app's own login item instead (it starts and takes over from this copy)")
                return true
            }
            log("login item: macOS doesn't take the app's own (\(ownLoginItemStatus)); putting the LaunchAgent back")
        } catch {
            log("login item: macOS doesn't take the app's own (\(error.localizedDescription)); putting the LaunchAgent back")
        }
        do { try data.write(to: a.url, options: .atomic) } catch {
            log("login item: couldn't write \(a.url.path): \(error.localizedDescription)")
        }
        return false
    }

    /// Loads the LaunchAgent anew. launchd can refuse for a moment after a bootout.
    private static func load(_ a: ScriptAgent) {
        if isLoaded(a.label) { _ = bootout(a) }
        for i in 1...5 {
            if bootstrap(a) { return }
            if i < 5 { Thread.sleep(forTimeInterval: Double(i)) }
        }
    }

    /// The way back when macOS doesn't start the app's own login item: the LaunchAgent install.sh
    /// would write, in its place. True once launchd has it.
    static func replaceLoginItemWithAgent() -> Bool {
        guard launchdLabel == nil, isAppBundle, isInApplications, !isTranslocated, !hasSystemAgent, !hasScriptAgent,
              loginItem != .needsApproval, let program = Bundle.main.executablePath else { return false }
        // First: macOS would go on starting the app's own item, and later this call could turn the agent off.
        try? disableLoginItem()
        let out = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/glide-host.log").path
        do {
            let data = try PropertyListSerialization.data(fromPropertyList: StartAtLogin.agent(label: bundleID, program: program, log: out), format: .xml, options: 0)
            try FileManager.default.createDirectory(at: scriptAgentURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: scriptAgentURL, options: .atomic)
        } catch {
            log("login item: couldn't write \(scriptAgentURL.path): \(error.localizedDescription)")
            return false
        }
        log("login item: macOS doesn't start it; \(scriptAgentURL.path) starts Glide at login instead")
        if let a = ownScriptAgent { load(a) }
        return true
    }

    /// install.sh's LaunchAgent still starts `Glide Host.app`, which is gone: an upgrade that
    /// replaced it without install.sh (Homebrew, the .dmg dragged over it). Point it at this app and
    /// start it (it takes over from this copy), so Glide keeps starting at login. Only for a copy in
    /// Applications, and never while the old app is still there.
    static func retargetStaleScriptAgent() {
        guard launchdLabel == nil, isAppBundle, isInApplications, !isTranslocated, !hasSystemAgent, hasScriptAgent,
              let a = scriptAgents().first(where: { $0.label == bundleID && HostInstance.samePath($0.url.path, scriptAgentURL.path) }),
              let program = a.program, !GlideAppBundle.startsApp(program: program, app: bundlePath),
              let old = GlideAppBundle.appPath(ofProgram: program),
              (old as NSString).lastPathComponent == GlideAppBundle.legacyHostFileName,
              !FileManager.default.fileExists(atPath: old) else { return }
        log("login item: the LaunchAgent starts \(old), which is gone; it starts \(bundlePath) now")
        if isLoaded(bundleID) { _ = bootout(a) }
        if let moved = retargetAgent(a, to: URL(fileURLWithPath: bundlePath)) { bootstrap(moved) }
    }

    // MARK: Install / replace

    /// In /Applications or ~/Applications, or a folder inside one (/Applications/Utilities).
    static var isInApplications: Bool { isInApplications(bundlePath) }
    static func isInApplications(_ path: String) -> Bool {
        HostInstance.isInApplications(path, home: FileManager.default.homeDirectoryForCurrentUser.path)
    }

    /// Launch Services runs quarantined downloads from a random read-only copy.
    static var isTranslocated: Bool { bundlePath.contains("/AppTranslocation/") }

    /// Where Install copies the app: Glide.app in the running copy's Applications folder (over
    /// it, or next to the `Glide Host.app` it replaces), else /Applications (if writable), else
    /// ~/Applications.
    static func installDestination(existing: String?) -> URL {
        let home = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Applications")
        if let e = existing, e.hasSuffix(".app"),
           ["/Applications", home.path].contains((e as NSString).deletingLastPathComponent) {
            return URL(fileURLWithPath: GlideAppBundle.upgradedPath(existing: e))
        }
        if FileManager.default.isWritableFile(atPath: "/Applications") { return URL(fileURLWithPath: "/Applications/\(GlideAppBundle.fileName)") }
        return home.appendingPathComponent(GlideAppBundle.fileName)
    }

    /// True when Install would put this app where it already is: it was dragged over the running
    /// host's app (in Applications), so installing means restarting into this version.
    static func installsInPlace(existing: String?) -> Bool {
        HostInstance.samePath(installDestination(existing: existing).path, bundlePath)
    }

    /// Put this version in place at `dest` and leave exactly one host running: this version, at
    /// `dest`. Returns an error text (with the previous host running again), or never returns.
    /// `stopRunning`: another host is running (installer role); false when this process is the
    /// running host moving itself into Applications. `runningPath`: the running host's app.
    ///
    /// - `dest` is this copy (it replaced the running host's app on disk): ask the old host to quit;
    ///   whatever starts it (the login item, the install script's LaunchAgent) now starts this
    ///   version, else this copy opens itself.
    /// - Otherwise stop the running host and anything launchd would restart it with, move the old
    ///   app to the Trash, copy this one there and start it. A failed copy puts the old app back
    ///   and starts it again.
    /// The install script's LaunchAgents are only removed once the new version is in place; the
    /// one that starts the installed copy under this app's label is kept (the new version, opened
    /// here, renews it, so that it starts this version at login).
    static func installAndRelaunch(to dest: URL, stopRunning: Bool, runningPath: String?) -> String {
        installing.set(true)
        defer { installing.set(false); HostShutdown.runDeferredSignal() }
        let plan = HostInstance.installPlan(destination: dest.path, bundlePath: bundlePath, otherHostRunning: stopRunning)
        log("install: \(bundlePath) → \(dest.path) (\(plan))")
        let agents = scriptAgents()
        let keep = agents.filter { HostInstance.keepsAgent(label: $0.label, program: $0.program, bundleID: bundleID, installedApp: dest.path) }
        // The running copy is `Glide Host.app` (an earlier release) and this one installs as
        // `Glide.app` next to it: the old app goes to the Trash once this one is in place, and
        // install.sh's LaunchAgent that started it starts Glide.app instead.
        let oldApp = runningPath.flatMap { p -> String? in
            HostInstance.samePath(p, dest.path) || HostInstance.samePath(p, bundlePath) ? nil : p
        }
        let retarget = oldApp.map { o in
            agents.filter { HostInstance.retargetsAgent(label: $0.label, program: $0.program, bundleID: bundleID, oldApp: o, installedApp: dest.path) }
        } ?? []
        let stale = agents.filter { a in !keep.contains(a) && !retarget.contains(a) }
        // install.sh's LaunchAgent of an earlier release (older bundle id) that starts the
        // installed copy: moved to this app's label once the old one is removed, so the host still
        // starts at login after the bundle id changed.
        let legacy = stale.first { HostInstance.migratesAgent(label: $0.label, program: $0.program, bundleID: bundleID, installedApp: dest.path, alreadyKept: !keep.isEmpty) }
        let legacyPlist = legacy.flatMap { try? Data(contentsOf: $0.url) }  // read before it's removed
        // This process's own job (a LaunchAgent started us): booting it out now would end us.
        let notMine = { (a: ScriptAgent) in a.label != launchdLabel }

        switch plan {
        case .alreadyInstalled:
            return "This copy is already installed."

        case .restartInPlace:
            // LaunchAgents that start another copy would bring an old host back: stop them first.
            let stopped = (stale + retarget).filter(notMine).filter { bootout($0) }
            stopLegacyLoginItems()
            // The old app's own login item restarts the old app: stop it too (this copy registers
            // its own once it runs).
            if oldApp != nil, isLoaded(bundleID) { run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(bundleID)"]) }
            // The own item of a Glide up to 0.9 would only start that build. This one, opened by hand, has its own.
            if let from = loadedJobPath(bundleID), !from.hasSuffix(".plist") { run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(bundleID)"]) }
            let launchdStartsIt = jobLabels.contains(where: isLoaded)
            log("install: in place; asking the running host to quit (\(launchdStartsIt ? "launchd restarts this version" : "then opening this copy"))")
            send("quit")
            var outcome = waitForTakeover(installed: dest, launchdStartsIt: launchdStartsIt)
            if outcome == .oldStillRunning {
                stopped.forEach { bootstrap($0) }
                return "The running Glide didn't quit. Quit it from its menu (or log out and back in), then open this copy again."
            }
            removeAgents(stale)
            let moved = retarget.compactMap { retargetAgent($0, to: dest) }
            if let oldApp { trashLegacyApp(oldApp) }
            if outcome == .openNew, !moved.isEmpty, !moved.filter({ bootstrap($0) }).isEmpty {
                outcome = waitForTakeover(installed: dest, launchdStartsIt: true, oldHostGone: true)
            } else if outcome == .openNew, let legacy, let moved = migrateLegacyAgent(legacy, plist: legacyPlist), bootstrap(moved) {
                outcome = waitForTakeover(installed: dest, launchdStartsIt: true, oldHostGone: true)
            }
            finishInstall(dest, outcome, isHost: false)

        case .copy:
            let fm = FileManager.default
            // "Glide.app" is a common name: only Glide itself is ever replaced there.
            if ConfigFile.entryExists(dest), !GlideAppBundle.mayReplace(existingBundleID: bundleID(at: dest), bundleID: bundleID) {
                log("install: \(dest.path) is another app (\(bundleID(at: dest) ?? "no bundle id")); not replacing it")
                return "There is already an app called \(dest.lastPathComponent) in \(dest.deletingLastPathComponent().path) that isn't Glide. Rename or move it, then install again."
            }
            // Copy first, next to the destination and while the old host still runs: a copy that
            // fails, or an installer that is quit meanwhile, leaves the installed app and its
            // host as they were. Swapping it in later is a rename.
            let stage = dest.deletingLastPathComponent().appendingPathComponent(".\(dest.lastPathComponent).installing")
            do {
                try fm.createDirectory(at: dest.deletingLastPathComponent(), withIntermediateDirectories: true)
                if fm.fileExists(atPath: stage.path) { try fm.removeItem(at: stage) }
                try fm.copyItem(atPath: bundlePath, toPath: stage.path)
            } catch {
                try? fm.removeItem(at: stage)
                log("install: copy failed (\(error.localizedDescription)); nothing changed")
                return "Couldn't copy Glide to \(dest.deletingLastPathComponent().path): \(error.localizedDescription)"
            }
            // Signed ad hoc and not notarized: Gatekeeper would block the copy while it's quarantined.
            run("/usr/bin/xattr", ["-dr", "com.apple.quarantine", stage.path])
            // A login item or LaunchAgent restarts the host it runs (KeepAlive): stop those first, so
            // nothing runs the old copy while it's replaced. Also when no other host answered: up to
            // 1.0.0-rc.1 one could run without its control socket.
            let stopped = agents.filter(notMine).filter { bootout($0) }
            // The login item of the app that is replaced. launchd is asked, not macOS's record: that
            // one says "not found" to a copy on a .dmg.
            for label in jobLabels where launchdLabel != label && isLoaded(label) {
                run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(label)"])
                log("install: stopped the login item's job")
            }
            if stopRunning {
                stopLegacyLoginItems()
                if !stopOtherHost() {
                    // Still running: leave it be, and its LaunchAgents as they were.
                    stopped.forEach { bootstrap($0) }
                    try? fm.removeItem(at: stage)
                    return "The running Glide didn't quit. Quit it from its menu, then try again."
                }
            }
            let existed = ConfigFile.entryExists(dest)
            // One atomic step: the new copy takes the destination's place and the old app ends up at
            // `stage` (RENAME_SWAP), so there is never a moment without an app there. Into an empty
            // place, a plain rename.
            let swapped = existed ? renamex_np(stage.path, dest.path, UInt32(RENAME_SWAP)) == 0 : rename(stage.path, dest.path) == 0
            guard swapped else {
                let reason = String(cString: strerror(errno))
                try? fm.removeItem(at: stage)
                stopped.forEach { bootstrap($0) }
                if stopRunning { reopen(runningPath ?? (existed ? dest.path : nil), if: stopped.isEmpty) }
                log("install: moving the copy into place failed (\(reason)); previous state restored")
                return "Couldn't put Glide in \(dest.deletingLastPathComponent().path): \(reason)"
            }
            if existed { trashReplaced(stage, name: dest.lastPathComponent) }
            removeAgents(stale.filter(notMine))
            var written = retarget.compactMap { retargetAgent($0, to: dest) }
            // Stopped above (stopOtherHost): nothing runs from it any more.
            if stopRunning, let oldApp { trashLegacyApp(oldApp) }
            if let legacy, let moved = migrateLegacyAgent(legacy, plist: legacyPlist) { written.append(moved) }
            // This process is the running host moving itself: run the exit steps (control socket
            // removed, displays back) before a LaunchAgent starts the new copy, so its
            // control socket isn't ours and it doesn't take over displays we still hold.
            if !stopRunning { HostShutdown.prepare(reason: "moved to \(dest.path)") }
            // A LaunchAgent written just now starts the installed copy, this version (RunAtLoad). One that
            // was there already doesn't: the app's own login item may be the one in charge at login, and
            // only a Glide opened by hand can find out and renew it (Hosting.renewLoginItem). That one
            // then has launchd start it.
            let launchdStartsIt = !written.filter { bootstrap($0) }.isEmpty
            if !stopRunning {
                // This process is the running host: leave it to launchd, or open the copy once gone.
                finishInstall(dest, launchdStartsIt ? .newRunning : .openNew, isHost: true,
                              thenRemove: stale.filter { !notMine($0) })
            }
            let outcome = waitForTakeover(installed: dest, launchdStartsIt: launchdStartsIt, oldHostGone: true)
            if outcome == .oldStillRunning {
                return "Glide \(GlideVersion.display) is installed in \(dest.deletingLastPathComponent().path), but another copy keeps running. Quit it from its menu, then open the new copy."
            }
            finishInstall(dest, outcome, isHost: false)
        }
    }

    /// The app swapped out of the destination (now at the hidden `old`): a copy goes to the Trash under
    /// its usual name, and the app itself is deleted. macOS's login entry follows an app that is moved,
    /// and would start the old Glide from the Trash; once it's gone, the entry means the app at its place.
    private static func trashReplaced(_ old: URL, name: String) {
        let fm = FileManager.default
        let holder = old.deletingLastPathComponent().appendingPathComponent(".glide-replaced-\(UUID().uuidString)", isDirectory: true)
        let copy = holder.appendingPathComponent(name)
        let copied = (try? fm.createDirectory(at: holder, withIntermediateDirectories: false)) != nil && (try? fm.copyItem(at: old, to: copy)) != nil
        do {
            try fm.removeItem(at: old)
            if copied { try? fm.trashItem(at: copy, resultingItemURL: nil) }
            log("install: deleted the previous copy\(copied && !fm.fileExists(atPath: copy.path) ? "; one like it is in the Trash" : "")")
        } catch {
            log("install: couldn't delete the previous copy (\(error.localizedDescription)); moving it to the Trash")
            try? fm.trashItem(at: old, resultingItemURL: nil)
        }
        try? fm.removeItem(at: holder)
    }

    /// The bundle id in `app`'s Info.plist, read afresh (Bundle(url:) caches per path).
    static func bundleID(at app: URL) -> String? {
        (NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) as? [String: Any])?["CFBundleIdentifier"] as? String
    }

    /// `Glide Host.app` (an earlier release, replaced by Glide.app) to the Trash; only an app of
    /// that name with this app's bundle id, so nothing else is ever moved. Its own login item
    /// (Start at Login, SMAppService) is unregistered first, by the old app itself as install.sh
    /// does: left registered, it would point at the trashed app, and macOS could report it as
    /// Glide.app's (same bundle id and plist name), so Glide.app would never register its own.
    /// Not when install.sh's LaunchAgent starts Glide (same label): install.sh removed the login
    /// item when it wrote that agent, and macOS can count the agent as the login item.
    private static func trashLegacyApp(_ path: String) {
        let url = URL(fileURLWithPath: path)
        guard url.lastPathComponent == GlideAppBundle.legacyHostFileName,
              bundleID(at: url) == bundleID else { return }
        let oldBinary = url.appendingPathComponent("Contents/MacOS/\(GlideAppBundle.hostCommand)").path
        if !hasScriptAgent, !hasSystemAgent, FileManager.default.isExecutableFile(atPath: oldBinary) {
            let r = run(oldBinary, ["--login-item", "unregister"])
            log("install: \(r.status == 0 ? "unregistered" : "couldn't unregister") the login item of \(path)"
                + (r.status == 0 ? "" : ": \(r.output.split(separator: "\n").first.map(String.init) ?? "no details")"))
        }
        do { try FileManager.default.trashItem(at: url, resultingItemURL: nil); log("install: moved \(path) to the Trash (Glide.app replaces it)") } catch {
            log("install: couldn't move \(path) to the Trash: \(error.localizedDescription)")
        }
    }

    /// install.sh's LaunchAgent that started `Glide Host.app` (already stopped): rewritten to start
    /// `dest` (Contents/MacOS/Glide), keeping its label and other keys. The agent, or nil.
    private static func retargetAgent(_ a: ScriptAgent, to dest: URL) -> ScriptAgent? {
        guard let data = try? Data(contentsOf: a.url),
              var plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
            log("install: couldn't read \(a.url.path); not moving it to \(dest.path)")
            return nil
        }
        let program = dest.appendingPathComponent("Contents/MacOS/\(GlideAppBundle.executable)").path
        if var args = plist["ProgramArguments"] as? [String], !args.isEmpty { args[0] = program; plist["ProgramArguments"] = args }
        if plist["Program"] != nil { plist["Program"] = program }
        // install.sh's KeepAlive PathState names the binary too (launchd runs it while it exists).
        if var keepAlive = plist["KeepAlive"] as? [String: Any], let state = keepAlive["PathState"] as? [String: Any], let old = a.program {
            keepAlive["PathState"] = Dictionary(uniqueKeysWithValues: state.map { ($0.key == old ? program : $0.key, $0.value) })
            plist["KeepAlive"] = keepAlive
        }
        do {
            let out = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            try out.write(to: a.url, options: .atomic)
        } catch {
            log("install: couldn't write \(a.url.path): \(error.localizedDescription)")
            return nil
        }
        log("install: LaunchAgent \(a.label) now starts \(program)")
        return ScriptAgent(label: a.label, url: a.url, program: program)
    }

    /// An install is under way (the Setup window and the menu don't quit meanwhile).
    static let installing = AtomicBool()

    /// Writes `old` (install.sh's LaunchAgent under an earlier bundle id, already removed; `data`
    /// is its plist as read before) again as
    /// ~/Library/LaunchAgents/<bundle id>.plist with this app's label, and clears the privacy
    /// grants recorded for the old id (they no longer apply; install.sh does the same). The new
    /// agent, or nil if it couldn't be written.
    static func migrateLegacyAgent(_ old: ScriptAgent, plist data: Data?) -> ScriptAgent? {
        guard let data, var plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
            log("install: couldn't read \(old.label)'s LaunchAgent; not moving it to \(bundleID)")
            return nil
        }
        plist["Label"] = bundleID
        let url = scriptAgentURL
        do {
            let out = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            try out.write(to: url, options: .atomic)
        } catch {
            log("install: couldn't write \(url.path): \(error.localizedDescription)")
            return nil
        }
        for service in ["ScreenCapture"] + MacPermission.control.resets { run("/usr/bin/tccutil", ["reset", service, old.label]) }
        log("install: moved LaunchAgent \(old.label) → \(bundleID)")
        return ScriptAgent(label: bundleID, url: url, program: old.program)
    }

    /// An earlier release's own login item (SMAppService under its bundle id, KeepAlive): this
    /// app can't unregister it, but it can stop it so it doesn't restart the old host meanwhile.
    static func stopLegacyLoginItems() {
        for id in HostInstance.legacyBundleIDs where id != bundleID && id != launchdLabel && isLoaded(id) {
            run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(id)"])
            log("install: stopped the earlier release's job \(id)")
        }
    }

    enum TakeoverOutcome: Equatable { case newRunning, openNew, oldStillRunning }

    /// Watches the control socket until the new version runs (launchd started it), nothing runs
    /// and nothing will (open it), or the old host won't go (HostInstance.Takeover).
    static func waitForTakeover(installed: URL, launchdStartsIt: Bool, oldHostGone: Bool = false) -> TakeoverOutcome {
        var t = HostInstance.Takeover(version: GlideVersion.display, installedPath: installed.path,
                                      launchdStartsIt: launchdStartsIt, oldHostGone: oldHostGone)
        let start = Date()
        while true {
            let (answered, info) = queryRunning()
            switch t.step(answered ? .host(info) : .nothing, at: Date().timeIntervalSince(start)) {
            case .wait: Thread.sleep(forTimeInterval: 0.25)
            case .forceQuit:
                log("install: the old host didn't quit; terminating it")
                killOtherHosts()
            case .showNew: return .newRunning
            case .openNew: return .openNew
            case .fail: return .oldStillRunning
            }
        }
    }

    /// The new version is in place: bring up the setup window of the one launchd started, or
    /// open the installed copy once this process is gone. `isHost`: this process is the running
    /// host (moving itself), so it gives the displays back first. `thenRemove`: this process's
    /// own LaunchAgent, removed last (booting it out ends this process).
    private static func finishInstall(_ dest: URL, _ outcome: TakeoverOutcome, isHost: Bool, thenRemove: [ScriptAgent] = []) -> Never {
        if outcome == .newRunning {
            log("install: done; launchd runs Glide \(GlideVersion.display) from \(dest.path)")
            if !isHost { send("show-setup") }
        } else {
            log("install: done; opening \(dest.path)")
            openOnceGone(dest)
        }
        // Before removing this process's own LaunchAgent: booting it out SIGTERMs us, and that
        // signal is deferred while installing, so the displays must be back first.
        if isHost { HostShutdown.prepare(reason: "moved to \(dest.path)") }  // on the main thread
        removeAgents(thenRemove)
        exit(0)
    }

    /// Opens `app` when this process has ended.
    static func openOnceGone(_ app: URL) {
        spawnDetached("/bin/sh", ["-c", "while kill -0 \(getpid()) 2>/dev/null; do sleep 0.2; done; /usr/bin/open -n \"$0\"", app.path])
    }

    /// Quit the running host (installer role); hosts too old for `quit` are terminated. False if
    /// one still answers.
    private static func stopOtherHost() -> Bool {
        send("quit")
        if waitUntilGone(seconds: 8) { return true }
        killOtherHosts()
        return waitUntilGone(seconds: 4)
    }

    /// SIGTERM to every other process of a Glide Host app (earlier releases) or a Glide app.
    private static func killOtherHosts() {
        let me = getpid()
        for pattern in ["Glide Host.app/Contents/MacOS/glide-host", "/Glide.app/Contents/MacOS/"] {
            for line in run("/usr/bin/pgrep", ["-f", pattern]).output.split(separator: "\n") {
                if let pid = Int32(line.trimmingCharacters(in: .whitespaces)), pid != me { kill(pid, SIGTERM) }
            }
        }
    }

    /// Start the previous host again by hand after a failed install (when no LaunchAgent does).
    private static func reopen(_ path: String?, if condition: Bool) {
        guard condition, let path, FileManager.default.fileExists(atPath: path) else { return }
        log("install: reopening \(path)")
        run("/usr/bin/open", ["-n", path])
    }

    // MARK: The install script's LaunchAgents

    struct ScriptAgent: Equatable {
        let label: String
        let url: URL
        /// The binary it starts (ProgramArguments[0] or Program).
        let program: String?
    }

    /// ~/Library/LaunchAgents/*.glide.host.plist (any label, e.g. an earlier bundle id).
    static func scriptAgents() -> [ScriptAgent] {
        let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/LaunchAgents")
        return ((try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []).sorted()
            .filter { $0.hasSuffix(".glide.host.plist") }
            .map { name in
                let url = dir.appendingPathComponent(name)
                let plist = (try? Data(contentsOf: url)).flatMap { try? PropertyListSerialization.propertyList(from: $0, format: nil) as? [String: Any] }
                let program = (plist?["ProgramArguments"] as? [String])?.first ?? plist?["Program"] as? String
                return ScriptAgent(label: plist?["Label"] as? String ?? String(name.dropLast(".plist".count)), url: url, program: program)
            }
    }

    static func isLoaded(_ label: String) -> Bool {
        run("/bin/launchctl", ["print", "gui/\(getuid())/\(label)"]).status == 0
    }

    /// Stops the job (and the host it runs). True if it was loaded.
    static func bootout(_ a: ScriptAgent) -> Bool {
        let ok = run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(a.label)"]).status == 0
        if ok { log("install: stopped LaunchAgent \(a.label)") }
        return ok
    }

    /// Loads the job again (RunAtLoad starts its host). True on success.
    @discardableResult
    static func bootstrap(_ a: ScriptAgent) -> Bool {
        let ok = run("/bin/launchctl", ["bootstrap", "gui/\(getuid())", a.url.path]).status == 0
        log("install: \(ok ? "started" : "couldn't start") LaunchAgent \(a.label)")
        return ok
    }

    /// Deletes the plists, then stops the jobs (this process's own job last: that ends it).
    private static func removeAgents(_ agents: [ScriptAgent]) {
        for a in agents {
            try? FileManager.default.removeItem(at: a.url)
            log("install: removed LaunchAgent \(a.label)")
        }
        for a in agents where a.label != launchdLabel { _ = bootout(a) }
        for a in agents where a.label == launchdLabel { _ = bootout(a) }
    }

    // MARK: Network

    /// This Mac's IPv4 addresses on active interfaces (no loopback/link-local), for the PC side.
    static func localAddresses() -> [(address: String, interface: String)] {
        var out: [(String, String)] = []
        var ifap: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifap) == 0, let first = ifap else { return [] }
        defer { freeifaddrs(ifap) }
        for p in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let i = p.pointee
            guard let sa = i.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
                  (Int32(i.ifa_flags) & (IFF_UP | IFF_RUNNING | IFF_LOOPBACK)) == (IFF_UP | IFF_RUNNING) else { continue }
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(sa, socklen_t(sa.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 else { continue }
            let a = String(cString: host)
            if a.hasPrefix("169.254.") { continue }
            out.append((a, String(cString: i.ifa_name)))
        }
        return out
    }
}

/// A Bool shared between threads.
final class AtomicBool: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false
    var isSet: Bool { lock.lock(); defer { lock.unlock() }; return value }
    func set(_ v: Bool) { lock.lock(); value = v; lock.unlock() }
}
