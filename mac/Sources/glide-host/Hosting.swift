import AppKit
import CryptoKit
import Foundation
import GlideCore

/// Host options from the command line (`glide-host --port N …`), applied whenever hosting starts.
struct HostLaunchOptions {
    var port: UInt16?
    var fps: Int?
    var bitrateKbps: Int?
    var maxWidth: Int?
    var connect: String?
    var noListen = false
    var tailscaleOnly = false
    var noTailscale = false
}

/// "Allow this computer to be controlled" (docs/design/ONE_APP.md): the host runs inside Glide.app
/// only while the switch is on. Turning it on starts listening (and dialing, for reverse connect),
/// shows the menu-bar icon, keeps the Mac awake, registers the login item and shows any
/// missing permissions in Settings. Turning it off stops all of that, ends any
/// session on this Mac and removes the login item. Paired viewers and settings stay.
/// Main thread.
final class Hosting {
    static let shared = Hosting()

    /// Hosting runs now.
    private(set) var isOn = false
    /// The switch as decided at launch and changed since (host.json `allowControl`).
    private(set) var state = AllowControl.State(on: false, locked: false, source: .newInstall, save: false)
    var options = HostLaunchOptions()
    /// GLIDE_HOST_TEST_MODE=1: protocol only, no UI, no capture (main.swift).
    var testMode = false
    /// `glide-viewer` running a session in its own process (main.swift): it never hosts, whatever
    /// the switch says, and leaves host.json and the login item alone.
    var viewerOnly = false
    /// The switch is on but hosting couldn't start (this Mac's key unreadable, the server not
    /// created). Glide stays in the menu bar with the error instead of quitting: started by launchd,
    /// quitting would only make KeepAlive start it again every few seconds.
    private(set) var startFailed = false

    /// Glide keeps running (menu-bar icon) for hosting: the switch is on, running or failed.
    var keepsAppRunning: Bool { isOn || startFailed }

    private(set) var server: Server?
    private(set) var statusMenu: StatusMenu?
    private var identity: Curve25519.KeyAgreement.PrivateKey?
    private var sleepAssertion: IOPMAssertionID?
    private var tailscaleTimer: DispatchSourceTimer?
    private var built = false
    private var managedStarted = false
    /// The login item should go, but this process is that login item's job: removing it now would
    /// end the app (and its viewer sessions). Done when the app quits (`finishLoginItem`).
    private(set) var loginItemRemovalPending = false

    /// The app's windows, for the menu-bar menu and pairing prompts (GlideApp.swift).
    struct Actions {
        var openApp: () -> Void = {}
        var showSettings: (SettingsModel.Tab?) -> Void = { _ in }
        var showSetup: () -> Void = {}
        /// Hosting turned on or off (presence, the main window's footer).
        var changed: () -> Void = {}
        /// Quit Glide (asks first while this computer may be controlled).
        var quit: () -> Void = {}
    }
    var actions = Actions()

    // MARK: The switch

    /// host.json existed before anything in this launch could create it (main.swift checks first).
    /// Decides the switch once (AllowControl.initial), saves it, and logs where it came from.
    func loadSwitch(hostConfigExisted: Bool) {
        if viewerOnly {
            log("allow control: not in this process (glide-viewer from a terminal; open Glide to let this Mac be controlled)")
            return
        }
        var saved: Bool?, unreadable = false
        do { saved = try ConfigFile.read(HostConfig.self, from: HostConfig.url)?.allowControl } catch {
            log("allow control: \(error)")
            unreadable = true
        }
        let registered = Instance.loginItem != .off || Instance.jobLabels.contains(where: Instance.isLoaded) || !Instance.scriptAgents().isEmpty
        state = AllowControl.initial(saved: saved, unreadable: unreadable, hostConfigExisted: hostConfigExisted,
                                     loginItemRegistered: registered, systemAgent: Instance.hasSystemAgent)
        log(AllowControl.describe(state))
        if state.save { save(state.on) }
    }

    /// nil when saved.
    @discardableResult
    private func save(_ on: Bool) -> Error? {
        do {
            try HostConfig.update { $0.allowControl = on }
            return nil
        } catch {
            log("allow control: not saved: \(error)")
            return error
        }
    }

    /// The user flipped the switch (Settings → This Computer, the menu-bar menu, the main window,
    /// `glide-host --allow-control`). Returns an error to show, or nil.
    @discardableResult
    func setAllowed(_ on: Bool, from source: String) -> String? {
        guard !viewerOnly else { return "This Glide was started from a terminal (glide-viewer) and only controls other computers. Open Glide from Applications to let other computers control this Mac." }
        guard !state.locked else { return "Your organization's installer starts Glide at login for every user of this Mac; this can't be turned off here." }
        guard on != state.on || on != isOn else { return nil }
        if on, let no = MoveToApplications.refusal { return no }
        if let e = save(on) { return HostConfig.notSavedText(e, what: "the setting") }
        state.on = on
        state.source = .saved
        log("allow control: turned \(on ? "on" : "off") (\(source))")
        var problem: String?
        if on {
            start(reason: source)
            problem = ensureLoginItem()
            // Show the reasons and let the user choose each Allow button. Stacking two macOS
            // prompts can leave the wrong privacy page behind the Quit & Reopen sheet.
            if !testMode, SettingsWindowController.shared?.window.isKeyWindow != true, Self.permissionsMissing, !Instance.scriptIsAsking() {
                actions.showSettings(.thisComputer)
            }
        } else {
            stop(reason: source)
            removeLoginItem()
        }
        checkStartAtLogin()
        actions.changed()
        return problem
    }

    // MARK: Login item

    /// While the switch is on, Glide starts at login: the app's own login item (SMAppService.agent),
    /// unless install.sh's LaunchAgent or the organization's already does. Returns a problem to
    /// show (needs approval, not in Applications), or nil.
    @discardableResult
    func ensureLoginItem() -> String? {
        guard !testMode, !viewerOnly, Instance.isAppBundle else { return nil }
        switch Instance.loginItem {
        case .on, .onViaScript, .notStarting: return renewLoginItem()
        case .managed: return renewLoginItem()
        case .needsApproval:
            return "Allow Glide in System Settings → General → Login Items, so it starts when you log in."
        case .off:
            do {
                try Instance.enableLoginItem()
                loginItemRefused = false
                // macOS may have had the entry from an earlier Glide, turned off.
                if Instance.launchdLabel == nil { lookAtLoginItem(after: StartAtLogin.looksAfter[0]) }
                return Instance.loginItem == .needsApproval ? "Allow Glide in System Settings → General → Login Items, so it starts when you log in." : nil
            } catch {
                // The same answer every minute goes into the log once.
                if !loginItemRefused { log("login item: \(error.localizedDescription)") }
                guard !(error is Instance.LoginItemRefused) else { return error.localizedDescription }
                return loginItemWasRefused()
            }
        }
    }

    /// The entry is there. After an update it may still be for the Glide before, and macOS doesn't start
    /// this one then: it is renewed (StartAtLogin.renewal). Every start of Glide asks for this, however
    /// it was started. Returns a problem to show, or nil.
    @discardableResult
    func renewLoginItem() -> String? {
        guard state.on, !testMode, !viewerOnly, Instance.isAppBundle, Instance.isInApplications, !Instance.isTranslocated,
              !Instance.installing.isSet else { return nil }
        Instance.removeOwnItemNextToAgent()
        var item = Instance.loginItem
        let byLaunchd = Instance.launchdLabel != nil, job = Instance.loginJob
        var renewal = StartAtLogin.renewal(item: item, byLaunchd: byLaunchd, job: job, agentIsOlder: Instance.scriptAgentIsOlder)
        if renewal == .ownItemElseRewrite {
            if Instance.ownItemInsteadOfScriptAgent() { item = .on } else { renewal = .rewriteAndStart }
        }
        switch renewal {
        case .nothing, .ownItemElseRewrite: break
        case .rewrite: Instance.renewScriptAgent(start: false)
        case .rewriteAndStart: DispatchQueue.global().async { Instance.renewScriptAgent(start: true) }
        case .register: if !Instance.registerLoginItemAgain() { return loginItemWasRefused() }
        }
        if item == .on, !byLaunchd, job != .running { lookAtLoginItem(after: StartAtLogin.looksAfter[0]) }
        return item == .notStarting ? Self.notStartingText : nil
    }

    /// How often the app's own item was registered again and refused all the same.
    private var loginItemKilled = 0
    private var loginItemLook: DispatchWorkItem?

    /// Did launchd start Glide? It then takes over from this copy, and this isn't reached.
    private func lookAtLoginItem(after seconds: Double) {
        loginItemLook?.cancel()
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.state.on, Instance.loginItem == .on else { return }
            switch Instance.loginJob {
            case .running: self.loginItemKilled = 0; return
            case .waiting: self.lookAtLoginItem(after: 60); return
            case .none, .refused: break
            }
            guard !self.inUse else { self.lookAtLoginItem(after: 60); return }
            self.loginItemKilled += 1
            let looks = StartAtLogin.looksAfter
            if self.loginItemKilled < looks.count {
                if Instance.registerLoginItemAgain() { self.lookAtLoginItem(after: looks[self.loginItemKilled]) } else { _ = self.loginItemWasRefused() }
            } else {
                DispatchQueue.global().async { [weak self] in
                    // Not written: the item is off now. It's tried again, and Settings says so.
                    if !Instance.replaceLoginItemWithAgent() { DispatchQueue.main.async { _ = self?.loginItemWasRefused() } }
                }
            }
        }
        loginItemLook = w
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: w)
    }

    /// Someone is connected, controls another computer from here, copies files, or is busy in Glide's windows: not
    /// the moment for launchd's Glide to take over from this one.
    private var inUse: Bool {
        let idle = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: CGEventType(rawValue: ~0)!)
        return Instance.live.any || Instance.installing.isSet || (NSApp.isActive && idle < 30)
    }

    static let refusedText = "Glide won't start when you log in yet: macOS still has an old entry for it. Glide tries again by itself; until then, open Glide after you log in."

    /// macOS refused to register the login item (see StartAtLogin); tried again every minute.
    private var loginItemRefused = false
    private var loginItemRetry: DispatchWorkItem?

    private func loginItemWasRefused() -> String {
        loginItemRefused = true
        tryLoginItemAgainLater()
        return Self.refusedText
    }

    private func tryLoginItemAgainLater() {
        loginItemRetry?.cancel()
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.state.on, self.loginItemRefused else { return }
            if StartAtLogin.triesAgain(allowed: self.state.on, refused: self.loginItemRefused, item: Instance.loginItem, inUse: self.inUse) {
                self.ensureLoginItem()
                self.checkStartAtLogin()
            } else if Instance.loginItem == .off {
                self.tryLoginItemAgainLater()
            } else {
                self.loginItemRefused = false
                self.checkStartAtLogin()
            }
        }
        loginItemRetry = w
        DispatchQueue.main.asyncAfter(deadline: .now() + 60, execute: w)
    }

    static let notStartingText = "macOS won't start Glide when you log in, although it's set up to. Installing the next version of Glide puts that right; until then, open Glide after you log in."

    private var loginTimer: Timer?

    /// The switch is on, but macOS won't start Glide at the next login. For the menu and the main
    /// window; Settings and the setup window ask for themselves.
    private(set) var wontStartAtLogin = false
    /// What the log says about start at login: once per start of Glide, and when it changes.
    private var loggedStartAtLogin: String?

    /// Now and every hour: a Mac that nobody sits at must not lose its autostart unnoticed. The first
    /// check waits until an installer that has just started Glide is done.
    func watchStartAtLogin() {
        guard loginTimer == nil, !testMode, !viewerOnly, Instance.isAppBundle else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 15) { [weak self] in self?.checkStartAtLogin() }
        let t = Timer(timeInterval: 3600, repeats: true) { [weak self] _ in self?.checkStartAtLogin() }
        t.tolerance = 300
        RunLoop.main.add(t, forMode: .common)
        loginTimer = t
    }

    func checkStartAtLogin() {
        guard !testMode, !viewerOnly, Instance.isAppBundle, !Instance.installing.isSet else { return }
        let now = Instance.loginItemSummary + (state.on ? "" : ", not needed: this Mac can't be controlled")
        if now != loggedStartAtLogin {
            log("login item: start at login is \(now)")
            loggedStartAtLogin = now
        }
        let wont = state.on && !Instance.loginItem.startsGlide
        guard wont != wontStartAtLogin else { return }
        wontStartAtLogin = wont
        actions.changed()
    }

    /// The switch went off: Glide no longer starts at login. When this process is the login
    /// item's own job, that waits until the app quits (removing it ends this process).
    private func removeLoginItem() {
        guard !testMode, !viewerOnly, Instance.isAppBundle, !Instance.hasSystemAgent else { return }
        if Instance.launchdLabel != nil {
            loginItemRemovalPending = true
            log("login item: removed when Glide quits (this copy was started at login)")
            return
        }
        do { try Instance.disableLoginItem() } catch { log("login item: couldn't remove it: \(error.localizedDescription)") }
    }

    /// At quit: a removal deferred by `removeLoginItem` (this ends the process: launchd stops the
    /// job it runs).
    func finishLoginItem() {
        guard loginItemRemovalPending, !state.on else { return }
        loginItemRemovalPending = false
        do { try Instance.disableLoginItem() } catch { log("login item: couldn't remove it: \(error.localizedDescription)") }
    }

    // MARK: Permissions

    static var permissionsMissing: Bool { PermissionProbe.screen.grant != .allowed || !ControlAccess.all }

    // MARK: Start / stop

    /// The host stack, built the first time hosting starts: identity, server, display controllers,
    /// managed mode, the pairing hooks and the menu-bar menu.
    private func build() -> Bool {
        guard !built else { return true }
        // First: a start that fails below still has the menu-bar icon to show why.
        if !testMode, statusMenu == nil { statusMenu = makeStatusMenu() }
        var config = HostConfig.load()
        if config.password != nil || config.salt != nil || ProcessInfo.processInfo.environment["GLIDE_PASSWORD"] != nil {
            log("config: the v1 password (host.json salt/password, $GLIDE_PASSWORD) is no longer used — viewers pair with this Mac instead; host.json keeps it for a rollback to v1")
        }
        let id: Curve25519.KeyAgreement.PrivateKey
        var created = false
        do { id = try HostIdentity.loadOrCreate { created = true } } catch {
            log("identity: \(error.localizedDescription)")
            HostStatus.shared.update { $0.serverError = "This Mac's key can't be read: \(error.localizedDescription)" }
            return false
        }
        identity = id
        let fp = GlideHandshake.fingerprint(id.publicKey.rawRepresentation)
        log("identity: this Mac's key is \(fp)")
        config = HostConfig.load()
        TrustStore.shared.load(config)
        HostStatus.shared.update { $0.hostFingerprint = fp }

        var settings = HostSettings(identity: id)
        let x = id.publicKey.rawRepresentation
        SessionSigner.host.prepare(x: x, new: created, log: log) {
            try OwnSigningKey.file(beside: HostIdentity.url, role: .host, xPublic: x)
        }
        settings.proofs = .ordinary(.host, config: HostConfig.self, url: HostConfig.url,
                                    paired: { $0.pairedKeys.contains($1) }, log: log)
        if let p = options.port { settings.port = p }
        settings.applySharing(config)
        settings.applyTailscale(config)
        if let v = ProcessInfo.processInfo.environment["GLIDE_FPS"], let n = Int(v), n > 0 { settings.fps = n }  // LaunchAgent-friendly
        if let n = options.fps { settings.fps = n }
        if let n = options.bitrateKbps { settings.bitrateKbps = n }
        if let n = options.maxWidth { settings.maxWidth = n }
        if options.tailscaleOnly { settings.tailscaleBindOnly = true }
        if options.noTailscale { settings.preferTailscale = false }

        let server: Server
        do { server = try Server(settings: settings) } catch {
            log("server: \(error)")
            HostStatus.shared.update { $0.serverError = "Glide couldn't start hosting: \(error)" }
            return false
        }
        self.server = server
        Instance.setHostUse { [weak server] in
            guard let use = server?.sessions.use else { return (.none, false) }
            // With the screen or without it.
            return (use.screen, use.files || !HostStatus.shared.fileProgress.isEmpty)
        }
        if !testMode { DisplayModeController.shared.start(); VirtualDisplayManager.shared.start() }
        ActiveDisplay.refreshNames()
        if !testMode {
            let ds = ActiveDisplay.displays()
            log("displays: " + (ds.isEmpty ? "none awake" : ds.map { "\($0.id) \($0.summary)\($0.isMain ? " (main)" : "")" }.joined(separator: "; "))
                + (ActiveDisplay.pinned.map { "; --display \($0)" } ?? ""))
        }
        let pairing = PairingController.shared
        pairing.showAlerts = !testMode
        // Managed mode (ENTERPRISE.md): the managed settings and the cached org policy apply before
        // the listener starts; the cloud connection starts after it.
        let managed = ManagedHost.shared
        if !testMode { managed.prepare(identity: id) }
        managed.applyInitialPolicy(to: server)
        pairing.onOpen = { [weak server] in server?.kickDialer() }
        pairing.onRemove = { [weak server] gone in server?.endSessions(of: gone.compactMap(\.keyData)); HostAway.shared.changed() }
        statusMenu?.downloadDir = settings.files.downloadDir
        log("files: transfer \(settings.files.enabled ? "on" : "off"), receiving \(settings.files.receive ? "on" : "off") into \(settings.files.downloadDir.path)")
        log("pairing: \(TrustStore.shared.list.count) paired viewer(s)\(TrustStore.shared.list.isEmpty ? " — Glide → Settings → This Computer → Pair New Viewer… (or glide-host --pair) adds one" : "")")
        built = true
        return true
    }

    func start(reason: String) {
        guard !isOn, !viewerOnly else { return }
        guard build(), let server else {
            log("hosting: couldn't start (\(reason)); staying in the menu bar with the error")
            startFailed = true
            statusMenu?.setVisible(AppPresence.showsStatusItem(hostingOn: true))
            return
        }
        startFailed = false
        isOn = true
        log("hosting: on (\(reason))")
        server.setEnabled(true)
        if !testMode {
            sleepAssertion = Power.preventSystemSleep()
            log(sleepAssertion != nil ? "power: preventing idle system sleep while this computer may be controlled" : "power: could not create sleep assertion")
        }
        statusMenu?.setVisible(AppPresence.showsStatusItem(hostingOn: true))
        // Tailscale (docs/TAILSCALE.md): probed in the background now and every 60 s, so one that
        // starts or signs in after Glide (common at login) is picked up. Never on the main thread.
        if !testMode {
            let t = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
            t.schedule(deadline: .now(), repeating: 60)
            t.setEventHandler { [weak server] in server?.refreshTailscale() }
            t.resume()
            tailscaleTimer = t
        }
        // Listen; also dial the PC when its address is known (reverse connect, Settings →
        // Advanced). Whichever direction the network allows connects.
        let config = HostConfig.load()
        if config.listensAtLaunch(cli: options.connect, noListenFlag: options.noListen) { server.start() } else { log("server: not listening (listen: false); dialing only") }
        if let target = config.launchDialTarget(cli: options.connect) { server.setDialTarget(target) }
        else if let saved = config.connect { log("dialer: not dialing \(saved) at start (connectAtLaunch is off); Settings → Advanced → Connect Now dials it") }
        if !testMode {
            if managedStarted { ManagedHost.shared.device?.start() } else { ManagedHost.shared.start(server: server); managedStarted = true }
        }
        if !testMode, let identity { HostAway.shared.start(identity: identity, server: server) }
        HostStatus.shared.update { $0.hostingOn = true }
    }

    func stop(reason: String) {
        if startFailed {
            startFailed = false
            statusMenu?.setVisible(AppPresence.showsStatusItem(hostingOn: false))
        }
        guard isOn, let server else { return }
        isOn = false
        log("hosting: off (\(reason))")
        let pairing = PairingController.shared
        if pairing.window.isOpen() || pairing.pendingCode != nil { pairing.cancelWindow(source: "hosting turned off") }
        HostAway.shared.stop()
        server.setEnabled(false)
        tailscaleTimer?.cancel(); tailscaleTimer = nil
        Power.release(sleepAssertion); sleepAssertion = nil
        statusMenu?.setVisible(AppPresence.showsStatusItem(hostingOn: false))
        // The cloud connection goes too: no offers while this Mac can't be controlled.
        ManagedHost.shared.device?.stop()
        // A virtual display kept "always on" for viewers isn't needed any more.
        if VirtualDisplayManager.shared.config.alwaysOn { VirtualDisplayManager.shared.removeNow() }
        HostStatus.shared.update { $0.hostingOn = false; $0.pairingUntil = nil }
    }

    /// The menu-bar menu. Its actions reach the server through `self`: the menu exists before the
    /// server does (build), and stays when starting fails.
    private func makeStatusMenu() -> StatusMenu {
        let managed = ManagedHost.shared
        let pairing = PairingController.shared
        let menu = StatusMenu(actions: .init(
            disconnect: { [weak self] id in
                guard let s = self?.server?.current, s.id == id else { return }
                if s.relaySessionId != nil { managed.endByHostUser(s) } else { s.end() }
            },
            setPaused: { [weak self] in self?.server?.setPaused($0) },
            openPairing: { pairing.openWindow(source: "menu") },
            cancelPairing: { pairing.cancelWindow(source: "menu") },
            removeViewer: { [weak self] v in self?.removeViewer(v, via: "menu") },
            sendFiles: { [weak self] id, urls in
                guard let s = self?.server?.current, s.id == id else { return false }
                return s.sendFiles(urls)
            },
            cancelFiles: { [weak self] in self?.server?.cancelFiles() },
            endFiles: { [weak self] in self?.server?.endFiles(id: $0) },
            selectDisplay: { [weak self] in self?.server?.current?.selectDisplay($0, by: .host) },
            showSetup: { [weak self] in self?.actions.showSetup() },
            showSettings: { [weak self] in self?.actions.showSettings(nil) },
            connectNow: { [weak self] in self?.server?.setDialTarget($0) },
            stopDialing: { [weak self] in self?.server?.setDialTarget(nil) },
            openApp: { [weak self] in self?.actions.openApp() },
            turnOff: { [weak self] in self?.confirmTurnOff() },
            quit: { [weak self] in self?.actions.quit() }),
            showStatusItem: false)
        HostNotifier.shared.setUp()
        HostNotifier.shared.onDisconnect = { [weak self] in self?.server?.endFiles(id: $0) }
        return menu
    }

    // MARK: Actions shared by the menu and Settings

    func removeViewer(_ v: PairedViewer, via: String) {
        defer { HostAway.shared.changed() }  // its server goes with it
        let gone: [PairedViewer]
        do { gone = try TrustStore.shared.remove(matching: v.key) } catch {
            // Fails closed: removed from memory and disconnected anyway; only the file is stale.
            let removed = (error as? TrustStore.NotSaved)?.removed ?? []
            log("pairing: removing “\(v.name)” via \(via) not saved: \(error); refused until Glide restarts")
            HostStatus.shared.note("Couldn't save the removal of “\(v.name)”: \(error). It is disconnected and refused until Glide restarts, then paired again. Fix the file or move it away, then remove it again.", warning: true)
            server?.endSessions(of: removed.compactMap(\.keyData))
            return
        }
        for g in gone { log("pairing: removed viewer “\(g.name)” (\(g.fingerprint)) via \(via)") }
        server?.endSessions(of: gone.compactMap(\.keyData))
    }

    /// Menu bar → "Allow This Computer to Be Controlled" (checked): turning it off ends a session
    /// on this Mac and files that another computer copies, so ask first when there is something.
    func confirmTurnOff() {
        if let ends = Instance.live.turningOffEnds {
            let a = NSAlert()
            a.messageText = "Stop allowing this computer to be controlled?"
            a.informativeText = "\(ends) Paired devices stay paired; turn it back on in Glide → Settings → This Computer."
            a.addButton(withTitle: "Turn Off")
            a.addButton(withTitle: "Cancel")
            NSApp.activate(ignoringOtherApps: true)
            guard a.runModal() == .alertFirstButtonReturn else { return }
        }
        if let problem = setAllowed(false, from: "menu bar") { HostStatus.shared.note(problem, warning: true) }
    }

    /// Settings: clipboard, audio and file transfer for the next session.
    func sharingChanged(_ c: HostConfig) {
        server?.updateSharing(c)
        statusMenu?.downloadDir = HostFileConfig(c.files).downloadDir
    }
}
