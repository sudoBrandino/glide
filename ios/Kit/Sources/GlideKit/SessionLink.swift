import CoreGraphics
import CryptoKit
import Foundation
import GlideCore
import Network

/// The video decoder of one connection. The app's is the Mac app's `VideoDecoder`.
public protocol LinkVideo: AnyObject {
    func reset(codec: Codec)
    /// May make the caller wait a moment while it is busy, but never for long (`VideoBacklog`).
    func decode(_ annexB: Data, keyframe: Bool, _ arrival: FrameArrival)
    /// It left pictures out, has caught up, and the whole picture it asked for hasn't come.
    var needsKeyframe: Bool { get }
    /// `VideoBacklog.mayWait`: false while other displays come through the same connection.
    var mayWait: Bool { get set }
    func invalidate()
}

/// The sound player of one connection. The app's is the Mac app's `SoundPlayer`.
public protocol LinkSound: AnyObject {
    var offered: Bool { get }
    /// It really can: only then a host hears of it.
    var playsOpus: Bool { get }
    func caps(_ c: SoundCaps)
    /// After each Pong: the codec to ask the host for, if that changes (PROTOCOL.md §3.2).
    func codec(rttMs: Double) -> AudioCodec?
    func config(_ c: AudioConfig)
    func frame(seq: UInt32, captureUs: UInt64, data: Data)
    func setMuted(_ on: Bool)
    func update()
    /// Only play while the app owns the device's audio session.
    func setOutputEnabled(_ on: Bool)
    func end()
}

/// A Mac shows the code, too, and the user compares them; a PC and a Linux computer ask for it.
public struct PairingPrompt: Identifiable, Equatable, Sendable {
    public let id = UUID()
    public var code: String
    public var theirs: String
    public var ours: String
    /// Confirmed here; the other computer hasn't answered yet.
    public var waiting = false
}

/// Before something happens on the other computer (PROTOCOL.md §12). `SessionLink.confirmPower` is a yes, `declinePower` a no.
public struct PowerPrompt: Equatable, Sendable {
    public var question: PowerQuestion
    public var chosen: HostPower.Chosen
    /// It comes because of what the computer said: a tap or key that was meant for that computer must not say yes.
    public var byComputer = false
}

/// All that the screen shows about a session.
public struct LinkState: Equatable, Sendable {
    public enum Phase: Equatable, Sendable { case idle, connecting, handshaking, pairing, authenticating, streaming, paused, stopped }
    public var phase = Phase.idle
    public fileprivate(set) var hasVisibleWindow = true
    public var overlay = ViewerSessionOverlay()
    /// The name the user gave it, and what it calls itself.
    public var label = ""
    public var hostName = ""
    public var host = HostType.unknown
    public var video: VideoConfig?
    public var displays: ViewerDisplays?
    public var ipadDisplay: IPadDisplayChoice?
    public var matchResult: DisplayMatch.Result?
    public var shownDisplay: DisplayDescriptor? { displays.flatMap { d in d.list.first { $0.id == d.streamed } } }
    public var fittedWorkspace: DisplayDescriptor? {
        otherDisplays.first { $0.isGlideVirtual && $0.offersMatch && extra(showing: $0.id) == nil }
    }
    /// How many displays the other computer sends beside the first one; 0 = it can't.
    public var streamCapsMax: UInt8 = 0
    /// Those that are open (`SessionLink.openExtraDisplay`).
    public var extras: [ExtraDisplay] = []
    public var pairing: PairingPrompt?
    /// The host's key isn't the one it was paired with.
    public var keyChanged = false
    /// Why there is no session. Stays through the attempts that follow, until one works.
    public var trouble: Trouble?
    /// iOS keeps the app from the local network: only the user can change that, in Settings.
    public var localNetworkOff = false
    public var inputReaches = true
    /// The other computer shows its desktop and takes typed text: the clipboard could be typed there.
    public var typesClipboard: Bool { phase == .streaming && inputReaches && atDesktop && caps.contains(.text) }
    var atDesktop = true
    /// The other computer is locked and takes the password from here.
    public var unlocksHere = false
    public var caps: InputCaps = []
    /// The Pencil can be a pen there, with pressure and tilt.
    public var takesPen: Bool { phase == .streaming && inputReaches && caps.contains(.pen) }
    /// The other computer's `PadCaps`: whether it takes game controllers. nil when it hasn't said.
    public var padCaps: PadMessage?
    /// What is pressed on a game controller goes there now.
    public var padsActive = false
    /// Paste and Copy: the host takes the clipboard only when asked (`ClipboardSwitch`).
    public var clipboard = false
    /// A lock screen may take keys for a password, but it isn't the desktop we meant to copy or paste in.
    public var canShareClipboard: Bool { phase == .streaming && clipboard && inputReaches && atDesktop }
    /// Pictures, too.
    public var clipboardImages = false
    /// The most that it takes at once.
    public var clipboardMaxBytes = 0
    /// What can be done with files, and what is on its way; nil when the other computer has nothing to do with files.
    public var files: ViewerFiles.State?
    public var soundOffered = false
    public var muted = false
    /// Power commands and the privacy screen; nil when the other computer offers neither.
    public var power: PowerMenu?
    /// A question comes before its screen is hidden ("…").
    public var asksToHide = false
    /// To ask now. It goes away by itself when it doesn't apply any more.
    public var asks: PowerPrompt?
    /// "Connection unsteady…" while the host doesn't answer.
    public var silence: String?
    /// "The Mac is showing its lock screen. Unlock it here…"
    public var screenWords: String?
    /// "Studio PC hasn't sent a picture yet…", from a few seconds after the start until one comes.
    public var noPicture: String?
    public var hasStreamed = false
    /// A lock screen or an administrator's question is there: what is typed now is probably a password.
    public var asksForPassword: Bool { unlocksHere || screenWords != nil }

    public init() {}

    public var name: String { hostName.isEmpty ? label : hostName }
}

/// The likely cause, as far as this device can tell.
public enum Trouble: Equatable, Sendable {
    /// Nothing answers at all.
    case silent
    /// The computer is there and refuses.
    case refused
    /// The computer takes the connection, but its Glide says nothing.
    case mute
    /// The other side ended a session.
    case closed
    /// This device has no network.
    case offline
    /// The person sent it to sleep, signed out, or switched it off: nothing is tried again. Or it restarts: that goes on
    /// until it is back, or `stopped`.
    case ended(HostPower.Ended)
    /// iOS keeps the app from the local network.
    case keptOut
    /// The key isn't the one it was paired with. The text has both.
    case otherKey(String)
    /// Glide answered, but someone must start pairing there.
    case pairingClosed
    /// The user said that the digits differ.
    case otherDigits
    /// Nothing answers at its address, and why the meeting point didn't help either.
    case away(AwayNoCall)
    case other(String)
}

/// One session with one computer: connecting, pairing, the stream, reconnecting (PROTOCOL.md §1–3). It has no
/// interface and no thread of its own: everything runs on `queue`, and the callbacks come there. Every
/// public method may be called from any thread.
public final class SessionLink: @unchecked Sendable {
    public struct Setup {
        public var target: ViewerTarget
        /// The service tapped in Nearby, when reusing an address saved without a port.
        public var announcedPort: UInt16?
        public var connectionID: String?
        public var label: String
        public var identity: Curve25519.KeyAgreement.PrivateKey
        var signer = SessionSigner.viewer
        /// The name the other computer lists this device by.
        public var deviceName: String
        public var words: DeviceWords
        /// What is known about the other computer.
        public var host: HostType
        public var resolution: StreamResolution = .display
        public var maxFps: Int
        public var muted: Bool
        public var isPad = false
        public var udp: Bool
        /// The networks this device is in.
        public var networks: @Sendable () -> [WakeNetwork] = { Wake.networks() }
        /// Unlike uptime this includes time the device spent asleep.
        var continuousNow: @Sendable () -> ContinuousClock.Instant = { .now }
        /// How long it waits for a computer that restarts.
        public var restartLimit = Wake.restartLimit
        /// Makes the connection to a meeting point.
        public var sockets: CloudWebSocketFactory = AwayLine.sockets
        /// Where files that arrive go (`ReceivedFiles`).
        public var downloads = FileManager.default.temporaryDirectory.appendingPathComponent("glide-received", isDirectory: true)

        public init(target: ViewerTarget, connectionID: String? = nil, label: String, identity: Curve25519.KeyAgreement.PrivateKey, deviceName: String,
                    words: DeviceWords, host: HostType = .unknown, maxFps: Int = 60, muted: Bool = false, udp: Bool = true) {
            self.target = target
            self.connectionID = connectionID
            self.label = label
            self.identity = identity
            self.deviceName = deviceName
            self.words = words
            self.host = host
            self.maxFps = maxFps
            self.muted = muted
            self.udp = udp
        }
    }

    public enum Cursor: Equatable, Sendable {
        /// 32-bit BGRA, premultiplied.
        case shape(w: Int, h: Int, hotX: Int, hotY: Int, bgra: Data)
        /// The usual arrow.
        case standard
        case visible(Bool)
    }

    public let queue = DispatchQueue(label: "glide.link", qos: .userInteractive)
    private let setup: Setup
    private let store: ComputerStore

    // Set these before `start`. They are called on `queue`.
    public var onState: @Sendable (LinkState) -> Void = { _ in }
    /// A short message over the picture, and for how many seconds.
    public var onNotice: @Sendable (String, TimeInterval) -> Void = { _, _ in }
    public var onCursor: @Sendable (Cursor) -> Void = { _ in }
    /// Where the other computer says its pointer is, 0...1 of the picture.
    public var onHostPointer: @Sendable (CGPoint) -> Void = { _ in }
    /// A drag that began in the window of another display goes on here, 0...1 of the picture.
    public var onDragged: @Sendable (CGPoint) -> Void = { _ in }
    public var onStats: @Sendable (SessionStats) -> Void = { _ in }
    /// What to do with the picture that is shown now, or was taken before (`PictureRule`), and the key of the computer
    /// that it is from.
    public var onPicture: @Sendable (PictureRule.Step, _ hostKey: Data) -> Void = { _, _ in }
    /// The strong and the weak motor of a game controller, until the next call.
    public var onPadRumble: @Sendable (ViewerPads.ID, _ strong: UInt16, _ weak: UInt16) -> Void = { _, _, _ in }
    /// The files and folders that a transfer brought. They are complete and checked.
    public var onReceived: @Sendable ([URL]) -> Void = { _ in }
    public var log: @Sendable (String) -> Void = { _ in }
    /// A decoder for a new connection. It calls `failed` when it needs a whole new picture.
    public var makeVideo: @Sendable (_ failed: @escaping @Sendable (String) -> Void) -> LinkVideo? = { _ in nil }
    public var makeSound: @Sendable (_ muted: Bool) -> LinkSound? = { _ in nil }

    // On `queue`:
    private var state = LinkState()
    private var generation = 0
    private var channel: SecureChannel?
    private var video: LinkVideo?
    private var sound: LinkSound?
    private var udp: UdpViewer?
    private var videoOnUdp = false
    private var pending: SecureChannel.ViewerConnected?
    /// Another window may change this address while a pairing question is open.
    private var pinAtHandshake: Data?
    private enum PairingChange: Error { case pinChanged }
    /// The key that the other side proved in this connection.
    private var hostKey: Data?
    private var pictureRule = PictureRule()
    /// Looks for the port of an address without one.
    private var portFinder: PortFinder?
    /// The port of this connection.
    private var dialedPort: UInt16?
    private var pairAgain = false
    /// Other ways to the computer, tried beside its address (`DirectWay`).
    private var race: WayRace?
    /// The address failed while those still run: how to report it if they fail too.
    private var addressFailure: (() -> Void)?
    /// The way of this connection, if it isn't the address.
    private var way: DirectWay.Way?
    /// Ways that led nowhere from the present network.
    private var noWay: Set<String> = []
    /// A way proved the key and the session then failed: from now on only the address.
    private var addressOnly = false
    /// The session that a direct one takes over from. The host ends it when the new one is accepted.
    private var before: SecureChannel?
    /// The call through a meeting point, beside the attempts at its addresses.
    private var awayTry: AwayTry?
    private var awayRests = AwayRests()
    /// The way of this connection, if that call came about. It lives until its call is over.
    private var carrier: AwayCarrier?
    /// This device's own server was offered in this connection: once is enough (§3.9).
    private var offeredServer = false
    /// Wait for the host's answer. Writing the new address sooner invalidates the proof's pairing snapshot.
    private var knownHost: (key: Data, port: UInt16?)?
    /// ClientHello was sent: only now may the host send anything but the answer to the pairing.
    private var helloSent = false
    private var backoff = ReconnectBackoff()
    private var retry: DispatchWorkItem?
    private var deadline: DispatchWorkItem?
    private var ticker: DispatchSourceTimer?
    private var pinger: DispatchSourceTimer?
    private var pingCount = 0
    private var silence = SilenceClock()
    private var probeAt: TimeInterval?
    private var streamStart = 0.0
    private var gotPicture = false
    private var rttMs: Double?
    /// The session's own window is on the screen.
    private var visible = true
    /// Any of its windows is.
    private var anyVisible: Bool { visible || streams.areShown }
    private var online = true
    private var leaving: DispatchWorkItem?
    private var backgroundUntil: ContinuousClock.Instant?
    private var over = false
    private var gate = HostInputGate()
    private var typing = ClipboardTyping()
    private var input = ViewerInput()
    private var scroll = ScrollAccumulator()
    private var pen = SessionPen<ViewerPanes.Pane>()
    private var penTimer: DispatchSourceTimer?
    private var pads = ViewerPads(on: true)
    private var padTimer: DispatchSourceTimer?
    /// What the app said last (`setPadsActive`).
    private var padsWanted = false
    private var size: PictureSize
    private var windowSize: DisplayMatch.Size?
    private var windowSettling: DispatchWorkItem?
    private var matchToken: UInt32 = 0
    private var matchRequest: DisplayMatch?
    private var releaseToken: UInt32?
    private var matchTimeout: DispatchWorkItem?
    private var previousDisplay: UInt32?
    private var sentSize: (w: Int, h: Int)?
    private var savingPower = false
    private var maxFps: UInt8 { UInt8(clamping: savingPower ? min(setup.maxFps, 30) : setup.maxFps) }
    private var sentMaxFps: UInt8 = 0
    private var cursors = ViewerCursorCache()
    private var lastKeyframeRequest = -Double.infinity
    /// The displays beside the main one (§13).
    private let streams: LinkStreams
    /// The display from last time was asked for: the host still says that it sends another one.
    private var restoring: UInt32?
    private let extraLock = NSLock()
    private var lastExtra = 0
    private var clipOffer: ViewerClipboard.Offer?
    private var clipOn = false
    private var clipSeq: UInt32 = 0
    private var clipOff: DispatchWorkItem?
    private var pasteKeys: DispatchWorkItem?
    private enum ClipboardAction {
        case waitingToCopy(UInt64, @Sendable (ClipboardCopyResult) -> Void)
        case copy(@Sendable (ClipboardCopyResult) -> Void)
        case paste(@Sendable (Bool) -> Void)
    }
    private var clipboardAction: ClipboardAction?
    /// The transfers of this connection.
    private var files: ViewerFiles?
    /// Those that a lost connection cut short, until it is back (§6.9).
    private let keptFiles = KeptTransfers()
    private var filesLook: DispatchWorkItem?
    /// The sheet with the other computer's folders, while it is open. Used on the main thread only.
    private var browser: FileBrowser?
    private var power: HostPower
    /// It restarts because the person wanted that: how long to wait for it.
    private var backBy: ContinuousClock.Instant?
    private var meter = SessionMeter()
    private var sessionLog = SessionLog()
    private var lastSample = SessionCounters()

    /// How long a session stays connected without being on the screen.
    public static let keptInBackground = 20.0

    public init(_ setup: Setup, store: ComputerStore, screen: CGSize) {
        self.setup = setup
        self.store = store
        size = PictureSize(pixels: screen, resolution: setup.resolution)
        streams = LinkStreams(queue: queue, resolution: setup.resolution)
        power = HostPower(device: setup.words.device, canWake: false)
        state.label = setup.label
        state.host = setup.host
        state.muted = setup.muted
        streams.mainSize = { [weak self] in self?.size.request ?? (0, 0) }
        streams.onChange = { [weak self] in self?.extrasChanged() }
        streams.onMainCursor = { [weak self] in self?.onCursor($0) }
        streams.onMainDragged = { [weak self] in self?.onDragged($0) }
        streams.onUnplugged = { [weak self] in self?.say("“\($0)” went away.") }
        streams.log = { [weak self] in self?.log($0) }
        keptFiles.onOver = { [weak self] _ in
            self?.queue.async { [weak self] in if let self, !self.over { self.say(FileWords.interrupted) } }
        }
    }

    deinit {
        awayTry?.start?.cancel()
        awayTry?.call?.cancel()
        carrier?.close()
    }

    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
    private func publish() {
        state.hasVisibleWindow = anyVisible
        onState(state)
    }
    private func say(_ text: String, seconds: TimeInterval = 4) { onNotice(text, seconds) }
    private func after(_ s: TimeInterval, _ body: @escaping () -> Void) -> DispatchWorkItem {
        let w = DispatchWorkItem(block: body)
        queue.asyncAfter(deadline: .now() + s, execute: w)
        return w
    }

    // MARK: From the app

    public func start() { queue.async { self.state.overlay.freshStart(); self.connect() } }

    /// The user closed the session.
    public func close() {
        queue.async {
            self.over = true
            self.drop("closed here", left: true)
            self.endExtras()
            self.state.phase = .stopped
        }
    }

    /// "Reconnect".
    public func reconnect() {
        queue.async {
            guard !self.over else { return }
            self.drop("reconnecting")
            self.backoff.reset()
            self.awayRests = AwayRests()
            // It is asked for again: why it was over says nothing about this attempt. One that restarts is still waited for.
            if self.backBy == nil, case .ended = self.state.trouble { self.state.trouble = nil }
            self.connect(manual: true)
        }
    }

    /// An existing session may still work, even when the default route went away.
    public func networkChanged(online: Bool) {
        queue.async {
            guard !self.over else { return }
            self.online = online
            self.resetRoutes()
            guard self.anyVisible else { return }
            guard online else {
                if self.retry != nil { self.waitForNetwork() }
                return
            }
            switch self.state.phase {
            case .idle where self.retry != nil || self.state.trouble == .offline:
                self.connect()
            case .connecting, .handshaking:
                // Give an attempt already making progress a chance to finish. Several path
                // reports in a row can retire the same generation only once.
                let gen = self.generation
                _ = self.after(0.25) { [weak self] in
                    guard let self, gen == self.generation, self.online, self.anyVisible,
                          self.state.phase == .connecting || self.state.phase == .handshaking else { return }
                    self.drop("network changed")
                    self.connect()
                }
            case .streaming: self.checkStream()
            default: break  // in particular, keep the pairing prompt and respect a final stop
            }
        }
    }

    private func resetRoutes() {
        cancelStreamCheck()
        noWay = []
        addressOnly = false
        awayRests = AwayRests()
        backoff.reset()
    }

    /// An answer to an old prompt must never confirm a new attempt.
    public func confirmPairing(_ ok: Bool, for prompt: PairingPrompt) {
        queue.async {
            guard self.visible, self.state.phase == .pairing, let p = self.state.pairing, p.id == prompt.id, !p.waiting else { return }
            guard ok else { self.stop("Pairing cancelled on this \(self.setup.words.device).", .otherDigits, last: .pairConfirm(false)); return }
            guard let saved = try? self.store.load(), saved.pinnedKey(for: self.setup.target) == self.pinAtHandshake else {
                return self.stop("The pairing couldn't be saved. Check the saved computer and try again.", last: .pairConfirm(false))
            }
            self.channel?.send(ClientMessage.pairConfirm(true).encoded)
            self.state.pairing?.waiting = true
            self.publish()
        }
    }

    /// Forgets the pinned key and pairs again. Only the user may ask for that.
    public func pairAnew() {
        queue.async {
            guard !self.over, self.visible, self.state.phase == .stopped, case .otherKey = self.state.trouble,
                  let pin = self.pinAtHandshake else { return }
            if self.store.update({ saved in
                guard saved.pinnedKey(for: self.setup.target) == pin else { throw PairingChange.pinChanged }
                saved.forget(self.setup.target)
            }) != nil {
                return self.stop("The saved key couldn't be removed. Check the saved computer and try again.")
            }
            self.drop("pairing again", left: true)
            self.endExtras()
            self.state.keyChanged = false
            self.state.trouble = nil
            self.connect()
        }
    }

    /// `extra`: the window of another display that it was done in (`openExtraDisplay`); nil = the session's own.
    public func send(_ i: LinkInput, in extra: Int? = nil) {
        queue.async { if !self.stopsTyping(i) { self.apply(i, in: extra.map { .side($0) } ?? .main) } }
    }

    public func setMuted(_ on: Bool) { queue.async { self.mute(on) } }

    private func mute(_ on: Bool) {
        guard state.muted != on else { return }
        state.muted = on
        sound?.setMuted(on)
        write(.audioEnable(!on))
        publish()
    }

    public func setSoundOutput(_ action: SharedAudio.Output) {
        queue.async {
            switch action {
            case .play:
                guard self.anyVisible, self.state.phase == .streaming, self.state.soundOffered, !self.state.muted else { return }
                self.sound?.setOutputEnabled(true)
            case .pause:
                self.sound?.setOutputEnabled(false)
            case .mute:
                self.sound?.setOutputEnabled(false)
                guard !self.over, !self.state.muted else { return }
                self.mute(true)
                self.say("Sound muted. Choose More → Sound on to listen again.")
            }
        }
    }

    public func selectDisplay(_ id: UInt32) {
        queue.async { [self] in
            guard let displays = state.displays else { return }
            if id != displays.streamed, state.ipadDisplay != nil { chooseFit(.whole) }
            write(.selectDisplay(id: id))
        }
    }

    /// The safe window without the keyboard. A monitor takes the picture away (nil).
    public func setIPadWindow(_ points: CGSize?) {
        queue.async { [self] in
            guard setup.isPad else { return }
            let next = points.flatMap(PictureSize.matchWindow)
            guard next != windowSize else { return }
            windowSize = next
            windowSettling?.cancel()
            windowSettling = nil
            guard points != nil else { stopMatching(); publish(); return }
            windowSettling = after(0.8) { [weak self] in
                guard let self else { return }
                self.windowSettling = nil
                if self.windowSize == nil { self.stopMatching() } else { self.followWindow() }
                self.publish()
            }
        }
    }

    /// The menu captured a particular display. A hot plug while it was open shouldn't
    /// authorize a different screen or take another window's display away from it.
    public func chooseIPadDisplay(_ choice: IPadDisplayChoice?, on display: DisplayDescriptor? = nil) {
        queue.async { [self] in
            guard setup.isPad, state.phase == .streaming, state.host == .mac else { return }
            if let choice, choice != .whole {
                guard let display, choice.applies(to: display), state.inputReaches, state.atDesktop,
                      let current = state.displays?.list.first(where: { $0.id == display.id }),
                      current.identity == display.identity, choice.applies(to: current),
                      current.id == state.displays?.streamed || current == state.fittedWorkspace else {
                    say("That display isn’t available. Choose a display again.")
                    return
                }
                // Selecting the checked item again should only reset local zoom.
                // Releasing and rematching would flash the same physical screen twice.
                if state.ipadDisplay == choice, restoring == current.id ||
                    (matchRequest?.display == current.id && state.matchResult != .unavailable) { return }
                chooseFit(choice)
                if current.id != state.displays?.streamed {
                    previousDisplay = state.displays?.selected
                    restoring = current.id
                    write(.selectDisplay(id: current.id))
                    return
                }
            } else { chooseFit(choice) }
            followWindow()
            tellSize()
            publish()
        }
    }

    public func refreshPicture() { queue.async { if self.state.phase == .streaming { self.requestKeyframe(); self.streams.refresh() } } }

    /// The zoom, or the screen the picture is on, changed.
    public func setZoom(_ z: CGFloat) { queue.async { self.size.setZoom(z, now: self.now); self.tellSize() } }
    public func setScreen(_ pixels: CGSize) { queue.async { self.size.setScreen(pixels); self.tellSize() } }

    /// Slow the stream at the source, before it costs bandwidth, decoding and display work on this device.
    public func setSavingPower(_ on: Bool) {
        queue.async {
            self.savingPower = on
            self.tellFrameRate()
        }
    }

    /// The app left the screen: the connection stays for a while, without a picture.
    public func enterBackground() {
        queue.async { [self] in
            guard !self.over, self.visible else { return }
            self.visible = false
            self.stopClipboard()
            if self.typing.stop() { self.typingStopped() }
            self.windowLeft()
            if self.state.phase == .streaming, let v = self.state.video { self.video?.reset(codec: v.codec) }
            // Others are still looked at: only this picture stops.
            if self.streams.areShown {
                // Closing the main stream also releases its mode on the Mac. Preserve
                // the choice for when it comes back beside the other windows.
                self.stopMatching()
                self.streams.showMain(false)
            }
        }
    }

    /// One of the session's windows left the screen.
    private func windowLeft() {
        guard backgroundUntil == nil else { return }
        apply(.releaseAll)
        guard !anyVisible else { return }
        padsWanted = false
        lookAtPads()
        backgroundUntil = setup.continuousNow() + .seconds(Self.keptInBackground)
        publish()
        cancelStreamCheck()
        // Keep an open session or a pairing prompt, but don't dial or count down off screen.
        if state.phase == .idle || state.phase == .connecting || state.phase == .handshaking || state.phase == .authenticating { return leave() }
        leaving?.cancel()
        leaving = after(Self.keptInBackground) { [weak self] in self?.leave() }
    }

    /// iOS is about to stop the app. `done` is called when the other side knows.
    public func leaveNow(_ done: @escaping @Sendable () -> Void) { queue.async { self.leave(); _ = self.after(0.4, done) } }

    private func leave() {
        leaving?.cancel()
        leaving = nil
        guard !anyVisible, !over, state.phase != .stopped, state.phase != .paused else { return }
        if state.phase == .streaming, let e = power.ended(now: now) {
            guard e == .restarting else { return stayAway(e) }
            waitForRestart()
        }
        drop("in the background")
        state.phase = .paused
        state.overlay.busy(title: SessionCardText.connecting(state.label))
        publish()
    }

    public func enterForeground() {
        queue.async {
            guard !self.over, !self.visible else { return }
            self.showWindow {
                self.visible = true
                self.streams.showMain(true)
            }
            self.followWindow()
            if self.state.phase == .streaming { self.requestKeyframe() }
        }
    }

    private func showWindow(_ show: () -> Void) {
        guard !anyVisible else { return show() }
        // The dispatch timer may not have run while the device was asleep. Retire the old
        // connection before asking it for a picture or reopening any of its displays.
        if let end = backgroundUntil, setup.continuousNow() >= end { leave() }
        backgroundUntil = nil
        leaving?.cancel()
        leaving = nil
        show()
        guard anyVisible else { return }
        if !state.hasVisibleWindow { publish() }
        resetRoutes()
        if state.phase == .streaming, online { checkStream() }
        tellFrameRate()
        guard state.phase == .paused || state.phase == .idle else { return }
        connect()
    }

    // MARK: Other displays at the same time (§13)

    /// Shows one more display of `LinkState.otherDisplays`, in a window of `pixels`. The result is its number for everything
    /// below, and in `LinkState.extras`; `output.onEnd` is called once when it is over, also when it can't be opened. It
    /// stays through a lost connection. Nothing is sent for other displays before this.
    @discardableResult
    public func openExtraDisplay(_ display: UInt32, pixels: CGSize, _ output: ExtraOutput) -> Int {
        let id = extraLock.withLock { lastExtra += 1; return lastExtra }
        queue.async {
            guard !self.over, self.state.phase == .streaming else { return output.onEnd(.refused) }
            self.streams.open(display, as: id, pixels: pixels, output)
        }
        return id
    }

    public func closeExtraDisplay(_ id: Int) {
        queue.async {
            self.sendPen(self.pen.left(.side(id)))  // while its stream is still there to say so
            self.streams.close(id)
        }
    }

    /// The window that is used now; nil = the session's own. The other computer sends that display first when it gets tight.
    public func focusStream(_ id: Int?) { queue.async { self.streams.focus(id) } }

    /// Its window, or the zoom in it, changed.
    public func resizeExtraDisplay(_ id: Int, pixels: CGSize) { queue.async { self.streams.setPixels(id, pixels) } }
    public func zoomExtraDisplay(_ id: Int, _ z: CGFloat) { queue.async { self.streams.setZoom(id, z) } }

    /// Its window left the screen, or is back. Meanwhile the other computer sends nothing for it.
    public func showExtraDisplay(_ id: Int, _ on: Bool) {
        queue.async {
            guard !self.over, self.streams.has(id), self.streams.isShown(id) != on else { return }
            if on { return self.showWindow { self.streams.show(id, true) } }
            self.sendPen(self.pen.left(.side(id)))
            self.streams.show(id, false)
            self.windowLeft()
        }
    }

    private func extrasChanged() {
        // With several displays none holds up the connection.
        video?.mayWait = streams.isEmpty
        let changed = takeExtras()
        // The host can unplug the last visible screen without a local window callback.
        if !over, !anyVisible, backgroundUntil == nil { windowLeft() }
        else if changed { publish() }
    }

    private func endExtras() {
        streams.end()
        takeExtras()
    }

    /// Whether anything is new.
    @discardableResult
    private func takeExtras() -> Bool {
        let all = streams.list
        guard state.extras != all || state.streamCapsMax != streams.max else { return false }
        (state.extras, state.streamCapsMax) = (all, streams.max)
        return true
    }

    // MARK: Power and the privacy screen (§12)

    /// Asks first where something can get lost or go wrong (`LinkState.asks`), else it is sent at once.
    public func choosePower(_ a: PowerAction) { queue.async { self.ask(self.power.chosen(a, on: self.state.name, self.state.host)) } }

    /// Hides the other computer's own screens, or shows them again.
    public func chooseHiding() { queue.async { self.ask(self.power.choseHiding(on: self.state.name)) } }

    /// Yes. Nothing happens if that connection is over: the question was about it.
    public func confirmPower(_ chosen: HostPower.Chosen) {
        queue.async {
            if let m = self.power.confirmed(chosen) { self.write(m) }
            self.answered(chosen)
        }
    }

    /// No.
    public func declinePower(_ chosen: HostPower.Chosen) { queue.async { self.answered(chosen) } }

    private func ask(_ c: (question: PowerQuestion?, chosen: HostPower.Chosen)) {
        guard state.phase == .streaming, state.asks?.byComputer != false else { return }
        guard let q = c.question else {
            if let m = power.confirmed(c.chosen) { write(m) }
            return
        }
        // The computer's own question hasn't been seen yet if this could be chosen: it comes after this one.
        if state.asks != nil { power.notLockedLater() }
        state.asks = PowerPrompt(question: q, chosen: c.chosen)
        publish()
    }

    private func answered(_ chosen: HostPower.Chosen) {
        guard state.asks?.chosen == chosen else { return }
        state.asks = nil
        askNotLocked()
        publish()
    }

    /// The computer says that it isn't locked. That waits while another question is there.
    private func askNotLocked() {
        guard state.phase == .streaming, state.asks == nil, power.saysNotLocked, let c = power.notLockedNow(on: state.name), let q = c.question else { return }
        state.asks = PowerPrompt(question: q, chosen: c.chosen, byComputer: true)
    }

    /// What the computer said before about that is out of date.
    private func forgetNotLocked() { if state.asks?.byComputer == true { state.asks = nil } }

    private func powerChanged() {
        state.power = power.menu
        state.asksToHide = power.menu?.hidden != nil && power.choseHiding(on: state.name).question != nil
        publish()
    }

    private func waitForRestart() {
        backBy = setup.continuousNow() + .seconds(setup.restartLimit)
        state.trouble = .ended(.restarting)
    }

    /// It is off or asleep because the person wanted that: no more attempts until they do.
    private func stayAway(_ e: HostPower.Ended) { stop(e.line(state.name, wakes: false), .ended(e)) }

    // MARK: Clipboard (PROTOCOL.md §5): only when the user asks

    /// Both actions use the same remote clipboard. Even a short text paste owns it until the keys go out.
    private var availableClipboard: ViewerClipboard.Offer? {
        guard visible, state.canShareClipboard, clipboardAction == nil, !typing.isOn else { return nil }
        return clipOffer
    }

    /// Puts it on the other computer's clipboard and presses its paste keys.
    public func paste(_ what: ClipboardPayload, done: @escaping @Sendable (Bool) -> Void = { _ in }) {
        queue.async {
            guard let offer = self.availableClipboard, let channel = self.channel else { done(false); return }
            let message: ClipboardData
            switch what.message(seq: self.clipSeq + 1, offer) {
            case let .failure(no):
                if let why = no.why { self.say(why) }
                done(false)
                return
            case let .success(m): message = m
            }
            self.clipboardAction = .paste(done)
            self.clipboard(on: true)
            self.clipSeq += 1
            self.write(.clipboard(message))
            self.pasteWhenSent(through: channel.outbound.total, picture: message.png != nil, until: self.now + 20)
        }
    }

    public func paste(_ text: String, done: @escaping @Sendable (Bool) -> Void = { _ in }) { paste(ClipboardPayload(text: text), done: done) }

    /// Wait for this message, including long text, but not for later traffic such as a file transfer.
    private func pasteWhenSent(through bytes: Int, picture: Bool, until end: TimeInterval) {
        guard let channel else { stopClipboard(); return }
        if bytes - channel.bytesProcessedTotal + channel.socketUnackedBytes > 16 * 1024 {
            guard now < end else {
                say("The clipboard took too long to send. Nothing was pasted.")
                stopClipboard()
                return
            }
            pasteKeys = after(0.05) { self.pasteWhenSent(through: bytes, picture: picture, until: end) }
            return
        }
        // The host still has to apply the clipboard, and unpack a picture.
        pasteKeys = after(picture ? 0.5 : 0.25) {
            guard case let .paste(done) = self.clipboardAction else { return }
            self.pasteKeys = nil
            self.chord(Key.v)
            self.clipboardAction = nil
            // Leave time for the app there to read it. Another action cancels this timer.
            self.clipOff = self.after(1.5) { [weak self] in self?.clipboard(on: false) }
            done(true)
        }
    }

    /// Presses the other computer's copy keys and waits for what that puts on its clipboard. Empty = nothing came.
    public func copy(done: @escaping @Sendable (ClipboardCopyResult) -> Void) {
        queue.async {
            guard let offer = self.availableClipboard else { done(ClipboardCopyResult()); return }
            // Drain replies already in flight on this connection. The host echoes the ping
            // after it reads the switch. Only that echo can trigger this copy's keys.
            let ping = hostTimeMicros()
            self.clipboardAction = .waitingToCopy(ping, done)
            self.clipboard(on: true)
            self.write(.ping(clientTimeUs: ping))
            // A picture has to be packed there, and is larger.
            self.clipOff = self.after(offer.formats & ClipboardData.capsPNG != 0 ? 4.1 : 2.1) { self.stopClipboard() }
        }
    }

    private func stopClipboard(copied: ClipboardData? = nil) {
        pasteKeys?.cancel()
        pasteKeys = nil
        clipboard(on: false)
        let action = clipboardAction
        clipboardAction = nil
        switch action {
        case let .waitingToCopy(_, done): done(ClipboardCopyResult())
        case let .copy(done): done(copied.map(ClipboardCopyResult.init) ?? ClipboardCopyResult())
        case let .paste(done): done(false)
        case nil: break
        }
    }

    // MARK: Typing the clipboard (§3.6)

    /// Types it there as if by hand, for a field that takes no paste. Any key or touch on the picture stops it.
    public func type(_ text: ClipboardTyping.Text) {
        queue.async {
            guard self.visible, self.state.typesClipboard, self.clipboardAction == nil, !self.typing.isOn else { return }
            self.typing.start(text, window: 0, connection: self.generation, at: ProcessInfo.processInfo.systemUptime)
            self.say(ClipboardTyping.started)
            self.typeOn()
        }
    }

    private func typeOn() {
        let streaming = state.phase == .streaming
        switch typing.step(.init(window: anyVisible ? 0 : nil, takes: state.typesClipboard, connection: streaming ? generation : nil, host: state.host), at: ProcessInfo.processInfo.systemUptime) {
        case .wait: break
        case let .send(m):
            for m in m { if case .releaseAll = m { apply(.releaseAll) } else { write(m) } }
        case .stopped: typingStopped()
        }
        if typing.isOn { _ = after(ClipboardTyping.pace) { [weak self] in self?.typeOn() } }
        if typing.isOverWithGaps() { say(ClipboardTyping.missing) }
    }

    private func typingStopped() {
        apply(.releaseAll)
        say(ClipboardTyping.stopped)
    }

    private func stopsTyping(_ i: LinkInput) -> Bool {
        let what: Int, down: Bool
        switch i {
        case let .key(usage, d): (what, down) = (Int(usage), d)
        case let .button(b, d): (what, down) = (0x10000 + Int(b), d)
        // Of the keyboard on the screen: there is no release.
        case .text: (what, down) = (-1, true)
        case let .pen(p): (what, down) = (0x20000, p.touches)
        case .move, .delta, .scroll, .capsLock, .penLeft, .releaseAll: return false
        }
        let p = typing.press(what, down: down, at: ProcessInfo.processInfo.systemUptime)
        if what < 0 { _ = typing.press(what, down: false, at: ProcessInfo.processInfo.systemUptime) }
        if p == .stops { typingStopped() }
        return p != .passes
    }

    private func chord(_ key: UInt16) {
        let m: ModifierLatch.Modifier = state.host == .mac ? .command : .control
        for s in KeyStroke.chord([m.rawValue], key) { apply(.key(s.usage, down: s.down)) }
    }

    private func clipboard(on: Bool) {
        clipOff?.cancel()
        clipOff = nil
        guard clipOn != on else { return }
        clipOn = on
        write(.clipboardSwitch(on: on ? 1 : 0))
    }

    // MARK: Files (§6) and the other computer's folders (§15)

    /// Sends files and folders. They have to stay as they are until they are there: `held` is a folder of Glide's own with
    /// copies of them, which goes away then (`OutgoingFiles`). `into`: the folder there (`FileBrowser.putting`), else
    /// where that computer keeps what it receives.
    public func sendFiles(_ urls: [URL], held: DropFolder? = nil, into: ((UInt32) -> Void)? = nil) {
        queue.async {
            guard self.state.phase == .streaming, let files = self.files else { self.say(FileWords.notConnected); return }
            files.send(urls, held: held, into: into)
            self.lookAtFiles()
        }
    }

    /// Ends every transfer, also one that waits for the connection.
    public func cancelFiles() {
        queue.async {
            if let files = self.files { files.cancelAll() } else { self.keptFiles.forget() }
            self.lookAtFiles()
        }
    }

    /// Shows the folders in `b`, on this connection and those that follow, until `stopBrowsing`. Main thread.
    public func browse(_ b: FileBrowser) {
        browser = b
        queue.async { if self.state.files?.shows == true { self.connectBrowser() } }
    }

    public func stopBrowsing() {
        browser?.disconnected("")
        browser = nil
    }

    private func connectBrowser() {
        guard let files, let ch = channel else { return }
        // Not by way of `queue`: the folder that files go into has to be named right before they are offered.
        DispatchQueue.main.async { [weak self, weak ch] in
            guard let b = self?.browser else { return }
            b.onGetting = { files.want($0, into: $1.dir, only: $1.only, done: $1.done) }
            b.connected { m in ch?.send(ClientMessage.folder(m).encoded) }
        }
    }

    private func makeFiles(_ ch: SecureChannel, key: Data) {
        // What is urgent goes first: a part of a file is only sent while next to nothing else waits for the network.
        var backlog = LinkBacklog(targetUs: 50_000)
        let f = ViewerFiles(.init(downloadDir: setup.downloads, peer: state.name, kept: keptFiles), send: { [weak ch] m, onSent in
            guard let ch else { onSent?(); return }
            ch.send(ClientMessage.file(m).encoded, completion: onSent.map { f in { _ in f() } })
        }, canSendBulk: { [weak ch] in
            guard let ch else { return false }
            let unacked = ch.socketUnackedBytes, inFlight = ch.bytesInFlight
            backlog.sample(nowUs: hostTimeMicros(), processedTotal: ch.bytesProcessedTotal, unacked: unacked)
            return !backlog.backedUp(pending: unacked + inFlight)
        })
        f.onNotice = { [weak self] n in self?.queue.async { [weak self] in self?.filesSay(n) } }
        f.onLog = { [weak self] in self?.log("files: \($0)") }
        f.identify(FilePeer(key: key))
        files = f
    }

    private func filesSay(_ n: ViewerFiles.Notice) {
        log("files: \(n.logText)")
        lookAtFiles()
        if case let .received(_, _, items) = n { onReceived(items) }
        // Whoever left knows that nothing goes on.
        guard !over, let text = FileWords.text(n, state.name) else { return }
        say(text, seconds: max(4, Double(text.count) / 20))
    }

    /// How far they are. The transfers have a queue of their own, so this looks again shortly after everything that could
    /// change it, and then for as long as something is on its way.
    private func lookAtFiles() {
        guard filesLook == nil, files != nil else { return }
        filesLook = after(0.05) { [weak self] in self?.showFiles() }
    }

    private func showFiles() {
        filesLook = nil
        guard state.phase == .streaming, let files else { return }
        var s = files.state
        let moves = files.moves
        if moves { s?.busy = true }
        if s != state.files {
            let shows = state.files?.shows == true
            state.files = s
            publish()
            if s?.shows == true, !shows { connectBrowser() }
        }
        if moves { filesLook = after(0.25) { [weak self] in self?.showFiles() } }
    }

    // MARK: Input

    private func apply(_ i: LinkInput, in pane: ViewerPanes.Pane = .main) {
        // Also without a session: a pen that touches since before the next one is no pen there until it was lifted.
        switch i {
        case let .pen(p): return sendPen(pen.pen(p, in: pane, takes: gate.isOpen && state.takesPen, at: now).send)
        case .penLeft: return sendPen(pen.left(pane))
        default: break
        }
        guard state.phase == .streaming else { return }
        switch i {
        case let .move(x, y): if gate.isOpen { point(streams.place(x, y, from: pane)) }
        case let .delta(dx, dy):
            guard gate.isOpen else { return }
            for m in input.motion(dx: dx, dy: dy) { write(m) }
        case let .button(b, down): if gate.button(b, down: down) { write(.mouseButton(button: b, down: down)) }
        case let .scroll(dx, dy, precise):
            guard gate.isOpen, let n = scroll.add(dx: dx, dy: dy, precise: precise) else { return }
            point(streams.bringPointer(to: pane))
            write(input.scroll(dx: n.dx, dy: n.dy, precise: precise))
        case let .key(usage, down): if gate.key(usage, down: down) { write(.key(usage: usage, down: down)) }
        case let .text(s):
            guard gate.isOpen, state.caps.contains(.text) else { return }
            for t in InputText.pieces(s) { write(.keyExtra(.text(t))) }
        case let .capsLock(on):
            guard gate.isOpen else { return }
            if let m = input.locks(capsLock: on) { write(m) } else {
                apply(.key(Key.capsLock, down: true))
                apply(.key(Key.capsLock, down: false))
            }
        case .releaseAll:
            write(.releaseAll)
            scroll.reset()
            gate.forgetHeld()
            pen.release()
        case .pen, .penLeft: break
        }
    }

    private func point(_ to: (stream: UInt8, x: Float, y: Float)?) {
        if let to { write(.mouseMove(x: to.x, y: to.y).about(to.stream)) }
    }

    /// The other computer ends the pen itself where a stream ends.
    private func sendPen(_ states: [SessionPen<ViewerPanes.Pane>.Sent]) {
        for (pane, p) in states { if let n = streams.stream(of: pane) { write(.pen(p).about(n)) } }
        guard pen.held, penTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 0.25, repeating: 0.25)
        t.setEventHandler { [weak self] in
            guard let self else { return }
            for (pane, p) in self.pen.tick(at: self.now) { if let n = self.streams.stream(of: pane) { self.write(.pen(p).about(n)) } }
            guard !self.pen.held else { return }
            self.penTimer?.cancel()
            self.penTimer = nil
        }
        penTimer = t
        t.activate()
    }

    // MARK: Game controllers (§11)

    /// A controller of this device, for as long as it is connected. `rumble`: it has motors.
    public func padPlugged(_ id: ViewerPads.ID, _ kind: PadKind, rumble: Bool) { queue.async { self.withPads { p, _, out in p.plugged(id, kind, rumble: rumble, &out) } } }
    public func padGone(_ id: ViewerPads.ID) { queue.async { self.withPads { p, _, out in p.gone(id, &out) } } }
    public func padState(_ id: ViewerPads.ID, _ s: PadState) { queue.async { self.withPads { $0.state(id, s, $1, &$2) } } }

    /// The setting.
    public func setPadsEnabled(_ on: Bool) { queue.async { self.withPads { p, _, out in p.turn(on, &out) } } }

    /// Controllers play there: the session is in front, and nothing of Glide's own is over it. Say it again every half
    /// second; an app that hangs lets go. What is pressed at that moment has to be said before.
    public func setPadsActive(_ on: Bool) {
        queue.async {
            self.padsWanted = on
            self.lookAtPads()
        }
    }

    private func lookAtPads() {
        let on = padsWanted && anyVisible && state.phase == .streaming && gate.isOpen
        withPads { $0.focus(on, $1, &$2) }
    }

    private func withPads(_ change: (inout ViewerPads, Double, inout [ViewerPads.Out]) -> Void) {
        let t = now
        var out: [ViewerPads.Out] = []
        change(&pads, t, &out)
        for o in out {
            switch o {
            case let .send(m): write(.pad(m))
            case .releaseAll: apply(.releaseAll)
            case let .motors(id, strong, weak): onPadRumble(id, strong, weak)
            case let .note(text): say(text)
            }
        }
        if state.padsActive != pads.active {
            state.padsActive = pads.active
            publish()
        }
        padTimer?.cancel()
        padTimer = nil
        guard let due = pads.dueIn(t) else { return }
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + max(due, 0.001), leeway: .milliseconds(1))
        timer.setEventHandler { [weak self] in self?.withPads { $0.tick($1, &$2) } }
        padTimer = timer
        timer.activate()
    }

    private func write(_ m: ClientMessage) { if state.phase == .streaming { channel?.send(m.encoded) } }

    // MARK: Connecting

    private func cancelRetry() {
        retry?.cancel()
        retry = nil
        ticker?.cancel()
        ticker = nil
    }

    private func waitForNetwork() {
        cancelRetry()
        state.phase = .idle
        state.trouble = .offline
        state.overlay.busy(title: SessionCardText.retrying(state.label, wasStreaming: state.hasStreamed), detail: setup.words.offline)
        publish()
    }

    private func connect(manual: Bool = false) {
        guard !over else { return }
        guard anyVisible else { return leave() }
        if !manual, let b = backBy, setup.continuousNow() >= b { return stayAway(.restarting) }
        guard online || manual else { return waitForNetwork() }
        cancelRetry()
        if state.trouble == .offline { state.trouble = backBy == nil ? nil : .ended(.restarting) }
        generation += 1
        let gen = generation, target = setup.target
        state.phase = .connecting
        state.pairing = nil
        state.overlay.busy(title: SessionCardText.connecting(state.label))
        publish()
        let saved = try? store.load()
        let known = pairAgain || addressOnly ? nil : saved
        let place = target.destination(in: saved, announcedPort: setup.announcedPort)
        if state.host == .unknown, !target.portGiven, place.portGiven { state.host = HostType.ofPort(place.port) ?? .unknown }
        let nets = setup.networks()
        let direct = known.map { directWays($0, networks: nets) } ?? []
        let others = (known?.otherAddresses(of: target) ?? []) + (known.map(names) ?? [])
        let othersDelay = DirectWay.othersDelay(for: target, networks: nets, hasDirect: !direct.isEmpty)
        way = nil
        addressFailure = nil
        let lanes = direct.map { WayRace.Lane($0) } + others.filter { o in !direct.contains { $0.target == o } }.map { WayRace.Lane(.init($0), after: othersDelay) }
        prepareAway(saved)
        if !lanes.isEmpty, let pin = known?.pinnedKey(for: target) { startRace(lanes, pin) }
        guard direct.isEmpty else {
            _ = after(DirectWay.headStart) { [weak self] in if let self, gen == self.generation { self.dial(place, gen) } }
            return
        }
        dial(place, gen)
    }

    /// The address itself.
    private func dial(_ target: ViewerTarget, _ gen: Int) {
        guard state.phase == .connecting, channel == nil, portFinder == nil else { return }
        let nothing: (SessionLink) -> String = { "Nothing answers at \(target.typed). " + $0.setup.words.unreachable(target, type: $0.state.host) }
        arm(10, .silent, nothing)
        guard target.portGiven else {
            portFinder = PortFinder(host: target.host, queue: queue) { [weak self] found in
                guard let self, gen == self.generation, self.state.phase == .connecting else { return }
                self.portFinder = nil
                switch found {
                case let .nobody(refused, keptOut):
                    self.state.localNetworkOff = keptOut
                    if keptOut { self.failed(self.setup.words.localNetworkOff, retryAfter: 3, .keptOut, answered: true) } else { self.failed(nothing(self), refused ? .refused : .silent) }
                case let .found(conn, port):
                    self.log("\(target.typed) answers on port \(port)")
                    self.state.localNetworkOff = false
                    self.dialedPort = port
                    // Every system has its own port, and the words for the pairing depend on it.
                    if self.state.host == .unknown { self.state.host = HostType.ofPort(port) ?? .unknown }
                    self.attach(SecureChannel(connection: conn, queue: self.queue), gen)
                    self.handshake(gen)
                }
            }
            return
        }
        guard let port = NWEndpoint.Port(rawValue: target.port) else { stop("\(target.port) isn't a port."); return }
        dialedPort = target.port
        let conn = NWConnection(host: NWEndpoint.Host(target.host), port: port, using: SecureChannel.tcpParameters())
        attach(SecureChannel(connection: conn, queue: queue), gen)
        conn.stateUpdateHandler = { [weak self] st in
            guard let self, gen == self.generation, self.state.phase == .connecting else { return }
            switch st {
            case .ready:
                self.state.localNetworkOff = false
                self.handshake(gen)
            case let .failed(e), let .waiting(e):
                self.log("can't connect: \(e)")
                self.state.localNetworkOff = Self.isKeptOut(conn)
                guard !self.state.localNetworkOff else { self.failed(self.setup.words.localNetworkOff, retryAfter: 3, .keptOut, answered: true); return }
                self.failed(nothing(self), Self.isRefusal(e) ? .refused : .silent)
            default: break
            }
        }
        conn.start(queue: queue)
    }

    /// The computer answered, only not Glide.
    static func isRefusal(_ e: NWError) -> Bool {
        guard case let .posix(code) = e else { return false }
        #if canImport(Darwin)
        return code == .ECONNREFUSED
        #else
        return code == ECONNREFUSED
        #endif
    }

    static func isKeptOut(_ c: NWConnection) -> Bool {
        #if os(iOS)
        return c.currentPath?.unsatisfiedReason == .localNetworkDenied
        #else
        return false
        #endif
    }

    private func waitForHello(_ ch: SecureChannel) {
        deadline?.cancel()
        let gen = generation
        let item = DispatchWorkItem { [weak self, weak ch] in
            guard let self, gen == self.generation, self.state.phase != .streaming, let ch else { return }
            if ch.hostAnswered {
                self.failed(SecureChannel.slowConnection(self.state.label), answered: true)
            } else {
                self.failed("\(self.state.label) didn't answer in time.", .mute)
            }
        }
        deadline = item
        ch.scheduleViewerTimeout(on: queue, item)
    }

    /// Ends the attempt unless it gets further within `seconds`.
    private func arm(_ seconds: TimeInterval, _ trouble: Trouble? = nil, _ why: @escaping (SessionLink) -> String) {
        deadline?.cancel()
        let gen = generation
        deadline = after(seconds) { [weak self] in
            guard let self, gen == self.generation, self.state.phase != .streaming else { return }
            self.failed(why(self), trouble)
        }
    }

    // MARK: Other ways to the same computer (`DirectWay`)

    private func directWays(_ c: ViewerConfig, networks: [WakeNetwork]? = nil) -> [DirectWay.Way] {
        // What a session from anywhere uses is no address in any network: then its own address is one of the ways, too.
        DirectWay.ways(to: setup.target, first: carrier == nil ? nil : ViewerTarget(host: "from anywhere", port: 1), in: c, networks: networks ?? setup.networks()).filter { !noWay.contains($0.target.pinKey) }
    }

    /// Its names in the local network (and, for `.local` addresses over a VPN, its unicast DNS name and
    /// remembered private IPs) (`FindAgain`).
    private func names(_ c: ViewerConfig) -> [ViewerTarget] {
        let f = FindAgain.candidates([], target: setup.target, pin: c.pinnedHosts[setup.target.pinKey], wakeCards: c.wakeCards(for: setup.target), skipBefore: true)
        return Array(f.all.dropFirst(f.saved + 1))
    }

    private func startRace(_ lanes: [WayRace.Lane], _ pin: Data) {
        race?.cancel()
        let r = WayRace(lanes, queue: queue, identity: setup.identity, name: setup.deviceName, pin: pin,
                        proofs: .viewer(at: store.url, signer: setup.signer, log: log), log: log)
        race = r
        r.onFailed = { [weak self] in _ = self?.noWay.insert($0.target.pinKey) }
        r.start(won: { [weak self, weak r] w in
            guard let self, let r, self.race === r else { w.channel.close(); return }
            self.take(w)
        }, lost: { [weak self, weak r] in
            guard let self, let r, self.race === r else { return }
            self.race = nil
            guard let report = self.addressFailure else { return }
            self.addressFailure = nil
            self.noWay = []  // nothing answers at all: the next attempt tries everything again
            report()
        })
    }

    /// The address didn't work. The other ways go on, and only when they fail too, `report` says why.
    private func addressFailed(_ why: String, _ report: @escaping () -> Void) {
        guard let race else { return report() }
        drop(why, keepsOthers: true)
        state.phase = .connecting
        addressFailure = report
        race.hurry()
    }

    // MARK: From anywhere (docs/design/AWAY.md): the rules are the Mac viewer's

    private final class AwayTry {
        let link: AwayLink, learned: Bool, host: Data
        /// The settings that it comes from.
        let settings: AwaySettings
        var start: DispatchWorkItem?
        var call: AwayCall?
        /// The address didn't work: how to report it if the server doesn't help either. `answered`: that says more.
        var home: (answered: Bool, report: () -> Void)?
        var failed: AwayNoCall?
        init(_ link: AwayLink, learned: Bool, host: Data, _ settings: AwaySettings) { (self.link, self.learned, self.host, self.settings) = (link, learned, host, settings) }
    }

    /// Only for a paired computer: the server never helps to pair.
    private func prepareAway(_ saved: ViewerConfig?) {
        cancelAway()
        guard !pairAgain, let pin = saved?.pinnedHosts[setup.target.pinKey], let host = pin.keyData else { return }
        let own = store.away
        guard let server = AwayRests.server(own: own, learned: pin.away) else { return }
        let t = AwayTry(server.link, learned: server.learned, host: host, own)
        awayTry = t
        guard awayRests.mayCall(t.link, now: now) else {
            t.failed = awayRests.last
            return
        }
        // At home the address answers within this, and the server hears nothing of the connection.
        t.start = after(AwayRests.headStart) { [weak self, weak t] in if let t { self?.startAway(t) } }
    }

    private func startAway(_ t: AwayTry) {
        guard awayTry === t, t.call == nil, t.failed == nil else { return }
        t.start?.cancel()
        log("trying from anywhere, through \(t.link.name)")
        t.call = AwayCall(t.link, own: setup.identity, host: t.host, factory: setup.sockets) { [weak self, queue] r in
            queue.async { [weak self] in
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
            log("not from anywhere: \(e)")
            t.failed = e
            awayRests.failed(e, now: now)
            settleAway(t)
        case let .success(c):
            // The address hasn't proven to be this computer by now.
            awayTry = nil
            drop("going on through \(t.link.name)")
            carrier = c
            state.phase = .connecting
            state.localNetworkOff = false
            state.overlay.busy(title: SessionCardText.connecting(state.label), detail: "from anywhere")
            publish()
            let gen = generation, file = store.awayURL, was = t.settings
            // Turned off here, or another server: that ends this connection, too.
            c.end(when: { AwaySettings.current(file).ends(was) })
            arm(10, .silent) { "\($0.state.label) didn't answer in time." }
            c.connect(sessionQueue: queue) { [weak self] conn in
                guard let self, gen == self.generation, self.state.phase == .connecting else {
                    conn?.cancel()
                    return c.close()
                }
                guard let conn else { return self.failed("Can't connect to \(self.state.label): no local connection.") }
                let ch = SecureChannel(connection: conn, queue: self.queue)
                self.attach(ch, gen)
                conn.stateUpdateHandler = { [weak self] st in
                    guard let self, gen == self.generation else { return }
                    switch st {
                    case .failed, .cancelled: self.closed(nil)
                    default: break
                    }
                }
                self.handshake(gen)
            }
        }
    }

    /// The address didn't work. True while the server may still help; the attempt then goes on.
    private func waitsForAway(_ why: String, answered: Bool, orElse report: @escaping () -> Void) -> Bool {
        guard let t = awayTry, t.home == nil, state.phase == .connecting || state.phase == .handshaking else { return false }
        t.home = (answered, report)
        drop(why, keepsOthers: true)
        state.phase = .connecting
        state.overlay.busy(title: SessionCardText.connecting(state.label), detail: "from anywhere")
        publish()
        startAway(t)
        settleAway(t)
        return true
    }

    /// Both ways failed: says what helps most.
    private func settleAway(_ t: AwayTry) {
        guard awayTry === t, let home = t.home, let away = t.failed else { return }
        awayTry = nil
        if AwayRests.homeSaysMore(answered: home.answered, learned: t.learned, away: away) { return home.report() }
        failed("Can't reach \(state.label) at its address or through the server: \(away)", .away(away))
    }

    /// The computer said where it can be reached from anywhere (PROTOCOL.md §3.9).
    private func heardAwayServer(_ m: AwayServer) {
        guard let key = hostKey else { return }
        let r = AwayRests.heard(m, own: store.away, mayOffer: !offeredServer), target = setup.target, link = r.learned?.text
        if let c = try? store.load(), let pin = c.pinnedHosts[target.pinKey], pin.away != link {
            if let e = store.update({ $0.setAway(target, key: key, link) }) { log("\(e)") }
            log(r.learned.map { "can be reached from anywhere through \($0.name)" } ?? "can't be reached from anywhere")
        }
        if let reply = r.reply {
            offeredServer = true
            write(.awayServer(reply))
        }
    }

    /// Goes on over a way that has proved the pinned key, also in the middle of a session.
    private func take(_ w: WayRace.Winner) {
        race = nil
        addressFailure = nil
        var old: SecureChannel?
        if state.phase == .streaming {
            write(.releaseAll)
            old = channel
            old?.onMessage = nil
            old?.onClose = nil
            channel = nil
        }
        drop("going on through \(w.way.target.display)")
        before = old
        let gen = generation, ch = w.channel
        way = w.way
        dialedPort = w.way.target.port
        attach(ch, gen)
        state.phase = .handshaking
        publish()
        waitForHello(ch)
        w.finish { [weak self] r in
            guard let self, gen == self.generation, self.state.phase == .handshaking else { return }
            self.shaken(r, ch)
        }
    }

    /// In a session that came another way: is there a direct one from here?
    private func lookForDirectWay(after s: TimeInterval) {
        guard state.phase == .streaming, way?.interface == nil else { return }
        let gen = generation
        _ = after(s) { [weak self] in
            guard let self, gen == self.generation, self.state.phase == .streaming, self.race == nil, !self.addressOnly, self.anyVisible, self.online else { return }
            guard self.clipboardAction == nil, !self.typing.isOn, self.state.asks == nil, self.files?.moves != true else { return self.lookForDirectWay(after: 3) }
            guard let c = try? self.store.load(), let pin = c.pinnedKey(for: self.setup.target) else { return }
            let ways = self.directWays(c)
            if !ways.isEmpty { self.startRace(ways.map { WayRace.Lane($0) }, pin) }
        }
    }

    private func attach(_ ch: SecureChannel, _ gen: Int) {
        ch.maxRecordBytes = SecureChannel.preAuthMaxRecord
        channel = ch
        helloSent = false
        meter = SessionMeter()
        sessionLog = SessionLog()
        lastSample = SessionCounters()
        video = makeVideo { [weak self] why in
            guard let self else { return }
            self.queue.async { if gen == self.generation { self.decoderFailed(why) } }
        }
        sound = makeSound(state.muted)
        video?.mayWait = streams.isEmpty
        videoOnUdp = false
        if let u = makeUdp(ch) {
            u.onFrame = { [weak self] d in if gen == self?.generation { self?.received(d) } }
            u.onLoss = { [sessionLog] in sessionLog.udpLost(frames: $0, resyncs: $1) }
            u.onPath = { [weak self] on in
                guard let self, gen == self.generation else { return }
                self.videoOnUdp = on
                self.sessionLog.videoPath(udp: on, atUs: hostTimeMicros())
            }
            udp = u
        }
        ch.onMessage = { [weak self] d in
            guard let self, gen == self.generation else { return }
            self.meter.received(bytes: d.count)
            // A frame that was still on its way when the video moved to UDP.
            if d.first == 0x40, self.udp?.active == true { return }
            self.received(d)
        }
        ch.onClose = { [weak self] e in
            guard let self, gen == self.generation else { return }
            self.closed(e)
        }
    }

    private func makeUdp(_ ch: SecureChannel, stream: UInt8 = 0) -> UdpViewer? {
        guard setup.udp else { return nil }
        let u = UdpViewer(queue: queue) { [weak ch] m in ch?.send(ClientMessage.udp(m).about(stream).encoded) }
        u.interface = way?.interface
        // From anywhere, a port of the tunnel's stands for the computer. It takes video only once the way is direct, and
        // only of the main display: another one's offer is declined.
        if let carrier { u.tunnelPort = { stream == 0 ? carrier.videoPort(for: $0) : nil } }
        u.log = { [weak self] in self?.log((stream == 0 ? "" : "stream \(stream): ") + $0) }
        u.onReceived = { [meter] in meter.received(bytes: $0) }
        return u
    }

    private func handshake(_ gen: Int) {
        guard let ch = channel else { return }
        state.phase = .handshaking
        publish()
        waitForHello(ch)
        guard let saved = try? store.load() else {
            // Without the pins there is no telling whether this is the paired computer.
            stop("The saved computers can't be read, so the connection can't be checked.")
            return
        }
        pinAtHandshake = saved.pinnedKey(for: setup.target)
        ch.performHandshake(identity: setup.identity, proofs: .viewer(at: store.url, signer: setup.signer, log: log),
                            name: setup.deviceName, pinned: pinAtHandshake, requestPairing: pairAgain, requireOpenPairingWindow: true, known: saved.knownKeys(for: setup.target)) { [weak self] r in
            guard let self, gen == self.generation, self.state.phase == .handshaking else { return }
            self.shaken(r, ch)
        }
    }

    private func shaken(_ r: Result<SecureChannel.ViewerConnected, Error>, _ ch: SecureChannel) {
        switch r {
        case let .failure(e):
            if SecureChannel.viewerTimedOut(e) { return failed(SecureChannel.slowConnection(state.label), answered: true) }
            if let reason = SessionProofs.signingFailure(e) {
                race?.cancel()
                race = nil
                cancelAway()
                return failed(reason)
            }
            log("handshake: \(e)")
            guard race == nil else { return addressFailed("\(e)") { [weak self] in self?.shaken(r, ch) } }
            switch e {
            case let SecureChannel.ViewerFailure.hostKeyChanged(pinned, presented):
                // Often another computer that has the address now.
                guard !waitsForAway("another computer answers there", answered: true, orElse: { [weak self] in self?.shaken(r, ch) }) else { return }
                pinAtHandshake = pinned
                state.keyChanged = true
                let text = setup.words.hostKeyChanged(state.label, presented: presented, type: state.host)
                stop(text, .otherKey(text))
            case SecureChannel.ViewerFailure.hostPairingClosed:
                failed(ViewerStatusText.pairingClosed(host: state.label, type: state.host), retryAfter: 3, .pairingClosed)
            case SecureChannel.ViewerFailure.hostIsV1:
                failed("\(state.label) closed the connection without an answer. Is Glide running there?", .refused, answered: true)
            case let GlideHandshake.HandshakeError.status(version, status):
                let text = ViewerStatusText.refused(status: status, version: version, host: state.label)
                if status == GlideHandshake.statusUnsupportedVersion { stop(text) } else { failed(text, retryAfter: status == GlideHandshake.statusRateLimited ? 5 : nil, answered: true) }
            default: failed("\(state.label) and this \(setup.words.device) couldn't agree on a secure connection.")
            }
        case let .success(c):
            race?.cancel()
            race = nil
            cancelAway()  // this is the computer
            guard carrier == nil || !c.pairing else { return stop("\(state.label) asked to pair from anywhere. Pair it again at home.") }
            hostKey = c.hostKey
            knownHost = c.known ? (c.hostKey, dialedPort) : nil
            if c.pairing {
                state.trouble = nil
                state.phase = .pairing
                pending = c
                state.overlay.busy(title: "Pairing with \(state.label)…")
            } else {
                state.phase = .authenticating
                hello(ch)
            }
            publish()
            ch.startReceiving()
        }
    }

    private func hello(_ ch: SecureChannel) {
        size.reset()
        let s = size.request
        sentSize = s
        sentMaxFps = maxFps
        helloSent = true
        // The Mac viewer's, without what this app has nothing for: a host then sends nothing about it. Copied files are
        // that, too: this app looks at the clipboard only when it is told to.
        var caps = ViewerHello.caps(clipboard: false, files: true, udp: udp != nil).subtracting([.secureScreens, .viewerFileClip])
        if setup.isPad { caps.insert(.displayMatch) }
        if sound?.playsOpus != true { caps.remove(.audioOpus) }
        ch.send(ClientMessage.hello(version: GlideHandshake.version, caps: caps, viewW: UInt16(clamping: s.w), viewH: UInt16(clamping: s.h),
                                    mode: .fast, maxFps: sentMaxFps, name: setup.deviceName).encoded)
    }

    // MARK: Messages

    private func received(_ d: Data) {
        let m: HostMessage
        do { m = try HostMessage.decode(d, proofRefusal: channel?.proofRefusal) } catch WireError.unknownMessage { return } catch {
            if d.first == 0x02, state.phase == .authenticating { stop("\(state.label) sent a picture format that this app doesn't know.") }
            if let t = d.first, t == UdpPathMessage.offerType || t == UdpPathMessage.videoPathType, state.phase == .streaming { udp?.malformed(type: t) }
            return
        }
        switch m {
        case let .pairReveal(nonce): return revealed(nonce)
        case let .authResult(code): return authenticated(code)
        case let .serverHello(_, name, cfg):
            // Before ClientHello (while pairing) nobody may start a stream.
            guard helloSent else { channel?.close(); return }
            guard state.phase == .authenticating else { return }
            if let revision = channel?.handshakeVersion { log("viewer handshake v\(revision)") }
            channel?.showSessionIdentity()
            return started(name, cfg)
        default: break
        }
        guard state.phase == .streaming else { return }
        switch m {
        case let .videoFrame(_, captureUs, keyframe, refresh, sharp, _, data):
            guard visible, !sharp else { return }
            gotPicture = true
            if state.noPicture != nil { state.noPicture = nil; publish() }
            video?.decode(data, keyframe: keyframe, sessionLog.received(captureUs: captureUs, refresh: refresh, nowUs: hostTimeMicros()))
        case let .audioFrame(seq, captureUs, data): sound?.frame(seq: seq, captureUs: captureUs, data: data)
        case let .sound(.caps(c)): sound?.caps(c)
        case let .audioConfig(c):
            sound?.config(c)
            state.soundOffered = sound?.offered ?? false
            publish()
        case let .udp(p): udp?.handle(p, hostIP: channel?.connection.currentPath?.remoteEndpoint.flatMap(Self.address))
        case let .stream(m): streams.heard(m)
        case let .videoConfig(cfg):
            udp?.config()  // hands over the last frames before this one
            video?.reset(codec: cfg.codec)
            state.video = cfg
            publish()
        case let .pong(client, host):
            let t = hostTimeMicros()
            if case let .waitingToCopy(ping, done) = clipboardAction, ping == client {
                clipboardAction = .copy(done)
                chord(Key.c)
            }
            silence.heard(now)
            sessionLog.pong(clientUs: client, hostUs: host, nowUs: t)
            if t >= client {
                // The ping says when it left here.
                picture(pictureRule.answered(pingOf: Double(client) / 1_000_000))
                let ms = Double(t - client) / 1000
                rttMs = ms
                if let codec = sound?.codec(rttMs: carrier == nil ? ms : .infinity) { write(.sound(.codec(codec.rawValue))) }
            }
            if now - streamStart >= 10 { backoff.reset() }
            if state.silence != nil { state.silence = nil; publish() }
        case let .cursorShape(id, w, h, hx, hy, bgra):
            if let s = cursors.define(id, w: w, h: h, hotX: hx, hotY: hy, bgra: bgra) { streams.cursor(s) }
        case let .cursorShapeRef(id):
            if let s = cursors.select(id) { streams.cursor(s) }
        case let .cursorPos(x, y, visible):
            let p = x.isFinite && y.isFinite ? CGPoint(x: CGFloat(x), y: CGFloat(y)) : nil
            streams.hostPointer(p, visible: visible)
            if let p { onHostPointer(p) }
        case let .hostType(t):
            state.host = t
            pads.host = t
            followWindow()
            if let e = store.update({ $0.markSystem(t, id: self.setup.connectionID, target: self.setup.target) }) { log("\(e)") }
            publish()
        case let .awayServer(m): heardAwayServer(m)
        case let .hostState(s):
            picture(pictureRule.said(s, at: Double(hostTimeMicros()) / 1_000_000))
            if s.screen == .lock {
                power.isLocked()
                forgetNotLocked()
            }
            screenChanged(s.effective)
        case let .powerCaps(p):
            // An iPhone or iPad can't wake anything yet: Apple has to allow an app to send to a whole network.
            power.offered(p, near: false)
            powerChanged()
            let target = setup.target
            guard let c = try? store.load(), c.wakeCards(for: target) != p.cards else { return }
            if let e = store.update({ $0.setWakeCards(p.cards, for: target) }) { log("\(e)") }
        case let .powerResult(action, status):
            guard let words = power.answered(action: action, status: status, on: state.host, now: now) else { return }
            log("power: action \(action), status \(status)")
            say(words, seconds: status == PowerStatus.ok ? 4 : 8)
        case let .privacyState(on, reason):
            log("privacy screen: \(on ? "on" : "off") (reason \(reason))")
            if let words = power.privacy(on: on, reason: reason, on: state.host) { say(words, seconds: 6) }
            forgetNotLocked()
            askNotLocked()
            powerChanged()
        case let .inputCaps(c):
            input.caps = c
            state.caps = c
            publish()
        case let .pad(p):
            if case .caps = p {
                state.padCaps = p
                publish()
            }
            withPads { $0.hostSays(p, $1, &$2) }
        case .textMissing: if typing.missed() { say(ClipboardTyping.missing) }
        case let .clipboardCaps(formats, maxBytes):
            var clip = ViewerClipboard(on: false)
            clip.hello(ViewerHello.caps(clipboard: false, files: false, udp: false))
            _ = clip.offered(formats: formats, maxBytes: maxBytes)
            clipOffer = clip.offer.flatMap { $0.switches && formats & (ClipboardData.capsText | ClipboardData.capsPNG) != 0 ? $0 : nil }
            state.clipboard = clipOffer != nil
            state.clipboardImages = clipOffer != nil && formats & ClipboardData.capsPNG != 0
            state.clipboardMaxBytes = clipOffer?.maxBytes ?? 0
            publish()
            if clipOffer == nil { stopClipboard() }
        case let .clipboard(c):
            // A change before our copy keys cannot be the selection we asked for.
            if case .copy = clipboardAction, c.text != nil || c.png != nil { stopClipboard(copied: c) }
        case let .file(f):
            files?.handle(f)
            lookAtFiles()
        case let .folder(f):
            // First: the offer that follows an answer has to find its folder, however busy the main thread is.
            files?.heard(f)
            DispatchQueue.main.async { [weak self] in self?.browser?.handle(f) }
        case let .displayMatchResult(token, result):
            matched(token, result)
        case let .displayList(streamed, selected, list): displaysChanged(streamed, selected, list)
        case let .displayChanged(id, reason, requested):
            // The host took the pen away with that picture.
            if id != state.displays?.streamed { pen.release() }
            guard let r = state.displays?.changed(to: id, reason: DisplayChangeReason(rawValue: reason), requested: requested) else { return }
            say(r.toast)
            remember(r.memory)
            restoring = nil
            if reason == DisplayChangeReason.unavailable.rawValue, previousDisplay != nil {
                chooseFit(.whole)
            } else if reason == DisplayChangeReason.host.rawValue, state.ipadDisplay != nil {
                chooseFit(.whole)
            }
            if let d = state.displays { streams.onDisplays(main: id, d) }
            followDisplay()
            publish()
        default: break
        }
    }

    private static func address(_ e: NWEndpoint) -> String? {
        guard case let .hostPort(host, _) = e else { return nil }
        switch host {
        case let .ipv4(a): return "\(a)"
        case let .ipv6(a): return "\(a)"
        default: return nil
        }
    }

    private func revealed(_ nonce: Data) {
        guard state.phase == .pairing, let c = pending, state.pairing == nil else { return }
        guard GlideHandshake.commitment(nonce) == c.hostInfo.commitment else {
            stop("Pairing failed: the other computer broke the rules of the exchange. Someone may be in between.")
            return
        }
        // From here on it waits for a person.
        arm(120) { _ in "Nobody confirmed the code in time." }
        let code = GlideHandshake.sasText(GlideHandshake.sasCode(handshakeHash: c.handshakeHash, viewerNonce: c.viewerNonce, hostNonce: nonce))
        state.pairing = PairingPrompt(code: code, theirs: GlideHandshake.fingerprint(c.hostKey),
                                      ours: GlideHandshake.fingerprint(setup.identity.publicKey.rawRepresentation))
        publish()
    }

    private func recognizeHost() -> String? {
        guard let host = knownHost else { return nil }
        knownHost = nil
        let target = setup.target
        var name: String?
        if let e = store.update({ name = $0.recognize(target, key: host.key, port: host.port) }) { log("\(e)") }
        log("\(target.display) is a computer that is paired already")
        return name
    }

    private func authenticated(_ code: AuthCode) {
        guard state.phase == .authenticating || state.phase == .pairing else { return }
        _ = recognizeHost() // A retry after unknownViewer must still require this key.
        if code == .ok {
            // Only what the user confirmed here is pinned.
            guard state.phase == .pairing, state.pairing?.waiting == true, let c = pending, let ch = channel else { return }
            if let e = store.update({ saved in
                guard saved.pinnedKey(for: self.setup.target) == self.pinAtHandshake else { throw PairingChange.pinChanged }
                // A host that forgot this viewer can still have a saved Match iPad choice here.
                if self.pinAtHandshake == c.hostKey {
                    saved.removeIdentity(for: c.hostKey)
                } else {
                    saved.pin(self.setup.target, key: c.hostKey, name: "", at: Date(), port: self.dialedPort)
                }
            }) {
                log("\(e)")
                stop("The pairing couldn't be saved on this \(setup.words.device).")
                return
            }
            log("paired with \(GlideHandshake.fingerprint(c.hostKey))")
            pairAgain = false
            pending = nil
            state.pairing = nil
            state.phase = .authenticating
            state.overlay.busy(title: "Paired. Starting…")
            publish()
            waitForHello(ch)
            hello(ch)
            return
        }
        let text = ViewerStatusText.authResult(code, host: state.label, type: state.host)
        switch code {
        case .unknownViewer:
            pairAgain = true  // the pinned key is still required
            failed(text, retryAfter: 2)
        case .pairingClosed: failed(text, retryAfter: 3, .pairingClosed)
        case .busy: failed(text, retryAfter: 5)
        case .identityRefused, .declined, .timeout, .ok: stop(text)
        }
    }

    private func started(_ name: String, _ cfg: VideoConfig) {
        let knownAs = recognizeHost()
        deadline?.cancel()
        deadline = nil
        channel?.maxRecordBytes = RecordCipher.maxRecord
        video?.reset(codec: cfg.codec)
        sessionLog.start(atUs: hostTimeMicros())
        state.phase = .streaming
        state.hostName = CloudText.deviceName(name)
        state.video = cfg
        state.hasStreamed = true
        state.trouble = nil
        state.inputReaches = true
        state.atDesktop = true
        state.overlay.streamStarted()
        gate = HostInputGate()
        input = ViewerInput()
        pads.host = state.host
        scroll.reset()
        cursors = ViewerCursorCache()
        clipSeq = 0
        clipOn = false
        if let channel, let hostKey { makeFiles(channel, key: hostKey) }
        restoring = nil
        if let ch = channel {
            streams.connected(.init(send: { [weak self] in self?.write($0) }, udp: { [weak self, weak ch] n in ch.flatMap { self?.makeUdp($0, stream: n) } },
                                    hostIP: { [weak ch] in ch?.connection.currentPath?.remoteEndpoint.flatMap(Self.address) }, host: { [weak self] in self?.state.host ?? .unknown }))
        }
        power.connected()
        backBy = nil
        awayRests.worked()
        if let carrier { log("connected from anywhere\(carrier.direct == nil ? "" : ", directly")") }
        streamStart = now
        gotPicture = false
        silence.start(now)
        let target = setup.target, id = setup.connectionID, hostName = state.hostName
        // Another way than the address says nothing about where a saved IP leads; for `.local`, keep learning the peer IP and unicast DNS name even over a fallback or direct way.
        let peer = carrier == nil && (way == nil || FindAgain.isLocalName(target.host)) ? channel?.connection.currentPath?.remoteEndpoint.flatMap(Self.address) : nil
        var pinnedKey: Data?
        if let e = store.update({ c in
            c.markConnected(id: id, target: target, at: Date())
            c.nameByHost(hostName, id: id, target: target)
            if let key = c.pinnedKey(for: target) {
                pinnedKey = key
                if setup.isPad, key == hostKey { state.ipadDisplay = c.pinnedHosts[target.pinKey]?.ipadDisplay }
                c.renamePin(target, key: key, name: hostName)
                c.rememberPlace(target, key: key, hostName: hostName, dns: nil, peer: peer)
            }
        }) { log("\(e)") }
        if let peer, let key = pinnedKey, FindAgain.applies(peer), FindAgain.applies(target.host) || FindAgain.isLocalName(target.host) {
            DispatchQueue.global(qos: .utility).async { [weak self] in
                guard let dns = FindAgain.reverseLookup(peer) else { return }
                self?.queue.async { [weak self] in
                    guard let self else { return }
                    if let e = self.store.update({ $0.rememberPlace(target, key: key, hostName: hostName, dns: dns, peer: peer) }) { self.log("\(e)") }
                }
            }
        }
        before?.close()  // the host has ended it by now
        before = nil
        if let knownAs {
            say(ViewerStatusText.known(knownAs))
        }
        log("streaming \(cfg.width)x\(cfg.height) \(cfg.codec)")
        onCursor(.standard)
        if state.muted { write(.audioEnable(false)) }
        tellSize()  // it may have changed since ClientHello
        tellFrameRate()
        publish()
        lookAtPads()
        ping()
        lookForDirectWay(after: 1.5)
    }

    private func picture(_ step: PictureRule.Step?) { if let step, let hostKey { onPicture(step, hostKey) } }

    private func screenChanged(_ s: HostScreenState) {
        let open = s.access.contains(.input)
        if gate.setOpen(open) {
            write(.releaseAll)
            scroll.reset()
            pen.release()
        }
        state.inputReaches = open
        state.atDesktop = s.screen == .desktop
        followWindow()
        state.overlay.hostScreenChanged(s, on: state.host)
        state.screenWords = HostScreenText.shown(s, on: state.host, control: true)
        state.unlocksHere = s.screen == .lock && open && (state.host == .mac || state.host == .linux)
        publish()
        if !state.canShareClipboard { stopClipboard() }
        if !state.typesClipboard, typing.stop() { typingStopped() }
        lookAtPads()
    }

    private func displaysChanged(_ streamed: UInt32, _ selected: UInt32, _ list: [DisplayDescriptor]) {
        if state.displays != nil {
            state.displays?.update(streamed: streamed, selected: selected, list: list)
        } else {
            state.displays = ViewerDisplays(streamed: streamed, selected: selected, list: list)
            let last = (try? store.load())?.lastDisplays[setup.target.pinKey]
            if let id = state.displays?.restore(last) {
                write(.selectDisplay(id: id))
                restoring = id
            }
        }
        // Another window may show the display that the host begins with: that one isn't taken from it for a moment.
        if let d = state.displays { streams.onDisplays(main: streamed == 0 ? 0 : restoring ?? streamed, d) }
        followDisplay()
        publish()
    }

    private func followDisplay() {
        followWindow()
        guard let d = state.displays, let shown = d.list.first(where: { $0.id == d.streamed }) else { return }
        size.setDisplay(pixelWidth: Int(shown.pixelWidth), now: now)
        tellSize()
    }

    private func remember(_ m: ViewerDisplays.Memory) {
        guard m != .keep else { return }
        let key = setup.target.pinKey
        if let e = store.update({ if case let .remember(d) = m { $0.lastDisplays[key] = d } else { $0.lastDisplays[key] = nil } }) { log("\(e)") }
    }

    private func chooseFit(_ choice: IPadDisplayChoice?) {
        previousDisplay = nil
        stopMatching()
        state.ipadDisplay = choice
        if let hostKey, let e = store.update({ $0.setIPadDisplay(choice, for: hostKey) }) { log("\(e)") }
        publish()
    }

    private func stopMatching() {
        matchTimeout?.cancel()
        matchTimeout = nil
        if let old = matchRequest, state.matchResult == .matched || state.matchResult == nil {
            matchToken &+= 1
            releaseToken = matchToken
            write(.matchDisplay(DisplayMatch(token: matchToken, display: old.display, virtual: false, size: nil)))
        }
        matchRequest = nil
        state.matchResult = nil
    }

    private func followWindow() {
        guard setup.isPad, state.phase == .streaming, state.host == .mac, visible, restoring == nil,
              state.inputReaches, state.atDesktop, windowSettling == nil, let target = windowSize,
              let shown = state.shownDisplay, state.ipadDisplay?.applies(to: shown) == true else { return }
        guard matchRequest?.display != shown.id || matchRequest?.size != target else { return }
        matchToken &+= 1
        releaseToken = nil
        let request = DisplayMatch(token: matchToken, display: shown.id, virtual: shown.isGlideVirtual, size: target)
        matchRequest = request
        state.matchResult = nil
        write(.matchDisplay(request))
        matchTimeout?.cancel()
        matchTimeout = after(12) { [weak self] in
            guard let self, self.matchRequest == request else { return }
            self.stopMatching()
            self.failedMatch("The Mac didn’t confirm the new size.")
        }
    }

    private func matched(_ token: UInt32, _ result: DisplayMatch.Result) {
        if token == releaseToken {
            releaseToken = nil
            if result == .refused {
                say("The Mac couldn’t restore its previous resolution. Check Displays on the Mac.", seconds: 8)
            }
            return
        }
        guard token == matchRequest?.token else { return }
        matchTimeout?.cancel()
        matchTimeout = nil
        state.matchResult = result
        switch result {
        case .matched:
            previousDisplay = nil
            say(state.shownDisplay?.isGlideVirtual == true ? "Virtual display matched to this window." : "Mac display matched to this window.")
        case .unavailable:
            // Keep the choice. A different, settled window shape may have a real mode.
            say(state.fittedWorkspace == nil
                ? "No matching mode. Showing the whole desktop. For a separate workspace, enable an extra virtual display on the Mac and reconnect."
                : "No matching mode. Showing the whole desktop. Choose Match iPad for a separate workspace.", seconds: 8)
        case .overridden, .released:
            previousDisplay = nil  // Never undo a change made on the Mac.
            failedMatch("The display changed on the Mac.")
        case .refused: failedMatch("The Mac couldn’t match this window.")
        }
        publish()
    }

    private func failedMatch(_ reason: String) {
        let back = previousDisplay
        chooseFit(.whole)
        if let back, back != state.displays?.selected { write(.selectDisplay(id: back)) }
        say(reason + " Showing the whole desktop.", seconds: 6)
    }

    private func tellSize() {
        // The Mac already captures the fitted window at Retina detail. Neither a pinch
        // nor the resulting DisplayList / VideoConfig is a reason to change modes again.
        guard state.phase == .streaming, matchRequest == nil else { return }
        let s = size.request
        if let old = sentSize, old == s { return }
        sentSize = s
        log("view size \(s.w)x\(s.h)")
        write(.viewSize(w: UInt16(clamping: s.w), h: UInt16(clamping: s.h)))
    }

    private func tellFrameRate() {
        guard state.phase == .streaming, anyVisible, maxFps != sentMaxFps else { return }
        sentMaxFps = maxFps
        write(.setMode(mode: .fast, bitrateKbps: 0, maxFps: sentMaxFps))
    }

    private func decoderFailed(_ why: String) {
        guard state.phase == .streaming, visible, now - lastKeyframeRequest > 0.5 else { return }
        sessionLog.decodeFailed()
        log("decoder: \(why); asking for a whole picture")
        requestKeyframe()
    }

    private func requestKeyframe() {
        lastKeyframeRequest = now
        sessionLog.keyframeRequested()
        write(.requestKeyframe)
    }

    /// A frame reached the screen. Any thread.
    public func shown(decodeUs: UInt64, _ arrival: FrameArrival) {
        let shownUs = hostTimeMicros()
        queue.async {
            guard self.state.phase == .streaming else { return }
            self.meter.shown(decodeUs: decodeUs)
            // Waiting for the renderer mustn't turn a picture received before unlock into a desktop picture.
            self.pictureRule.shown(at: Double(arrival.receivedUs) / 1_000_000)
            self.sessionLog.shown(arrival, decodeUs: decodeUs, atUs: shownUs)
        }
    }

    // MARK: Is the host still there?

    /// After a handoff or a short absence give the old connection a chance to answer.
    /// A partial record counts too, just as it does during normal playback.
    private func checkStream() {
        probeAt = now
        write(.ping(clientTimeUs: hostTimeMicros()))
        lookForDirectWay(after: 1)
    }

    private func cancelStreamCheck() {
        guard state.phase == .streaming else { return }
        probeAt = nil
        race?.cancel()
        race = nil
    }

    private func ping() {
        pinger?.cancel()
        pingCount = 0
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now(), repeating: SilenceClock.every)
        t.setEventHandler { [weak self] in self?.pingTick() }
        pinger = t
        t.activate()
    }

    private func pingTick() {
        guard state.phase == .streaming else { return }
        // On a slow line the answers wait behind the video: what arrives is a sign of life, too.
        let received = [channel?.secondsSinceLastReceive, udp?.secondsSinceLastReceive].compactMap { $0 }.min()
        let quiet = silence.tick(now, received: received)
        if let start = probeAt {
            let elapsed = now - start
            if let received, received < elapsed {
                probeAt = nil
            } else if elapsed >= 2, quiet >= 2 {
                failed("\(state.name) stopped answering.", retryAfter: 0, .silent)
                return
            }
        }
        if silence.gone {
            failed("\(state.name) stopped answering.", .silent)
            return
        }
        let words = ConnectionSilence.text(after: quiet, on: state.host)
        if words != state.silence { state.silence = words; publish() }
        let none = visible && !gotPicture && now - streamStart > 3 && state.screenWords == nil ? setup.words.noPicture(state.name, type: state.host) : nil
        if none != state.noPicture { state.noPicture = none; publish() }
        // Leave room for a late timer tick before the host releases held keys (§3).
        write(.ping(clientTimeUs: hostTimeMicros()))
        defer { pingCount += 1 }
        guard pingCount % 2 == 0 else { return }
        size.tick(now)
        tellSize()
        streams.tick()
        if visible { picture(pictureRule.tick(at: Double(hostTimeMicros()) / 1_000_000)) }
        sound?.update()
        if video?.needsKeyframe == true { decoderFailed("it was too slow") }
        let sample = meter.sample(at: hostTimeMicros())
        var s = SessionStats(computer: state.name)
        s.video = state.video
        s.streamBytes = sample.bytes
        s.rates = lastSample.timeUs == 0 ? SessionRates() : SessionRates.between(lastSample, sample)
        s.rttMs = rttMs
        s.udp = videoOnUdp
        s.away = carrier.map { $0.direct == nil ? .relayed : .direct }
        s.view = sentSize ?? (0, 0)
        s.maxFps = Int(sentMaxFps)
        lastSample = sample
        onStats(s)
        if let line = sessionLog.periodIfDue(atUs: sample.timeUs, .init(bytes: sample.bytes, video: state.video, rttMs: rttMs, sound: nil)) { log(line) }
    }

    // MARK: The end

    private func closed(_ e: Error?) {
        if SecureChannel.viewerTimedOut(e) { return failed(SecureChannel.slowConnection(state.label), answered: true) }
        log("closed (\(e.map { "\($0)" } ?? "by the other side")) while \(state.phase)")
        switch state.phase {
        case .stopped, .paused, .idle: break
        case .streaming: failed("The connection was lost.", .closed)
        case .pairing: failed("Pairing failed: \(state.label) closed the connection.")
        default: failed("\(state.label) closed the connection.")
        }
    }

    /// This attempt or session is over; the next one follows by itself.
    /// `answered`: the computer itself, or another one at its address, was there and refused.
    private func failed(_ why: String, retryAfter: TimeInterval? = nil, _ trouble: Trouble? = nil, answered: Bool = false) {
        guard !over, state.phase != .stopped else { return }
        if way != nil, state.phase != .streaming { addressOnly = true }
        if race != nil, state.phase == .connecting || state.phase == .handshaking {
            return addressFailed(why) { [weak self] in self?.failed(why, retryAfter: retryAfter, trouble, answered: answered) }
        }
        if waitsForAway(why, answered: answered, orElse: { [weak self] in self?.failed(why, retryAfter: retryAfter, trouble, answered: answered) }) { return }
        if carrier != nil, state.phase != .streaming { awayRests.failed(.failed(why), now: now) }
        if state.phase == .streaming, let e = power.ended(now: now) {
            guard e == .restarting else { return stayAway(e) }
            waitForRestart()
        }
        if let b = backBy, setup.continuousNow() >= b { return stayAway(.restarting) }
        drop(why)
        guard anyVisible else {
            // In the background nothing is tried again; coming back does.
            state.phase = .paused
            state.overlay.busy(title: SessionCardText.connecting(state.label))
            publish()
            return
        }
        guard online else { return waitForNetwork() }
        let restarts = backBy != nil, delay = retryAfter ?? (restarts ? 2 : backoff.next()), t = now
        state.trouble = restarts && trouble != .keptOut ? .ended(.restarting) : trouble ?? .other(setup.words.fit(why))
        state.phase = .idle
        state.overlay.retrying(title: SessionCardText.retrying(state.label, wasStreaming: state.hasStreamed), detail: setup.words.fit(why), until: t + delay, now: t)
        publish()
        retry = after(delay) { [weak self] in self?.connect() }
        let c = DispatchSource.makeTimerSource(queue: queue)
        c.schedule(deadline: .now() + 0.25, repeating: 0.25)
        c.setEventHandler { [weak self] in if let self, self.state.overlay.tick(now: self.now) { self.publish() } }
        ticker = c
        c.activate()
    }

    /// Over until the user does something.
    private func stop(_ why: String, _ trouble: Trouble? = nil, last: ClientMessage? = nil) {
        drop(why, last: last)
        endExtras()
        backBy = nil
        state.trouble = trouble ?? .other(setup.words.fit(why))
        state.phase = .stopped
        state.overlay.stopped(title: SessionCardText.stopped(state.label, wasStreaming: state.hasStreamed), detail: setup.words.fit(why))
        publish()
    }

    /// `last`: what the other side should still hear. `left`: on purpose, so no transfer goes on later (§6.9).
    /// `keepsOthers`: the other addresses and the call through a meeting point go on.
    private func drop(_ why: String, last: ClientMessage? = nil, keepsOthers: Bool = false, left: Bool = false) {
        log("over: \(why)")
        generation += 1
        if !keepsOthers {
            cancelAway()
            race?.cancel()
            race = nil
            addressFailure = nil
        }
        way = nil
        portFinder?.cancel()
        portFinder = nil
        dialedPort = nil
        picture(pictureRule.ended())
        hostKey = nil
        before?.close()
        before = nil
        cancelRetry()
        deadline?.cancel()
        deadline = nil
        probeAt = nil
        pinger?.cancel()
        pinger = nil
        let last = last ?? (state.phase == .streaming ? .releaseAll : nil)
        let wasStreaming = state.phase == .streaming
        state.phase = .idle
        // Nothing of this reaches the host any more, but the motors stop.
        pen.release()
        state.padsActive = false
        lookAtPads()
        withPads { p, _, out in p.restart(&out) }
        stopClipboard()
        _ = typing.stop()
        typing.forgetHeld()
        filesLook?.cancel()
        filesLook = nil
        if let files {
            files.stop(lost: !left)
            DispatchQueue.main.async { [weak self] in
                guard let b = self?.browser else { return }
                b.onGetting = { $1.done?(nil) }
                b.disconnected("The connection was lost.")
            }
        }
        files = nil
        if left { keptFiles.forget() }
        video?.invalidate()
        video = nil
        sound?.end()
        sound = nil
        udp?.stop()
        udp = nil
        videoOnUdp = false
        if let ch = channel {
            // Closing right behind a message can lose it. The closure keeps the channel until it is out.
            if let last { ch.sendFinal(last.encoded, drainTimeout: 0.3, sendTimeout: 1) { _ = ch } } else { ch.close() }
        }
        channel = nil
        streams.lost()
        takeExtras()
        restoring = nil
        carrier = nil  // ends with the connection, once everything has arrived
        offeredServer = false
        helloSent = false
        pending = nil
        clipOffer = nil
        clipOn = false
        rttMs = nil
        state.pairing = nil
        matchTimeout?.cancel()
        matchTimeout = nil
        matchRequest = nil
        releaseToken = nil
        previousDisplay = nil
        state.ipadDisplay = nil
        state.matchResult = nil
        state.displays = nil
        state.caps = []
        state.padCaps = nil
        state.clipboard = false
        state.clipboardImages = false
        state.clipboardMaxBytes = 0
        state.files = nil
        state.soundOffered = false
        state.power = nil
        state.asksToHide = false
        state.asks = nil
        state.silence = nil
        state.noPicture = nil
        state.screenWords = nil
        state.unlocksHere = false
        state.overlay.streamEnded(frameOnScreen: wasStreaming || state.overlay.lastFrameKept)
    }
}
