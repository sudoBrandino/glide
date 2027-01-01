import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network

/// The viewer's persistent files. viewer.json writes are a locked read-modify-write, so another
/// viewer process editing the same file at the same time loses nothing.
enum ViewerStore {
    static func load() throws -> ViewerConfig {
        try ConfigFile.read(ViewerConfig.self, from: ViewerPaths.config) ?? ViewerConfig()
    }

    /// Applies `change` to viewer.json. Errors are logged (and returned).
    @discardableResult
    static func update(_ change: (inout ViewerConfig) -> Void) -> Error? {
        do {
            try ViewerPaths.ensureDirectory()
            // Several glide-viewer processes share viewer.json: ConfigFile.update holds a lock
            // (viewer.json.lock) across the whole read-modify-write, so no update (a new pin) is lost.
            _ = try ConfigFile.update(ViewerPaths.config, defaults: { ViewerConfig() }) { c in
                change(&c)
                // Also for a session that was still open when its computer was removed.
                c.forgetRemovedDisplays()
            }
            return nil
        } catch {
            viewerLog("error: \(error)")
            return error
        }
    }
}

/// Which stream messages one connection may deliver, read and written on the network queue and
/// the main thread. Nothing reaches the decoder until this viewer has sent ClientHello (so it has
/// authenticated the host, or finished pairing), and no frame until a ServerHello followed it: an
/// unpaired peer can't stream during the pairing prompt or lift the pre-auth record cap.
final class StreamGate: @unchecked Sendable {
    private let lock = NSLock()
    private var helloSent = false
    private var streaming = false
    private var visible = true
    private var blocked = false

    func setVisible(_ value: Bool) { lock.withLock { visible = value } }
    /// The PC's protected part hasn't said that the desktop is up (§10.5): this connection's picture may be a false
    /// one. When this returns, none of it is drawn any more.
    func setBlocked(_ value: Bool) { lock.withLock { blocked = value } }
    var isBlocked: Bool { lock.withLock { blocked } }
    var acceptsFrames: Bool { lock.withLock { streaming && visible && !blocked } }
    func present(_ frame: () -> Void) { lock.withLock { if streaming && visible && !blocked { frame() } } }

    func openHello() { lock.lock(); helloSent = true; lock.unlock() }

    /// A ServerHello arrived: true if it is allowed (ClientHello was sent), and streaming starts.
    func acceptServerHello() -> Bool {
        lock.lock(); defer { lock.unlock() }
        if helloSent {
            streaming = true
            clock.start(now)
        }
        return helloSent
    }

    var isStreaming: Bool { lock.lock(); defer { lock.unlock() }; return streaming }

    /// How long the host hasn't answered. Kept on the network queue, where the Pongs arrive: neither a
    /// busy main thread (menu tracking, a modal sheet) nor a pause of that queue looks like silence.
    private var clock = SilenceClock()
    private var pinger: DispatchSourceTimer?
    private var quiet = 0.0, over = false
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
    func pongReceived() {
        lock.withLock {
            clock.heard(now)
            (quiet, over) = (0, false)
        }
    }

    /// A busy main thread mustn't make the host let go of keys or drop the session. The timer
    /// belongs to this connection alone, even if the window is already connecting again.
    func startPinging(_ channel: SecureChannel, udp: UdpViewer?) {
        lock.withLock {
            guard streaming, pinger == nil else { return }
            let t = DispatchSource.makeTimerSource(queue: channel.queue)
            t.schedule(deadline: .now(), repeating: SilenceClock.every)
            t.setEventHandler { [weak self, weak channel, weak udp] in
                guard let self, let channel, self.isStreaming else { return }
                self.tick(received: [channel.secondsSinceLastReceive, udp?.secondsSinceLastReceive].compactMap { $0 }.min())
                channel.send(ClientMessage.ping(clientTimeUs: hostTimeMicros()).encoded)
            }
            pinger = t
            t.activate()
        }
    }

    /// Every `SilenceClock.every` seconds, on the network queue.
    func tick(received: TimeInterval?) {
        lock.withLock {
            quiet = clock.tick(now, received: received)
            over = clock.gone
        }
    }
    /// At the last `tick`, the host was gone.
    var isGone: Bool { lock.withLock { over } }
    /// Seconds without an answer at the last `tick`.
    var silence: TimeInterval { lock.withLock { quiet } }

    func close() {
        lock.lock()
        pinger?.cancel()
        pinger = nil
        helloSent = false
        streaming = false
        blocked = false
        lock.unlock()
    }
}

/// One connection to one host and its windows (`SessionWindow`): connection, handshake and pairing
/// (PROTOCOL.md §1–2), the stream (§3), input, and reconnecting. Everything here runs on the main thread
/// except the channel callbacks and the decoder, which run on `net` (see `received`).
final class ViewerSession: NSObject, KeySink {
    enum Phase: Equatable { case idle, connecting, handshaking, pairing, authenticating, streaming, stopped }

    // Local to this window and its retries. Never use the saved connection or cloud session ID.
    private let logID = "viewer \(UUID().uuidString.prefix(8))"
    private var attempt = 0
    private var attemptStart = 0.0
    private var attemptLog: String {
        let route: String
        if cloud != nil { route = "managed" }
        else if let carrier { route = carrier.direct == nil ? "meeting point, relayed" : "meeting point, direct" }
        else { route = way == nil ? "TCP" : "direct interface" }
        return "\(logID): attempt \(attempt) (\(route), \(phase)) after \(Int((Self.uptime - attemptStart) * 1000)) ms"
    }

    let target: ViewerTarget
    /// Dial candidates for the next attempt (Tailscale.resolveDial: maybe the peer's Tailscale
    /// IPv4, then `target`); nil = just `target`.
    private let candidatesProvider: (() -> [ViewerTarget])?
    /// This attempt's candidates (`FindAgain.candidates`): Tailscale's, where the computer was found the
    /// last time, `target`, and its names on the network.
    private var dialCandidates: [ViewerTarget] = []
    /// Which of them is `target`.
    private var savedIndex = 0
    /// What to say when none of the names after `target` leads to the computer: `target`'s own failure.
    private var savedFailure: (() -> Void)?
    /// Which of them this attempt is on.
    private var candidateIndex = 0
    /// Looks for the port of an address without one.
    private var portFinder: PortFinder?
    /// The port of the computer that this attempt is connected to. nil: not at an address.
    private var dialedPort: UInt16?
    /// An address tried before `target` failed before authenticating: not tried again in this session.
    private var skipSubstitutes = false
    /// The direct ways of this attempt, tried a moment before `dialCandidates` (`DirectWay`).
    private var race: WayRace?
    /// The way of this connection, if it isn't one of `dialCandidates`.
    private var way: DirectWay.Way?
    /// Tried in this session, and nothing answered there.
    private var noWay: Set<String> = []
    /// A way proved the key and the session then failed: from now on only the usual way.
    private var usualOnly = false
    /// The usual way's failure, reported if the direct ones fail too.
    private var usualFailure: (() -> Void)?
    /// Wait for the host's answer. Writing the new address sooner invalidates the proof's pairing snapshot.
    private var knownHost: (key: Data, port: UInt16?)?
    let connectionID: String?
    /// What the user called it (saved connection name, else the address).
    let label: String
    private let identity: Curve25519.KeyAgreement.PrivateKey
    private var forcePair: Bool
    /// The host answered AuthResult 1 (it forgot us): pair again, still requiring the pinned key.
    private var repair = false
    /// The setting. Whether it applies depends on the other computer (`MacKeymap.remaps`).
    private var wantsRemap: Bool
    private let wantFullscreen: Bool
    /// Called once the last window is closed.
    var onEnd: (() -> Void)?
    /// The status card's "Back to Computers": show the computer list (the window closes too).
    var onBackToComputers: (() -> Void)?
    /// viewer.json has something new about this computer that the list shows (main thread).
    var onSaved: (() -> Void)?

    /// The main stream's window; closed while the user only wants the other displays (§13).
    private let main: SessionWindow
    /// With *Show All Displays*: one for each other display, by the number `panes` gave it.
    private var sides: [Int: SessionWindow] = [:]
    /// Which windows there are, which streams they need, and which one is in use.
    private var panes: ViewerPanes
    /// The windows on screen.
    private var windows: [SessionWindow] { (panes.mainOpen ? [main] : []) + sides.keys.sorted().compactMap { sides[$0] } }
    private func window(of p: ViewerPanes.Pane) -> SessionWindow? {
        if case let .side(id) = p { return sides[id] }
        return panes.mainOpen ? main : nil
    }
    /// The one in use: the key window, or the last one that was.
    private var front: SessionWindow { window(of: panes.front) ?? windows.first ?? main }
    var window: NSWindow { front.window }
    /// The other streams of this connection.
    private var feeds = PictureFeeds()
    private var overlay = ViewerSessionOverlay()
    /// Windows on their way into full screen or out of it, one after the other.
    /// `byPerson`: chosen here, and not because the other computer has a new display.
    private struct FullScreenJob { let window: SessionWindow, on: Bool, screen: NSScreen?; var byPerson = true }
    private var fullScreenJobs: [FullScreenJob] = []
    private var fullScreenBusy = false, fullScreenTurn = 0
    /// The window in use when they set out: it has the keyboard again afterwards.
    private weak var fullScreenFront: SessionWindow?
    /// The user closed the main window and not the session.
    private var mainClosed = false
    /// Ticks the card's retry countdown; runs only while waiting to retry.
    private var countdownTimer: Timer?
    /// A stream started at least once in this session (the card then says "reconnecting").
    private var hasStreamed = false
    private let keys: KeyCapture

    private let net = DispatchQueue(label: "glide.viewer.net", qos: .userInteractive)
    private var channel: SecureChannel?
    /// The main display's, for the tests.
    var decoder: PictureDecoder? { main.feed?.decoder }
    /// What this connection asks for: hybrid where this Mac shows the sharp layer (PROTOCOL.md §3.1).
    private var mode: StreamMode = .fast
    /// One for each connection.
    private var sound: SoundPlayer?
    /// This Mac's, for programs on the other computer (§14); nil in a managed session. One for each connection.
    private var microphone: ViewerMicrophone?
    private var muted: Bool
    private var clip: ViewerClipboard
    private var clipSecrets: Bool
    /// While the connection syncs the clipboard.
    private var clipSync: ClipboardSync?
    /// One for each connection that asked for file transfer.
    private var files: ViewerFiles?
    /// Transfers that wait for the connection to come back (PROTOCOL.md §6.9).
    private lazy var keptFiles: KeptTransfers = {
        let k = KeptTransfers()
        k.onOver = { [weak self] _ in
            let n = ViewerFiles.Notice.failed("File transfer interrupted: connection lost")
            HostStatus.shared.addTransfer(.init(incoming: false, files: 0, bytes: 0, items: [], ok: false, text: "File transfer interrupted: connection lost", date: Date()))
            DispatchQueue.main.async { self?.filesNotice(n) }
        }
        return k
    }()
    /// Files copied here that programs on the other computer may still be pasting then.
    private let keptClips = KeptClips()
    private var filesOn: Bool
    /// Files copied on the other computer, for programs here to paste (§6.7). For all connections of this window.
    private lazy var pasteHere: PasteHere = {
        let p = PasteHere(.viewer, limits: HostFileConfig(HostConfig.load().files).limits) { [weak self] e in MainWork.shared.add { self?.pasted(e) } }
        p.paste.turn(on: clip.on)
        return p
    }()
    /// The managed session that `pasteHere` belongs to now.
    private var pasteSession: String?
    private var udpVideo: Bool
    /// The transfer shown in the title and the connection bar.
    private var shownTransfer: String?
    /// The files received last (Show Received Files).
    private var receivedItems: [URL] = []
    private var generation = 0
    private(set) var phase: Phase = .idle
    private var backoff = ReconnectBackoff()
    private var sleepGate = ViewerSleepGate.active
    private var wakeMonitor: NWPathMonitor?
    private var retryWork: DispatchWorkItem?
    private var deadlineWork: DispatchWorkItem?
    private var closing = false
    private var streamStart = 0.0
    private var streamTimer: Timer?
    private var streamTicks = 0
    /// What the toast says while the host doesn't answer.
    private var silenceWords: String?
    private var hostName = ""
    private var scroll = ScrollAccumulator()
    /// Closed while input doesn't reach the PC's screen (PROTOCOL.md §3.7).
    private var inputGate = HostInputGate()
    /// The PC's administrator prompts and lock screen (§10), one for each connection; nil where this Mac doesn't
    /// offer it.
    private var secure: SecureSession?
    /// The window that the picture of a secure screen is in: the main one, or the first while that is closed.
    private weak var secureWindow: SessionWindow?
    /// What the PC said last about its screen, and what of it was applied.
    private var hostState: HostScreenState?
    private var appliedHostState: HostScreenState?
    /// The PC's input extensions (§3.6), and this Mac's lock keys.
    private var pcInput = ViewerInput()
    /// The relative mouse is on (⌃⌥⇧G). `updatePointerLock` applies it.
    private var relativeMouse = false
    /// The pen of a graphics tablet (§3.10), and this Mac's game controllers (§11).
    private var viewerPen = SessionPen<ViewerPanes.Pane>()
    private var penTimer: Timer?
    /// It touches on the PC.
    private var penDown = false
    private let pads: SessionPads
    /// The PC's displays, once it named them in this connection.
    private var displays: ViewerDisplays?
    /// How the main window's display is set, and this Mac's as the host knows it: only one that isn't a Mac is told (§3.3).
    private var hostDisplay: HostDisplay?
    private var sentScreen: ViewerScreen?
    /// The clipboard, typed there as if by hand (§3.6).
    private var typing = ClipboardTyping()
    private var typingTimer: Timer?
    /// Power commands and the privacy screen of the other computer (§12).
    private var power = HostPower()
    private var powerAlert: NSAlert?
    /// It is up because of what the computer said, not because of a choice here.
    private var computerAsked = false
    /// Whose turn it is for the keyboard, in all sessions.
    private static let turns = SessionTurns.shared
    /// Wakes the computer while it doesn't answer (§12.3). Only after the person asked to connect.
    private var waker: Waker?
    private var wakeTimer: Timer?
    private var wakeCards: [PowerCard] = []
    /// It restarts because it was told to here: until when to wait for it.
    private var backBy: TimeInterval?
    private var pendingPair: SecureChannel.ViewerConnected?
    private var pairConfirmed = false
    private var pairingAlert: NSAlert?
    private var cursor = ViewerCursor()
    private(set) var rttText = ""
    private var rttMs: Double?
    /// What this session shows and asks for (viewer.json; GlideApp applies changes to every session).
    private var resolution: StreamResolution
    private var frameRate: FrameRateLimit
    private var bitrate: BitratePreset
    private var sentBitrate = BitratePreset.automatic
    private var sentMaxFps = 0
    /// What the other computer says it is (PROTOCOL.md §3.8); nil until it does. Kept while reconnecting.
    private var hostSaysType: HostType?
    private let guessedType: HostType
    private var hostType: HostType { hostSaysType ?? guessedType }
    /// For advice about the other computer: `.unknown` rather than a guess.
    private let knownType: HostType
    private var adviceType: HostType { hostSaysType ?? knownType }
    private(set) var statsShown = false
    /// For tests, where macOS may call the windows covered: pictures are decoded and shown anyway.
    var countsAsSeen = false
    /// ⌃⌥⇧K: keys stay with this Mac until the user clicks the session (or the window becomes
    /// key again, or ⌃⌥⇧K once more).
    private(set) var keyboardReleased = false
    /// The Controls menu is tracking: its keys must reach the menu.
    private var menuOpen = false
    /// Kept until the next one: an item's action may run just after the menu has closed.
    private var controlsMenu: NSMenu?
    private var hintShown = false
    /// This Mac keeps its system shortcuts (`KeyCapture.onShortcutIssue`). Said once while Glide runs, not in every session.
    private var keysLimited: String?
    private static var saidKeysLimited = false
    private var toast: ToastView { front.toast }
    /// The Glide that runs there, and an update of it (§3.11).
    private var hostGlide = HostGlide()
    /// What the toast said last about the host's screen (§3.7).
    private var screenWords: String?
    /// Commands the app carries out: windows of its own, and the settings every session shares.
    var onAppCommand: ((SessionCommand) -> Void)?
    /// Opens the window with the other computer's files, which has a connection of its own (PROTOCOL.md §15.1).
    /// nil: not for this session.
    var onShowFiles: (() -> Void)?
    /// Managed session (ENTERPRISE.md §5.3): the cloud connector, else nil for a LAN connection.
    /// It never reconnects on its own: every attempt is a new session request (and approval).
    let cloud: CloudConnector?

    // From anywhere (docs/design/AWAY.md): away.json's server or the one that the computer named.
    /// This attempt's call through the server, beside the way to the address. nil: there is none, or one of
    /// the two ways was chosen.
    private var awayTry: AwayTry?
    private var awayRests = AwayRests()
    /// The tunnel of the current connection, when it came through the server.
    private var carrier: AwayCarrier?

    init(target: ViewerTarget, dialCandidates: (() -> [ViewerTarget])? = nil, connectionID: String?, label: String, identity: Curve25519.KeyAgreement.PrivateKey,
         remap: Bool, forcePair: Bool, fullscreen: Bool, settings: ViewerConfig, platform: String?, kind: HostType, cloud: CloudConnector? = nil) {
        self.cloud = cloud
        self.target = target
        self.candidatesProvider = dialCandidates
        self.connectionID = connectionID
        self.label = label
        self.identity = identity
        self.forcePair = forcePair
        self.wantFullscreen = fullscreen
        resolution = settings.streamResolution
        frameRate = settings.maxFrameRate
        bitrate = settings.bitratePreset
        muted = settings.muteSound
        clip = ViewerClipboard(on: settings.clipboard)
        clipSecrets = settings.clipboardSecrets
        filesOn = settings.files
        udpVideo = settings.udpVideo
        pads = SessionPads(on: settings.controllers)
        knownType = kind
        guessedType = SessionMenuState.guessedType(platform: platform, port: target.port, known: kind)
        wantsRemap = remap
        keys = KeyCapture(remap: MacKeymap.remaps(wanted: remap, host: guessedType))

        panes = ViewerPanes(on: cloud == nil && settings.allDisplays[target.pinKey] == true)
        main = SessionWindow(pane: .main, title: label, barPinned: settings.pinConnectionBar)
        super.init()
        SharpSupport.shared.start()
        main.owner = self
        keys.sink = self
        keys.onShortcutIssue = { [weak self] issue in
            if let issue, issue != self?.keysLimited { viewerLog(issue) }
            self?.keysLimited = issue
            self?.sayKeysLimited()
        }
        pads.note = { [weak self] text in DispatchQueue.main.async { self?.toast.show(text, seconds: 4) } }
    }

    func start() {
        window.center()
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(main.video)
        NSApp.activate(ignoringOtherApps: true)
        if wantFullscreen { toggleFullScreen() }
        keys.start()
        NotificationCenter.default.addObserver(self, selector: #selector(screenParametersChanged(_:)),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(managedPolicyChanged(_:)),
                                               name: ManagedViewer.changed, object: nil)
        let workspace = NSWorkspace.shared.notificationCenter
        // Another window than before can have the keyboard now.
        NotificationCenter.default.addObserver(self, selector: #selector(tellTurns), name: NSApplication.didBecomeActiveNotification, object: nil)
        workspace.addObserver(self, selector: #selector(willSleep), name: NSWorkspace.willSleepNotification, object: nil)
        workspace.addObserver(self, selector: #selector(woke(_:)), name: NSWorkspace.screensDidWakeNotification, object: nil)
        workspace.addObserver(self, selector: #selector(woke(_:)), name: NSWorkspace.didWakeNotification, object: nil)
        overlay.freshStart()
        wakeWhenSilent()
        connect()
    }

    /// LAN settings at runtime (ENTERPRISE.md §6.7): when `lan_mode` becomes false a LAN session
    /// ends at once (connecting, pairing, streaming or waiting to retry); a pairing in progress
    /// ends when `allow_local_pairing` becomes false. Managed sessions are not affected.
    @objc private func managedPolicyChanged(_ n: Notification) {
        guard phase != .stopped else { return }
        let mv = ManagedViewer.shared
        guard ViewerLANGate.mustEnd(managedSession: cloud != nil, pairing: phase == .pairing, policy: mv.policy) else { return }
        if let why = mv.lanBlockedReason {
            viewerLog("\(logID): LAN mode turned off, ending the session")
            stop(message: "LAN connections were \(why), so the session with \(shownName) ended.", left: true)
        } else {
            viewerLog("\(logID): local pairing disabled by policy, ending pairing")
            stop(message: pairingOffText)
        }
    }

    /// A LAN pairing may start (§6.7: never while `allow_local_pairing` or `lan_mode` is false).
    private var mayPair: Bool { ViewerLANGate.mayPair(managedSession: cloud != nil, policy: ManagedViewer.shared.policy) }

    private var pairingOffText: String {
        "Pairing is turned off by \(ManagedViewer.shared.orgName). Ask your administrator, or connect through your organization's list."
    }

    // MARK: Status card

    /// Connecting, pairing, authenticating or waiting for an approval: a spinner and Cancel.
    private func showBusy(_ title: String, detail: String = "") {
        // Approval text and addresses on the card aren't log fields.
        overlay.busy(title: title, detail: detail)
        applyOverlay()
    }

    /// Draws `overlay` in every window, and what a display alone has to say.
    private func applyOverlay() {
        let late = !Self.turns.isFree(for: self)
        if late { Self.turns.ask(self, "card") { [weak self] in self?.applyOverlay() } }
        for w in windows {
            var trouble: SessionCard?
            if case let .side(id) = w.pane, let t = panes.trouble(id, host: hostType) { trouble = .hostScreen(title: t.title, detail: t.detail) }
            if secure?.showsPicture == true, w !== secureWindow {
                let t = SecureScreensText.elsewhere(pc: hostName.isEmpty ? label : hostName)
                trouble = .hostScreen(title: t.title, detail: t.detail)
            }
            let wasActive = w.video.active
            w.draw(overlay, trouble: trouble, live: panes.stream(of: w.pane) != nil, blocked: secureScreenShown, late: late)
            // The other computer says how its pointer looks only when that changes.
            if w.video.active && (!wasActive || !panes.single) { showCursor(in: w) }
        }
        renderControls()
        updatePointerLock()
    }

    func cardAction(_ a: SessionCardAction) {
        viewerLog("status card: \(a.title)")
        switch a {
        case .reconnectNow, .reconnect:
            reconnect(nil)
        case .continueWithout:
            secure?.continueWithout()
        case .cancel, .backToComputers:
            let back = onBackToComputers
            close()
            back?()
        }
    }

    private func startCountdown() {
        countdownTimer?.invalidate()
        let t = Timer(timeInterval: 1, repeats: true) { [weak self] _ in
            guard let self else { return }
            if self.overlay.tick(now: ProcessInfo.processInfo.systemUptime) { self.applyOverlay() }
        }
        RunLoop.main.add(t, forMode: .common)
        countdownTimer = t
    }

    private func stopCountdown() {
        countdownTimer?.invalidate()
        countdownTimer = nil
    }

    private func updateTitle() {
        var t = hostName.isEmpty ? label : hostName
        if let c = cloud {
            t += " — via Glide Cloud"
            if c.permissions?.control == false { t += " (view only)" }
        }
        if let p = shownTransfer { t += " — \(p)" }
        if !rttText.isEmpty { t += " — \(rttText)" }
        if keyboardReleased { t += " — keyboard released" }
        for w in windows {
            // Only the window with the picture from the PC's protected part gets the lock.
            let words = displayName(w.pane).map { "\($0) — \(t)" } ?? t
            w.window.title = SecureScreensText.windowTitle(words, protected: secure?.showsPicture == true && w === secureWindow)
        }
        renderControls()
    }

    // MARK: Session controls

    /// The ordinary session may not be used now: the PC shows a secure screen, or nobody knows what it shows (§10.5).
    /// For every display. Always false where this Mac doesn't offer that.
    var secureScreenShown: Bool { main.feed?.gate.isBlocked ?? false }

    /// Whether input for the ordinary session goes anywhere.
    private var inputReachesScreen: Bool { inputGate.isOpen && !secureScreenShown }

    private var offersSecureScreens: Bool { SecureScreensRelease.offers(managed: cloud != nil, away: carrier != nil) }

    /// A port number alone is too little to tell someone to install Windows services.
    private var setupSession: SecureSession? {
        phase == .streaming && offersSecureScreens && adviceType == .windows ? secure : nil
    }

    func menuState(for w: SessionWindow) -> SessionMenuState {
        var s = SessionMenuState(computer: hostName.isEmpty ? label : hostName, streaming: phase == .streaming)
        s.control = cloud?.permissions?.control ?? true
        s.inputReachesScreen = inputReachesScreen
        s.secureScreens = setupSession?.menuState
        s.hostType = hostType
        s.displays = displays
        s.hostDisplay = hostDisplay
        s.allDisplays = panes.possible ? panes.on : nil
        s.openDisplays = windows.map { panes.display(of: $0.pane) }
        s.windowDisplay = panes.single ? 0 : panes.display(of: w.pane)
        s.fullScreen = w.isFullScreen
        s.keyboardReleased = keyboardReleased
        s.statsShown = statsShown
        s.muted = soundMuted
        s.microphone = phase == .streaming ? microphone?.isOn : nil
        s.microphoneSign = microphone?.sign
        s.clipboard = clip.checked(streaming: phase == .streaming, allowed: clipboardAllowed)
        s.typesClipboard = startsTypingClipboard
        s.files = phase == .streaming ? files?.state : nil
        if PromisedDrop.isBusy(self) { s.files?.busy = true }
        if onShowFiles == nil { s.files?.shows = false }
        s.power = phase == .streaming ? power.menu : nil
        s.barPinned = w.bar.pinned
        s.mapsModifiers = wantsRemap
        s.relativeMouse = pcInput.caps.contains(.relative) ? relativeMouse : nil
        s.resolution = resolution
        s.frameRate = frameRate
        s.bitrate = bitrate
        s.hostGlide = cloud == nil ? hostGlide.item : nil
        return s
    }

    /// One submenu for the Connection menu in the menu bar; nil when it doesn't apply here.
    func submenuItems(_ m: SessionSubmenu) -> [SessionMenuItem]? { SessionMenu.submenu(m, menuState(for: front)) }

    /// `w`: the window it was chosen in; nil = the one in use.
    func perform(_ c: SessionCommand, in w: SessionWindow? = nil) {
        if let w, windows.contains(where: { $0 === w }) { panes.focus(w.pane) }
        viewerLog("menu: \(c.logText)")
        switch c {
        case .toggleStats: toggleStats()
        case .toggleMute: toggleMute()
        case .toggleMicrophone: microphone?.toggle()
        case .typeClipboard: typeClipboard()
        case .toggleFullScreen: toggleFullScreen()
        case .toggleKeyboard: setKeyboardReleased(!keyboardReleased)
        case .toggleRelativeMouse: toggleRelativeMouse()
        case .refreshPicture: refreshPicture()
        case let .display(id): selectDisplay(id)
        case let .displayMode(p): if phase == .streaming { send(.setDisplayPreference(mode: p.wireValue)) }
        case .nextDisplay: stepDisplay(1)
        case .previousDisplay: stepDisplay(-1)
        case .showFiles: onShowFiles?()
        case .toggleAllDisplays: toggleAllDisplays()
        case .sendFiles: chooseFiles()
        case .getFiles: getFiles()
        case .cancelFiles: cancelFiles()
        case .showReceivedFiles: showReceivedFiles()
        case let .power(a): ask(power.chosen(a, on: computerName, hostType))
        case .togglePrivacyScreen: ask(power.choseHiding(on: computerName))
        case .secureScreens: setupSession?.setUp(in: window)
        case .reconnect: reconnect(nil)
        case .updateHost: updateHost()
        // Not from inside the button or menu that asked for it: closing the window removes them.
        case .disconnect: DispatchQueue.main.async { [weak self] in self?.close() }
        case let .sendShortcut(s): for e in s.events { sendKey(usage: e.usage, down: e.down, capsLetter: false, happened: nil) }  // held back like typed keys
        case .resolution, .frameRate, .bitrate, .toggleClipboard, .toggleModifierMapping, .togglePinBar, .showComputers, .showSettings: onAppCommand?(c)
        }
    }

    private var shownName: String { hostName.isEmpty ? label : hostName }

    /// The user wants a newer Glide on the other computer (§3.11).
    private func updateHost() {
        if phase == .streaming, cloud == nil, hostGlide.ask() { send(.updateHost) }
    }

    /// The shared settings changed (this menu, another session's, or Settings).
    func apply(_ cfg: ViewerConfig, remap: Bool) {
        setRemap(remap)
        resolution = cfg.streamResolution
        frameRate = cfg.maxFrameRate
        bitrate = cfg.bitratePreset
        sendStreamLimitsIfChanged()
        applyClipboard(cfg)
        filesOn = cfg.files  // from the next connection
        udpVideo = cfg.udpVideo
        pads.turn(cfg.controllers)
        for w in [main] + sides.values {
            if w.bar.pinned != cfg.pinConnectionBar {
                w.bar.pinned = cfg.pinConnectionBar
                if !w.bar.pinned { w.bar.reveal(now: ProcessInfo.processInfo.systemUptime) }
            }
            w.barChanged()
        }
    }

    func runMenu(at p: NSPoint, in v: NSView, of w: SessionWindow) {
        guard !menuOpen else { return }
        releaseAll()
        menuOpen = true
        updatePointerLock()
        lookAtPads()
        w.bar.hold()
        let menu = SessionMenuBuilder.menu(SessionMenu.build(menuState(for: w))) { [weak self, weak w] c in self?.perform(c, in: w) }
        controlsMenu = menu
        menu.popUp(positioning: nil, at: p, in: v)
        menuOpen = false
        updatePointerLock()
        lookAtPads()
        syncLocks()
        w.bar.release(now: ProcessInfo.processInfo.systemUptime)
        w.barChanged()
    }

    private func toggleStats() {
        statsShown.toggle()
        renderControls()
    }

    private var soundAllowed: Bool { cloud?.permissions?.audio ?? true }
    private var soundOffered: Bool { sound?.offered ?? false }

    /// nil = there is nothing to mute. A Mac that starts muted never says whether it would send sound.
    var soundMuted: Bool? { soundOffered || (muted && phase == .streaming && soundAllowed) ? muted : nil }

    /// Only this session, and the ones started later.
    private func toggleMute() {
        guard phase == .streaming else { return }
        guard soundAllowed else {
            toast.show("Your organization has turned off sound for this session.", seconds: 3)
            return
        }
        guard muted || soundOffered else {
            let pc = hostName.isEmpty ? label : hostName
            toast.show("\(pc) sends no sound. It needs a newer Glide and a sound output there.", seconds: 4)
            return
        }
        muted.toggle()
        sound?.setMuted(muted)
        send(.audioEnable(!muted))
        let m = muted
        ViewerStore.update { $0.muteSound = m }
        toast.show(m ? "Sound muted. \(ShortcutBindings.label(.mute)) turns it on again." : "Sound on.", seconds: m ? 3 : 1.5)
        renderControls()
    }

    // MARK: Clipboard (PROTOCOL.md §5)

    /// What a managed session allows: (this Mac -> the other computer, the other computer -> this Mac).
    private var clipboardDirections: (send: Bool, receive: Bool) {
        guard let p = cloud?.permissions else { return (true, true) }
        return (ManagedPermissions.hostAcceptsClipboard(p), ManagedPermissions.hostSendsClipboard(p))
    }

    private var clipboardAllowed: Bool { clipboardDirections.send || clipboardDirections.receive }

    /// The setting changed, here or in Settings. It holds for every session.
    private func applyClipboard(_ cfg: ViewerConfig) {
        let secrets = clipSecrets != cfg.clipboardSecrets
        clipSecrets = cfg.clipboardSecrets
        pasteHere.paste.turn(on: cfg.clipboard)
        // Also while the connection is away, or isn't complete yet.
        if !cfg.clipboard { if let files { files.revokeCopied() } else { keptClips.forget() } }
        // A managed session isn't connected again: that would be a new request for its host to approve.
        defer { tellClipboard() }  // after an off is complete here
        switch clip.set(cfg.clipboard, streaming: phase == .streaming) {
        case let .start(offer): startClipboard(offer)
        case .stop: stopClipboard()
        case .reconnect where cloud == nil:
            toast.show("Reconnecting to turn on clipboard sync…", seconds: 3)
            reconnect(nil)
        case .reconnect: toast.show("Clipboard sync is on from the next session.", seconds: 3)
        case .none:
            if secrets { clipSync?.setSyncConcealed(clipSecrets) }
        }
    }

    /// The other computer follows the setting, if its Glide can.
    private func tellClipboard() {
        if let on = clip.toTell() { send(.clipboardSwitch(on: on ? 1 : 0)) }
    }

    private func startClipboard(_ offer: ViewerClipboard.Offer) {
        stopClipboard()
        let allowed = clipboardDirections
        guard allowed.send || allowed.receive else { return }
        let s = ClipboardSync(peer: .host(formats: offer.formats, maxBytes: offer.maxBytes), privacyNegotiated: offer.privacy, syncConcealed: clipSecrets,
                              allowSend: allowed.send, allowReceive: allowed.receive) { [weak self] c in self?.send(.clipboard(c)) }
        if let sid = cloud?.sessionId {
            s.onTransfer = { toHost, image, bytes in
                ManagedViewer.shared.audit?.clipboard(sessionId: sid, toHost: toHost, image: image, bytes: bytes)
            }
        }
        // Files copied here, to paste there (PROTOCOL.md §6.8).
        s.onFiles = { [weak self] urls in if let urls { self?.files?.announce(urls) } else { self?.files?.withdraw() } }
        s.takesFiles = { [weak self] in self?.files?.takesCopied == true }
        s.mayAnnounceFiles = { [weak self] in self?.isKey == true && NSApp.isActive }
        if secure != nil, let gate = main.feed?.gate {
            // Nothing that is copied during a secure screen goes to the PC, now or later: as if this Mac was locked.
            s.isLocked = { gate.isBlocked ? true : ClipboardSync.lockAnswer() }
            s.isLockedMeanwhile = { gate.isBlocked ? true : ClipboardSync.lockAnswer() }
        }
        clipSync = s
        s.start()
        pasteHere.sync = s
    }

    private func stopClipboard() {
        if clipSync != nil { files?.revokeCopied() }
        clipSync?.stop()
        clipSync = nil
    }

    // MARK: Typing the clipboard (PROTOCOL.md §3.6)

    /// Whether it could be typed on the other computer now. nil: not with this one, or not in this session: an
    /// organization decides about input and about the clipboard.
    private var typesClipboard: Bool? {
        guard phase == .streaming, pcInput.caps.contains(.text), cloud?.permissions?.control ?? true, clipboardDirections.send else { return nil }
        // Not at a lock screen or a question for an administrator, whoever could answer it from here.
        return (hostState?.screen ?? .desktop) == .desktop && !secureScreenShown
    }

    /// Whether it may begin. Not while any session shows a protected screen, as nothing copied then goes to another computer
    /// either (§10.5): it can be the password for that screen. What is being typed already goes on.
    private var startsTypingClipboard: Bool? { typesClipboard.map { $0 && !SessionTurns.isAnyProtected } }

    private func typeClipboard() {
        guard startsTypingClipboard == true, mayAsk else { return }
        let text: ClipboardTyping.Text
        // Also one that is marked secret: it was just chosen to be typed.
        do { text = try ClipboardTyping.Text(NSPasteboard.general.string(forType: .string) ?? "") } catch {
            toast.show((error as? ClipboardTyping.Refused)?.why ?? "\(error)", seconds: 5)
            return
        }
        let gen = generation, w = front
        let start = { [weak self, weak w] in
            guard let self, let w, gen == self.generation, self.startsTypingClipboard == true else { return }
            if let sid = self.cloud?.sessionId { ManagedViewer.shared.audit?.clipboard(sessionId: sid, toHost: true, image: false, bytes: text.bytes) }
            self.setKeyboardReleased(false)
            self.typing.start(text, window: w.window.windowNumber, connection: gen, at: ProcessInfo.processInfo.systemUptime)
            self.toast.show(ClipboardTyping.started, seconds: 3)
            self.typingTimer?.invalidate()
            let t = Timer(timeInterval: ClipboardTyping.pace, repeats: true) { [weak self] _ in self?.typeOn() }
            RunLoop.main.add(t, forMode: .common)
            self.typingTimer = t
        }
        guard let q = text.question(on: computerName) else { return start() }
        ask(title: q.title, text: q.text, yes: q.yes, then: start)
    }

    /// What is due of it.
    private func typeOn() {
        let window = capturingKeys ? windows.first { $0.window.isKeyWindow }?.window.windowNumber : nil
        switch typing.step(.init(window: window, takes: typesClipboard == true, connection: phase == .streaming ? generation : nil, host: hostType), at: ProcessInfo.processInfo.systemUptime) {
        case .wait: break
        case let .send(m): m.forEach(send)
        case .stopped: typingStopped()
        }
        if !typing.isOn { typingTimer?.invalidate(); typingTimer = nil }
        if typing.isOverWithGaps() { textIsMissing() }
    }

    private func textIsMissing() { toast.show(ClipboardTyping.missing, seconds: 8) }

    private func typingStopped() {
        send(.releaseAll)
        toast.show(ClipboardTyping.stopped, seconds: 4)
    }

    private func stopsTyping(_ what: Int, down: Bool) -> Bool {
        let p = typing.press(what, down: down, at: ProcessInfo.processInfo.systemUptime)
        if p == .stops { typingStopped() }
        return p != .passes
    }

    func stopsTyping(_ key: UInt16, down: Bool) -> Bool { stopsTyping(Int(key), down: down) }

    // MARK: Microphone (PROTOCOL.md §14)

    private func makeMicrophone(_ ch: SecureChannel) -> ViewerMicrophone {
        var backlog = LinkBacklog(targetUs: 300_000)
        var awake: NSObjectProtocol?
        return ViewerMicrophone(other: { [weak self] in self?.hostType.theOther ?? HostType.unknown.theOther }, hooks: .init(
            allowed: MicrophoneInput.allowed,
            open: { hear, failed in try MicrophoneInput(hear: hear, failed: failed) },
            send: { [weak ch] m in ch?.send(m.encoded) },
            canSend: { [weak ch] in
                guard let ch else { return false }
                let unacked = ch.socketUnackedBytes
                backlog.sample(nowUs: hostTimeMicros(), processedTotal: ch.bytesProcessedTotal, unacked: unacked)
                return !backlog.backedUp(pending: unacked + ch.bytesInFlight)
            },
            locked: { ScreenLock.answer },
            awake: { on in
                if let a = awake { ProcessInfo.processInfo.endActivity(a) }
                // Without App Nap. The Mac may still go to sleep.
                awake = on ? ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: "The microphone is on for another computer") : nil
            },
            changed: { [weak self] news in self?.microphoneChanged(news) }), log: { viewerLog($0) })
    }

    private func microphoneChanged(_ news: String?) {
        if let news { toast.show(news, seconds: 4) }
        renderControls()
    }

    // MARK: Files (PROTOCOL.md §6)

    /// The transfers of one connection. Video, sound and input go first: a chunk is only sent while
    /// next to nothing else waits for the network.
    private func makeFiles(_ ch: SecureChannel) -> ViewerFiles {
        let f = ViewerFiles.over(ch, peer: label, permissions: cloud?.permissions, kept: keptFiles, paste: PasteMount.works ? pasteHere.paste : nil, keptClips: keptClips)
        pasteSession = cloud?.sessionId
        if let sid = cloud?.sessionId {
            f.onAudit = { sent, t in
                ManagedViewer.shared.audit?.files(sent: sent, sessionId: sid, count: t.files, bytes: t.bytes, names: t.names, partial: t.partial)
            }
        }
        f.onLog = { viewerLog("files: \($0)") }
        f.beforeListing = { [weak self] list in DispatchQueue.main.async { self?.clipSync?.look(); list() } }
        f.isLocked = { ScreenLock.isLocked }
        let name = label
        f.onNotice = { [weak self] n in
            ViewerFiles.record(n, from: name)
            DispatchQueue.main.async { self?.filesNotice(n) }
        }
        return f
    }

    /// A program here pasted files from the other computer, or couldn't.
    private func pasted(_ e: FilePaste.Event) {
        switch e {
        case .changed: break
        case let .failed(why), let .broken(why): filesNotice(.failed(why), fromElsewhere: true)
        case let .info(m): filesNotice(.info(m))
        case .quiet: filesNotice(.info(FilePaste.quietText))
        case let .pasted(files, bytes, names):
            viewerLog("files: pasted here: \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            HostStatus.shared.addTransfer(.init(incoming: true, files: files, bytes: bytes, items: [], ok: true, text: nil, date: Date()))
            if let sid = pasteSession { ManagedViewer.shared.audit?.files(sent: false, sessionId: sid, count: files, bytes: bytes, names: names, partial: false) }
        }
    }

    /// `fromElsewhere`: about something in another program here. Finder's own message can lie right over it, so it stays
    /// until somebody is back in the session.
    private func filesNotice(_ n: ViewerFiles.Notice, fromElsewhere: Bool = false) {
        viewerLog("files: \(n.logText)")
        let text: String
        switch n {
        case let .started(incoming, files, bytes), let .goesOn(incoming, files, bytes):
            text = incoming ? "Receiving \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes))) from \(label)…"
                : "Sending \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes))) to \(label)…"
        case let .received(files, _, items):
            receivedItems = items
            let dir = items.first?.deletingLastPathComponent().path ?? ""
            text = "Received \(FileOffers.fileText(files)) in \((dir as NSString).abbreviatingWithTildeInPath)"
        case let .sent(files, _): text = "Sent \(FileOffers.fileText(files)) to \(label)"
        case let .failed(why): text = why
        case let .info(m): text = m
        case .paused: text = "File transfer paused: connection lost. It goes on when the connection is back"
        }
        toast.show(text, seconds: Self.readingTime(text), hold: fromElsewhere && !isKey)
        updateTransfer()
    }

    private static func readingTime(_ text: String) -> TimeInterval { max(4, Double(text.count) / 20) }

    /// Progress in the title and the connection bar.
    private func updateTransfer() {
        let p = files?.state?.progress
        guard p != shownTransfer else { return }
        shownTransfer = p
        updateTitle()
    }

    private func chooseFiles() {
        guard files?.state?.sends == true, window.attachedSheet == nil else { return }
        let p = NSOpenPanel()
        p.canChooseDirectories = true
        p.allowsMultipleSelection = true
        p.prompt = "Send"
        p.message = "Choose files or folders to send to \(hostName.isEmpty ? label : hostName)."
        p.beginSheetModal(for: window) { [weak self] r in
            if r == .OK { self?.filesDropped(p.urls) }
        }
    }

    func filesDragged(count: Int, over w: SessionWindow) -> Bool {
        guard phase == .streaming else { return false }
        guard files?.state?.sends == true else {
            w.toast.show("\(label) doesn't accept files from this session", seconds: 3)
            return false
        }
        w.toast.show("Drop to send \(count == 1 ? "it" : "\(count) items") to \(label)", seconds: 2)
        return true
    }

    func filesDropped(_ urls: [URL]) {
        guard phase == .streaming, let files else { return }
        files.send(urls)
    }

    func promisesDropped(_ from: [NSFilePromiseReceiver]) {
        guard phase == .streaming, let who = files?.who, !from.isEmpty else { return }
        toast.show("Getting the files from that program…", seconds: 4)
        PromisedDrop.receive(from, for: self) { [weak self] got in
            guard let self else { return }
            viewerLog("files: a drop of files that aren't on the disk: \((try? got.get())?.urls.count ?? 0) arrived")
            switch got {
            case let .failure(f): filesNotice(.failed("Files not sent: \(f.detail)"))
            // That may have taken a while. The files are only for the computer and user they were dropped for.
            case let .success(g):
                guard phase == .streaming, let files, files.who == who else { return filesNotice(.failed("Not connected. Files not sent")) }
                files.send(g.urls, held: g.folder)
            }
        }
    }

    /// The files copied on the other computer (⌃⌥⇧V).
    private func getFiles() {
        guard phase == .streaming else { return }
        guard let files, files.state?.gets == true else {
            toast.show("\(label) doesn't send files in this session", seconds: 3)
            return
        }
        toast.show("Getting the files copied on \(label)…", seconds: 2)
        files.get()
    }

    private func cancelFiles() {
        if PromisedDrop.cancel(self) { toast.show("File transfer cancelled", seconds: 3) }
        // Also while the connection is away.
        if let files { files.cancelAll() } else { keptClips.forget() }
        pasteHere.paste.cancelAll()
    }

    private func showReceivedFiles() {
        if receivedItems.contains(where: { FileManager.default.fileExists(atPath: $0.path) }) { return HostNotifier.reveal(receivedItems) }
        guard let dir = files?.downloadDir, FileManager.default.fileExists(atPath: dir.path) else {
            toast.show("No files received yet", seconds: 2)
            return
        }
        NSWorkspace.shared.open(dir)
    }

    /// Ask for a whole new picture.
    func requestKeyframe(for w: SessionWindow) {
        guard let feed = w.feed else { return }
        w.lastKeyframeRequest = Date()  // frames that come before it are no news (`decodeError`)
        feed.log.keyframeRequested()
        send(.requestKeyframe, stream: feed.stream)
    }

    private func refreshPicture() {
        guard phase == .streaming else { return }
        for w in windows { requestKeyframe(for: w) }
        toast.show("Refreshing the picture…", seconds: 1.5)
    }

    /// Once a second while streaming: the rates since the last time.
    private func sampleStats() {
        sound?.update()
        updateTransfer()
        for w in windows {
            guard let feed = w.feed, let now = w.sample() else { continue }
            if let line = feed.log.periodIfDue(atUs: now.timeUs, logState(w, bytes: now.bytes)) { viewerLog(logName(w) + line) }
        }
        renderControls()
    }

    private func logName(_ w: SessionWindow) -> String { w === main ? "\(logID): " : "\(logID): display \(w.feed?.stream ?? 0): " }

    private func logState(_ w: SessionWindow, bytes: UInt64) -> SessionLog.State {
        SessionLog.State(bytes: bytes, video: w.config, rttMs: rttMs, sound: soundState)
    }

    /// A side stream can end or be replaced before the connection ends. A stream
    /// that never received its first configuration has no start time or totals.
    private func logTotal(_ w: SessionWindow, at t: UInt64) {
        guard let feed = w.feed, feed.gate.isStreaming else { return }
        viewerLog(logName(w) + feed.log.total(atUs: t, logState(w, bytes: feed.meter.receivedBytes)))
    }

    private var soundState: SessionStats.Sound? {
        guard soundOffered else { return nil }
        return muted ? .muted : sound?.status ?? .quiet
    }

    /// Draws every window's bar and stats overlay.
    private func renderControls() {
        for w in windows {
            w.showMicrophone(microphone?.sign, other: hostType.theOther)
            w.render(menuState(for: w), delay: rttText, stats: statsShown ? stats(of: w) : nil)
        }
    }

    private func stats(of w: SessionWindow) -> SessionStats {
        var s = SessionStats(computer: hostName.isEmpty ? label : hostName)
        s.video = phase == .streaming ? w.config : nil
        s.rates = w.rates
        s.streamBytes = w.feed?.meter.receivedBytes
        s.rttMs = rttMs
        s.view = w.sentViewSize ?? (0, 0)
        s.maxFps = sentMaxFps
        s.udp = w.feed?.onUdp ?? false
        s.sharp = mode == .hybrid ? w.feed?.decoder.showsSharp : nil
        s.keyboardReleased = keyboardReleased
        s.sound = soundState
        return s
    }

    func fullScreenChanged(_ w: SessionWindow) {
        if w.isFullScreen {
            // On screen long enough to be noticed, then out of the way.
            w.bar.reveal(for: 5, now: ProcessInfo.processInfo.systemUptime)
            if w === front { w.toast.show(ShortcutBindings.fullScreenHint, seconds: 5) }
        } else {
            w.bar.reset()
        }
        w.barChanged()
        nextFullScreen()
    }

    /// The shortcut hint, once per session when the stream starts (full screen has its own).
    private func showShortcutHint() {
        toast.show(ShortcutBindings.hint, seconds: 5)
    }

    /// Why ⌘Tab does nothing on the other computer. After the hint at the start, which is up for five seconds.
    private func sayKeysLimited() {
        guard keysLimited != nil, phase == .streaming, cloud?.permissions?.control ?? true, !Self.saidKeysLimited else { return }
        Self.saidKeysLimited = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 5.5) { [weak self] in
            guard let self, self.phase == .streaming, let message = self.keysLimited else {
                Self.saidKeysLimited = false  // the next one says it
                return
            }
            self.toast.show(message, seconds: Self.readingTime(message))
        }
    }

    // MARK: Connection

    @objc private func willSleep() {
        guard !closing, phase != .stopped, sleepGate != .asleep else { return }
        // A managed session needs a fresh request and approval, never an automatic redial.
        guard cloud == nil else {
            stop(message: "Your Mac went to sleep. Reconnect to request a new session.")
            return
        }
        drop("this Mac went to sleep")  // retires the attempt, including its ping timer, deadlines and pending retry
        phase = .idle
        sleepGate = .asleep
        showBusy("Connection paused while your Mac sleeps")
    }

    // Interrupted sleep can leave the screen on, with no screen-wake notification.
    // A device wake alone isn't enough: require an active, awake display other than Glide's.
    @objc private func woke(_ notification: Notification) {
        guard sleepGate == .asleep else { return }
        let awake = notification.name == NSWorkspace.screensDidWakeNotification ||
            VirtualDisplayManager.physicalDisplays(excluding: ActiveDisplay.virtualDisplay).contains {
                ActiveDisplay.isOnline($0) && CGDisplayIsAsleep($0) == 0
            }
        guard sleepGate.wake(displayAwake: awake) else { return }
        showBusy("Waiting for the network…")
        let monitor = NWPathMonitor()
        wakeMonitor = monitor
        monitor.pathUpdateHandler = { [weak self, weak monitor] path in
            guard let self, let monitor, self.wakeMonitor === monitor,
                  self.sleepGate.pathChanged(satisfied: path.status == .satisfied) else { return }
            monitor.cancel()
            self.wakeMonitor = nil
            self.backoff.reset()
            // Perhaps in another network now.
            (self.noWay, self.usualOnly) = ([], false)
            self.connect()
        }
        monitor.start(queue: .main)
    }

    /// `sharpAsked`: whether this Mac shows sharp text is known, or took too long to find out.
    private func connect(sharpAsked: Bool = SharpSupport.shared.isKnown) {
        guard !closing, sleepGate == .active else { return }
        retryWork?.cancel()
        retryWork = nil
        stopCountdown()
        generation += 1
        let gen = generation
        phase = .connecting
        pendingPair = nil
        pairConfirmed = false
        guard sharpAsked else {
            // Only when the app was started right into this session.
            showBusy(SessionCardText.connecting(shownName))
            return SharpSupport.shared.whenKnown(atMost: 1.5) { [weak self] in
                guard let self, self.generation == gen, self.phase == .connecting else { return }
                self.connect(sharpAsked: true)
            }
        }
        attempt += 1
        attemptStart = Self.uptime
        if let cloud {
            showBusy(SessionCardText.connecting(shownName))  // until Glide Cloud says more
            connectCloud(cloud, gen: gen)
            return
        }
        if let why = ManagedViewer.shared.lanBlockedReason {
            stop(message: "LAN connections are \(why). Connect through your organization's list instead.")
            return
        }
        let saved = try? ViewerStore.load()
        (dialCandidates, savedIndex) = FindAgain.candidates(candidatesProvider?() ?? [], target: target, pin: saved?.pinnedHosts[target.pinKey],
                                                            others: saved?.otherAddresses(of: target) ?? [], wakeCards: saved?.wakeCards(for: target) ?? [], skipBefore: skipSubstitutes)
        savedFailure = nil
        prepareAway()
        guard let saved, startRace(saved) else { return connectCandidate(index: 0, gen: gen) }
        showBusy(SessionCardText.connecting(shownName))
        DispatchQueue.main.asyncAfter(deadline: .now() + DirectWay.headStart) { [weak self] in self?.dialUsual(gen) }
    }

    // MARK: The direct way (`DirectWay`)

    /// Starts racing same-subnet direct ways and, for `.local` targets, pinned-key unicast fallbacks.
    /// Returns true only when same-subnet direct ways were started (which get `DirectWay.headStart`
    /// before `dialUsual`).
    private func startRace(_ saved: ViewerConfig) -> Bool {
        endRace()
        way = nil
        guard !forcePair, !repair, !usualOnly, let pin = saved.pinnedKey(for: target) else { return false }
        let nets = Wake.networks()
        let direct = DirectWay.ways(to: target, first: dialCandidates.first, in: saved, networks: nets).filter { !noWay.contains($0.target.pinKey) }
        var lanes = direct.map { WayRace.Lane($0) }
        if FindAgain.isLocalName(target.host), savedIndex + 1 < dialCandidates.count {
            let delay = DirectWay.othersDelay(for: target, networks: nets, hasDirect: !direct.isEmpty)
            let fallbacks = dialCandidates[(savedIndex + 1)...].filter { o in !noWay.contains(o.pinKey) && !direct.contains { $0.target == o } }
            lanes.append(contentsOf: fallbacks.map { WayRace.Lane(.init($0), after: delay) })
        }
        guard !lanes.isEmpty else { return false }
        let r = WayRace(lanes, queue: net, identity: identity, name: Host.current().localizedName ?? "Mac", pin: pin,
                        proofs: cloud == nil ? .viewer(at: ViewerPaths.config, log: viewerLog) : .managed, log: { viewerLog($0) })
        race = r
        r.onFailed = { [weak self] w in DispatchQueue.main.async { _ = self?.noWay.insert(w.target.pinKey) } }
        let gen = generation
        let waitDirect = !direct.isEmpty
        net.async { [weak self] in
            r.start(won: { w in
                DispatchQueue.main.async {
                    guard let self, self.race === r else { return w.channel.close() }
                    self.take(w)
                }
            }, lost: {
                DispatchQueue.main.async {
                    guard let self, self.race === r else { return }
                    self.race = nil
                    guard let report = self.usualFailure else {
                        if waitDirect { self.dialUsual(gen) }
                        return
                    }
                    self.usualFailure = nil
                    self.noWay = []  // nothing answers at all: the next attempt tries everything again
                    report()
                }
            })
        }
        return waitDirect
    }

    private func endRace() {
        if let race { net.async { race.cancel() } }
        race = nil
        usualFailure = nil
    }

    /// The direct way had its moment.
    private func dialUsual(_ gen: Int) {
        guard gen == generation, phase == .connecting, channel == nil, portFinder == nil else { return }
        connectCandidate(index: 0, gen: gen)
    }

    /// Goes on over a way that has proved the pinned key.
    private func take(_ w: WayRace.Winner) {
        race = nil
        drop("switching to a direct connection")
        phase = .connecting
        (way, dialedPort) = (w.way, w.way.target.port)
        (dialCandidates, candidateIndex, savedIndex, savedFailure) = ([], 0, 0, nil)
        let gen = generation
        attach(w.channel, gen: gen)
        stopWaking()  // it answers
        phase = .handshaking
        arm(gen, seconds: 5, what: "waiting for the host")
        net.async { [weak self] in w.finish { res in DispatchQueue.main.async { self?.handshakeDone(gen, res) } } }
    }

    /// The usual way didn't work. True while a direct or fallback race still may; `report` says why if that fails, too.
    private func waitsForDirect(orElse report: @escaping () -> Void) -> Bool {
        guard let race, phase == .connecting || phase == .handshaking else { return false }
        drop("waiting for a direct connection", keepOthers: true)
        phase = .connecting
        usualFailure = report
        net.async { race.hurry() }
        return true
    }

    // MARK: From anywhere

    private static var awayFile: URL { ViewerPaths.directory.appendingPathComponent(AwaySettings.file) }

    /// Why the way to the address didn't work, and what to do about it if the other way fails too.
    private struct HomeFailure {
        var message: String
        var retryAfter: TimeInterval?
        /// The computer itself, or another one at its address, was there and refused.
        var answered = false
        /// Ends the session, with an alert of this title.
        var alert: String?
    }

    private final class AwayTry {
        let link: AwayLink, learned: Bool, host: Data
        var start: DispatchWorkItem?
        var call: AwayCall?
        var home: HomeFailure?
        var failed: AwayNoCall?
        init(link: AwayLink, learned: Bool, host: Data) { (self.link, self.learned, self.host) = (link, learned, host) }
    }

    private static var uptime: Double { ProcessInfo.processInfo.systemUptime }

    /// Only for a paired computer: the server never helps to pair.
    private func prepareAway() {
        cancelAway()
        guard !forcePair, !repair, !ManagedViewer.shared.isManaged,
              let pin = (try? ViewerStore.load())?.pinnedHosts[target.pinKey], let host = pin.keyData,
              let server = AwayRests.server(own: .current(Self.awayFile), learned: pin.away) else { return }
        let t = AwayTry(link: server.link, learned: server.learned, host: host)
        awayTry = t
        guard awayRests.mayCall(t.link, now: Self.uptime) else {
            t.failed = awayRests.last
            return
        }
        // At home, the address answers within this, and the server hears nothing of the connection.
        let w = DispatchWorkItem { [weak self] in self?.startAway(t) }
        t.start = w
        DispatchQueue.main.asyncAfter(deadline: .now() + AwayRests.headStart, execute: w)
    }

    private func startAway(_ t: AwayTry) {
        guard awayTry === t, t.call == nil, t.failed == nil else { return }
        t.start?.cancel()
        t.call = AwayCall(t.link, own: identity, host: t.host) { [weak self] r in
            DispatchQueue.main.async {
                if let self, self.awayTry === t { return self.awayCame(t, r) }
                if case let .success(c) = r { c.close() }
            }
        }
    }

    private func cancelAway() {
        awayTry?.start?.cancel()
        awayTry?.call?.cancel()
        awayTry = nil
    }

    private func awayCame(_ t: AwayTry, _ r: Result<AwayCarrier, AwayNoCall>) {
        switch r {
        case let .failure(e):
            t.failed = e
            switch e {
            case .failed, .line(.network): viewerLog("\(logID): meeting point connection failed")
            default: viewerLog("\(logID): meeting point: \(e)")
            }
            if e == .notNow { stopWaking() }  // the computer itself said so
            awayRests.failed(e, now: Self.uptime)
            settleAway(t)
        case let .success(c):
            // The address hasn't proven to be this computer by now.
            stopWaking()  // it answered
            awayTry = nil
            drop("switching to the meeting point")
            phase = .connecting
            (dialCandidates, candidateIndex, savedIndex, savedFailure, dialedPort) = ([], 0, 0, nil, nil)
            showBusy(SessionCardText.connecting(shownName), detail: "from anywhere")
            let gen = generation
            carrier = c
            // Turned off here, or another server: also this connection ends.
            let was = AwaySettings.current(Self.awayFile)
            c.end(when: { AwaySettings.current(Self.awayFile).ends(was) })
            arm(gen, seconds: 10, what: "connecting")
            c.connect(sessionQueue: net) { [weak self] conn in
                DispatchQueue.main.async {
                    guard let self, self.generation == gen, self.phase == .connecting else {
                        conn?.cancel()
                        return c.close()
                    }
                    guard let conn else { return self.failed(gen, "Can't connect to \(self.shownName): no local connection", retryAfter: nil) }
                    self.attach(conn, gen: gen)
                    conn.stateUpdateHandler = { [weak self] st in
                        switch st {
                        case .failed, .cancelled: DispatchQueue.main.async { self?.closed(gen, nil) }
                        default: break
                        }
                    }
                    self.connected(gen)
                }
            }
        }
    }

    /// The address didn't work. True while the server may still help; the attempt then goes on.
    private func waitsForAway(_ gen: Int, _ h: HomeFailure) -> Bool {
        guard gen == generation, let t = awayTry, t.home == nil, phase == .connecting || phase == .handshaking else { return false }
        viewerLog("\(attemptLog): \(t.failed == nil ? "trying the meeting point" : "meeting point also failed")")
        t.home = h
        drop("waiting for the meeting point", keepOthers: true)
        phase = .connecting
        if let w = waitingText { showBusy(w.title, detail: w.detail) } else {
            showBusy(SessionCardText.connecting(shownName), detail: "from anywhere")
        }
        startAway(t)
        settleAway(t)
        return true
    }

    /// Both ways failed: says what helps most.
    private func settleAway(_ t: AwayTry) {
        guard awayTry === t, let h = t.home, let away = t.failed else { return }
        awayTry = nil
        guard AwayRests.homeSaysMore(answered: h.answered, learned: t.learned, away: away) else {
            return failed(generation, "Can't reach \(shownName) at its address or through the server: \(away)", retryAfter: nil)
        }
        guard let title = h.alert else { return failed(generation, h.message, retryAfter: h.retryAfter) }
        stop(message: h.message)
        showAlert(title, h.message)
    }

    /// The computer said where it can be reached from anywhere (PROTOCOL.md §3.9).
    private func heardAwayServer(_ m: AwayServer) {
        guard cloud == nil, !ManagedViewer.shared.isManaged, let key = currentPin() else { return }
        let r = AwayRests.heard(m, own: .current(Self.awayFile), mayOffer: true)
        let to = target, link = r.learned?.text
        if (try? ViewerStore.load())?.pinnedHosts[to.pinKey]?.away != link {
            ViewerStore.update { $0.setAway(to, key: key, link) }
            viewerLog(r.learned == nil ? "meeting point removed" : "meeting point updated")
        }
        if let reply = r.reply { send(.awayServer(reply)) }
    }

    /// A pre-auth failure (handshake, wrong key, refusal, close, timeout) while on an address other than
    /// `target`: not reported (only `target` itself can show "host key changed"). Before `target`:
    /// remember it and go on with `target`. After it: go on with the next name. Returns false when on
    /// `target` itself.
    private func fallBackFromSubstitute(_ gen: Int) -> Bool {
        guard gen == generation, cloud == nil, phase != .streaming, phase != .stopped, candidateIndex != savedIndex else { return false }
        guard candidateIndex < savedIndex else { return lookElsewhere(gen, orElse: {}) }
        viewerLog("\(attemptLog): alternate address failed, trying the saved address")
        skipSubstitutes = true
        drop("trying the saved address", keepOthers: true)
        phase = .connecting
        connectCandidate(index: savedIndex, gen: generation)
        return true
    }

    /// `target` didn't answer, or another computer has its address now, or one of the names didn't lead to
    /// the computer: dial its next name on the network (`FindAgain`). `orElse`: reports `target`'s failure,
    /// once no name is left. Returns false when there is nothing to try.
    private func lookElsewhere(_ gen: Int, orElse report: @escaping () -> Void) -> Bool {
        guard gen == generation, cloud == nil, race == nil || !FindAgain.isLocalName(target.host), candidateIndex >= savedIndex, savedIndex + 1 < dialCandidates.count else { return false }
        if candidateIndex == savedIndex { savedFailure = report }
        let next = candidateIndex + 1
        guard next < dialCandidates.count else {
            viewerLog("\(attemptLog): not found by name")
            let f = savedFailure
            savedFailure = nil
            f?()
            return true
        }
        viewerLog("\(attemptLog): trying candidate \(next + 1) of \(dialCandidates.count)")
        drop("trying another name", keepOthers: true)
        phase = .connecting
        connectCandidate(index: next, gen: generation)
        return true
    }

    /// Dials `dialCandidates[index]` (Tailscale first when resolved, then the configured address).
    /// A candidate that fails or doesn't connect within 4 s hands over to the next one; the last
    /// one fails the attempt as before. Only the current candidate's events count: an abandoned
    /// one is closed without reporting, so its late `.ready`/close can't touch the next attempt.
    private func connectCandidate(index: Int, gen: Int) {
        guard gen == generation, phase == .connecting, index < dialCandidates.count else { return }
        candidateIndex = index
        portFinder?.cancel()
        portFinder = nil
        dialedPort = nil
        let cand = dialCandidates[index]
        let viaTS = Tailscale.isTailscaleAddress(cand.host) && cand.host.lowercased() != target.host.lowercased()
        if let w = waitingText { showBusy(w.title, detail: w.detail) } else {
            showBusy(SessionCardText.connecting(shownName), detail: index > savedIndex ? "Looking for it as \(cand.host)" : viaTS ? "via Tailscale (\(cand.host))" : "")
        }
        guard let port = NWEndpoint.Port(rawValue: cand.port) else { stop(message: "Bad port \(cand.port)"); return }
        let conn = cand.portGiven ? NWConnection(host: NWEndpoint.Host(cand.host), port: port, using: SecureChannel.tcpParameters()) : nil
        if let conn {
            dialedPort = cand.port
            attach(conn, gen: gen)
        } else {
            channel = nil
        }
        let ch = channel
        let label = shownName
        let hasFallback = index < savedIndex
        let isCurrent: () -> Bool = { [weak self] in
            guard let self else { return false }
            return self.generation == gen && self.phase == .connecting && self.channel === ch
        }
        let refused: (NWError) -> Bool = { $0 == .posix(.ECONNREFUSED) }
        let fallbackOrFail: (String, Bool, String?) -> Void = { [weak self] msg, awake, hint in
            guard let self, isCurrent() else { return }
            let reason = hint != nil ? "address lookup or local network access failed" : awake ? "connection refused" : "unreachable or timed out"
            viewerLog("\(self.attemptLog): candidate \(index + 1) of \(self.dialCandidates.count): \(reason)")
            if awake { self.stopWaking() }
            if hasFallback {
                viewerLog("\(self.attemptLog): falling back to the next address")
                ch?.onClose = nil
                ch?.close()
                self.channel = nil
                self.connectCandidate(index: index + 1, gen: gen)
            } else {
                let report = { [weak self] in
                    guard let self else { return }
                    let text = hint ?? msg + "\n" + ViewerStatusText.portHint(self.portForAdvice(cand), type: self.adviceType)
                    self.failed(self.generation, text, retryAfter: nil)
                }
                if !self.lookElsewhere(gen, orElse: report) { report() }
            }
        }
        conn?.stateUpdateHandler = { [weak self, weak conn] st in
            switch st {
            case .ready:
                DispatchQueue.main.async { if isCurrent() { self?.connected(gen) } }
            case .failed(let e), .waiting(let e):
                let failure = DialFailure()
                failure.record(e, reason: conn?.currentPath?.unsatisfiedReason)
                let hint = failure.hint(for: cand.host)
                DispatchQueue.main.async { fallbackOrFail("Can't connect to \(label) (\(e.words))", refused(e), hint) }
            default:
                break
            }
        }
        if dialCandidates.count > savedIndex + 1 || hasFallback {
            deadlineWork?.cancel()
            let w = DispatchWorkItem { fallbackOrFail("Timed out connecting to \(cand.display)", false, nil) }
            deadlineWork = w
            DispatchQueue.main.asyncAfter(deadline: .now() + 4, execute: w)
        } else {
            arm(gen, seconds: 10, what: "connecting")
        }
        if let conn { return conn.start(queue: net) }
        portFinder = PortFinder(host: cand.host, queue: net) { [weak self] found in
            guard let self, isCurrent() else { found?.0.cancel(); return }
            let hint = self.portFinder?.failure.hint(for: cand.host)
            self.portFinder = nil
            guard let (conn, port) = found else { return fallbackOrFail("Can't reach \(label)", false, hint) }
            viewerLog("\(self.attemptLog): candidate \(index + 1) answered on port \(port)")
            self.dialedPort = port
            self.attach(conn, gen: gen)
            conn.stateUpdateHandler = { [weak self] st in
                if case .failed = st { DispatchQueue.main.async { self?.closed(gen, nil) } }
            }
            self.connected(gen)
        }
    }

    private func portForAdvice(_ t: ViewerTarget) -> UInt16 { t.portGiven ? t.port : ViewerTarget.standardPort(adviceType) }

    /// A managed session: ask Glide Cloud (waiting for the host's approval), then the relay; the
    /// loopback connection it hands over is used like a dialed one (§6.6).
    private func connectCloud(_ c: CloudConnector, gen: Int) {
        // POST /v1/sessions may wait 60 s for an approval, the relay 60 s for the host.
        arm(gen, seconds: 150, what: "waiting for the session")
        c.open(queue: net, status: { [weak self] text in
            guard let self, self.generation == gen, self.phase == .connecting else { return }
            self.showBusy(text)
        }, completion: { [weak self] r in
            guard let self, self.generation == gen, self.phase == .connecting else {
                if case let .success(conn) = r { conn.cancel() }
                return
            }
            switch r {
            case let .failure(f):
                viewerLog("\(self.attemptLog): managed session request or relay failed")
                self.stop(message: f.text)
            case let .success(conn):
                self.attach(conn, gen: gen)
                conn.stateUpdateHandler = { [weak self] st in
                    switch st {
                    case .failed, .cancelled: DispatchQueue.main.async { self?.closed(gen, nil) }
                    default: break
                    }
                }
                self.connected(gen)
            }
        })
    }

    private var takesUdp: Bool { cloud == nil && udpVideo && ProcessInfo.processInfo.environment["GLIDE_UDP"] != "0" }

    /// The channel, decoder and message handlers for connection attempt `gen`.
    private func attach(_ conn: NWConnection, gen: Int) {
        let ch = SecureChannel(connection: conn, queue: net)
        ch.maxRecordBytes = SecureChannel.preAuthMaxRecord
        attach(ch, gen: gen)
    }

    private func attach(_ ch: SecureChannel, gen: Int) {
        channel = ch
        feeds = PictureFeeds()
        let feeds = self.feeds
        let sharp = MacVideo.decodesHEVC && SharpSupport.shared.isAvailable
        mode = sharp ? .hybrid : .fast
        // Frames still in flight from an earlier attempt are dropped with its feed.
        let feed = PictureFeed(stream: 0, sharp: sharp, view: main.video, queue: net, send: takesUdp ? { [weak ch] m in ch?.send(ClientMessage.udp(m).encoded) } : nil)
        main.start(feed)
        feed.onError = { [weak self] why in if let self, self.generation == gen { self.decodeError(self.main, why) } }
        feed.onSharpError = { [weak self] why, giveUp in if let self, self.generation == gen { self.sharpError(why, giveUp: giveUp) } }
        let sound = SoundPlayer(muted: muted)
        self.sound?.end()
        self.sound = sound
        microphone?.end()
        microphone = cloud == nil && MicrophoneInput.usable ? makeMicrophone(ch) : nil
        files?.stop(lost: true)
        let files = filesOn ? makeFiles(ch) : nil
        if files == nil { pasteHere.paste.disconnected(); keptClips.forget() }  // nothing goes on in a session without files
        self.files = files
        // Snapshot the route on the main thread before handing the receiver to the network queue.
        let perms = cloud?.permissions, secureOffered = offersSecureScreens
        let handle = { [weak self, weak ch, weak feed] (d: Data) in
            guard let ch, let feed else { return }
            self?.received(d, gen: gen, channel: ch, feed: feed, feeds: feeds, sound: sound, files: files, permissions: perms, secureOffered: secureOffered)
        }
        if let carrier { feed.udp?.tunnelPort = { carrier.videoPort(for: $0) } }
        feed.udp?.interface = way?.interface
        feed.udp?.onFrame = handle
        ch.onMessage = { [weak feed] d in
            // The other displays count for themselves.
            if d.first != 0xEC { feed?.meter.received(bytes: d.count) }
            // A frame that was still on its way when the video moved to UDP.
            if d.first == 0x40, feed?.udp?.active == true { return }
            handle(d)
        }
        ch.onClose = { [weak self] err in DispatchQueue.main.async { self?.closed(gen, err) } }
    }

    /// Fails attempt `gen` if it hasn't got past the pre-auth phases within `seconds`.
    private func arm(_ gen: Int, seconds: TimeInterval, what: String) {
        deadlineWork?.cancel()
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.generation == gen else { return }
            switch self.phase {
            case .connecting, .handshaking, .pairing, .authenticating:
                viewerLog("\(self.attemptLog): \(Int(seconds)) s deadline reached")
                if self.fallBackFromSubstitute(gen) { return }
                let text: String
                if self.phase == .pairing {
                    text = ViewerStatusText.authResult(.timeout, host: self.shownName, type: self.adviceType)
                } else if self.phase != .connecting, self.channel?.hostAnswered == true {
                    return self.failed(gen, SecureChannel.slowConnection(self.shownName), retryAfter: nil, answered: true)
                } else if self.phase == .connecting && self.cloud == nil && self.carrier == nil {
                    let hint = self.portFinder?.failure.hint(for: self.target.host)
                    text = hint ?? "Timed out \(what) (\(self.shownName))\n" + ViewerStatusText.portHint(self.portForAdvice(self.target), type: self.adviceType)
                } else {
                    text = "Timed out \(what) (\(self.shownName)). Check your network and make sure Glide is running there."
                }
                self.failed(gen, text, retryAfter: nil)
            default: break
            }
        }
        deadlineWork = w
        if phase == .handshaking, let channel {
            channel.scheduleViewerTimeout(on: .main, w)
        } else {
            DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: w)
        }
    }

    private func connected(_ gen: Int) {
        guard gen == generation, phase == .connecting, let ch = channel else { return }
        stopWaking()  // it answers
        phase = .handshaking
        // Pre-auth deadline (PROTOCOL.md §2.4): 5 s through PairReveal / ServerHello, plus 3 s for negotiated proofs.
        arm(gen, seconds: 5, what: "waiting for the host")
        let pinned = currentPin()
        // A managed session never pairs: the cloud named the host key (pinned in memory).
        if cloud != nil, pinned == nil { stop(message: "Glide Cloud didn't name the computer's key."); return }
        let wantsPairing = cloud == nil && (forcePair || repair)
        if wantsPairing, !mayPair {
            stop(message: pairingOffText)
            return
        }
        ch.performHandshake(identity: identity, proofs: cloud == nil ? .viewer(at: ViewerPaths.config, log: viewerLog) : .managed,
                            name: Host.current().localizedName ?? "Mac", pinned: pinned,
                            requestPairing: cloud == nil && (forcePair || repair) && mayPair, requireOpenPairingWindow: true,
                            known: cloud == nil ? (try? ViewerStore.load())?.knownKeys(for: target) ?? [] : []) { [weak self] res in
            DispatchQueue.main.async { self?.handshakeDone(gen, res) }
        }
    }

    private func currentPin() -> Data? {
        if let cloud { return cloud.pin?.hostKey }  // relay:<session_id>, never viewer.json
        return (try? ViewerStore.load())?.pinnedKey(for: target)
    }

    private func handshakeDone(_ gen: Int, _ res: Result<SecureChannel.ViewerConnected, Error>) {
        guard gen == generation, phase == .handshaking, let ch = channel else { return }
        switch res {
        case .failure(let e):
            if SecureChannel.viewerTimedOut(e) {
                if !fallBackFromSubstitute(gen) { failed(gen, SecureChannel.slowConnection(shownName), retryAfter: nil, answered: true) }
                return
            }
            if let reason = SessionProofs.signingFailure(e) {
                endRace()
                cancelAway()
                return failed(gen, reason, retryAfter: nil)
            }
            let reason: String
            switch e {
            case SecureChannel.ViewerFailure.hostKeyChanged: reason = "host key changed"
            case SecureChannel.ViewerFailure.hostPairingClosed: reason = "host pairing closed"
            case SecureChannel.ViewerFailure.hostIsV1: reason = "closed before host preamble"
            case GlideHandshake.HandshakeError.status: reason = String(describing: e)
            default: reason = "handshake failed (error \((e as NSError).code))"
            }
            viewerLog("\(attemptLog): \(reason)")
            if fallBackFromSubstitute(gen) { return }
            cloud?.reportError("handshake_failed", reason)
            switch e {
            case SecureChannel.ViewerFailure.hostKeyChanged(_, let presented) where cloud != nil:
                stop(message: "The computer presented a key (\(GlideHandshake.fingerprint(presented))) that isn't the one Glide Cloud named. Not connecting.")
            case SecureChannel.ViewerFailure.hostKeyChanged(_, let presented):
                let text = ViewerStatusText.hostKeyChanged(host: target.display, presented: presented, type: adviceType), title = "Host key changed"
                // Often another computer that got the address: the one that is meant may have a new one, or be somewhere else.
                let report = { [weak self] in
                    guard let self else { return }
                    let stop = { [weak self] in
                        guard let self, !self.waitsForAway(self.generation, HomeFailure(message: text, answered: true, alert: title)) else { return }
                        self.stop(message: text)
                        self.showAlert(title, text)
                    }
                    if !self.waitsForDirect(orElse: stop) { stop() }
                }
                if !lookElsewhere(gen, orElse: report) { report() }
            case SecureChannel.ViewerFailure.hostPairingClosed:
                failed(gen, ViewerStatusText.pairingClosed(host: shownName, type: adviceType), retryAfter: 3)
            case SecureChannel.ViewerFailure.hostIsV1:
                failed(gen, "\(shownName) closed the connection without answering. Check the address and port, and make sure Glide is up to date there.", retryAfter: nil, answered: true)
            case GlideHandshake.HandshakeError.status(let version, let st):
                let text = ViewerStatusText.refused(status: st, version: version, host: shownName)
                if st == GlideHandshake.statusUnsupportedVersion { stop(message: text) } else { failed(gen, text, retryAfter: st == GlideHandshake.statusRateLimited ? 5 : nil, answered: true) }
            default:
                failed(gen, ViewerStatusText.secureConnectionFailed(host: shownName), retryAfter: nil)
            }
        case .success(let vc):
            cancelAway()  // this is the computer
            endRace()
            knownHost = vc.known ? (vc.hostKey, dialedPort) : nil
            if vc.pairing, !mayPair {
                // The host started a pairing this Mac may not take part in.
                stop(message: cloud != nil ? "\(shownName) asked to pair over Glide Cloud. Not connecting." : pairingOffText)
                return
            }
            if vc.pairing {
                phase = .pairing
                pendingPair = vc
                showBusy("Pairing with \(shownName)…")
            } else {
                phase = .authenticating
                sendHello(ch, hostKey: vc.hostKey)
                if phase == .stopped { return }
            }
            ch.startReceiving()
        }
    }

    /// Keeps where this computer is now and what it is called on the network (`FindAgain`). The lookup of
    /// the name can be slow: in the background.
    private func rememberPlace(key: Data, hostName: String) {
        guard FindAgain.applies(target.host) || FindAgain.isLocalName(target.host) else { return }
        // Another way than the address says nothing about where a saved IP leads; for `.local`, keep learning the peer IP and unicast DNS name even over a fallback or direct way.
        let t = target, peer = carrier == nil && (way == nil || FindAgain.isLocalName(t.host)) ? channel?.connection.currentPath?.remoteEndpoint.flatMap(Session.hostString) : nil
        ViewerStore.update { $0.rememberPlace(t, key: key, hostName: hostName, dns: nil, peer: peer) }
        guard let peer, FindAgain.applies(peer) else { return }
        DispatchQueue.global(qos: .utility).async {
            guard let dns = FindAgain.reverseLookup(peer) else { return }
            DispatchQueue.main.async {
                ViewerStore.update { $0.rememberPlace(t, key: key, hostName: hostName, dns: dns, peer: peer) }
            }
        }
    }

    /// `hostKey`: the one that this connection's handshake proved.
    private func sendHello(_ ch: SecureChannel, hostKey: Data) {
        let px = viewSize(of: main), fps = maxFps()
        main.sentViewSize = px
        sentMaxFps = fps
        // ClientHello has no bitrate. Ask for a non-default target after each ServerHello.
        sentBitrate = .automatic
        secure = nil
        // Even on Away or in a build without the offer, honor an existing broker pin.
        // The user must explicitly choose to continue without protection in this session.
        if cloud == nil {
            do {
                let s = try SecureSession(identity: identity, name: Host.current().localizedName ?? "Mac", pcKey: hostKey, address: target.pinKey, owner: self)
                microphone?.setBlocked(!s.isNormalOpen)
                main.feed?.gate.setBlocked(!s.isNormalOpen)  // before the first picture; a stream that opens later asks (`startFeed`)
                secure = s
            } catch {
                // It would look like a PC that was never set up, and a false prompt there like a real one.
                stop(message: "Glide can't read which computers may show their administrator prompts and lock screen here (\(ViewerPaths.secureScreens.path)): \(error.localizedDescription)")
                return
            }
        }
        tellTurns()
        main.feed?.gate.openHello()
        var hello = ViewerHello.message(viewW: px.w, viewH: px.h, maxFps: fps, name: Host.current().localizedName ?? "Mac", clipboard: clip.on, files: files != nil, udp: main.feed?.udp != nil, hevc: MacVideo.decodesHEVC, sharp: mode == .hybrid,
                                          managed: cloud != nil, away: carrier != nil, microphone: microphone != nil, pastes: PasteMount.works)
        if case .hello(let v, var caps, let w, let h, let mode, let f, let n) = hello {
            if let p = cloud?.permissions { caps = ManagedPermissions.viewerCaps(caps, p) }
            clip.hello(caps)
            hello = .hello(version: v, caps: caps, viewW: w, viewH: h, mode: mode, maxFps: f, name: n)
        }
        ch.send(hello.encoded)
    }

    /// The picture size to ask for: the window's screen, within the setting's limit.
    private func viewSize(of w: SessionWindow) -> (w: Int, h: Int) {
        let px = screenPixels(w.window.screen ?? NSScreen.main)
        return resolution.request(w: px.w, h: px.h)
    }

    /// The frame rate to ask for, for every display: the fastest screen that shows one.
    private func maxFps() -> Int {
        frameRate.request(screen: windows.compactMap { ($0.window.screen ?? NSScreen.main)?.maximumFramesPerSecond }.max() ?? 60)
    }

    private func screenPixels(_ s: NSScreen?) -> (w: Int, h: Int) {
        guard let s else { return (1920, 1080) }
        return (Int((s.frame.width * s.backingScaleFactor).rounded()), Int((s.frame.height * s.backingScaleFactor).rounded()))
    }

    /// Channel callback, on `net`. Video frames are handed off asynchronously to `PictureDecoder`'s
    /// serial decode queues, so `net` doesn't wait for a picture (`VideoBacklog`); non-video messages
    /// go to the main thread.
    private func received(_ d: Data, gen: Int, channel ch: SecureChannel, feed: PictureFeed, feeds: PictureFeeds, sound: SoundPlayer, files: ViewerFiles?,
                          permissions: CloudPermissions?, secureOffered: Bool) {
        let gate = feed.gate, udp = feed.udp, log = feed.log
        if secureOffered, SecureOuter.isOuter(d) {
            // The time counts here: the main thread may get to it late (§10.4).
            let arrived = SecureSession.now
            guard gate.isStreaming, let m = try? SecureOuter.decode(d) else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == gen, self.phase == .streaming else { return }
                self.secure?.received(m, arrived: arrived)
            }
            return
        }
        let m: HostMessage
        do { m = try HostMessage.decode(d, proofRefusal: ch.proofRefusal) }
        catch WireError.unknownMessage { return }
        catch {
            // A malformed ServerHello would otherwise look like a generic handshake timeout.
            if d.first == 0x02 {
                let reason = String(describing: error)
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.generation == gen, self.phase == .authenticating else { return }
                    self.stop(message: "The host sent an invalid stream configuration: \(reason).")
                }
            }
            if let t = d.first, t == UdpPathMessage.offerType || t == UdpPathMessage.videoPathType, gate.isStreaming { udp?.malformed(type: t) }
            return
        }
        // Managed sessions also enforce the permissions on what the host sends (§6.3).
        if let p = permissions, !ManagedPermissions.viewerAccepts(m, p) { return }
        switch m {
        case let .videoFrame(_, captureUs, keyframe, refresh, sharp, rects, data):
            feed.frame(data, captureUs: captureUs, keyframe: keyframe, refresh: refresh, sharp: sharp, rects: rects)
            return
        case let .stream(.data(stream, inner)):
            guard gate.isStreaming else { return }
            feeds[stream]?.receive(inner, hostIP: ch.connection.currentPath?.remoteEndpoint.flatMap(Session.hostString))
            return
        case let .udp(p):
            guard gate.isStreaming else { return }
            udp?.handle(p, hostIP: ch.connection.currentPath?.remoteEndpoint.flatMap(Session.hostString))
            return
        case let .audioFrame(seq, captureUs, data):
            guard gate.isStreaming else { return }
            sound.frame(seq: seq, captureUs: captureUs, data: data)
            return
        case let .file(f):
            guard gate.isStreaming else { return }
            files?.handle(f)
            return
        case let .audioConfig(c):
            guard gate.isStreaming else { return }
            sound.config(c)  // before the frames that follow it; the main thread hears of it too
        case let .sound(.caps(c)):
            guard gate.isStreaming else { return }
            sound.caps(c)
        case let .serverHello(_, _, cfg):
            // Before ClientHello (during pairing) a ServerHello is a protocol violation: drop the
            // connection rather than configure the stream.
            guard !gate.isStreaming else { return }
            guard gate.acceptServerHello() else {
                ch.close()
                return
            }
            if let revision = ch.handshakeVersion { viewerLog("viewer handshake v\(revision)") }
            ch.showSessionIdentity()
            gate.startPinging(ch, udp: udp)
            log.start(atUs: hostTimeMicros())
            feed.decoder.reset(cfg)
            ch.maxRecordBytes = RecordCipher.maxRecord
        case let .videoConfig(cfg):
            guard gate.isStreaming else { return }
            udp?.config()  // hands the decoder the last frames before this config
            feed.decoder.reset(cfg)
        case .authResult, .pairReveal: break
        case let .pong(client, host):
            guard gate.isStreaming else { return }
            gate.pongReceived()
            log.pong(clientUs: client, hostUs: host, nowUs: hostTimeMicros())
        default:
            guard gate.isStreaming else { return }
        }
        DispatchQueue.main.async { [weak self] in self?.handle(m, gen) }
    }

    private func recognizeHost() -> String? {
        guard let host = knownHost else { return nil }
        knownHost = nil
        var name: String?
        ViewerStore.update { name = $0.recognize(target, key: host.key, port: host.port) }
        viewerLog("\(attemptLog): recognized a previously paired computer")
        return name
    }

    private func handle(_ m: HostMessage, _ gen: Int) {
        guard gen == generation, let ch = channel else { return }
        switch m {
        case let .pairReveal(nH):
            guard phase == .pairing, let vc = pendingPair, pairingAlert == nil, !pairConfirmed else { return }
            guard mayPair else { stop(message: pairingOffText); return }
            guard GlideHandshake.commitment(nH) == vc.hostInfo.commitment else {
                viewerLog("\(attemptLog): pairing commitment mismatch")
                stop(message: "Pairing failed: the host's pairing nonce doesn't match its commitment.")
                return
            }
            // The host has committed: now involve the user, with a total of 120 s.
            deadlineWork?.cancel()
            arm(gen, seconds: 120, what: "waiting for the codes to be confirmed")
            let code = GlideHandshake.sasText(GlideHandshake.sasCode(handshakeHash: vc.handshakeHash, viewerNonce: vc.viewerNonce, hostNonce: nH))
            askToPair(gen, code: code, hostKey: vc.hostKey, channel: ch)
        case let .authResult(code):
            guard phase == .authenticating || phase == .pairing else { return }
            _ = recognizeHost() // A retry after unknownViewer must still require this key.
            viewerLog("\(attemptLog): AuthResult \(code.rawValue) (\(code))")
            dismissPairingAlert()
            if code == .ok, phase == .pairing, pairConfirmed, let vc = pendingPair {
                let t = target, key = vc.hostKey, port = dialedPort
                if let error = ViewerStore.update({ $0.pin(t, key: key, name: "", at: Date(), port: port) }) {
                    viewerLog("\(attemptLog): could not save pairing")
                    stop(message: "The host accepted pairing, but Glide could not save its key: \(error.localizedDescription)")
                    return
                }
                onSaved?()
                viewerLog("\(attemptLog): pairing saved")
                repair = false
                forcePair = false
                pendingPair = nil
                phase = .authenticating
                showBusy("Paired. Starting the stream…")
                arm(gen, seconds: 5, what: "waiting for the host")
                sendHello(ch, hostKey: key)
                return
            }
            let text = ViewerStatusText.authResult(code, host: shownName, type: adviceType)
            // Under one of its names (after `target`) it is the computer itself that said no.
            if code != .ok, candidateIndex < savedIndex, fallBackFromSubstitute(gen) { return }
            if cloud != nil {
                cloud?.reportError("handshake_failed", "the host refused the session (\(code))")
                stop(message: "\(shownName) refused the managed session (\(code)). Ask your administrator to check your access.")
                return
            }
            switch code {
            case .unknownViewer where !mayPair:
                stop(message: "\(text)\n\n\(pairingOffText)")
            case .unknownViewer:
                repair = true
                failed(gen, text, retryAfter: 2)
            case .pairingClosed: failed(gen, text, retryAfter: 3)
            case .busy: failed(gen, text, retryAfter: 5)
            case .identityRefused, .declined, .timeout, .ok: stop(message: text)
            }
        case let .serverHello(_, sentName, cfg):
            guard phase == .authenticating else { return }
            let knownAs = recognizeHost()
            let name = CloudText.deviceName(sentName)
            phase = .streaming
            if let key = currentPin() {
                // A managed session goes on only with what the same signed-in user's left. Without a user a
                // name of its own: that matches nothing.
                files?.identify(FilePeer(key: key, user: cloud.map { _ in ManagedViewer.shared.user?.id ?? UUID().uuidString }))
            }
            deadlineWork?.cancel()
            streamStart = ProcessInfo.processInfo.systemUptime
            hostName = name
            if cloud == nil {
                let t = target, id = connectionID, key = currentPin()
                ViewerStore.update { c in
                    c.markConnected(id: id, target: t, at: Date())
                    if let key { c.renamePin(t, key: key, name: name) }
                }
                onSaved?()
                if let key { rememberPlace(key: key, hostName: name) }
            }
            viewerLog("\(attemptLog): connected, \(cfg.width)x\(cfg.height) \(cfg.codec)")
            hasStreamed = true
            awayRests.worked()
            if let carrier { viewerLog("connected from anywhere\(carrier.direct == nil ? "" : ", directly")") }
            if way != nil { viewerLog("\(logID): connected directly") }
            main.video.clearIfUnframed()
            resetCursor()
            inputGate = HostInputGate()
            hostSaysType = nil
            (hostState, appliedHostState) = (nil, nil)
            startPads()
            sentScreen = nil
            backBy = nil
            power.connected()
            hostGlide.connected()
            overlay.streamStarted()
            applyOverlay()
            main.apply(cfg)
            sendStreamLimitsIfChanged()
            if let secure {
                if secureScreenShown { clearPictures() }
                secureWindow = windows.first
                secure.start(over: (secureWindow ?? main).video, pc: name, hasKeyboard: isKey)
            }
            if muted { send(.audioEnable(false)) }
            startStreamTimer()
            updateTitle()
            if !isKey { releaseAll() }
            if !hintShown {
                hintShown = true
                if front.isFullScreen { fullScreenChanged(front) } else { showShortcutHint() }
            }
            if let knownAs {
                toast.show(ViewerStatusText.known(knownAs), seconds: 5)
            }
            sayKeysLimited()
        case let .videoConfig(cfg):
            main.apply(cfg)
        case let .stream(s):
            guard phase == .streaming else { return }
            streamsChanged(s)
        case let .pong(c, _):
            show(silence: nil)
            if ProcessInfo.processInfo.systemUptime - streamStart >= 10 { backoff.reset() }
            let now = hostTimeMicros()
            if now >= c {
                let ms = Double(now - c) / 1000
                rttMs = ms
                rttText = String(format: "%.1f ms", ms)
                // A meeting point is never near: its server carries the sound for others, too (§3.2).
                if let codec = sound?.codec(rttMs: carrier == nil ? ms : .infinity) { send(.sound(.codec(codec.rawValue))) }
            }
            updateTitle()
        case let .cursorShape(id, w, h, hx, hy, bgra):
            guard cursor.shapes.define(id, w: w, h: h, hotX: hx, hotY: hy, bgra: bgra) != nil else { return }
            for w in windows { showCursor(in: w) }
        case let .cursorShapeRef(id):
            guard cursor.shapes.select(id) != nil else { return }
            for w in windows { showCursor(in: w) }
        case let .cursorPos(_, _, visible):
            cursorMoved(visible: visible)
        case let .clipboardCaps(formats, maxBytes):
            guard phase == .streaming else { return }
            if formats & ClipboardData.capsFormatted != 0 {
                send(.clipboardTakes(formats: ClipboardData.capsText | ClipboardData.capsPNG | ClipboardData.capsFormatted))
            }
            if let offer = clip.offered(formats: formats, maxBytes: maxBytes) { startClipboard(offer) }
            tellClipboard()  // it may have changed since the ClientHello
        case let .clipboard(c):
            guard phase == .streaming else { return }
            clipSync?.apply(c)
        case let .hostType(t):
            guard phase == .streaming else { return }
            hostSaysType = t
            setRemap(wantsRemap)
            if cloud == nil {
                let to = target, id = connectionID
                ViewerStore.update { $0.markSystem(t, id: id, target: to) }
                onSaved?()
            }
            viewerLog("host type: \(t)")
            pads.hostType(t)
            tellScreen()  // at once: the host waits a moment for it
        case let .awayServer(m):
            guard phase == .streaming else { return }
            heardAwayServer(m)
        case let .displayInfo(preference, w, h, hidpi):
            guard phase == .streaming else { return }
            hostDisplay = HostDisplay(preference: preference, width: w, height: h, hidpi: hidpi)
            viewerLog("the host's display: \(w)x\(h), mode \(preference)")
            renderControls()
        // Not from an organization's session: nothing there can be updated through one.
        case let .hostApp(by, sent):
            guard phase == .streaming, cloud == nil else { return }
            let version = CloudText.deviceName(sent)
            viewerLog("the host has Glide \(version), updated by \(by)")
            if let said = hostGlide.isAt(version, by: by, newest: AppUpdates.shared.newest, host: shownName) { toast.show(said, seconds: 5) }
        case let .updateState(step, percent, sent):
            guard phase == .streaming, cloud == nil else { return }
            let version = CloudText.deviceName(sent)
            viewerLog("the host's update: \(step) \(percent) % \(version)")
            if let said = hostGlide.state(step, percent: percent, version: version, host: shownName) { toast.show(said, seconds: 5) }
        case let .displayList(streamed, selected, list):
            guard phase == .streaming else { return }
            if displays != nil {
                displays?.update(streamed: streamed, selected: selected, list: list)
            } else {
                // The connection's first: go back to the display chosen last time.
                displays = ViewerDisplays(streamed: streamed, selected: selected, list: list)
                viewerLog("\(logID): host reported \(list.count) displays")
                let last = cloud == nil ? (try? ViewerStore.load())?.lastDisplays[target.pinKey] : nil
                if let id = displays?.restore(last) { send(.selectDisplay(id: id)) }
            }
            panes.onDisplays(streamed: streamed, displays?.list ?? [])
            panesChanged()
        case let .displayChanged(id, reason, requested):
            guard phase == .streaming, let r = displays?.changed(to: id, reason: DisplayChangeReason(rawValue: reason), requested: requested) else { return }
            viewerLog("showing display \(id) (reason \(reason), requested \(requested))")
            toast.show(r.toast, seconds: 3)
            rememberDisplay(r.memory)
            updateTitle()
        case let .hostState(state):
            guard phase == .streaming else { return }
            hostState = state
            if state.screen == .lock { power.isLocked() }  // it only takes a question away
            hostScreenChanged(secure?.sees(state) ?? state.effective)
        case let .inputCaps(c):
            guard phase == .streaming else { return }
            pcInput.caps = c
            syncLocks()
            renderControls()
        case .textMissing:
            guard phase == .streaming else { return }
            if typing.missed() { textIsMissing() }
        case let .pad(m):
            guard phase == .streaming else { return }
            pads.host(m)
        case .audioConfig:
            renderControls()
        case let .powerCaps(c):
            guard phase == .streaming else { return }
            power.offered(c, near: !Wake.plan(Wake.networks(), c.cards).isEmpty)
            keepWakeCards(c.cards)
            renderControls()
        case let .powerResult(action, status):
            guard phase == .streaming, let words = power.answered(action: action, status: status, on: hostType, now: ProcessInfo.processInfo.systemUptime) else { return }
            viewerLog("power: action \(action), status \(status)")
            toast.show(words, seconds: status == PowerStatus.ok ? 4 : 8)
        case let .privacyState(on, reason):
            guard phase == .streaming else { return }
            viewerLog("privacy screen: \(on ? "on" : "off") (reason \(reason))")
            if let words = power.privacy(on: on, reason: reason, on: hostType) { toast.show(words, seconds: 6) }
            askNotLocked()
            renderControls()
        case let .sound(s):
            guard phase == .streaming else { return }
            microphone?.received(s)
        default:
            break
        }
    }

    private func showCursor(in w: SessionWindow) {
        w.video.setHostCursor(cursor.shapes.current, visible: cursor.visible)
    }

    private func resetCursor() {
        // Pairing can finish while another window still has the keyboard.
        cursor = ViewerCursor(hasKeyboard: isKey)
        for w in [main] + sides.values { w.video.resetHostCursor() }
    }

    private func recoverCursor() {
        guard phase == .streaming,
              cursor.recover(relative: relativeMouse, blocked: secureScreenShown || (appliedHostState?.screen ?? .desktop) != .desktop) else { return }
        for w in [main] + sides.values { w.video.resetHostCursor() }
    }

    /// The newest one counts, whichever display it is for (§13).
    private func cursorMoved(visible: Bool) {
        guard cursor.move(visible: visible) else { return }
        for w in windows { w.video.setHostCursorVisible(visible) }
    }

    private func selectDisplay(_ id: UInt32) {
        guard displays != nil else { return }
        if id != 0, panes.on, panes.possible {
            // It has a window, or gets one.
            let p = panes.show(id)
            panesChanged()
            guard let w = p.flatMap(window(of:)) else {
                toast.show("No more displays can be shown at the same time.", seconds: 3)
                return
            }
            w.window.makeKeyAndOrderFront(nil)
            return
        }
        send(.selectDisplay(id: id))
    }

    private func stepDisplay(_ step: Int) {
        guard phase == .streaming else { return }
        if let id = displays?.next(step, from: panes.single ? nil : panes.display(of: front.pane)) {
            selectDisplay(id)
        } else {
            toast.show(displays == nil ? "Choosing a display needs a newer Glide on \(hostName.isEmpty ? label : hostName)." : "\(hostName.isEmpty ? label : hostName) has only one display.", seconds: 3)
        }
    }

    /// A managed session leaves nothing behind.
    private func rememberDisplay(_ m: ViewerDisplays.Memory) {
        guard cloud == nil, m != .keep else { return }
        let key = target.pinKey
        ViewerStore.update { c in
            if case let .remember(d) = m { c.lastDisplays[key] = d } else { c.lastDisplays[key] = nil }
        }
    }

    /// The host shows an administrator prompt, its lock screen or the desktop again (§3.7).
    private func hostScreenChanged(_ s: HostScreenState) {
        let returning = (appliedHostState?.screen ?? .desktop) != .desktop && s.screen == .desktop
        appliedHostState = s
        if returning { recoverCursor() }
        viewerLog("the host's screen: \(s.screen), shown \(s.access.contains(.shown)), input \(s.access.contains(.input))")
        let open = s.access.contains(.input)
        if open != inputGate.isOpen {
            keys.screenChanged()
            for w in windows { w.video.resetPointer() }
        }
        if inputGate.setOpen(open) {
            channel?.send(ClientMessage.releaseAll.encoded)
            scroll.reset()
            pcInput.forgetHeld()
            viewerPen.release()
            penDown = false
        }
        lookAtPads()
        updatePointerLock()
        syncLocks()
        overlay.hostScreenChanged(s, on: hostType)
        overlay.secureScreen(secure?.card)
        applyOverlay()
        if let old = screenWords { hideToast(old) }
        screenWords = HostScreenText.shown(s, on: hostType, control: cloud?.permissions?.control ?? true)
        if let words = screenWords { toast.show(words, seconds: 8) }
    }

    // MARK: Power, waking and the privacy screen (§12)

    private var computerName: String { hostName.isEmpty ? label : hostName }

    /// Asks first where something can get lost or go wrong, then sends it.
    /// `byComputer`: it comes because of what the computer said. Then no key answers it with yes, and its button works only
    /// after a second, as when pairing.
    private func ask(_ c: (question: PowerQuestion?, chosen: HostPower.Chosen), byComputer: Bool = false) {
        guard mayAsk else { return }
        guard let q = c.question else {
            if let m = power.confirmed(c.chosen) { send(m) }
            return
        }
        ask(title: q.title, text: q.text, yes: q.yes, danger: q.danger, byComputer: byComputer) { [weak self] in
            if let self, let m = self.power.confirmed(c.chosen) { self.send(m) }
        }
    }

    /// Only while `mayAsk`.
    private func ask(title: String, text: String, yes: String, danger: Bool = false, byComputer: Bool = false, then act: @escaping () -> Void) {
        releaseAll()
        let a = NSAlert()
        a.messageText = title
        a.informativeText = text
        let does = a.addButton(withTitle: yes)
        does.hasDestructiveAction = danger
        if danger || byComputer { does.keyEquivalent = "" }  // Return, meant for the other computer, must not say yes
        if byComputer { Self.enableLater(does) }
        a.addButton(withTitle: "Cancel")
        (powerAlert, computerAsked) = (a, byComputer)
        a.beginSheetModal(for: window) { [weak self] r in
            guard let self, self.powerAlert === a else { return }
            self.powerAlert = nil
            if r == .alertFirstButtonReturn { act() }
        }
    }

    private var mayAsk: Bool {
        if let a = powerAlert, a.window.sheetParent == nil { powerAlert = nil }  // it went with its window
        return phase == .streaming && powerAlert == nil && window.attachedSheet == nil
    }

    private static func enableLater(_ b: NSButton) {
        b.isEnabled = false
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { b.isEnabled = true }
    }

    /// The computer says that it isn't locked: not the person's own question, so it waits for its turn, and for another
    /// question that is up (`sheetEnded`). Meanwhile the window that they look at says it, without taking the keyboard.
    private func askNotLocked() {
        if secure?.showsLockScreen == true { power.isLocked() }  // the protected part knows better
        let gen = generation
        Self.turns.ask(self, "not locked") { [weak self] in
            guard let self, gen == self.generation, self.mayAsk, let q = self.power.notLockedNow(on: self.computerName) else { return }
            self.ask(q, byComputer: true)
        }
        guard power.saysNotLocked else { return }
        let key = NSApplication.shared.keyWindow, at = (key?.sheetParent ?? key)?.delegate as? SessionWindow ?? front
        at.toast.show(SecureScreensText.notLocked(pc: computerName), seconds: 10)
    }

    /// A question in one of its windows was answered, or went away.
    func sheetEnded() {
        // After what the answer does.
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if self.power.saysNotLocked { self.askNotLocked() }
            // The sheet may still have been attached when recovery ran. Apply
            // the latest host state here, without overriding a later hide.
            guard self.phase == .streaming, !self.secureScreenShown else { return }
            for w in self.windows where w.video.active { w.video.applyCursorUnderPointer() }
        }
    }

    private func dismissPowerAlert() {
        guard let a = powerAlert else { return }
        (powerAlert, computerAsked) = (nil, false)
        a.window.sheetParent?.endSheet(a.window, returnCode: .abort)
    }

    /// The computer is off or asleep because the person wanted that: no more attempts until they do.
    private func stayAway(_ e: HostPower.Ended) {
        stop(message: e.line(computerName, wakes: power.wakes))
    }

    /// The latest cards replace the old ones, also when there are none.
    private func keepWakeCards(_ cards: [PowerCard]) {
        guard cloud == nil, let saved = try? ViewerStore.load(), saved.wakeCards(for: target) != cards else { return }
        let t = target
        ViewerStore.update { $0.setWakeCards(cards, for: t) }
    }

    /// The person wants this computer: wake it if it doesn't answer. Nothing happens without its cards, or
    /// from another network.
    private func wakeWhenSilent() {
        stopWaking()
        guard cloud == nil, ManagedViewer.shared.lanBlockedReason == nil else { return }
        wakeCards = (try? ViewerStore.load())?.wakeCards(for: target) ?? []
        guard !Wake.plan(Wake.networks(), wakeCards).isEmpty else { return }
        waker = Waker(now: ProcessInfo.processInfo.systemUptime)
        let t = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in self?.wakeTick() }
        RunLoop.main.add(t, forMode: .common)
        wakeTimer = t
    }

    private func wakeTick() {
        guard let before = waker?.phase else { return }
        let send = waker?.tick(now: ProcessInfo.processInfo.systemUptime) == true
        if send {
            let cards = wakeCards, first = before == .waiting
            DispatchQueue.global().async {
                // The networks can change meanwhile: this Mac may just have woken up itself.
                let problem = Wake.send(Wake.plan(Wake.networks(), cards))
                if first { viewerLog(problem.map { "wake: nothing could be sent: \($0)" } ?? "wake: asked the computer to wake up") }
            }
        }
        if waker?.phase == .gaveUp {
            wakeTimer?.invalidate()
            wakeTimer = nil
        } else if before == .waiting, send, phase == .connecting || phase == .idle, let w = waitingText {
            showBusy(w.title, detail: w.detail)
        }
    }

    private func stopWaking() {
        wakeTimer?.invalidate()
        wakeTimer = nil
        waker = nil
    }

    /// What the card says instead of "connecting", and why it tries again at once.
    private var waitingText: (title: String, detail: String)? {
        if backBy != nil { return ("\(computerName) is restarting", "Waiting for it to come back. This can take a few minutes.") }
        return waker?.phase == .waking ? (WakeText.waking(shownName), WakeText.wakingDetail) : nil
    }

    // MARK: Relative mouse and lock keys (§3.6)

    private func toggleRelativeMouse() {
        guard phase == .streaming, cloud?.permissions?.control ?? true else { return }
        guard relativeMouse || pcInput.caps.contains(.relative) else {
            toast.show("The relative mouse needs a newer Glide on \(hostName.isEmpty ? label : hostName).", seconds: 3)
            return
        }
        guard relativeMouse || !keyboardReleased else { return }
        setRelativeMouse(!relativeMouse)
        toast.show(relativeMouse ? "Relative mouse on, for games and 3D apps. \(ShortcutBindings.label(.relativeMouse)) turns it off." : "Relative mouse off.",
                   seconds: relativeMouse ? 4 : 1.5)
    }

    private func setRelativeMouse(_ on: Bool) {
        guard on != relativeMouse else { return }
        relativeMouse = on
        pcInput.resetMotion()
        updatePointerLock()
        if !on { recoverCursor() }
        renderControls()
    }

    /// The menu, and a PC screen that takes no input, get the pointer back for as long as they last.
    private func updatePointerLock() {
        let locked = relativeMouse && phase == .streaming && !menuOpen && inputReachesScreen, front = self.front
        for w in windows where w !== front { w.video.pointerLocked = false }
        front.video.pointerLocked = locked && front.video.active
    }

    /// Makes the PC's Caps Lock and Num Lock match this Mac.
    private func syncLocks() {
        guard capturingKeys, inputReachesScreen, let m = pcInput.locks(capsLock: NSEvent.modifierFlags.contains(.capsLock)) else { return }
        send(m)
    }

    private func decodeError(_ w: SessionWindow, _ why: String) {
        guard phase == .streaming else { return }
        guard Date().timeIntervalSince(w.lastKeyframeRequest) > 0.5 else { return }
        w.feed?.log.decodeFailed()
        viewerLog("\(logName(w))decode problem (\(why)); requesting a keyframe")
        requestKeyframe(for: w)
    }

    // MARK: Every display at once (PROTOCOL.md §13)

    /// What the display in a window is called, when there are several windows.
    private func displayName(_ p: ViewerPanes.Pane) -> String? {
        guard !panes.single else { return nil }
        let id = panes.display(of: p)
        if id != 0, let name = displays?.distinctName(id) { return name }
        if case let .side(n) = p { return panes.name(of: n) }
        return nil
    }

    private func toggleAllDisplays() {
        guard phase == .streaming, panes.possible else { return }
        let on = !panes.on
        if cloud == nil {
            let key = target.pinKey
            ViewerStore.update { $0.allDisplays[key] = on ? true : nil }
        }
        panes.turn(on)
        panesChanged()
        toast.show(on ? "Every display has its own window." : "One display at a time.", seconds: 3)
    }

    /// StreamCaps or StreamState.
    private func streamsChanged(_ m: StreamMessage) {
        switch m {
        case let .caps(max): panes.onCaps(max)
        case let .state(stream, open, display, reason):
            // Its window, before the stream leaves it.
            let id = panes.side(byStream: stream)
            if let line = panes.onState(stream: stream, open: open, display: display, reason: reason, nowUs: hostTimeMicros()) { viewerLog(line) }
            if !open, stream != 0 {
                feeds[stream] = nil
                if let w = id.flatMap({ sides[$0] }) { finish(w) }
            }
        case .open, .close, .data, .focus: return
        }
        panesChanged()
    }

    /// A side window's picture is over. The last one stays, dimmed.
    private func finish(_ w: SessionWindow) {
        penLeft(w)
        if w.video.resetPointer() { releaseAll() }
        guard w !== main, let feed = w.feed else { return }
        logTotal(w, at: hostTimeMicros())
        feeds[feed.stream] = nil
        feed.end()
        w.feed = nil
        w.config = nil
        w.sentViewSize = nil
        w.video.endStream(keepLastFrame: true)
    }

    /// Opens and closes windows until they are the ones there should be, and asks for their pictures.
    private func panesChanged() {
        guard !closing else { return }
        let old = sides.filter { !panes.sides.contains($0.key) }
        let new = panes.sides.filter { sides[$0] == nil }
        let used = front, hadKeys = isKey
        if panes.mainOpen, mainClosed {
            mainClosed = false
            main.window.orderFront(nil)
        }
        for id in new { openSide(id, from: used) }
        // After the new ones: the last window never closes on the way.
        for (id, w) in old {
            sides[id] = nil
            finish(w)
            w.close()
        }
        // Only if the keyboard was in one of them: the person can be typing in another session.
        if hadKeys, NSApp.isActive, !isKey { front.window.makeKeyAndOrderFront(nil) }
        askForStreams()
        placeSecureView()
        updateTitle()
        applyOverlay()
    }

    private func askForStreams() {
        guard phase == .streaming else { return }
        for (id, w) in sides {
            let px = viewSize(of: w)
            panes.viewed(id, w: px.w, h: px.h)
        }
        for m in panes.next(view: viewSize(of: main), nowUs: hostTimeMicros()) {
            switch m {
            case .open(0, _, _, _): main.sentViewSize = viewSize(of: main)
            case let .open(stream, _, _, _): if let w = panes.side(byStream: stream).flatMap({ sides[$0] }) { startFeed(w, stream) }
            case let .close(stream): if stream != 0 { feeds[stream] = nil }
            default: break
            }
            send(.stream(m))
        }
        tellScreen()
    }

    /// Before the host is asked for it: whatever comes finds its window.
    private func startFeed(_ w: SessionWindow, _ stream: UInt8) {
        guard let ch = channel else { return }
        if w.feed != nil { logTotal(w, at: hostTimeMicros()) }
        let feed = PictureFeed(stream: stream, sharp: mode == .hybrid, view: w.video, queue: net, send: takesUdp ? { [weak ch] m in
            ch?.send(ClientMessage.stream(.data(stream: stream, inner: ClientMessage.udp(m).encoded)).encoded)
        } : nil)
        w.start(feed)
        w.sentViewSize = viewSize(of: w)
        let current: () -> Bool = { [weak w, weak feed] in feed != nil && w?.feed === feed }
        feed.onConfig = { [weak self, weak w] cfg in
            guard let self, let w, current() else { return }
            w.apply(cfg)
            if self.panes.onPicture(stream: stream) { self.applyOverlay() }
        }
        feed.onCursorPos = { [weak self] visible in if current() { self?.cursorMoved(visible: visible) } }
        feed.onError = { [weak self, weak w] why in if let self, let w, current() { self.decodeError(w, why) } }
        // The tunnel of a session from anywhere carries the UDP of the main display only: an offer is declined.
        if carrier != nil { feed.udp?.tunnelPort = { _ in nil } }
        feed.udp?.interface = way?.interface
        feed.udp?.onFrame = { [weak feed] d in feed?.handle(d, hostIP: nil) }
        feed.gate.setBlocked(secureScreenShown)
        feeds[stream] = feed
        main.feed?.decoder.mayWait = false
    }

    /// The screens, beginning with the one of `w`.
    private func screens(from w: SessionWindow) -> [NSScreen] {
        let here = w.window.screen ?? NSScreen.main
        return (here.map { [$0] } ?? []) + NSScreen.screens.filter { $0 != here }
    }

    /// The screen for each window in full screen, so that neighbours stay neighbours; nil = there is none.
    private func arranged(on screens: [NSScreen]) -> [(pane: ViewerPanes.Pane, size: CGSize, screen: NSScreen?)] {
        let known = panes.places.compactMap { p in p.place.map { (p.pane, $0) } }
        // AppKit counts from the bottom, the other computer's desk from the top.
        let there = screens.map { DisplayDesk.Place(x: Int($0.frame.minX), y: -Int($0.frame.maxY), w: Int($0.frame.width), h: Int($0.frame.height)) }
        return zip(known, DisplayDesk.arrange(known.map(\.1), on: there)).map { k, i in
            (k.0, CGSize(width: k.1.w, height: k.1.h), i.map { screens[$0] })
        }
    }

    /// On a screen that has no window of this session yet, if there is one.
    private func openSide(_ id: Int, from used: SessionWindow) {
        let w = SessionWindow(pane: .side(id), title: panes.name(of: id) ?? label, barPinned: main.bar.pinned)
        w.owner = self
        w.window.tabbingMode = .disallowed
        let screens = self.screens(from: used)
        let mine = arranged(on: screens).first { $0.pane == w.pane }
        let count = { (s: NSScreen) in self.windows.filter { $0.window.screen == s }.count }
        let to = [mine?.screen].compactMap { $0 }.first { count($0) == 0 } ?? screens.first { count($0) == 0 } ?? screens.first
        let n = to.map(count) ?? 0
        sides[id] = w
        if let to {
            let size = mine?.size ?? CGSize(width: 16, height: 9)
            w.place(on: to, after: n, display: size, beside: windows.filter { $0 !== w && $0.window.screen == to }.map(\.window.frame))
            w.lastAppliedSize = size
        }
        // The one in use stays in front, unless nothing of the new one could be seen then. It keeps the keyboard.
        let hidden = !used.isFullScreen && used.window.frame.contains(w.window.frame)
        w.window.order(hidden ? .above : .below, relativeTo: used.window.windowNumber)
        w.window.makeFirstResponder(w.video)
        viewerLog("\(logID): opened a display window")
        if used.isFullScreen, n == 0, NSScreen.screensHaveSeparateSpaces { followIntoFullScreen(w) }
    }

    /// A window for a new display, beside others in full screen. On its way there it has the keyboard for a moment, so it
    /// waits for its turn.
    private func followIntoFullScreen(_ w: SessionWindow) {
        guard case let .side(id) = w.pane else { return }
        Self.turns.ask(self, "full screen \(id)") { [weak self, weak w] in
            guard let self, let w, self.sides[id] === w else { return }
            // The person can have left full screen, or gone to another window, while it waited.
            let used = self.fullScreenFront ?? self.front
            guard used.isFullScreen else { return }
            self.startFullScreen(self.fullScreenJobs + [FullScreenJob(window: w, on: true, screen: nil, byPerson: false)], front: used)
        }
    }

    /// Full screen is for all windows together: each display gets a screen so that neighbours stay
    /// neighbours. Those for which there is none stay windows.
    func toggleFullScreen() {
        let used = front, on = !used.isFullScreen
        // The one in use last: it ends up in front.
        let all = windows.filter { $0 !== used } + [used]
        var jobs: [FullScreenJob] = []
        if !on {
            jobs = all.map { FullScreenJob(window: $0, on: false, screen: nil) }
        } else if !panes.single, NSScreen.screensHaveSeparateSpaces {
            let places = arranged(on: screens(from: used))
            for w in all {
                if let to = places.first(where: { $0.pane == w.pane })?.screen { jobs.append(FullScreenJob(window: w, on: true, screen: to)) }
            }
        }
        if jobs.isEmpty { jobs = [FullScreenJob(window: used, on: true, screen: nil)] }
        startFullScreen(jobs, front: used)
    }

    private func startFullScreen(_ jobs: [FullScreenJob], front w: SessionWindow) {
        (fullScreenJobs, fullScreenFront) = (jobs, w)
        if !fullScreenBusy { nextFullScreen() }
    }

    /// macOS moves one window at a time in or out: the next one goes when the last has arrived.
    func nextFullScreen() {
        fullScreenTurn += 1
        fullScreenBusy = false
        while let job = fullScreenJobs.first {
            fullScreenJobs.removeFirst()
            let w = job.window
            guard w.isFullScreen != job.on, windows.contains(where: { $0 === w }) else { continue }
            if !job.byPerson, !Self.turns.isFree(for: self) {
                followIntoFullScreen(w)  // a protected screen came while it was in this queue
                continue
            }
            if let s = job.screen, w.window.screen != s {
                w.place(on: s, after: 0, display: w.lastAppliedSize ?? CGSize(width: 16, height: 9))
            }
            fullScreenBusy = true
            w.window.toggleFullScreen(nil)
            let turn = fullScreenTurn
            // Should macOS never say that it has arrived.
            DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
                if let self, self.fullScreenTurn == turn { self.nextFullScreen() }
            }
            return
        }
        let used = fullScreenFront
        fullScreenFront = nil
        if !panes.single, let used, NSApp.isActive, isKey, !used.window.isKeyWindow, windows.contains(where: { $0 === used }) {
            used.window.makeKeyAndOrderFront(nil)
        }
    }

    /// The main display's sharp layer failed; the picture goes on without it.
    private func sharpError(_ why: String, giveUp: Bool) {
        guard phase == .streaming, mode == .hybrid else { return }
        if giveUp {
            viewerLog("sharp text: \(why); off for the rest of this connection")
            mode = .fast
            send(.setMode(mode: mode, bitrateKbps: bitrate.kbps, maxFps: 0))
        } else {
            viewerLog("sharp text: \(why); trying again")
            requestKeyframe(for: main)
        }
    }

    private func startStreamTimer() {
        streamTimer?.invalidate()
        streamTicks = 0
        let t = Timer(timeInterval: SilenceClock.every, repeats: true) { [weak self] _ in
            guard let self, self.phase == .streaming else { return }
            let gate = self.main.feed?.gate, silence = gate?.silence ?? 0
            if gate?.isGone == true {
                viewerLog("\(self.logID): connection timed out after \(Int(silence)) s without a reply")
                self.failed(self.generation, "Connection to \(self.shownName) timed out. Check your network or VPN.", retryAfter: nil)
                return
            }
            self.show(silence: ConnectionSilence.text(after: silence, on: self.hostType))
            self.lookAtPads()
            // The request after catching up may have been lost or come too soon after another one.
            for w in self.windows where w.feed?.gate.acceptsFrames == true && w.feed?.decoder.needsKeyframe == true { self.decodeError(w, "pictures left out") }
            if self.panes.waiting { self.askForStreams() }
            // The displays share one connection: none may hold it up while its decoder is slow.
            self.main.feed?.decoder.mayWait = self.feeds.isEmpty
            self.streamTicks += 1
            guard self.streamTicks % 2 == 0 else { return }  // once a second
            self.sampleStats()
            if let said = self.hostGlide.due(host: self.shownName) { self.toast.show(said, seconds: 6) }
        }
        RunLoop.main.add(t, forMode: .common)
        streamTimer = t
    }

    /// Keeps the line up while the host doesn't answer. nil: it does, or the connection is over.
    private func show(silence words: String?) {
        if let words {
            if silenceWords == nil { viewerLog("\(logID): connection unsteady: no answer for \(Int(ConnectionSilence.unsteady)) s") }
            toast.show(words, seconds: 2)
        } else if let old = silenceWords {
            hideToast(old)
        }
        silenceWords = words
    }

    private func hideToast(_ text: String) { for w in windows { w.toast.hide(text) } }

    /// Ends attempt / session `gen` and, unless told otherwise, reconnects with backoff.
    private func failed(_ gen: Int, _ message: String, retryAfter: TimeInterval?, answered: Bool = false) {
        guard gen == generation, phase != .stopped else { return }
        if way != nil, phase != .streaming { usualOnly = true }
        if waitsForDirect(orElse: { [weak self] in
            if let self { self.failed(self.generation, message, retryAfter: retryAfter, answered: answered) }
        }) { return }
        if waitsForAway(gen, HomeFailure(message: message, retryAfter: retryAfter, answered: answered)) { return }
        if carrier != nil, phase != .streaming { awayRests.failed(.failed(message), now: Self.uptime) }
        if cloud != nil {
            // No automatic retry: it would be a new session request for the host to approve.
            stop(message: message)
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        if phase == .streaming, let e = power.ended(now: now) {
            guard e == .restarting else { stayAway(e); return }
            backBy = now + Wake.restartLimit
        }
        if let b = backBy, now >= b { stayAway(.restarting); return }
        let context = attemptLog
        drop("connection lost")
        phase = .idle
        let delay: TimeInterval
        if let w = waitingText {
            delay = retryAfter ?? 2
            showBusy(w.title, detail: w.detail)
        } else {
            delay = retryAfter ?? backoff.next()
            let said = hostGlide.isRestarting() ? "Glide is being updated there." : message
            let detail = waker?.phase == .gaveUp ? "\(said)\nIt couldn’t be woken. \(Wake.advice(wakeCards))" : said
            overlay.retrying(title: SessionCardText.retrying(shownName, wasStreaming: hasStreamed), detail: detail, until: now + delay, now: now)
            applyOverlay()
            startCountdown()
        }
        viewerLog("\(context): retrying in \(delay) s")
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.phase == .idle else { return }
            self.connect()
        }
        retryWork = w
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: w)
    }

    /// The channel closed (by the host or the network).
    private func closed(_ gen: Int, _ err: Error?) {
        guard gen == generation, phase != .stopped else { return }
        if SecureChannel.viewerTimedOut(err) {
            if !fallBackFromSubstitute(gen) { failed(gen, SecureChannel.slowConnection(shownName), retryAfter: nil, answered: true) }
            return
        }
        viewerLog("\(attemptLog): channel closed" + (err.map { " (error \(($0 as NSError).code))" } ?? ""))
        if fallBackFromSubstitute(gen) { return }
        if cloud != nil {
            stop(message: phase == .streaming ? "The session with \(shownName) ended." : "\(shownName) closed the connection. Check that it's connected to Glide Cloud and try again.")
            return
        }
        switch phase {
        case .streaming: failed(gen, "Connection to \(shownName) lost. Check your network or VPN.", retryAfter: nil)
        case .pairing: failed(gen, "\(shownName) closed the connection. Start pairing again there.", retryAfter: nil)
        default: failed(gen, "\(shownName) closed the connection. Check that Glide is running there.", retryAfter: nil)
        }
    }

    /// Closes the current connection without reporting it. `keepLastFrame`: the last frame
    /// stays on screen, dimmed, behind the status card (not when the window is closing). `why`: for the log.
    /// `left`: on purpose, so no file transfer goes on later (PROTOCOL.md §6.9). `keepOthers`: the call through the server and the direct ways go on.
    private func drop(_ why: StaticString, keepLastFrame: Bool = true, left: Bool = false, keepOthers: Bool = false) {
        if !keepOthers {
            cancelAway()
            endRace()
        }
        if phase == .streaming {
            let t = hostTimeMicros()
            // The main feed lives for the whole session, even with its window closed.
            if let feed = main.feed { viewerLog("\(logID): session ended after \(feed.log.lasted(atUs: t)): \(why)") }
            for w in [main] + sides.values { logTotal(w, at: t) }
        }
        generation += 1
        wakeMonitor?.cancel()
        wakeMonitor = nil
        sleepGate.cancelWait()
        retryWork?.cancel()
        retryWork = nil
        deadlineWork?.cancel()
        deadlineWork = nil
        portFinder?.cancel()
        portFinder = nil
        streamTimer?.invalidate()
        streamTimer = nil
        show(silence: nil)
        stopCountdown()
        dismissPairingAlert()
        dismissPowerAlert()
        // After a block the PC was told already.
        if phase == .streaming, !secureScreenShown { channel?.send(ClientMessage.releaseAll.encoded) }
        secure?.end()
        (secure, secureWindow) = (nil, nil)
        (hostState, appliedHostState) = (nil, nil)
        pads.restart(sending: nil)
        viewerPen = SessionPen()
        penDown = false
        panes.lost()
        feeds = PictureFeeds()
        var kept = false
        for w in [main] + sides.values {
            w.feed?.end()
            w.feed = nil
            if w.video.endStream(keepLastFrame: keepLastFrame) { kept = true }
            w.config = nil
            w.video.active = false
        }
        tellTurns()  // the person may still be typing: it waits for that, whatever comes next
        resetCursor()
        overlay.streamEnded(frameOnScreen: kept)
        sound?.end()
        sound = nil
        microphone?.end()
        microphone = nil
        files?.stop(lost: !left)
        files = nil
        if left { keptFiles.forget(); keptClips.forget(); pasteHere.paste.disconnected(); PromisedDrop.cancel(self) }
        shownTransfer = nil
        stopClipboard()
        clip.ended()
        channel?.close()
        channel = nil
        carrier = nil  // ends with the connection, when everything has arrived
        way = nil
        cloud?.close(byUser: false)
        pendingPair = nil
        pairConfirmed = false
        displays = nil
        hostDisplay = nil
        setRelativeMouse(false)
        pcInput = ViewerInput()
        keys.reset()
        rttText = ""
        rttMs = nil
        scroll.reset()
        updateTitle()
    }

    /// Gives up (no reconnect) and shows `message` on the card, with Reconnect and Back to
    /// Computers.
    private func stop(message: String?, left: Bool = false) {
        if attempt > 0 { viewerLog("\(attemptLog): stopped") }
        drop(left ? "ended on this Mac" : "stopped", left: left)
        phase = .stopped
        stopWaking()
        backBy = nil
        overlay.stopped(title: SessionCardText.stopped(shownName, wasStreaming: hasStreamed), detail: message ?? "")
        applyOverlay()
    }

    @objc func reconnect(_ sender: Any?) {
        guard !closing else { return }
        // Explicit user action overrides both sleep and the post-wake network wait.
        drop("reconnecting (asked for on this Mac)")
        backoff.reset()
        phase = .idle
        backBy = nil
        wakeWhenSilent()
        connect()
    }

    /// Settings changed the modifier remap: applies from the next key. Held keys are released
    /// first, so a modifier pressed under the old mapping doesn't stay down on the PC.
    func setRemap(_ on: Bool) {
        wantsRemap = on
        let now = MacKeymap.remaps(wanted: on, host: hostType)
        guard keys.remap != now else { return }
        releaseAll()
        keys.remap = now
    }

    /// ⌃⌥⇧K / Connection → Release Keyboard: stop (or resume) sending keys to the PC. Held
    /// keys are released on the PC first.
    func setKeyboardReleased(_ released: Bool) {
        guard released != keyboardReleased else { return }
        releaseAll()
        if released { setRelativeMouse(false) }
        keyboardReleased = released
        lookAtPads()
        syncLocks()
        overlay.keyboardReleased = released
        updateTitle()
        // While streaming, the pill says it for as long as it lasts (its tooltip has the details).
        applyOverlay()
        if released {
            if !overlay.showsKeyboardPill {
                toast.show("Keyboard released: shortcuts stay on this Mac. Click the session or press \(ShortcutBindings.label(.releaseKeyboard)) to send keys to \(hostType.theOther) again.", seconds: 5)
            }
        } else {
            toast.show("Keys go to \(hostType.theOther) again.", seconds: 2)
        }
    }

    /// ⌃⌥⇧Space: the Controls menu at the pointer (in the middle when the pointer is elsewhere).
    func showSessionMenu() {
        let w = front, video = w.video
        let p = video.convert(w.window.mouseLocationOutsideOfEventStream, from: nil)
        let at = video.bounds.contains(p) ? p : NSPoint(x: video.bounds.midX, y: video.bounds.midY)
        runMenu(at: at, in: video, of: w)
    }

    /// Glide quits: no half file stays. `done` once that is so and the audit was told what was sent.
    func endFiles(_ done: @escaping () -> Void) {
        PromisedDrop.cancel(self)
        if let files { files.stop(done) } else { done() }
        keptFiles.forget()
        keptClips.forget()
        pasteHere.end()
    }

    /// Ends the session: every window closes.
    func close() {
        closing = true
        cloud?.close(byUser: phase == .streaming)
        drop("disconnected on this Mac", keepLastFrame: false, left: true)
        pasteHere.end()
        phase = .stopped
        for w in windows { w.close() }
        sides = [:]
        ended()
    }

    // MARK: Pairing prompt (PROTOCOL.md §2.4)

    private func askToPair(_ gen: Int, code: String, hostKey: Data, channel ch: SecureChannel) {
        Self.turns.ask(self, "pairing") { [weak self] in
            guard let self, gen == self.generation, self.phase == .pairing, self.pairingAlert == nil else { return }
            self.showPairing(gen, code: code, hostKey: hostKey, channel: ch)
        }
    }

    private func showPairing(_ gen: Int, code: String, hostKey: Data, channel ch: SecureChannel) {
        let alert = NSAlert()
        let who = [target.display, target.host].contains(label) ? target.display : "\(label) (\(target.display))"
        let words = ViewerStatusText.pairing(adviceType)
        alert.messageText = "Pair this Mac with \(who)?"
        alert.informativeText = """
        \(words.text)

        Its key:    \(GlideHandshake.fingerprint(hostKey))
        This Mac:  \(GlideHandshake.fingerprint(identity.publicKey.rawRepresentation))
        """
        alert.accessoryView = PairingController.codeLabel(code)
        alert.alertStyle = .warning
        let cancel = alert.addButton(withTitle: "Cancel")
        cancel.keyEquivalent = "\r"
        let pair = alert.addButton(withTitle: words.confirm)
        pair.keyEquivalent = ""
        Self.enableLater(pair)  // no accidental Return-through
        pairingAlert = alert
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self, self.pairingAlert === alert else { return }
            self.pairingAlert = nil
            guard gen == self.generation, self.phase == .pairing else { return }
            let ok = response == .alertSecondButtonReturn
            ch.send(ClientMessage.pairConfirm(ok).encoded)
            if ok {
                self.pairConfirmed = true
                self.showBusy("Waiting for \(adviceType.theOther) to confirm the code…")
            } else {
                viewerLog("\(self.attemptLog): pairing cancelled on this Mac")
                self.stop(message: "Pairing cancelled on this Mac.")
            }
        }
        if !NSApp.isActive { NSApp.requestUserAttention(.criticalRequest) }
    }

    private func dismissPairingAlert() {
        guard let a = pairingAlert else { return }
        pairingAlert = nil
        a.window.sheetParent?.endSheet(a.window, returnCode: .abort)
    }

    private func showAlert(_ title: String, _ text: String) {
        let a = NSAlert()
        a.messageText = title
        a.informativeText = text
        a.alertStyle = .critical
        // It comes because of what a computer did: no key that was meant for something else may take it away unread.
        let ok = a.addButton(withTitle: "OK")
        ok.keyEquivalent = ""
        Self.turns.ask(self, "alert") { [weak self] in
            guard let self, !self.closing else { return }
            Self.enableLater(ok)
            a.beginSheetModal(for: self.window, completionHandler: nil)
        }
    }

    // MARK: Input

    private func send(_ m: ClientMessage) {
        guard phase == .streaming else { return }
        if m.isInput, secureScreenShown { return }
        if let p = cloud?.permissions, !ManagedPermissions.viewerMaySend(m, p) { return }
        channel?.send(m.encoded)
    }

    /// A message about one stream's picture.
    private func send(_ m: ClientMessage, stream: UInt8) {
        send(stream == 0 ? m : .stream(.data(stream: stream, inner: m.encoded)))
    }

    private func releaseAll() {
        if !secureScreenShown { send(.releaseAll) }
        secure?.forgetHeld()
        for w in windows { w.video.resetPointer() }
        scroll.reset()
        pcInput.forgetHeld()
        keys.reset()
        inputGate.forgetHeld()
        viewerPen.release()
        penDown = false
        lookAtPads()
    }

    // MARK: Pen and game controllers (§3.10, §11)

    func pen(_ p: PenState, onControls: Bool, in w: SessionWindow) -> Bool {
        guard phase == .streaming, panes.stream(of: w.pane) != nil else { return false }
        if p.touches, typing.stop() { typingStopped() }
        let takes = pcInput.caps.contains(.pen) && inputReachesScreen && !onControls && !menuOpen && secure?.movedBy() != false
        let r = viewerPen.pen(p, in: w.pane, takes: takes, at: ProcessInfo.processInfo.systemUptime)
        sendPen(r.send)
        if viewerPen.held, penTimer == nil {
            let t = Timer(timeInterval: 0.25, repeats: true) { [weak self] t in
                guard let self, self.viewerPen.held else { t.invalidate(); self?.penTimer = nil; return }
                self.sendPen(self.viewerPen.tick(at: ProcessInfo.processInfo.systemUptime))
            }
            RunLoop.main.add(t, forMode: .common)
            penTimer = t
        }
        return !r.isMouse
    }

    func penLeft(_ w: SessionWindow) { sendPen(viewerPen.left(w.pane)) }

    private func sendPen(_ states: [SessionPen<ViewerPanes.Pane>.Sent]) {
        for (pane, p) in states {
            // Held-back modifiers apply to its touch as to a click.
            if p.touches != penDown { keys.mouseButton(0, down: p.touches) }
            penDown = p.touches
            // The host ends it with the stream.
            if let stream = panes.stream(of: pane) { send(.pen(p), stream: stream) }
        }
    }

    /// They don't go through the main thread, so what they send doesn't either.
    private func startPads() {
        guard let ch = channel else { return }
        let permissions = cloud?.permissions
        pads.restart { [weak ch] m in
            if let p = permissions, !ManagedPermissions.viewerMaySend(m, p) { return }
            ch?.send(m.encoded)
        }
        lookAtPads()
    }

    /// Controllers play on the other computer while the keyboard types there. Said again twice a second.
    private func lookAtPads() { pads.focus(capturingKeys && inputReachesScreen) }

    /// The keyboard is with one of its windows.
    var isKey: Bool { windows.contains { $0.window.isKeyWindow } }

    /// The pointer goes from one window to the next without a click.
    var sharesPointer: Bool { !panes.single && isKey }

    var capturingKeys: Bool {
        phase == .streaming && isKey && NSApp.isActive && window.attachedSheet == nil && !keyboardReleased && !menuOpen
            && (cloud?.permissions?.control ?? true)  // view-only managed session: keys stay on this Mac
    }

    func sendKey(usage: UInt16, down: Bool, capsLetter: Bool, happened: TimeInterval?) {
        if let secure, !secure.key(usage, down: down, capsLetter: capsLetter, happened: happened) { return }
        if usage == ViewerInput.numLockUsage, pcInput.caps.contains(.locks) {
            if inputGate.key(usage, down: down), pcInput.numLockKey(down: down) { syncLocks() }
            return
        }
        if inputGate.key(usage, down: down) { send(.key(usage: usage, down: down)) }
    }

    func capsLock(_ on: Bool) {
        guard inputReachesScreen else { return }
        if let m = pcInput.locks(capsLock: on) {
            send(m)
        } else {  // an older Glide: a press switches it there too
            sendKey(usage: 0x39, down: true, capsLetter: false, happened: nil)
            sendKey(usage: 0x39, down: false, capsLetter: false, happened: nil)
        }
    }

    func mediaKey(usage: UInt16, down: Bool) -> Bool {
        if stopsTyping(0x20000 + Int(usage), down: down) { return true }
        guard pcInput.caps.contains(.consumer), inputReachesScreen else { return false }
        send(.keyExtra(.consumerKey(usage: usage, down: down)))
        return true
    }

    func shortcut(_ s: ViewerShortcut) {
        // From inside the event tap / key monitor: act after it returns (closing the window stops
        // the capture, and the menu runs its own tracking loop).
        DispatchQueue.main.async { [weak self] in
            guard let self, self.phase != .stopped || s == .disconnect || s == .reconnect else { return }
            viewerLog("shortcut \(ShortcutBindings.label(s)): \(s.title)")
            switch s {
            case .disconnect: self.close()
            case .reconnect: self.reconnect(nil)
            case .toggleFullScreen: self.toggleFullScreen()
            case .releaseKeyboard: self.setKeyboardReleased(true)
            case .stats: self.toggleStats()
            case .mute: self.toggleMute()
            case .getFiles: self.getFiles()
            case .cancelFiles: self.cancelFiles()
            case .refreshPicture: self.refreshPicture()
            case .openMenu: self.showSessionMenu()
            case .nextDisplay: self.stepDisplay(1)
            case .previousDisplay: self.stepDisplay(-1)
            case .relativeMouse: self.toggleRelativeMouse()
            }
        }
    }

    func pointerMoved(x: Float, y: Float, in w: SessionWindow) {
        if let secure, !secure.moved(x: x, y: y, in: w.video.videoRect) { return }
        if inputGate.isOpen, let stream = panes.stream(of: w.pane) { send(.mouseMove(x: x, y: y), stream: stream) }
    }

    /// A drag that began in `w` is at `p` of its video view: it goes on in the window it is over, or on
    /// the display that is beside this one on the other computer (§13).
    func pointerDragged(to p: NSPoint, from w: SessionWindow) -> Bool {
        guard !panes.single else { return false }
        let at = w.window.convertPoint(toScreen: w.video.convert(p, to: nil))
        let number = NSWindow.windowNumber(at: at, belowWindowWithWindowNumber: 0)
        if let over = windows.first(where: { $0 !== w && $0.window.windowNumber == number }), over.video.active {
            let q = over.video.convert(over.window.convertPoint(fromScreen: at), from: nil)
            if over.video.videoRect.contains(q) {
                let n = PointerMath.normalize(q, in: over.video.videoRect, scale: over.window.backingScaleFactor)
                pointerMoved(x: n.x, y: n.y, in: over)
                return true
            }
        }
        guard !w.video.videoRect.contains(p) else { return false }
        let n = PointerMath.position(p, in: w.video.videoRect, scale: w.window.backingScaleFactor)
        guard let to = panes.position(from: w.pane, x: n.x, y: n.y) else { return false }
        if inputReachesScreen, secure?.movedBy() != false { send(.mouseMove(x: Float(to.x), y: Float(to.y)), stream: to.stream) }
        return true
    }

    func pointerMovedBy(dx: Double, dy: Double) {
        guard inputGate.isOpen, secure?.movedBy() != false else { return }
        for m in pcInput.motion(dx: dx, dy: dy) { send(m) }
    }

    func mouseButton(_ button: UInt8, down: Bool) {
        if stopsTyping(0x10000 + Int(button), down: down) { return }
        // Held-back Control/Option/Shift apply to the click (Shift-click, Ctrl-click); the filter
        // also tracks the button so modifiers pressed mid-drag reach the PC at once.
        keys.mouseButton(button, down: down)
        if let secure, !secure.button(button, down: down) { return }
        if inputGate.button(button, down: down) { send(.mouseButton(button: button, down: down)) }
    }

    func scrolled(dx: Double, dy: Double, precise: Bool) {
        guard inputReachesScreen, secure?.movedBy() != false else { return }
        guard let n = scroll.add(dx: dx, dy: dy, precise: precise) else { return }
        if capturingKeys { keys.flushModifiers() }
        send(pcInput.scroll(dx: n.dx, dy: n.dy, precise: precise))
    }

    func clickToCapture() -> Bool {
        guard keyboardReleased, phase == .streaming else { return false }
        setKeyboardReleased(false)
        return true
    }

    // MARK: Window

    func windowResignedKey() {
        typing.forgetHeld()
        DispatchQueue.main.async { [weak self] in  // the next key window isn't known yet
            guard let self else { return }
            self.tellTurns()
            if !self.isKey { self.secure?.keyboard(here: false) }
        }
        guard !panes.single else { return keyboardLeft() }
        // The next key window isn't known yet. Going to another window of this session lets go of nothing.
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.isKey else { return }
            self.keyboardLeft()
        }
    }

    private func keyboardLeft() {
        cursor.keyboard(here: false)
        // Keys and buttons released elsewhere would otherwise stay held on the PC.
        releaseAll()
        setRelativeMouse(false)
    }

    func windowBecameKey(_ w: SessionWindow) {
        if cursor.keyboard(here: true) { recoverCursor() }
        tellTurns()
        for w in windows { w.toast.release() }
        secure?.keyboard(here: true)
        // macOS can choose this window itself, while somebody types on: then its card gets no keys either.
        if !Self.turns.isFree(for: self) { applyOverlay() }
        if panes.front != w.pane {
            panes.focus(w.pane)
            updatePointerLock()
            askForStreams()
            renderControls()
        }
        // Coming back to the session (a click on it, ⌘Tab) ends "keyboard released".
        if keyboardReleased && phase == .streaming { setKeyboardReleased(false) }
        if w.video.active && !secureScreenShown { w.video.applyCursorUnderPointer() }
        lookAtPads()
        clipSync?.look()  // files copied in another app can be pasted there from now on
        keys.startTap()
        // Modifiers already held when the window became key (⌘ still down after ⌘Tab, Shift
        // held while clicking in) produced no event here: send them now.
        if capturingKeys { keys.modifiersHeld() }
        syncLocks()  // Caps Lock may have changed in another app
    }

    @objc private func screenParametersChanged(_ n: Notification) { sendStreamLimitsIfChanged() }

    /// A window moved to another screen, or a limit was changed: ask for what fits now.
    func sendStreamLimitsIfChanged() {
        guard phase == .streaming else { return }
        let fps = maxFps()
        if fps != sentMaxFps || bitrate != sentBitrate {
            let requestedFps = fps == sentMaxFps ? 0 : UInt8(clamping: fps)
            sentMaxFps = fps
            sentBitrate = bitrate
            viewerLog("sending SetMode for up to \(fps) fps at \(bitrate.title)")
            send(.setMode(mode: mode, bitrateKbps: bitrate.kbps, maxFps: requestedFps))
        }
        for w in windows {
            let px = viewSize(of: w)
            if case let .side(id) = w.pane { panes.viewed(id, w: px.w, h: px.h) }
            if let s = w.sentViewSize, s.w == px.w, s.h == px.h {
                if w === main { tellScreen() }
                continue
            }
            guard let stream = panes.stream(of: w.pane) else { continue }  // it is told when it opens
            w.sentViewSize = px
            viewerLog("\(logName(w))view size -> \(px.w)x\(px.h); sending ViewSize")
            if w === main, tellsScreen {
                tellScreen(anyway: true)
                continue
            }
            send(.viewSize(w: UInt16(clamping: px.w), h: UInt16(clamping: px.h)), stream: stream)
        }
    }

    /// Only a host that said it's a PC or a Linux computer can fit its display to this one, and only while no
    /// other display is shown (§13).
    private var tellsScreen: Bool { panes.showsOne && hostSaysType.map { $0 != .mac } ?? false }

    private func tellScreen(anyway: Bool = false) {
        guard tellsScreen, let px = main.sentViewSize else { return }
        let s = main.window.screen ?? NSScreen.main
        // In full screen the window starts below the notch. A screen of the full height would be scaled down.
        var own = screenPixels(s)
        if let s { own.h -= Int((s.safeAreaInsets.top * s.backingScaleFactor).rounded()) }
        let screen = resolution.screen(w: own.w, h: own.h, scale: Double(s?.backingScaleFactor ?? 1))
        guard anyway || screen != sentScreen else { return }
        sentScreen = screen
        send(.viewSizeOnScreen(w: UInt16(clamping: px.w), h: UInt16(clamping: px.h), screen: screen))
    }

    /// The user closes a window: that display's picture ends, and with the last one the session.
    func windowClosing(_ w: SessionWindow) {
        penLeft(w)  // while its stream is still there to say so
        if !closing, panes.close(w.pane) {
            viewerLog("\(logName(w))window closed, other displays continue")
            if case let .side(id) = w.pane { sides[id] = nil } else { mainClosed = true }
            w.closed()
            finish(w)
            panesChanged()
            return
        }
        guard !closing else { return }
        closing = true
        stopWaking()
        cloud?.close(byUser: phase == .streaming)
        drop("window closed", keepLastFrame: false, left: true)
        phase = .stopped
        w.closed()
        ended()
    }

    private func ended() {
        fullScreenJobs = []
        keys.stop()
        pads.stop()
        penTimer?.invalidate()
        penTimer = nil
        NotificationCenter.default.removeObserver(self)
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        Self.turns.forget(self)
        let end = onEnd
        onEnd = nil
        DispatchQueue.main.async { end?() }
    }
}

// MARK: Administrator prompts and lock screen (PROTOCOL.md §10)

extension ViewerSession: SecureSessionOwner {
    func secureSend(_ m: SecureOuter) {
        guard phase == .streaming, offersSecureScreens else { return }
        channel?.send(m.encoded)
    }

    /// For every display: while the PC shows a secure screen, none of its ordinary pictures may be used (§10.5).
    private func setBlocked(_ on: Bool) {
        for w in [main] + sides.values { w.feed?.gate.setBlocked(on) }
        microphone?.setBlocked(on)
        guard on else { return }
        tellTurns()
        if computerAsked, powerAlert != nil {
            // The keys are for the protected screen now. It comes back after that, if it still applies.
            dismissPowerAlert()
            power.notLockedLater()
            askNotLocked()
        }
    }

    /// Whenever a protected screen comes or goes here, and the keyboard. A question on one of its windows is part of it.
    @objc private func tellTurns() {
        let app = NSApplication.shared, key = app.keyWindow
        let has = windows.contains { $0.window === key || $0.window === key?.sheetParent }
        // Once *Continue without it* is offered, it can take any time: nobody else waits for that.
        Self.turns.set(self, shown: secureScreenShown, holds: secure?.offersToContinue != true, keys: app.isActive && key != nil ? has : nil)
    }

    func secureIsSeen(_ v: NSView) -> Bool { windows.first { $0.window === v.window }?.isSeen ?? false }

    /// The pictures that were there may be false ones too.
    private func clearPictures() {
        for w in [main] + sides.values {
            w.video.active = false
            w.video.endStream(keepLastFrame: false)
        }
    }

    func secureBlocked() {
        setBlocked(true)
        channel?.send(ClientMessage.releaseAll.encoded)
        keys.screenChanged()
        pcInput.forgetHeld()
        scroll.reset()
        inputGate.forgetHeld()
        viewerPen.release()
        penDown = false
        clearPictures()
        lookAtPads()
        applyOverlay()
    }

    func secureSetupClosed() { recoverCursor() }

    func secureUnblocked() {
        keys.screenChanged()
        clipSync?.look()  // what was copied until now stays here
        setBlocked(false)
        recoverCursor()
        for w in [main] + sides.values {
            guard let feed = w.feed, let cfg = w.config else { continue }
            feed.decoder.reset(cfg)
            requestKeyframe(for: w)
        }
        lookAtPads()
        applyOverlay()
        syncLocks()
        tellTurns()
    }

    func secureRelease(_ usage: UInt16) { channel?.send(ClientMessage.key(usage: usage, down: false).encoded) }

    func secureChanged() {
        guard phase == .streaming else { return }
        tellTurns()
        if secure?.showsLockScreen == true { power.isLocked() }
        if let state = hostState, let secure {
            let s = secure.sees(state)
            if s != appliedHostState { hostScreenChanged(s) }
        }
        overlay.secureScreen(secure?.card)
        applyOverlay()
        updateTitle()
    }

    /// The window with the protected picture was closed, or the main one is back.
    private func placeSecureView() {
        guard let secure, phase == .streaming, let w = windows.first, w !== secureWindow else { return }
        secureWindow = w
        secure.move(over: w.video)
    }

    /// A click on the status card.
    func cardClicked() { secure?.showSignIn() }

    func secureClickToCapture() -> Bool { clickToCapture() }
    func securePointerSeen(at p: NSPoint?, dragging: Bool) -> Bool { secureWindow?.pointerSeen(at: p, dragging: dragging) ?? false }
    func secureIsOverControls(_ p: NSPoint) -> Bool { secureWindow?.isOverControls(p) ?? false }
}
