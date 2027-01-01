import AppKit
import CryptoKit
import Foundation
import GlideCore

/// Glide.app (docs/design/ONE_APP.md): one process, one Dock icon, at most one menu-bar icon.
///
/// - The main window is the computer list (ConnectionListController). Double-click connects.
/// - Each viewer session is its own window in this process; several can run at once.
/// - Settings → This Computer holds "Allow this computer to be controlled" (Hosting.swift): the
///   host runs in this process while it is on, with the menu-bar icon.
/// - Dock icon while any window is open; menu bar only when the switch is on and every window is
///   closed; not running at all when the switch is off and nothing is open (AppPresence).
final class GlideAppDelegate: NSObject, NSApplicationDelegate, NSMenuItemValidation {
    static private(set) weak var shared: GlideAppDelegate?

    /// `glide-viewer` options for this run (a target connects at launch; flags apply to every session).
    private var options: ViewerOptions
    let launchMode: AppLaunch.Mode
    /// Started by launchd after taking over from a copy that had windows open: show the main window.
    private let showWindowAtLaunch: Bool
    private var viewerIdentity: Curve25519.KeyAgreement.PrivateKey?
    private var list: ConnectionListController?
    /// Every change is reported at once: installers ask (`sessions`) before they stop Glide.
    private var filesWindows: [String: FilesWindow] = [:] {
        didSet { Instance.setFilesWindows(filesWindows.values.map { w in { w.moves } }) }
    }
    private var sessions = SessionList<ViewerSession>() {
        didSet { Instance.viewerSessionsOpen.set(!sessions.isEmpty) }
    }
    private var signIn: SignInController?
    /// Quit Glide was confirmed while hosting is on: also stop launchd from starting it again
    /// until the next login.
    private var quitUntilLogin = false
    private var launched = false

    init(options: ViewerOptions, launchMode: AppLaunch.Mode, showWindowAtLaunch: Bool) {
        self.options = options
        self.launchMode = launchMode
        self.showWindowAtLaunch = showWindowAtLaunch
        super.init()
        GlideAppDelegate.shared = self
    }

    // MARK: Launch

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMenu()
        let identity = ViewerCLI.loadIdentity()
        viewerIdentity = identity
        log("viewer: this Mac's viewer key is \(GlideHandshake.fingerprint(identity.publicKey.rawRepresentation))")
        // Managed mode (docs/ENTERPRISE.md): enrollment and sign-in from the managed settings.
        ManagedViewer.shared.prepare(identity: identity)
        // What versions up to 0.9.7 left of removed computers.
        if var c = try? ViewerStore.load(), c.forgetRemovedDisplays() { ViewerStore.update { _ in } }
        DispatchQueue.global(qos: .utility).async { DropFolder.clean(); PasteMount.tidy() }
        Unfinished.shared.start(own: ViewerPaths.directory)
        let hosting = Hosting.shared
        hosting.actions = .init(
            openApp: { [weak self] in self?.showList() },
            showSettings: { [weak self] tab in self?.showSettings(tab: tab) },
            showSetup: { [weak self] in self?.showSetup() },
            changed: { [weak self] in self?.hostingChanged() },
            quit: { [weak self] in self?.quitGlide(nil) })
        NotificationCenter.default.addObserver(forName: NSWindow.willCloseNotification, object: nil, queue: .main) { [weak self] _ in
            // After the window is gone.
            DispatchQueue.main.async { self?.updatePresence() }
        }
        if let t = options.target {
            connect(cliTarget: t)
        } else if launchMode == .window || showWindowAtLaunch {
            showList()
        }
        if hosting.keepsAppRunning {
            // Opened from the .dmg or the downloads while no Glide ran: it would work, but the one in
            // Applications, maybe an older one, starts at the next login. The setup window offers to move it.
            let elsewhere = Instance.launchdLabel == nil && Instance.isAppBundle && !HostShutdown.testMode
                && (!Instance.isInApplications || Instance.isTranslocated)
            // Each ad-hoc-signed build needs new grants; without them hosting is useless.
            if elsewhere { showSetup() } else { showMissingPermissions() }
            // The switch is on: Glide starts at login. After an update macOS may still have the entry
            // of the Glide before, or one that points at the app's old name.
            DispatchQueue.main.async {
                if Instance.launchdLabel == nil {
                    Instance.retargetStaleScriptAgent()
                    if let p = hosting.ensureLoginItem() { log("login item: \(p)") }
                } else {
                    hosting.renewLoginItem()
                }
            }
            hosting.watchStartAtLogin()
        }
        launched = true
        updatePresence()
    }

    /// Not over the terminal while install.sh asks something there: the window would take the keyboard, and the answer.
    private func showMissingPermissions() {
        guard !Instance.scriptIsAsking() else {
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in self?.showMissingPermissions() }
            return
        }
        if Hosting.shared.isOn, ControlAccess.settled() != .all || Hosting.permissionsMissing { showSettings(tab: .thisComputer) }
    }

    /// Hosting turned on or off.
    private func hostingChanged() {
        list?.refreshFooter()
        updatePresence()
    }

    // MARK: Presence (Dock icon / menu bar / not running)

    /// Windows that keep Glide in the Dock: the computer list, sessions, Settings, setup, sign-in.
    private var openWindowCount: Int {
        let shown = { (w: NSWindow?) -> Bool in guard let w else { return false }; return w.isVisible || w.isMiniaturized }
        var n = sessions.count + filesWindows.count
        for w in [list?.window, SettingsWindowController.shared?.window, SetupWindowController.shared?.window, signIn?.window] where shown(w) { n += 1 }
        return n
    }

    func updatePresence() {
        guard launched else { return }
        // For `handoff` (Instance.handle, on the control socket's thread).
        Instance.windowsOpen.set(openWindowCount > 0)
        // A start that failed counts as hosting (the switch is on): quitting would only make launchd
        // start Glide again every few seconds. The menu-bar icon shows the error instead.
        let decision = AppPresence.decide(hostingOn: Hosting.shared.keepsAppRunning, openWindows: openWindowCount,
                                          busy: Instance.installing.isSet || AppUpdates.shared.isBusy || PairingController.shared.pendingCode != nil)
        switch decision {
        case .regular:
            if NSApp.activationPolicy() != .regular { NSApp.setActivationPolicy(.regular) }
        case .accessory:
            if NSApp.activationPolicy() != .accessory { NSApp.setActivationPolicy(.accessory) }
        case .quit:
            log("app: no window open and this computer isn't controlled; quitting")
            NSApp.terminate(nil)
        }
    }

    /// A window opened (Settings, setup): Dock icon and focus.
    func windowOpened() {
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }

    // MARK: The computer list

    private func connectionList() -> ConnectionListController {
        if let list { return list }
        let l = ConnectionListController()
        l.preferTailscale = { [weak self] config in self?.usesTailscale(config) ?? false }
        l.onConnect = { [weak self] c in
            guard let self, let t = c.target else { return }
            let cfg = (try? ViewerStore.load()) ?? ViewerConfig()
            self.open(target: t, connectionID: c.id, label: cfg.shownName(of: c), config: cfg)
        }
        l.onShowFiles = { [weak self] c in
            guard let self, let t = c.target else { return }
            let cfg = (try? ViewerStore.load()) ?? ViewerConfig()
            self.showFiles(target: t, connectionID: c.id, label: cfg.shownName(of: c), config: cfg)
        }
        l.onConnectTailscale = { [weak self] peer, status in
            guard let self, let t = peer.hostTarget(magicDNSEnabled: status.magicDNSEnabled) else { return }
            let cfg = (try? ViewerStore.load()) ?? ViewerConfig()
            let savedID = cfg.connectionIndex(id: nil, target: t).map { cfg.connections[$0].id }
            self.open(target: t, connectionID: savedID, label: peer.displayName, config: cfg, forceTailscale: true)
        }
        l.onConnectCloud = { [weak self] host, viewOnly in self?.openCloud(host, viewOnly: viewOnly) }
        l.onSignIn = { [weak self] in self?.showSignIn(nil) }
        l.thisComputer = { Self.footer() }
        l.onThisComputer = { [weak self] in self?.showSettings(tab: .thisComputer) }
        list = l
        return l
    }

    /// What this computer is doing, beside "This Computer" at the bottom of the computer list.
    static func footer() -> (text: String, button: String) {
        let h = Hosting.shared
        guard h.isOn else { return ("Not shared.", "Turn On…") }
        let s = HostStatus.shared.snapshot
        if let v = s.viewer { return ("\(v.cloudUser?.label ?? v.name) is connected.", "Settings…") }
        if Hosting.permissionsMissing { return ("Check permissions to share this Mac.", "Fix…") }
        if let e = s.serverError { return ("\(e)", "Settings…") }
        if h.wontStartAtLogin { return ("Can be controlled, but Glide won't start when you log in.", "Settings…") }
        let n = s.pairedViewers.count
        return ("Ready. \(n == 0 ? "No device is paired yet." : "\(n) paired device\(n == 1 ? "" : "s") can connect.")", "Settings…")
    }

    private func showList() {
        SharpSupport.shared.start()  // known by the time a computer is clicked
        connectionList().show()
        windowOpened()
    }

    // MARK: Sessions

    /// `glide-viewer NAME|HOST[:PORT]` (at launch, or handed over by a second launch).
    private func connect(cliTarget t: String) {
        let cfg = (try? ViewerStore.load()) ?? ViewerConfig()
        guard let r = cfg.resolve(t) else {
            log("viewer: not a saved connection or HOST[:PORT]: \(t)")
            showList()
            return
        }
        if let why = ManagedViewer.shared.lanBlockedReason {
            log("viewer: LAN connections are \(why); not connecting to \(t)")
            showList()
            return
        }
        let name = cfg.connections.first { $0.id == r.connectionID }.map(cfg.shownName)
        let open = { self.open(target: r.target, connectionID: r.connectionID, label: name ?? r.target.display,
                               config: cfg, forcePair: self.options.pair) }
        // The first Tailscale probe runs off the main thread; the session dials once it's in.
        if usesTailscale(cfg) { TailscaleCache.shared.refresh { _ in open() } } else { open() }
    }

    /// A second launch (`glide-viewer HOST`, or opening the app again) handed this to us.
    func handOver(_ o: ViewerOptions) {
        options.noRemap = options.noRemap || o.noRemap
        options.fullscreen = o.fullscreen
        options.tailscale = o.tailscale
        options.noTailscale = o.noTailscale
        options.pair = o.pair
        if let t = o.target { connect(cliTarget: t) } else { showList() }
    }

    /// Tailscale-first dialing for this run: `--tailscale`, else the setting; `--no-tailscale` wins.
    private func usesTailscale(_ cfg: ViewerConfig) -> Bool {
        (options.tailscale || cfg.preferTailscale) && !options.noTailscale
    }

    private func open(target: ViewerTarget, connectionID: String?, label: String, config: ViewerConfig, forceTailscale: Bool = false, forcePair: Bool = false) {
        let key = SessionList<ViewerSession>.key(connectionID: connectionID, pinKey: target.pinKey)
        if let running = sessions.session(for: key) {
            // One session per computer: bring its window forward instead of connecting twice.
            running.window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        guard let identity = viewerIdentity else { return }
        // Recomputed for every attempt from the latest snapshot (TailscaleCache), which the
        // session refreshes in the background between attempts.
        let candidates = self.candidates(target, preferTailscale: forceTailscale || usesTailscale(config))
        let saved = config.connections.first { $0.id == connectionID }
        let kind = ViewerStatusText.kind(of: saved, target: target, status: TailscaleCache.shared.current)
        let s = ViewerSession(target: target, dialCandidates: candidates, connectionID: connectionID, label: label, identity: identity,
                              remap: config.remapModifiers && !options.noRemap, forcePair: forcePair,
                              fullscreen: options.fullscreen || config.startFullScreen, settings: config,
                              platform: saved?.platform, kind: kind)
        s.onShowFiles = { [weak self] in self?.showFiles(target: target, connectionID: connectionID, label: label, config: config, forceTailscale: forceTailscale) }
        start(s, key: key)
    }

    private func candidates(_ target: ViewerTarget, preferTailscale: Bool) -> (() -> [ViewerTarget])? {
        guard preferTailscale else { return nil }
        return {
            TailscaleCache.shared.refresh()
            return Tailscale.resolveDial(target: target, status: TailscaleCache.shared.current).candidates
        }
    }

    /// The window with a paired computer's files: one for each computer, beside its session or without one.
    private func showFiles(target: ViewerTarget, connectionID: String?, label: String, config: ViewerConfig, forceTailscale: Bool = false) {
        let key = SessionList<ViewerSession>.key(connectionID: connectionID, pinKey: target.pinKey)
        if let w = filesWindows[key] {
            w.window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        guard let identity = viewerIdentity else { return }
        let link = FilesLink(target: target, label: label, identity: identity, candidates: candidates(target, preferTailscale: forceTailscale || usesTailscale(config)))
        let w = FilesWindow(link: link, label: label)
        w.onEnd = { [weak self] in
            guard let self else { return }
            self.filesWindows[key] = nil
            if self.sessions.isEmpty, self.filesWindows.isEmpty, self.list?.window.isVisible != true { self.showList() }
            self.updatePresence()
        }
        filesWindows[key] = w
        windowOpened()
        w.show()
    }

    /// A managed session with one of the organization's hosts (ENTERPRISE.md §5.3).
    private func openCloud(_ host: CloudHost, viewOnly: Bool) {
        let key = SessionList<ViewerSession>.cloudKey(hostID: host.id)
        if let running = sessions.session(for: key) {
            running.window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        guard let identity = viewerIdentity else { return }
        let cfg = (try? ViewerStore.load()) ?? ViewerConfig()
        let target = ViewerTarget(host: "relay:" + host.id, port: 0)
        let s = ViewerSession(target: target, connectionID: nil, label: CloudText.name(host.name, fallback: "the computer"), identity: identity,
                              remap: cfg.remapModifiers && !options.noRemap, forcePair: false,
                              fullscreen: options.fullscreen || cfg.startFullScreen, settings: cfg, platform: host.platform, kind: HostType(name: host.platform), cloud: CloudConnector(host: host, viewOnly: viewOnly))
        start(s, key: key)
    }

    private func start(_ s: ViewerSession, key: String) {
        s.onEnd = { [weak self, weak s] in
            guard let self, let s, self.sessions.remove(s) else { return }
            // The last session window closed: back to the computer list, as before (and so the
            // app doesn't quit under the person who just disconnected).
            if self.sessions.isEmpty, self.filesWindows.isEmpty, self.list?.window.isVisible != true { self.showList() }
            self.list?.reload()
            self.updatePresence()
        }
        s.onSaved = { [weak self] in self?.list?.refresh() }
        s.onAppCommand = { [weak self] c in self?.sessionCommand(c) }
        s.onBackToComputers = { [weak self] in self?.showList() }
        sessions.add(s, key: key)
        windowOpened()
        s.start()
    }

    /// The session the menu commands act on: the key window's, else the main window's.
    private var session: ViewerSession? { frontSession }

    fileprivate var frontSession: ViewerSession? {
        sessions.active(isKey: { $0.window.isKeyWindow }, isMain: { $0.window.isMainWindow })
    }

    /// The viewer settings changed: every running session and files window follows.
    func viewerSettingsChanged(_ cfg: ViewerConfig) {
        for s in sessions.sessions { s.apply(cfg, remap: cfg.remapModifiers && !options.noRemap) }
        for w in filesWindows.values { w.recheck() }
    }

    /// A session's Controls menu asked for something that isn't that session's alone.
    private func sessionCommand(_ c: SessionCommand) {
        switch c {
        case let .resolution(r): changeViewerSettings { $0.streamResolution = r }
        case let .frameRate(f): changeViewerSettings { $0.maxFrameRate = f }
        case let .bitrate(b): changeViewerSettings { $0.bitratePreset = b }
        case .toggleClipboard: changeViewerSettings { $0.clipboard.toggle() }
        case .togglePinBar: changeViewerSettings { $0.pinConnectionBar.toggle() }
        case .toggleModifierMapping:
            // What applies now, which --no-remap may have turned off for this run.
            let on = !((try? ViewerStore.load())?.remapModifiers ?? true) || options.noRemap
            options.noRemap = false
            changeViewerSettings { $0.remapModifiers = on }
        case .showComputers: showList()
        case .showSettings: showSettings(tab: .general)
        default: break
        }
    }

    private func changeViewerSettings(_ change: @escaping (inout ViewerConfig) -> Void) {
        var saved: ViewerConfig?
        if let e = ViewerStore.update({ c in change(&c); saved = c }) {
            let a = NSAlert()
            a.messageText = "Couldn't save the setting"
            a.informativeText = "\(e)"
            a.runModal()
        } else if let saved {
            viewerSettingsChanged(saved)
        }
    }

    // MARK: Windows

    func showSettings(tab: SettingsModel.Tab? = nil) {
        let ctl = SettingsWindowController.shared ?? SettingsWindowController(model: SettingsModel(actions: Self.settingsActions()))
        SettingsWindowController.shared = ctl
        ctl.model.viewerFingerprint = viewerIdentity.map { GlideHandshake.fingerprint($0.publicKey.rawRepresentation) }
        ctl.model.noRemapFlag = options.noRemap
        ctl.model.fullscreenFlag = options.fullscreen
        ctl.show(tab: tab)
    }

    static func settingsActions() -> SettingsModel.Actions {
        let pairing = PairingController.shared
        return .init(
            setDialTarget: { Hosting.shared.server?.setDialTarget($0) },
            isDialing: { Hosting.shared.server?.isDialing ?? false },
            openPairing: { pairing.openWindow(source: "settings window") },
            cancelPairing: { pairing.cancelWindow(source: "settings window") },
            removeViewer: { Hosting.shared.removeViewer($0, via: "settings window") },
            sharingChanged: { Hosting.shared.sharingChanged($0) },
            tailscaleChanged: { Hosting.shared.server?.updateTailscale($0) },
            showSetup: { GlideAppDelegate.shared?.showSetup() },
            viewerChanged: { GlideAppDelegate.shared?.viewerSettingsChanged($0) },
            signIn: { GlideAppDelegate.shared?.showSignIn(nil) })
    }

    /// The setup checklist (Setup.swift): installing into Applications, the permissions, pairing.
    func showSetup() {
        let pairing = PairingController.shared
        let ctl = SetupWindowController.shared ?? SetupWindowController(model: SetupModel(installer: nil, actions: .init(
            setDialTarget: { Hosting.shared.server?.setDialTarget($0) },
            isDialing: { Hosting.shared.server?.isDialing ?? false },
            openPairing: { pairing.openWindow(source: "setup window") },
            cancelPairing: { pairing.cancelWindow(source: "setup window") },
            showSettings: { GlideAppDelegate.shared?.showSettings(tab: .thisComputer) })))
        SetupWindowController.shared = ctl
        ctl.show()
    }

    @objc func showSignIn(_ sender: Any?) {
        if let s = signIn { s.window.makeKeyAndOrderFront(nil); windowOpened(); return }
        let s = SignInController()
        s.onClose = { [weak self] in self?.signIn = nil; self?.updatePresence() }
        signIn = s
        windowOpened()
        s.start()
    }

    @objc private func signOut(_ sender: Any?) { ManagedViewer.shared.signOut() }

    // MARK: Quit

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if !flag { showList() }
        return true
    }

    /// Glide → Quit Glide (⌘Q) and the menu-bar menu's Quit. While this computer may be
    /// controlled, quitting stops that until the next login (or until Glide is opened again);
    /// the switch itself stays on.
    @objc func quitGlide(_ sender: Any?) {
        guard !Instance.installing.isSet else { NSSound.beep(); return }
        if Hosting.shared.startFailed {
            // Nothing to interrupt, but launchd would start it again at once: until the next login.
            quitUntilLogin = true
        } else if Hosting.shared.isOn {
            let a = NSAlert()
            a.messageText = "Quit Glide?"
            a.informativeText = "This computer can't be controlled until you open Glide again or log in again. “Allow this computer to be controlled” stays on."
                + (sessions.isEmpty ? "" : " Your open sessions are disconnected.")
            a.addButton(withTitle: "Quit")
            a.addButton(withTitle: "Cancel")
            NSApp.activate(ignoringOtherApps: true)
            guard a.runModal() == .alertFirstButtonReturn else { return }
            quitUntilLogin = true
        }
        NSApp.terminate(sender)
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        // Not halfway through installing (Instance.installAndRelaunch): the old copy may be
        // stopped and the new one not yet in place.
        if Instance.installing.isSet { log("quit: ignored while installing"); return .terminateCancel }
        // Cmd-Q, logout, shutdown: the same steps as every exit (Shutdown.swift); AppKit exits.
        HostShutdown.prepare(reason: "application quit")
        // The same while host.json can't be read: the login item stays, but must not open the window again at once.
        if quitUntilLogin || Hosting.shared.state.source == .unreadable { Self.stopLaunchdJob() }
        // The switch went off while this copy ran as the login item: remove it now (launchd stops
        // this process with it).
        Hosting.shared.finishLoginItem()
        return .terminateNow
    }

    /// Glide quits (HostShutdown, on every way out): ends the transfers of every window to another computer.
    func endFiles(_ all: DispatchGroup) {
        for s in sessions.sessions { all.enter(); s.endFiles { all.leave() } }
        for w in filesWindows.values { all.enter(); w.end { all.leave() } }
    }

    /// The same for the sessions through Glide Cloud.
    var managedSessions: [CloudConnector] { sessions.sessions.compactMap(\.cloud) }

    /// launchd would start Glide again (KeepAlive) after it quits: unload the job until the next
    /// login. When this process is that job, launchd sends it SIGTERM, which exits it the usual way.
    static func stopLaunchdJob() {
        guard let label = Instance.launchdLabel ?? Instance.jobLabels.first(where: Instance.isLoaded) else { return }
        log("quit: until the next login (launchctl bootout gui/\(getuid())/\(label))")
        Instance.spawnDetached("/bin/launchctl", ["bootout", "gui/\(getuid())/\(label)"])
    }

    // MARK: Instance commands (a second launch, glide-host --allow-control)

    /// The running app's extra control-socket commands (Instance.handle covers the rest).
    func instanceCommand(_ line: String) -> String? {
        if line.hasPrefix("open-viewer ") {
            guard let o = ViewerOptions(command: line) else { return "error bad options" }
            DispatchQueue.main.async { self.handOver(o) }
            return "ok"
        }
        if line == "allow-control on" || line == "allow-control off" {
            let on = line.hasSuffix(" on")
            // Answered on the control socket's thread; the switch changes on the main thread. The
            // result is read only once the main thread has written it (no reply of "ok" for a change
            // still pending or refused).
            let result = LockedResult()
            DispatchQueue.main.async { result.set(Hosting.shared.setAllowed(on, from: "glide-host --allow-control")) }
            guard let problem = result.wait(seconds: 10) else {
                return "error Glide didn't answer within 10 s; check Settings → This Computer"
            }
            return problem.map { "error \($0)" } ?? "ok allow-control \(on ? "on" : "off")"
        }
        if line == "allow-control" {
            return "allow-control \(Hosting.shared.state.on ? "on" : "off")"
        }
        return nil
    }

    /// Viewer sessions run here: a launchd copy must not take over (that would end them).
    var hasViewerSessions: Bool { !sessions.isEmpty }

    /// Every window to another computer ("Close them now", for an update).
    func closeSessions() {
        sessions.sessions.forEach { $0.close() }
        for w in Array(filesWindows.values) { w.window.close() }
    }

    /// Some Glide window is on screen (a launchd copy that takes over shows the main window).
    var hasOpenWindows: Bool { openWindowCount > 0 }

    // MARK: Menu actions

    @objc private func showConnections(_ sender: Any?) { showList() }

    @objc private func newConnection(_ sender: Any?) {
        let l = connectionList()
        showList()
        l.addClicked(sender)
    }

    @objc private func disconnect(_ sender: Any?) { session?.close() }

    @objc private func reconnect(_ sender: Any?) { session?.reconnect(sender) }

    @objc private func toggleKeyboard(_ sender: Any?) {
        guard let s = session else { return }
        s.setKeyboardReleased(!s.keyboardReleased)
    }

    @objc private func showSessionMenu(_ sender: Any?) { session?.showSessionMenu() }

    @objc private func toggleStats(_ sender: Any?) { session?.perform(.toggleStats) }

    @objc private func toggleMute(_ sender: Any?) { session?.perform(.toggleMute) }

    @objc private func refreshPicture(_ sender: Any?) { session?.perform(.refreshPicture) }

    @objc private func showSettingsMenu(_ sender: Any?) { showSettings() }
    @objc private func showUpdate(_ sender: NSMenuItem) { AppUpdates.shared.openFromMenu(sender) }

    @objc private func toggleAllowControl(_ sender: Any?) {
        if Hosting.shared.isOn { Hosting.shared.confirmTurnOff() } else { showSettings(tab: .thisComputer) }
    }

    /// A menu item whose key equivalent is a session shortcut (⌃⌥⇧+key). In a menu it works while
    /// keys are not being sent to the PC; while they are, KeyCapture takes the same chord first.
    @discardableResult
    private func shortcutItem(_ m: NSMenu, _ title: String, _ action: Selector, _ s: ViewerShortcut) -> NSMenuItem {
        let i = m.addItem(withTitle: title, action: action, keyEquivalent: s.character)
        i.keyEquivalentModifierMask = [.control, .option, .shift]
        i.target = self
        return i
    }

    @objc private func showAbout(_ sender: Any?) {
        var about: [NSApplication.AboutPanelOptionKey: Any] = [
            .applicationName: "Glide",
            .applicationVersion: GlideVersion.display,
            .version: "protocol v\(GlideVersion.protocolVersion)",
        ]
        if let licenses = Bundle.main.url(forResource: "THIRD_PARTY_NOTICES", withExtension: "txt") {
            let center = NSMutableParagraphStyle()
            center.alignment = .center
            about[.credits] = NSAttributedString(string: "Licenses", attributes: [
                .link: licenses, .font: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize), .paragraphStyle: center,
            ])
        }
        NSApp.orderFrontStandardAboutPanel(options: about)
        NSApp.activate(ignoringOtherApps: true)
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        switch item.action {
        case #selector(showUpdate(_:)):
            AppUpdates.shared.configure(item)
            return true
        case #selector(disconnect(_:)), #selector(reconnect(_:)), #selector(showSessionMenu(_:)): return session != nil
        case #selector(toggleKeyboard(_:)):
            item.title = session?.keyboardReleased == true ? "Capture Keyboard" : "Release Keyboard"
            return session?.phase == .streaming
        case #selector(refreshPicture(_:)): return session?.phase == .streaming
        case #selector(toggleStats(_:)):
            item.state = session?.statsShown == true ? .on : .off
            return session != nil
        case #selector(toggleMute(_:)):
            item.state = session?.soundMuted == true ? .on : .off
            return session?.soundMuted != nil
        case #selector(toggleAllowControl(_:)):
            item.state = Hosting.shared.isOn ? .on : .off
            return !Hosting.shared.state.locked
        case #selector(showSignIn(_:)):
            item.isHidden = !ManagedViewer.shared.isManaged || ManagedViewer.shared.isSignedIn
            return ManagedViewer.shared.isEnrolled
        case #selector(signOut(_:)):
            item.isHidden = !ManagedViewer.shared.isSignedIn
            return true
        default: return true
        }
    }

    private func buildMenu() {
        let main = NSMenu()
        func submenu(_ title: String) -> NSMenu {
            let item = NSMenuItem()
            main.addItem(item)
            let m = NSMenu(title: title)
            item.submenu = m
            return m
        }
        func add(_ m: NSMenu, _ title: String, _ action: Selector, _ key: String = "", _ mods: NSEvent.ModifierFlags = .command, target: AnyObject? = nil) {
            let i = m.addItem(withTitle: title, action: action, keyEquivalent: key)
            i.keyEquivalentModifierMask = mods
            i.target = target
        }

        let app = submenu("Glide")
        add(app, "About Glide", #selector(showAbout(_:)), target: self)
        add(app, "Check for Updates…", #selector(showUpdate(_:)), target: self)
        app.addItem(.separator())
        add(app, "Settings…", #selector(showSettingsMenu(_:)), ",", target: self)
        add(app, "Allow This Computer to Be Controlled", #selector(toggleAllowControl(_:)), target: self)
        app.addItem(.separator())
        add(app, "Sign In to Your Organization…", #selector(showSignIn(_:)), target: self)
        add(app, "Sign Out of Your Organization", #selector(signOut(_:)), target: self)
        app.addItem(.separator())
        let services = NSMenu(title: "Services")
        app.addItem(withTitle: "Services", action: nil, keyEquivalent: "").submenu = services
        NSApp.servicesMenu = services
        app.addItem(.separator())
        add(app, "Hide Glide", #selector(NSApplication.hide(_:)), "h")
        add(app, "Hide Others", #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option])
        add(app, "Show All", #selector(NSApplication.unhideAllApplications(_:)))
        app.addItem(.separator())
        add(app, "Quit Glide", #selector(quitGlide(_:)), "q", target: self)

        let conn = submenu("Connection")
        add(conn, "Add Computer…", #selector(newConnection(_:)), "n", target: self)
        add(conn, "Computers", #selector(showConnections(_:)), "0", target: self)
        conn.addItem(.separator())
        // The same submenus as a session's Controls menu, filled in when the menu opens.
        for m in SessionSubmenu.allCases {
            let i = conn.addItem(withTitle: m.title, action: nil, keyEquivalent: "")
            i.identifier = NSUserInterfaceItemIdentifier(m.rawValue)
            i.submenu = NSMenu(title: m.title)
        }
        conn.delegate = self
        // Session shortcuts (⌃⌥⇧+key): never sent to the PC, so they work while streaming too.
        shortcutItem(conn, "Refresh Picture", #selector(refreshPicture(_:)), .refreshPicture)
        shortcutItem(conn, "Reconnect", #selector(reconnect(_:)), .reconnect)
        shortcutItem(conn, "Disconnect", #selector(disconnect(_:)), .disconnect)
        conn.addItem(.separator())
        shortcutItem(conn, "Release Keyboard", #selector(toggleKeyboard(_:)), .releaseKeyboard)
        shortcutItem(conn, "Session Controls", #selector(showSessionMenu(_:)), .openMenu)

        // Text fields (Add / Edit, search, Settings) need these for ⌘C / ⌘V / ⌘A to work.
        let edit = submenu("Edit")
        add(edit, "Undo", Selector(("undo:")), "z")
        add(edit, "Redo", Selector(("redo:")), "z", [.command, .shift])
        edit.addItem(.separator())
        add(edit, "Cut", #selector(NSText.cut(_:)), "x")
        add(edit, "Copy", #selector(NSText.copy(_:)), "c")
        add(edit, "Paste", #selector(NSText.paste(_:)), "v")
        add(edit, "Select All", #selector(NSText.selectAll(_:)), "a")

        let view = submenu("View")
        // NSWindow's own action (nil target): AppKit keeps the title (Enter / Exit) and doesn't
        // add a second full-screen item.
        shortcutItem(view, "Enter Full Screen", #selector(NSWindow.toggleFullScreen(_:)), .toggleFullScreen).target = nil

        shortcutItem(view, "Mute Sound", #selector(toggleMute(_:)), .mute)
        shortcutItem(view, "Stats Overlay", #selector(toggleStats(_:)), .stats)

        let window = submenu("Window")
        add(window, "Minimize", #selector(NSWindow.performMiniaturize(_:)), "m")
        add(window, "Zoom", #selector(NSWindow.performZoom(_:)))
        add(window, "Close Window", #selector(NSWindow.performClose(_:)), "w")
        window.addItem(.separator())
        add(window, "Bring All to Front", #selector(NSApplication.arrangeInFront(_:)))
        NSApp.windowsMenu = window
        NSApp.mainMenu = main
    }
}

extension GlideAppDelegate: NSMenuDelegate {
    /// The Connection menu's submenus say what the front session offers and has chosen.
    func menuNeedsUpdate(_ menu: NSMenu) {
        for i in menu.items {
            guard let which = (i.identifier?.rawValue).flatMap(SessionSubmenu.init(rawValue:)), let sub = i.submenu else { continue }
            let s = frontSession, items = s?.submenuItems(which)
            i.isHidden = items == nil
            SessionMenuBuilder.fill(sub, items ?? []) { [weak s] c in s?.perform(c) }
        }
    }
}

/// The installer role's app delegate: no quitting halfway through an install.
final class InstallerAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if Instance.installing.isSet { log("quit: ignored while installing"); return .terminateCancel }
        return .terminateNow
    }
}

/// GLIDE_HOST_TEST_MODE=1: a protocol-only host with no windows (main.swift).
final class TestModeAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        HostShutdown.prepare(reason: "application quit")
        return .terminateNow
    }
}

/// A result handed from the main thread to a waiting thread: set once, read under the lock.
private final class LockedResult: @unchecked Sendable {
    private let lock = NSLock()
    private let done = DispatchSemaphore(value: 0)
    private var value: String??

    func set(_ v: String?) {
        lock.lock(); value = .some(v); lock.unlock()
        done.signal()
    }

    /// The value (itself optional), or nil if it wasn't set within `seconds`.
    func wait(seconds: Double) -> String?? {
        _ = done.wait(timeout: .now() + seconds)
        lock.lock(); defer { lock.unlock() }
        return value
    }
}
