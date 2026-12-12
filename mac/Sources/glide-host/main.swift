import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network

struct HostSettings {
    var port: UInt16 = 7420
    /// This Mac's static key (host-key, see HostIdentity).
    var identity: Curve25519.KeyAgreement.PrivateKey
    var fps = StreamTuning.defaultFpsCap
    var bitrateKbps = 0
    var maxWidth = 3840
    var maxInFlightBytes = 6 * 1024 * 1024
    /// host.json `clipboard.enabled`: sync the clipboard with the viewer.
    var clipboardEnabled = true
    /// host.json `clipboard.syncConcealed`: also sync password-manager (concealed) items.
    var clipboardSyncConcealed = false
    /// host.json `audio.enabled` (and not `GLIDE_NO_AUDIO=1`): send system audio.
    var audioEnabled = true
    /// host.json `files` (PROTOCOL.md §6).
    var files = HostFileConfig()
    /// Prefer Tailscale addresses when dialing out and displaying addresses (`tailscale.preferTailscale`).
    var preferTailscale = true
    /// Listen and accept inbound LAN connections only on Tailscale (`tailscale.bindOnly` / `--tailscale-only`).
    var tailscaleBindOnly = false

    /// The host.json parts a Session reads when it starts (Settings window: next connection).
    mutating func applySharing(_ c: HostConfig) {
        clipboardEnabled = c.clipboard?.isEnabled ?? true
        clipboardSyncConcealed = c.clipboard?.syncsConcealed ?? false
        audioEnabled = c.audio?.isEnabled ?? true
        files = HostFileConfig(c.files)
    }

    mutating func applyTailscale(_ c: HostConfig) {
        preferTailscale = c.prefersTailscale
        tailscaleBindOnly = c.tailscaleBindOnly
    }
}

/// host.json reading and writing (the struct and its decisions are in GlideCore/HostConfig.swift).
extension HostConfig {
    static var dir: URL {
        let base: URL
        if let d = ProcessInfo.processInfo.environment["GLIDE_HOST_CONFIG_DIR"], !d.isEmpty {
            base = URL(fileURLWithPath: d, isDirectory: true)
        } else {
            base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("Glide", isDirectory: true)
        }
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return base
    }

    static var url: URL { dir.appendingPathComponent("host.json") }

    /// For reading only. Never overwrites an existing file it can't decode (that would drop the
    /// paired viewers); uses defaults in memory instead. To change the file, use `update`.
    static func load() -> HostConfig {
        do {
            if let c = try ConfigFile.read(HostConfig.self, from: url) { return c }
            // Create it under the update lock: another writer may have created it meanwhile, and
            // its change must not be replaced by defaults.
            return try ConfigFile.update(url, defaults: { HostConfig() }) { _ in }
        } catch {
            log("config: \(error); using defaults without saving — fix the file")
            return HostConfig()
        }
    }

    /// Read-modify-write of host.json for callers that show the error (setup window, CLI). A
    /// missing file starts from defaults; an existing file that can't be read or decoded is never
    /// overwritten: this throws `ConfigFile.Failure` and writes nothing. (`modify`, in
    /// DisplayModeController.swift, refuses the same way and only logs.) Every writer of host.json
    /// goes through here: it's locked across threads and processes, and keeps unknown keys.
    @discardableResult
    static func update(_ change: (inout HostConfig) -> Void) throws -> HostConfig {
        try ConfigFile.update(url, defaults: { HostConfig() }, change)
    }

    /// Why host.json can't be used, or nil when it's fine (or doesn't exist yet).
    static var problem: String? {
        do { _ = try ConfigFile.read(HostConfig.self, from: url); return nil } catch { return "\(error)" }
    }

    /// The message for a refused change (setup window, CLI).
    static func notSavedText(_ error: Error, what: String) -> String {
        "Couldn't save \(what): \(error). Nothing was changed, so your paired viewers are kept. Fix the file or move it away, then try again."
    }
}

func usage() -> Never {
    print("""
    usage: glide-host [--port N] [--fps N] [--bitrate-kbps N] [--max-width PX] [--display ID]
                      [--connect HOST[:PORT]] [--no-listen] [--tailscale-only] [--no-tailscale]
           glide-host --tailscale-status    (print local Tailscale status and discovered peers)
           glide-host --pair                (open the 2-minute pairing window of the running host;
                                             in a terminal, wait for the viewer and type its code)
           glide-host --pair-code NNNNNN    (confirm the viewer that is waiting to pair, if the code
                                             matches what the PC shows; else decline it)
           glide-host --paired              (list paired viewers)
           glide-host --unpair NAME|KEY     (remove a paired viewer: name, key or fingerprint prefix)
           glide-host --identity            (print this Mac's key fingerprint)
           glide-host --version             (print the version and protocol version)
           glide-host --request-permissions (prompt for Screen Recording + Accessibility, wait, exit)
           glide-host --permission-status   (print whether both are granted, without prompting; run it
                                             with `open -W -a "Glide Host" --stdout F --args …` so
                                             the answer is about Glide Host, not the terminal)
           glide-host --set-connect HOST[:PORT] (save the PC's address: the host dials it as well as listening;
                                                "" forgets it)
           glide-host --set-listen on|off      (off: nothing listens while a PC address is set; host.json "listen")
           glide-host --login-item on|off|unregister|status (start this app at login, like the setup
                      window's button; off also removes install.sh's LaunchAgent, unregister only
                      the app's own login item)
           glide-host --setup-preview OUT.png [--installer] (render the setup window to a PNG; no server)
           glide-host --settings-preview OUT.png [--tab NAME] [--dark] (render a Settings tab to a PNG: general,
                                                connection, display, viewers, sharing, advanced; no server)
           glide-host --drag-helper-preview     (open System Settings' Screen Recording list with the
                                                drag-into-the-list panel for 90 s; no server)
           glide-host --selftest-ui [--out DIR] (print the status menu per state + display-mode picks; no capture)
           glide-host --encode-bench [SECONDS]  (offline VideoToolbox encode timing, normal vs low-latency RC,
                                                synthetic 2560x1440 desktop content; no capture, no network)
           glide-host --virtual-display-selftest [--viewer WxH] [--hz N] [--yes]
                                               (CREATES temporary virtual displays for ~30 s and checks
                                                creation, HiDPI/1x, resizing, mirroring, removal on release
                                                and after exit; never touches physical displays' modes or
                                                arrangement; no capture, no network; docs/VIRTUAL_DISPLAY.md)
           glide-host --list-display-modes [ID] (print a display's current and usable modes; read-only)
      Latency tuning (env, see docs/LATENCY.md): GLIDE_FPS=N (like --fps), GLIDE_LL=1 (low-latency RC),
      GLIDE_SCK_QUEUE_DEPTH=N (default 5), GLIDE_SCK_INTERVAL=native|fps (minimumFrameInterval)
      --connect: also dial out to the viewer's PC (reconnects automatically). The host always
                 listens too, so whichever direction the network allows connects.
      Security v2: no password. A viewer pairs once (6-digit code confirmed on both screens) and
      is then recognized by its key. Config: ~/Library/Application Support/Glide (host.json,
      host-key; $GLIDE_HOST_CONFIG_DIR overrides).
    """)
    exit(2)
}

var args = Array(CommandLine.arguments.dropFirst())
func takeValue(_ flag: String) -> String? {
    guard let i = args.firstIndex(of: flag) else { return nil }
    guard i + 1 < args.count else { usage() }
    let v = args[i + 1]
    args.removeSubrange(i...i + 1)
    return v
}
if args.contains("-h") || args.contains("--help") { usage() }
if args.contains("--version") || args.contains("-V") { print(GlideVersion.banner("glide-host")); exit(0) }
if args.contains("--tailscale-status") {
    // LAN mode off (DisableLANMode, or the org's cached settings) turns Tailscale off too.
    let mc = ManagedConfig.read()
    // Only settings recorded for this CloudURL count (like CloudDevice): an enrollment or a
    // revocation record from another cloud leaves them unknown (LAN off, fail closed).
    let cached: OrgSettings? = mc.cloudURL.flatMap { url in
        let store = EnrollmentStore.file(for: .host, in: HostConfig.dir)
        if let e = (try? store.load()) ?? nil, e.isFor(url) { return e.settings }
        if let r = store.loadRevoked(), r.isFor(url) { return r.settings }
        return nil
    }
    if ManagedPolicy(settings: cached, config: mc, appVersion: GlideVersion.version).lanAllowed {
        print(Tailscale.formatStatusReport(probe: Tailscale.probe(allowUserPaths: true), preferOS: .windows), terminator: "")
    } else {
        print("LAN connections are turned off by policy, and Tailscale connections with them.")
    }
    exit(0)
}
if args.contains("--selftest-ui") { runSelfTestUI(outDir: takeValue("--out")) }  // offscreen; never captures
if let i = args.firstIndex(of: "--list-display-modes") {  // read-only
    runListDisplayModes(i + 1 < args.count ? UInt32(args[i + 1]) : nil)
}
if args.contains("--virtual-display-selftest-worker") {  // the self-test's child: creates the displays
    args.removeAll { $0 == "--virtual-display-selftest-worker" }
    runVirtualDisplaySelfTestWorker(viewer: takeValue("--viewer"), hz: takeValue("--hz").flatMap(Double.init))
}
if args.contains("--virtual-display-selftest") {  // explicit only: creates temporary virtual displays
    args.removeAll { $0 == "--virtual-display-selftest" }
    let yes = args.contains("--yes")
    runVirtualDisplaySelfTest(viewer: takeValue("--viewer"), hz: takeValue("--hz").flatMap(Double.init), skipCountdown: yes)
}
if let i = args.firstIndex(of: "--encode-bench") {  // offline; never captures or listens
    let secs = i + 1 < args.count ? Double(args[i + 1]) ?? 3 : 3
    runEncodeBench(seconds: secs)
}

if args.contains("--permission-status") {
    // Read-only, for install.sh: a fresh process sees a new Screen Recording grant, which the
    // --request-permissions process only sees after a relaunch.
    print("screen-recording=\(CGPreflightScreenCaptureAccess() ? "granted" : "missing") accessibility=\(AXIsProcessTrusted() ? "granted" : "missing")")
    exit(0)
}
if let v = takeValue("--login-item") {  // the setup window's Start at Login, for scripts/uninstall
    do {
        switch v {
        case "on": try Instance.enableLoginItem()
        case "off": try Instance.disableLoginItem()  // the app's login item and install.sh's LaunchAgent
        case "unregister": try Instance.unregisterAppLoginItem()  // the app's login item only
        case "status": break
        default: usage()
        }
        // Line 1 as before (install.sh of earlier releases matches it whole); line 2 is the app's
        // own registration whatever else starts the host (install.sh, the .pkg).
        print("login-item=\(Instance.loginItem)")
        print("app-login-item=\(Instance.appLoginItemStatus)")
        exit(0)
    } catch { print("error: \(error.localizedDescription)"); exit(1) }
}
if args.contains("--request-permissions") {
    // Run from the app bundle so macOS attributes the grants to Glide Host itself.
    let screen0 = CGPreflightScreenCaptureAccess(), ax0 = AXIsProcessTrusted()
    print("Screen Recording: \(screen0 ? "granted" : "missing"), Accessibility: \(ax0 ? "granted" : "missing")")
    if !screen0 { CGRequestScreenCaptureAccess() }
    if !ax0 { _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary) }
    let deadline = Date().addingTimeInterval(600)
    while Date() < deadline {
        // Screen Recording only reflects a new grant after relaunch; Accessibility updates live.
        if AXIsProcessTrusted() && (screen0 || CGPreflightScreenCaptureAccess()) { break }
        Thread.sleep(forTimeInterval: 1)
    }
    print("Accessibility: \(AXIsProcessTrusted() ? "granted" : "missing"); Screen Recording: \(CGPreflightScreenCaptureAccess() ? "granted" : "grant pending (takes effect on next launch)")")
    exit(0)
}

for legacy in ["--password", "--password-file", "--set-password-file"] where args.contains(legacy) {
    _ = takeValue(legacy)
    print("note: \(legacy) is ignored: Glide v2 pairs viewers instead of using a password (glide-host --pair)")
}

if let out = takeValue("--setup-preview") {  // offscreen render; never listens or captures
    let installer = args.contains("--installer")
    _ = NSApplication.shared
    let m = SetupModel(installer: installer ? ("0.2.0", "/Users/you/Applications/Glide Host.app") : nil, actions: .init())
    m.refresh()
    Thread.sleep(forTimeInterval: 0.5)  // the Screen Recording check runs in a child process
    RunLoop.main.run(until: Date().addingTimeInterval(0.3))
    print(SetupWindowController.renderPreview(m, to: out, dark: args.contains("--dark")) ? "wrote \(out)" : "render failed")
    exit(0)
}

if let out = takeValue("--settings-preview") {  // offscreen render; never listens, captures or writes
    _ = NSApplication.shared
    let tab = takeValue("--tab").flatMap(SettingsModel.Tab.init(rawValue:)) ?? .general
    TrustStore.shared.load(((try? ConfigFile.read(HostConfig.self, from: HostConfig.url)) ?? nil) ?? HostConfig())
    HostStatus.shared.update { $0.listenPort = 7420; $0.hostFingerprint = "eed3 85a2 4ef7 976a" }
    let m = SettingsModel(actions: .init())
    m.tab = tab
    m.refresh()
    print(SettingsWindowController.renderPreview(m, to: out, dark: args.contains("--dark")) ? "wrote \(out)" : "render failed")
    exit(0)
}

if args.contains("--drag-helper-preview") {  // opens System Settings' Screen Recording list; never listens or captures
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    SetupModel.openPrivacy("Privacy_ScreenCapture")
    PermissionDragHelper.shared.show(permission: "Screen Recording") { false }
    DispatchQueue.main.asyncAfter(deadline: .now() + 90) { exit(0) }
    app.run()
}

// Every command below reads or writes the config folder: it must be this user's and private
// (it holds this Mac's key and the paired viewers). Files an older build wrote 0644 become 0600.
do { try ConfigFile.secureDirectory(HostConfig.dir) } catch {
    FileHandle.standardError.write(Data("error: \(error)\n".utf8))
    log("config: \(error)")
    exit(1)
}
for name in ["host.json", "host-key", "host.json.lock"] where ConfigFile.tighten(HostConfig.dir.appendingPathComponent(name)) {
    log("config: \(name) was readable by other users; made it private (0600)")
}

// Pairing / identity commands talk to the running host over its control socket, or (--paired,
// --unpair, --identity with no host running) read and write the config folder: only once it is
// known to be private.
if args.contains("--pair") || args.contains("--paired") || args.contains("--unpair") || args.contains("--pair-code") || args.contains("--identity") {
    runTrustCommand(&args)  // exits
}

if let v = takeValue("--set-listen") {  // install.sh: "off" = host.json "listen": false; "on" = the default
    guard v == "on" || v == "off" else { usage() }
    do {
        try HostConfig.update { $0.listen = v == "off" ? false : nil }
        print(v == "off" ? "saved listen: false (nothing listens while a PC address is set)" : "listening (the default)")
        exit(0)
    } catch {
        FileHandle.standardError.write(Data("error: \(HostConfig.notSavedText(error, what: "the listen setting"))\n".utf8))
        exit(1)
    }
}
if let v = takeValue("--set-connect") {
    let target = v.trimmingCharacters(in: .whitespaces)
    do {
        try HostConfig.update { $0.connect = target.isEmpty ? nil : target }
        print(target.isEmpty ? "cleared the connect target" : "saved connect target \(target)")
        exit(0)
    } catch {
        FileHandle.standardError.write(Data("error: \(HostConfig.notSavedText(error, what: "the connect target"))\n".utf8))
        exit(1)
    }
}
var config = HostConfig.load()
Instance.redirectLogIfNeeded()
log("starting \(GlideVersion.banner("glide-host")) (pid \(getpid()))")
if config.password != nil || config.salt != nil || ProcessInfo.processInfo.environment["GLIDE_PASSWORD"] != nil {
    log("config: the v1 password (host.json salt/password, $GLIDE_PASSWORD) is no longer used — viewers pair with this Mac instead; host.json keeps it for a rollback to v1")
}
let identity: Curve25519.KeyAgreement.PrivateKey
do { identity = try HostIdentity.loadOrCreate() } catch { log("identity: \(error.localizedDescription)"); exit(1) }
let hostFingerprint = GlideHandshake.fingerprint(identity.publicKey.rawRepresentation)
log("identity: this Mac's key is \(hostFingerprint)")
TrustStore.shared.load(config)
HostStatus.shared.update { $0.hostFingerprint = hostFingerprint }
log("pairing: \(TrustStore.shared.list.count) paired viewer(s)\(TrustStore.shared.list.isEmpty ? " — open Glide → Pair New Viewer… (or glide-host --pair) to add one" : "")")

var settings = HostSettings(identity: identity)
if let v = takeValue("--port"), let n = UInt16(v) { settings.port = n }
settings.applySharing(config)
settings.applyTailscale(config)
if let v = ProcessInfo.processInfo.environment["GLIDE_FPS"], let n = Int(v), n > 0 { settings.fps = n }  // LaunchAgent-friendly
if let v = takeValue("--fps"), let n = Int(v) { settings.fps = n }
if let v = takeValue("--bitrate-kbps"), let n = Int(v) { settings.bitrateKbps = n }
if let v = takeValue("--max-width"), let n = Int(v) { settings.maxWidth = n }
if let v = takeValue("--display"), let n = UInt32(v) { ActiveDisplay.pinned = n }
let cliConnect = takeValue("--connect")
let noListenFlag = args.contains("--no-listen")
args.removeAll { $0 == "--no-listen" }
let cliTailscaleOnly = args.contains("--tailscale-only")
args.removeAll { $0 == "--tailscale-only" }
let cliNoTailscale = args.contains("--no-tailscale")
args.removeAll { $0 == "--no-tailscale" }
if cliTailscaleOnly { settings.tailscaleBindOnly = true }
if cliNoTailscale { settings.preferTailscale = false }
guard args.isEmpty else { print("unknown arguments: \(args)"); usage() }

/// GLIDE_HOST_TEST_MODE=1: protocol-only test instance (used with $GLIDE_HOST_CONFIG_DIR and
/// another --port to exercise handshake/pairing against the real viewer without disturbing a
/// running host): no capture, no display-mode changes, no power assertions, no status item, no
/// alerts; an authenticated viewer gets a ServerHello and nothing else.
let hostTestMode = ProcessInfo.processInfo.environment["GLIDE_HOST_TEST_MODE"] == "1"
if hostTestMode { log("TEST MODE: protocol only (no capture, no display changes, no UI)") }
HostShutdown.testMode = hostTestMode

// One host per user (Instance.swift). Only for the app bundle: a bare binary from `swift build`
// or a test instance with its own config folder keeps the old behaviour.
let role: Instance.Role = (Instance.isAppBundle && !hostTestMode) ? Instance.resolveRole() : .primary
switch role {
case .primary: break
case .defer_:
    log("instance: Glide Host is already running; showing its setup window")
    Instance.send("show-setup")
    exit(0)
case let .installer(version, path):
    // A new download (or another copy) while a host runs: only offer to replace it.
    log("instance: Glide Host \(version ?? "(older)") is running from \(path ?? "?"); opening the installer")
    let app = NSApplication.shared
    // This process has no control socket, displays or cloud connection of its own: an exit
    // must never unlink the running host's socket. While it installs (the running host may be
    // stopped and the new copy not yet in place) Cmd-Q and signals wait for the install.
    HostShutdown.steps = .init(armBackstop: HostShutdown.real.armBackstop, unlinkSocket: {}, restoreDisplays: { _ in }, endManaged: {})
    let installerDelegate = InstallerAppDelegate()
    app.delegate = installerDelegate
    HostShutdown.installSignalHandlers()
    let ctl = SetupWindowController(model: SetupModel(installer: (version, path), actions: .init()))
    SetupWindowController.shared = ctl
    ctl.show()
    withExtendedLifetime(installerDelegate) { app.run() }
    exit(0)
}
if !hostTestMode { HostLog.shared.manageStandardLog() }
let showSetupAtLaunch = Instance.isAppBundle && !hostTestMode && SetupModel.shouldShowAtLaunch()

// Permissions (the setup window asks for them itself, with explanations)
if hostTestMode || showSetupAtLaunch {} else if !CGPreflightScreenCaptureAccess() {
    log("Screen Recording permission missing — requesting (grant it in System Settings, then restart glide-host)")
    CGRequestScreenCaptureAccess()
}
if !hostTestMode && !showSetupAtLaunch && !AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary) {
    log("Accessibility permission missing — remote input will not work until granted")
}

// Listener
final class Server: @unchecked Sendable {
    private var settingsValue: HostSettings
    /// What the next session starts with (`updateSharing` changes it; a running session keeps its own).
    var settings: HostSettings { lock.lock(); defer { lock.unlock() }; return settingsValue }
    /// The LAN listener (nil while not listening: `listen: false`, or LAN mode off).
    private var listener: NWListener?
    /// host.json / command line want the LAN listener.
    private var wantsListen = false
    /// Org policy (ENTERPRISE.md §7): LAN mode on. Off = no listener, no dialer.
    private var lanAllowed = true
    /// The dial target set while LAN mode was off, restored when it comes back.
    private var dialTargetBeforeLANOff: String??
    /// Active session + connections still authenticating (an unauthenticated connection never
    /// touches the active session; see SessionRegistry).
    let sessions = SessionRegistry<Session>(maxPending: 4)
    var current: Session? { sessions.current }
    var nextId = 1
    let lock = NSLock()
    private var paused = false
    private var dialTarget: (host: String, port: UInt16)?
    /// The generation of the dial whose connection is in flight or whose session is running (nil:
    /// none). A second dial() for the same generation (kickDialer racing the re-check timer) backs off.
    private var dialInFlightGen: Int?
    /// Dial mode: consecutive sessions that ended without authenticating (backoff 2 s → 60 s).
    private var dialFailures = 0
    /// Dial mode: consecutive unreachable TCP connect failures (gentle backoff 2 s → 10 s).
    private var dialConnectFailures = 0
    /// The scheduled redial. `token` lets the work item tell whether it is still the scheduled one
    /// (kickDialer may have taken it over and dialed already).
    private var pendingRedial: (token: Int, work: DispatchWorkItem)?
    private var redialSeq = 0
    /// Dialing is held back until pairing opens (DialPolicy.waitForPairing); logged once per stretch.
    private var waitingForPairing = false
    /// Dialing is paused while another session is active (DialPolicy.waitForSession); resumed from `onEnd`.
    private var waitingForSession = false

    init(settings: HostSettings) throws {
        settingsValue = settings
    }

    /// Last dial error logged, so an unreachable PC doesn't log the same line every 2 s.
    private var lastDialError: String?
    /// Bumped by `setDialTarget`, so a redial scheduled for an old target does nothing.
    private var dialGeneration = 0
    /// Cached Tailscale status snapshot (`refreshTailscale`, every 60 s; nil while LAN mode is off).
    private var tailscaleStatus: TailscaleStatus?
    /// The first probe has answered (tailscale-only listening waits for it).
    private var tailscaleProbed = false
    /// The address the listener is bound to in tailscale-only mode (nil: all addresses).
    private var listenerBindIP: String?
    /// The PC's substituted Tailscale address failed before authenticating: dial only the
    /// configured address until the target changes.
    private var skipTailscaleSubstitute = false
    /// Probes run here, one at a time; `lastTailscaleLine` is only touched on it.
    private let tailscaleQueue = DispatchQueue(label: "glide.tailscale", qos: .utility)
    private var lastTailscaleLine: String?

    /// This Mac's Tailscale address in tailscale-only mode: IPv4, else IPv6 (as glide-host.exe).
    private static func bindIP(_ st: TailscaleStatus?) -> String? {
        guard let st, st.isRunning else { return nil }
        return st.selfNode?.ipv4 ?? st.selfNode?.ipv6
    }

    /// Probes Tailscale in the background (never while LAN mode is off: then it is hidden) and
    /// applies the answer: status for the menu/setup/dialer, and in tailscale-only mode a listener
    /// started, moved to a new Tailscale IP, or stopped when Tailscale is gone.
    func refreshTailscale() {
        tailscaleQueue.async { [self] in
            let probe: TailscaleProbe? = isLANAllowed ? Tailscale.probe() : nil
            setTailscaleStatus(probe?.status, probed: probe != nil)
            let line: String?
            switch probe {
            case let .running(st)?:
                let addr = st.selfPreferredAddress ?? "?"
                let ipNote = (st.selfNode?.ipv4).flatMap { $0 != addr ? " (\($0))" : nil } ?? ""
                let lan = Instance.localAddresses().filter { !Tailscale.isTailscaleIPv4($0.address) }.map(\.address)
                line = "tailscale: connected as \(addr)\(ipNote)" + (lan.isEmpty ? "" : "; LAN fallback: \(lan.joined(separator: ", "))")
            case let .notRunning(state, detail)?:
                let why = detail.flatMap { $0 != state.label && !$0.isEmpty ? " (\($0))" : nil } ?? ""
                line = "tailscale: \(state.label)\(why); using LAN addresses"
            case .notInstalled?, nil: line = nil
            }
            if let line, line != lastTailscaleLine { log(line) }
            lastTailscaleLine = line
        }
    }

    /// `probed`: `st` is the answer of a probe (false: cleared because LAN mode is off). A cleared
    /// status leaves the listener alone and makes tailscale-only listening wait for the next real
    /// probe, so LAN mode coming back doesn't briefly report "Tailscale is not running".
    func setTailscaleStatus(_ st: TailscaleStatus?, probed: Bool) {
        lock.lock()
        tailscaleStatus = st
        tailscaleProbed = probed
        let bindOnly = settingsValue.tailscaleBindOnly
        let manage = bindOnly && wantsListen && lanAllowed
        let want = Self.bindIP(st), have = listenerBindIP, listening = listener != nil
        lock.unlock()
        HostStatus.shared.update { $0.tailscale = st; $0.tailscaleOnly = bindOnly }
        guard probed, manage, !listening || want != have else { return }
        if listening {
            log(want == nil ? "server: Tailscale is gone; not listening (tailscale-only)" : "server: Tailscale address changed to \(want!)")
            stopListening()
        }
        if want != nil { startListening() } else { HostStatus.shared.update { $0.serverError = "Tailscale-only mode: Tailscale is not running" } }
    }

    func updateTailscale(_ c: HostConfig) {
        lock.lock()
        settingsValue.preferTailscale = c.prefersTailscale
        lock.unlock()
        log("settings: preferTailscale \(c.prefersTailscale ? "on" : "off")")
    }

    /// Change the PC to dial at runtime (setup window): nil stops dialing. The listener keeps
    /// running either way, so whichever direction the network allows connects.
    func setDialTarget(_ target: String?) {
        lock.lock()
        if !lanAllowed, target != nil {
            dialTargetBeforeLANOff = .some(target)
            lock.unlock()
            log("dialer: not dialing \(target!): LAN connections are turned off by the organization")
            return
        }
        dialGeneration += 1
        pendingRedial?.work.cancel(); pendingRedial = nil
        dialFailures = 0
        dialConnectFailures = 0
        lastDialError = nil
        waitingForPairing = false
        waitingForSession = false
        skipTailscaleSubstitute = false
        dialTarget = target.flatMap(Self.parseTarget)
        let t = dialTarget
        lock.unlock()
        HostStatus.shared.update { $0.dialTarget = t.map { "\($0.host):\($0.port)" }; $0.dialDetail = nil }
        if let t { dial(host: t.host, port: t.port) } else { log("dialer: off") }
    }

    static func parseTarget(_ s: String) -> (host: String, port: UInt16)? { DialPolicy.parseTarget(s) }

    /// Shown (menu, setup window) while dialing waits for the pairing window.
    static let waitingForPairingText = "waiting until pairing is opened on this Mac"

    /// Keep a connection to `host:port` alive, redialing after it drops. Idle while another
    /// session (a viewer that dialed in) is active, so there is only ever one, and while no viewer
    /// is paired and the pairing window is closed (DialPolicy): the PC could only be refused then,
    /// which would also grow its per-address backoff for this Mac.
    func dial(host: String, port: UInt16) {
        lock.lock()
        guard let t = dialTarget, t.host == host, t.port == port else { lock.unlock(); return }
        let isPaused = paused || !lanAllowed
        let generation = dialGeneration
        lock.unlock()
        let action = DialPolicy.next(paused: isPaused, sessionActive: sessions.current != nil,
                                     pairedViewers: TrustStore.shared.list.count,
                                     pairingOpen: PairingController.shared.window.isOpen())
        switch action {
        case .stop:
            lock.lock(); waitingForSession = false; waitingForPairing = false; lock.unlock()
            return
        case .waitForSession:
            lock.lock()
            waitingForPairing = false  // the viewer row replaces dialDetail
            // The active session's `onEnd` wakes us (resumeDialerIfWaitingForSession), so no 2 s
            // polling; a slow re-check stays as a safety net. Re-check after setting
            // `waitingForSession` so a concurrent end cannot be missed.
            if sessions.current != nil {
                waitingForSession = true
                lock.unlock()
                scheduleRedial(host: host, port: port, generation: generation, idle: true, delay: Self.idleRecheck)
                return
            }
            waitingForSession = false
            lock.unlock()
            scheduleRedial(host: host, port: port, generation: generation, idle: true)
            return
        case .waitForPairing:
            lock.lock()
            let already = waitingForPairing
            waitingForPairing = true
            waitingForSession = false
            // Re-check after setting `waitingForPairing` so a concurrent `kickDialer()` isn't missed.
            let readyNow = PairingController.shared.window.isOpen() || !TrustStore.shared.list.isEmpty
            if readyNow { waitingForPairing = false }
            lock.unlock()
            if readyNow {
                scheduleRedial(host: host, port: port, generation: generation, idle: true)
                return
            }
            if !already {
                log("dialer: no paired viewer and pairing is closed; not dialing \(host):\(port) until pairing opens (Pair New Viewer…)")
                HostStatus.shared.update { $0.dialTarget = "\(host):\(port)"; $0.dialDetail = Self.waitingForPairingText }
            }
            // Opening the pairing window dials right away (kickDialer); the slow re-check catches a
            // viewer paired some other way (e.g. `glide-host trust` from a shell).
            scheduleRedial(host: host, port: port, generation: generation, idle: true, delay: Self.idleRecheck)
            return
        case .dial:
            break
        }
        lock.lock()
        // One dial at a time per target: kickDialer and the re-check timer can both get here.
        if dialInFlightGen == generation { lock.unlock(); return }
        dialInFlightGen = generation
        waitingForPairing = false
        waitingForSession = false
        let tsStatus = skipTailscaleSubstitute ? nil : tailscaleStatus
        let preferTS = settingsValue.preferTailscale
        lock.unlock()
        HostStatus.shared.update {
            $0.dialTarget = "\(host):\(port)"
            if $0.dialDetail == nil || $0.dialDetail == Self.waitingForPairingText { $0.dialDetail = "connecting" }
        }
        let resolution = Tailscale.resolveDial(target: ViewerTarget(host: host, port: port), status: tsStatus, preferTailscale: preferTS)
        dialCandidate(resolution.candidates, index: 0, canonical: (host, port), generation: generation)
    }

    /// Clears the one-dial-at-a-time mark set in `dial` once this attempt is over.
    private func endDialAttempt(_ generation: Int) {
        lock.lock(); if dialInFlightGen == generation { dialInFlightGen = nil }; lock.unlock()
    }

    /// Dials `candidates[index]` (Tailscale.resolveDial: maybe the PC's Tailscale IPv4, then the
    /// configured address, always last). A substitute that doesn't connect within 4 s, fails, or
    /// whose session ends before any verdict hands over to the configured address without
    /// counting as a failed handshake (only the configured address's key matters); such a failure
    /// also stops substituting until the target changes. A verdict over the substitute (AuthResult,
    /// pairing declined or timed out) is final for this attempt (DialPolicy.tryNextCandidate).
    private func dialCandidate(_ candidates: [ViewerTarget], index: Int, canonical: (host: String, port: UInt16), generation: Int) {
        lock.lock()
        let wanted = generation == dialGeneration && lanAllowed
        lock.unlock()
        guard wanted else { endDialAttempt(generation); return }  // the target changed or LAN mode turned off meanwhile
        guard index < candidates.count else {
            endDialAttempt(generation)
            scheduleRedial(host: canonical.host, port: canonical.port, generation: generation)
            return
        }
        let cand = candidates[index]
        let isSubstitute = index + 1 < candidates.count
        let next = { [weak self] (why: String) in
            log("dialer: \(cand.display) (Tailscale for \(canonical.host):\(canonical.port)) \(why); trying \(candidates[index + 1].display)")
            self?.dialCandidate(candidates, index: index + 1, canonical: canonical, generation: generation)
        }
        guard let nwPort = NWEndpoint.Port(rawValue: cand.port) else {
            dialCandidate(candidates, index: index + 1, canonical: canonical, generation: generation)
            return
        }
        lock.lock()
        let queue = DispatchQueue(label: "glide.session.\(nextId)", qos: .userInteractive)
        let quiet = dialFailures > 2 || lastDialError != nil
        lock.unlock()
        let conn = NWConnection(host: NWEndpoint.Host(cand.host), port: nwPort, using: SecureChannel.tcpParameters())
        if !quiet { log("dialer: connecting to \(cand.display)\(isSubstitute ? " (Tailscale for \(canonical.host):\(canonical.port))" : "")") }
        let redial = { [weak self] in self?.scheduleRedial(host: canonical.host, port: canonical.port, generation: generation) }
        // Touched only on `queue` (state handler and deadline), so the first of them wins; this
        // also makes `failed` run at most once per candidate.
        var settled = false
        let failed = { [weak self] (e: NWError) in
            guard let self else { return }
            if isSubstitute { next("unreachable (\(e))"); return }
            let text = "\(e)"
            self.lock.lock()
            if self.dialInFlightGen == generation { self.dialInFlightGen = nil }
            let repeated = self.lastDialError == text
            self.lastDialError = text
            self.dialConnectFailures += 1
            self.lock.unlock()
            if !repeated { log("dialer: \(canonical.host):\(canonical.port) not reachable (\(text)); retrying with backoff (2–10 s)") }
            HostStatus.shared.update { $0.dialDetail = Self.dialErrorText(e) }
            redial()
        }
        if isSubstitute {
            queue.asyncAfter(deadline: .now() + 4) {
                guard !settled else { return }
                settled = true
                conn.cancel()
                next("didn't answer within 4 s")
            }
        }
        conn.stateUpdateHandler = { [weak self] st in
            guard let self else { return }
            switch st {
            case .ready where !settled:
                settled = true
                self.lock.lock()
                self.lastDialError = nil
                self.dialConnectFailures = 0
                let current = self.dialGeneration, lan = self.lanAllowed
                self.lock.unlock()
                // A dial that was in flight when the target changed or LAN mode turned off is dropped.
                guard LANGate.adoptsDialed(generation: generation, current: current, lanAllowed: lan) else {
                    self.endDialAttempt(generation)
                    log("dialer: dropping a connection to \(cand.display) that is no longer wanted\(lan ? "" : " (LAN mode is off)")")
                    conn.cancel()
                    return
                }
                // Hand the live connection to a Session (it re-installs its own state handler).
                self.adopt(conn, queue: queue, outbound: true, onEnd: { [weak self] s in
                    guard let self else { return }
                    // Only a failure before any verdict falls through; a declined/timed-out pairing
                    // or an AuthResult is final (the fallback is the same PC: a second prompt and
                    // another of its failed-attempt slots). The path below clears dialInFlightGen.
                    if DialPolicy.tryNextCandidate(isSubstitute: isSubstitute, authenticated: !s.failedAuth, answered: s.answered) {
                        self.lock.lock(); self.skipTailscaleSubstitute = true; self.lock.unlock()
                        next("ended before authenticating")
                        return
                    }
                    self.lock.lock()
                    self.dialFailures = s.failedAuth ? self.dialFailures + 1 : 0
                    if self.dialInFlightGen == generation { self.dialInFlightGen = nil }
                    // This redial (with its backoff) is the wake-up; resumeDialerIfWaitingForSession
                    // must not replace it with an idle 2 s one.
                    self.waitingForSession = false
                    self.lock.unlock()
                    redial()
                })
            case .waiting(let e) where !settled:
                settled = true
                conn.cancel()
                failed(e)
            case .failed(let e) where !settled:
                settled = true
                failed(e)
            default: break
            }
        }
        conn.start(queue: queue)
    }

    /// Safety re-check while dialing waits for the active session to end or for pairing to open;
    /// both normally wake the dialer directly (`onEnd`, `kickDialer`).
    static let idleRecheck: TimeInterval = 30

    /// Gentle backoff for unreachable TCP dial errors: the first 3 retries stay at 2 s for fast
    /// reconnects, then 4 s, 6 s, 8 s, capped at 10 s (a PC that comes back is found within 10 s).
    static func connectBackoffDelay(failures: Int) -> TimeInterval {
        guard failures > 3 else { return DialPolicy.interval }
        return min(10, DialPolicy.interval * Double(failures - 2))
    }

    /// Short, plain text for the menu and the setup window.
    static func dialErrorText(_ e: NWError) -> String {
        if case let .posix(code) = e {
            switch code {
            case .ECONNREFUSED: return "the PC answers, but Glide isn't waiting for this Mac there"
            case .ETIMEDOUT, .EHOSTUNREACH, .ENETUNREACH, .EHOSTDOWN: return "no answer (a firewall or the network may block it)"
            default: break
            }
        }
        if case .dns = e { return "the name doesn't resolve" }
        return "\(e)"
    }

    /// Redial after 2 s, longer after repeated failed handshakes (2 s doubling to 60 s) so an
    /// unpaired/impostor viewer isn't hammered, or with gentle backoff (2 s → 10 s) while the PC
    /// is unreachable. `kickDialer()` (pairing window opened) cuts it short. `delay` overrides it
    /// (idle re-checks).
    private func scheduleRedial(host: String, port: UInt16, generation: Int, idle: Bool = false, delay override: TimeInterval? = nil) {
        lock.lock()
        guard generation == dialGeneration else { lock.unlock(); return }
        let authFails = idle ? 0 : dialFailures
        let connectFails = idle ? 0 : dialConnectFailures
        let delay: TimeInterval
        if let override {
            delay = override
        } else if authFails > 0 {
            delay = DialPolicy.redialDelay(failures: authFails)
        } else if connectFails > 0 {
            delay = Self.connectBackoffDelay(failures: connectFails)
        } else {
            delay = DialPolicy.interval
        }
        redialSeq += 1
        let token = redialSeq
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.lock.lock()
            // Not ours any more: replaced, cancelled with a target change, or taken by kickDialer.
            let mine = self.pendingRedial?.token == token && generation == self.dialGeneration
            if mine { self.pendingRedial = nil }
            self.lock.unlock()
            if mine { self.dial(host: host, port: port) }
        }
        pendingRedial?.work.cancel()
        pendingRedial = (token, work)
        lock.unlock()
        if authFails > 1 { HostStatus.shared.update { $0.dialDetail = "viewer not accepted — retrying in \(Int(delay)) s" } }
        DispatchQueue.global().asyncAfter(deadline: .now() + delay, execute: work)
    }

    /// Resumes a dialer that went to sleep because another session was active. The only redial
    /// pending then is the slow safety re-check (dial() clears `waitingForSession` whenever it
    /// dials), which this replaces with the usual 2 s.
    private func resumeDialerIfWaitingForSession() {
        lock.lock()
        guard sessions.current == nil, waitingForSession, let t = dialTarget, !paused, lanAllowed else {
            lock.unlock()
            return
        }
        waitingForSession = false
        pendingRedial?.work.cancel(); pendingRedial = nil
        let gen = dialGeneration
        lock.unlock()
        scheduleRedial(host: t.host, port: t.port, generation: gen, idle: true)
    }

    /// The pairing window opened: forget the dial backoff and dial now if we're waiting (backing
    /// off, or holding back until pairing opens). A dial already in flight is left alone; if it
    /// fails, the reset backoff redials it after 2 s.
    func kickDialer() {
        lock.lock()
        dialFailures = 0
        dialConnectFailures = 0
        let w = pendingRedial?.work
        pendingRedial = nil  // the scheduled work item sees it is no longer the pending one
        let target = dialTarget
        let wasWaiting = waitingForPairing
        waitingForPairing = false
        // A dial already connecting (or streaming) is left alone; dial() would back off anyway.
        let active = !paused && lanAllowed && dialInFlightGen != dialGeneration
        lock.unlock()
        guard active, let target else { return }
        if let w, !w.isCancelled {
            w.cancel()
        } else if !wasWaiting {
            return
        }
        log("dialer: pairing window opened; \(wasWaiting ? "dialing" : "redialing") \(target.host):\(target.port) now")
        DispatchQueue.global().async { self.dial(host: target.host, port: target.port) }
    }

    /// Paired viewers were removed: end their sessions.
    func endSessions(of keys: [Data]) {
        for s in sessions.all where s.viewerKey.map(keys.contains) == true {
            log("server: ending session \(s.id) (viewer unpaired)")
            s.end()
        }
    }

    /// A managed session's bridged connection (ENTERPRISE.md §6.6): adopted like one the host
    /// dialed (never charged to the inbound rate limiter), accepted only for `sessionId`'s grant.
    func adoptRelay(_ conn: NWConnection, queue: DispatchQueue, sessionId: String, grants: GrantStore, audit: AuditReporter?,
                    onAuthenticated: @escaping (Session) -> Void, onEnd: @escaping (Session) -> Void) {
        adopt(conn, queue: queue, outbound: true, configure: { s in
            s.relaySessionId = sessionId
            s.grants = grants
            s.audit = audit
        }, onAuth: onAuthenticated, onEnd: onEnd)
    }

    /// `outbound`: the dialer opened `conn`; the session then stays out of the inbound rate limiter
    /// (the dialer has its own backoff, see `scheduleRedial`).
    private func adopt(_ conn: NWConnection, queue: DispatchQueue? = nil, outbound: Bool = false, configure: ((Session) -> Void)? = nil,
                       onAuth: ((Session) -> Void)? = nil, onEnd extra: ((Session) -> Void)? = nil) {
        lock.lock()
        let id = nextId; nextId += 1
        lock.unlock()
        let s = Session(id: id, connection: conn, settings: settings, queue: queue)
        s.outbound = outbound
        configure?(s)
        // A session refused before it starts never fires `onEnd`: run the caller's cleanup (a relay
        // bridge's) here instead, so nothing waits for a session that never ran.
        let refuse = { [weak self] in
            conn.cancel()
            extra?(s)
            self?.resumeDialerIfWaitingForSession()
        }
        // LAN mode is enforced at admission (ENTERPRISE.md §7): a LAN connection accepted by the
        // listener just before it stopped is refused here.
        guard LANGate.admits(relaySessionId: s.relaySessionId, lanAllowed: isLANAllowed) else {
            refuse()
            return
        }
        s.lanAllowed = { [weak self] in self?.isLANAllowed ?? false }
        s.managedBusy = { [weak self] in self?.sessions.managedBusy ?? false }
        // A paused host still answers the handshake preamble (status 2) so the viewer can say why.
        s.isPaused = { [weak self] in
            guard let self else { return true }
            self.lock.lock(); defer { self.lock.unlock() }
            return self.paused
        }
        var source = "\(conn.endpoint)"
        if case let .hostPort(host, _) = conn.endpoint { source = "\(host)" }
        // Tailscale-only mode: refuse non-Tailscale inbound LAN connections before handshake.
        if s.relaySessionId == nil && !outbound && settings.tailscaleBindOnly && !Tailscale.isTailscalePeerIP(source) {
            PeerLog.line(source, "server: refused non-Tailscale connection from \(source) (tailscale-only mode)")
            refuse()
            return
        }
        // Rate limits are per address bucket; a rate-limited peer still gets its status-3 answer
        // but may not push anyone else out. Outbound (dialed) and relay sessions are never evicted.
        let inbound = !outbound && s.relaySessionId == nil
        let rateLimited = inbound && PairingController.shared.backoff.blocked(source) != nil
        if let drop = sessions.admit(s, source: HandshakeBackoff.key(source), mayEvict: !rateLimited, protected: !inbound) {
            if drop === s {
                PeerLog.line(source, "server: too many unauthenticated connections; refusing connection \(id)")
                refuse()
                return
            }
            PeerLog.line(source, "server: too many unauthenticated connections; dropping pending session \(drop.id)")
            drop.end()
        }
        s.onPairing = { [weak self] s in self?.sessions.protect(s) }
        // Coalesced per address: an unauthenticated peer can open any number of connections.
        PeerLog.line(source, "server: connection \(id) with \(conn.endpoint) (authenticating)")
        s.onAuthenticated = { [weak self] s in
            guard let self else { return }
            self.lock.lock(); let isPaused = self.paused; self.lock.unlock()
            if isPaused { log("server: paused; closing session \(s.id)"); s.end(); return }
            if !LANGate.admits(relaySessionId: s.relaySessionId, lanAllowed: self.isLANAllowed) {
                log("server: LAN mode is off; closing LAN session \(s.id)"); s.end(); return
            }
            // Only now may the new viewer replace the active one, and never across managed and LAN
            // sessions (ENTERPRISE.md §6.7): a managed session is never replaced by a LAN viewer,
            // and never replaces a LAN session.
            let r = self.sessions.authenticated(s, managed: s.relaySessionId != nil)
            if r.refused {
                log("server: session \(s.id) refused: busy with \(s.relaySessionId == nil ? "a managed" : "another") session")
                if s.relaySessionId == nil { s.refuseBusy() } else { s.end() }
                return
            }
            if let old = r.replaced { log("server: session \(s.id) replaces session \(old.id)"); old.end() }
            onAuth?(s)
        }
        s.onEnd = { [weak self] ended in
            guard let self else { return }
            self.sessions.ended(ended)
            extra?(ended)
            self.resumeDialerIfWaitingForSession()
        }
        s.start()
    }

    /// Settings window: clipboard, audio and file-transfer options for the next session.
    func updateSharing(_ c: HostConfig) {
        lock.lock(); settingsValue.applySharing(c); let s = settingsValue; lock.unlock()
        log("settings: next session: clipboard \(s.clipboardEnabled ? "on" : "off")\(s.clipboardSyncConcealed ? " (concealed too)" : ""), audio \(s.audioEnabled ? "on" : "off"), files \(s.files.enabled ? "on" : "off") (receiving \(s.files.receive ? "on" : "off") into \(s.files.downloadDir.path))")
    }

    /// Whether the dialer has a PC to dial (setDialTarget with an address).
    var isDialing: Bool { lock.lock(); defer { lock.unlock() }; return dialTarget != nil }

    /// Ends the active session (menu). In dial mode the host redials after 2 s.
    func disconnect() { current?.end() }

    /// Paused: refuse new connections, stop dialing, and end any current/pending session.
    func setPaused(_ p: Bool) {
        lock.lock()
        paused = p
        let target = dialTarget
        // Resuming cancels any redial scheduled before the pause and dials afresh; pausing cancels
        // any pending redial immediately so we don't wake up unnecessarily.
        let needDial = !p && target != nil
        dialGeneration += 1
        pendingRedial?.work.cancel(); pendingRedial = nil
        waitingForPairing = false
        waitingForSession = false
        if !p { dialConnectFailures = 0 }
        lock.unlock()
        HostStatus.shared.update { $0.paused = p; if p { $0.dialDetail = nil } }
        log("server: \(p ? "paused" : "resumed")")
        if p {
            // A managed session still opening its relay (no Session yet) ends too, and frees the slot.
            if Thread.isMainThread { ManagedHost.shared.pausedByHostUser() } else { DispatchQueue.main.async { ManagedHost.shared.pausedByHostUser() } }
            // A managed session ended by pausing is ended by the person at this Mac: reported to
            // the cloud and audited like menu → End Session (ENTERPRISE.md §9).
            for s in sessions.all {
                if s.relaySessionId != nil {
                    let end = { ManagedHost.shared.endByHostUser(s) }
                    if Thread.isMainThread { end() } else { DispatchQueue.main.async(execute: end) }
                } else {
                    s.end()
                }
            }
        }
        if needDial, let t = target { dial(host: t.host, port: t.port) }
    }

    var isPaused: Bool { lock.lock(); defer { lock.unlock() }; return paused }

    /// Org policy changed (ENTERPRISE.md §7). Off: stop listening and dialing, end LAN sessions
    /// (managed sessions continue). On: listen and dial again as configured.
    func setLANAllowed(_ on: Bool) {
        lock.lock()
        guard on != lanAllowed else { lock.unlock(); return }
        lanAllowed = on
        let listen = wantsListen
        let restore = dialTargetBeforeLANOff
        dialTargetBeforeLANOff = nil
        let current = dialTarget
        lock.unlock()
        if on {
            log("server: LAN mode on")
            if listen { startListening() }
            refreshTailscale()
            if let r = restore { setDialTarget(r) } else if let t = current { dial(host: t.host, port: t.port) }
        } else {
            log("server: LAN mode turned off by the organization: not listening or dialing; managed sessions only")
            stopListening()
            lock.lock()
            dialTargetBeforeLANOff = .some(current.map { "\($0.host):\($0.port)" })
            dialGeneration += 1
            pendingRedial?.work.cancel(); pendingRedial = nil
            waitingForPairing = false
            waitingForSession = false
            dialConnectFailures = 0
            dialTarget = nil
            lock.unlock()
            // Not listening on purpose: an earlier listener error no longer applies.
            HostStatus.shared.update { $0.dialTarget = nil; $0.dialDetail = nil; $0.listenPort = nil; $0.serverError = nil }
            setTailscaleStatus(nil, probed: false)
            if PairingController.shared.window.isOpen() { PairingController.shared.cancelWindow(source: "LAN mode turned off") }
            for s in sessions.all where s.relaySessionId == nil {
                log("server: ending LAN session \(s.id) (LAN mode turned off)")
                s.end()
            }
        }
    }

    var isLANAllowed: Bool { lock.lock(); defer { lock.unlock() }; return lanAllowed }

    /// Listen on the LAN port (if LAN mode allows it now; otherwise once it is turned back on).
    func start() {
        lock.lock(); wantsListen = true; let on = lanAllowed; lock.unlock()
        if on { startListening() } else { log("server: not listening: LAN mode is turned off by the organization") }
    }

    /// The listener's callbacks, one serial queue for every listener (old and new), so a stale
    /// listener's last callbacks run in order with its replacement's.
    private let listenerQueue = DispatchQueue(label: "glide.listener")

    private func stopListening() {
        lock.lock(); let l = listener; listener = nil; listenerBindIP = nil; lock.unlock()
        guard let l else { return }
        // Its `.cancelled` callback is stale by then (no longer the current listener) and
        // changes nothing, so the status is cleared here.
        HostStatus.shared.update { $0.listenPort = nil }
        l.cancel()
    }

    private func startListening() {
        let params = SecureChannel.tcpParameters()
        let bindOnly = settings.tailscaleBindOnly
        var bindDesc = "port \(settings.port)"
        var bindIP: String?
        if bindOnly {
            lock.lock(); let ts = tailscaleStatus, probed = tailscaleProbed; lock.unlock()
            guard probed else {
                log("server: tailscale-only mode: waiting for Tailscale before listening")
                return
            }
            guard let ip = Self.bindIP(ts), let port = NWEndpoint.Port(rawValue: settings.port) else {
                log("server: tailscale-only mode is on, but Tailscale is not running; not listening (starts once Tailscale is up)")
                HostStatus.shared.update { $0.serverError = "Tailscale-only mode: Tailscale is not running" }
                return
            }
            params.requiredLocalEndpoint = NWEndpoint.hostPort(host: NWEndpoint.Host(ip), port: port)
            bindIP = ip
            bindDesc = "Tailscale \(ip):\(settings.port) (tailscale-only)"
        }
        let l: NWListener
        do {
            l = bindOnly ? try NWListener(using: params) : try NWListener(using: params, on: NWEndpoint.Port(rawValue: settings.port)!)
        } catch {
            log("server: can't create the listener: \(error)")
            HostStatus.shared.update { $0.serverError = "Can't listen on \(bindDesc): \(error)" }
            return
        }
        // Two callers may race here (Tailscale came up, LAN mode turned on): one listener wins.
        lock.lock()
        guard listener == nil else { lock.unlock(); l.cancel(); return }
        listener = l
        listenerBindIP = bindIP
        lock.unlock()
        // A listener that was stopped or replaced may still report `.ready`, `.failed` or
        // `.cancelled`: only the current one changes the status (or exits).
        let isCurrent = { [weak self, weak l] () -> Bool in
            guard let self, let l else { return false }
            self.lock.lock(); defer { self.lock.unlock() }
            return self.listener === l
        }
        /// Forgets the listener if it is still the current one; true then.
        let forget = { [weak self, weak l] () -> Bool in
            guard let self, let l else { return false }
            self.lock.lock(); defer { self.lock.unlock() }
            guard self.listener === l else { return false }
            self.listener = nil; self.listenerBindIP = nil
            return true
        }
        l.newConnectionHandler = { [weak self] conn in
            self?.adopt(conn)
        }
        l.stateUpdateHandler = { st in
            switch st {
            case .ready:
                guard isCurrent() else { return }
                log("server: listening on \(bindDesc)")
                HostStatus.shared.update { $0.listenPort = self.settings.port; $0.serverError = nil }
            case .failed(let e):
                guard forget() else { log("server: an old listener (\(bindDesc)) failed after it was replaced: \(e)"); return }
                log("server: listener failed: \(e)")
                HostStatus.shared.update { $0.serverError = "Can't listen on \(bindDesc): \(e)"; $0.listenPort = nil }
                // Port in use: another host (or app) has it. With a PC address the dialer still
                // works; otherwise nothing could connect, so exit (launchd retries later). A
                // managed host still takes sessions through Glide Cloud, and a tailscale-only
                // listener is rebuilt by the next Tailscale probe.
                self.lock.lock(); let dialing = self.dialTarget != nil; self.lock.unlock()
                if !dialing && !ManagedHost.shared.isManaged && !bindOnly {
                    // The usual exit steps (control socket, displays back), then exit 1.
                    DispatchQueue.main.async { shutdown(reason: "listener failed", code: 1) }
                }
            case .cancelled:
                if forget() { HostStatus.shared.update { $0.listenPort = nil } }
            default: break
            }
        }
        l.start(queue: listenerQueue)
    }
}

let app = NSApplication.shared
let sleepAssertion = hostTestMode ? nil : Power.preventSystemSleep()
if !hostTestMode { log(sleepAssertion != nil ? "power: preventing idle system sleep while the host runs" : "power: could not create sleep assertion") }
app.setActivationPolicy(.accessory)  // LSUIElement: menu-bar status item only
let server = try Server(settings: settings)
if !hostTestMode { DisplayModeController.shared.start(); VirtualDisplayManager.shared.start() }
ActiveDisplay.refreshNames()
if !hostTestMode {
    let ds = ActiveDisplay.displays()
    log("displays: " + (ds.isEmpty ? "none awake" : ds.map { "\($0.id) \($0.summary)\($0.isMain ? " (main)" : "")" }.joined(separator: "; "))
        + (ActiveDisplay.pinned.map { "; --display \($0)" } ?? ""))
}
let pairing = PairingController.shared
pairing.showAlerts = !hostTestMode
// Managed mode (ENTERPRISE.md): the managed settings and the cached org policy apply before the
// listener starts; the cloud connection starts after it.
let managed = ManagedHost.shared
if !hostTestMode { managed.prepare(identity: identity) }
managed.applyInitialPolicy(to: server)
pairing.pairingAllowed = { managed.policy.localPairingAllowed }
pairing.onOpen = { server.kickDialer() }
pairing.onRemove = { gone in server.endSessions(of: gone.compactMap(\.keyData)) }
pairing.startControlSocket()
let statusMenu = StatusMenu(actions: .init(disconnect: {
                                               if let s = server.current, s.relaySessionId != nil { managed.endByHostUser(s) } else { server.disconnect() }
                                           }, setPaused: { server.setPaused($0) },
                                           openPairing: { pairing.openWindow(source: "menu") },
                                           cancelPairing: { pairing.cancelWindow(source: "menu") },
                                           removeViewer: { v in
                                               let gone: [PairedViewer]
                                               do { gone = try TrustStore.shared.remove(matching: v.key) } catch {
                                                   // Fails closed: removed from memory and disconnected anyway; only the file is stale.
                                                   let removed = (error as? TrustStore.NotSaved)?.removed ?? []
                                                   log("pairing: removing “\(v.name)” via menu not saved: \(error); refused until the host restarts")
                                                   HostStatus.shared.note("Couldn't save the removal of “\(v.name)”: \(error). It is disconnected and refused until Glide Host restarts, then paired again. Fix the file or move it away, then remove it again.", warning: true)
                                                   server.endSessions(of: removed.compactMap(\.keyData))
                                                   return
                                               }
                                               for g in gone { log("pairing: removed viewer “\(g.name)” (\(g.fingerprint)) via menu") }
                                               server.endSessions(of: gone.compactMap(\.keyData))
                                           },
                                           sendFiles: { server.current?.sendFiles($0) ?? false },
                                           cancelFiles: { server.current?.cancelFiles() },
                                           selectDisplay: { server.current?.selectDisplay($0, by: .host) },
                                           showSetup: { showSetup() },
                                           showSettings: { showSettings() },
                                           connectNow: { if let pc = HostConfig.load().connect { server.setDialTarget(pc) } },
                                           stopDialing: { server.setDialTarget(nil) }),
                            showStatusItem: !hostTestMode)
HostNotifier.shared.setUp()
statusMenu.downloadDir = settings.files.downloadDir
log("files: transfer \(settings.files.enabled ? "on" : "off"), receiving \(settings.files.receive ? "on" : "off") into \(settings.files.downloadDir.path)")
/// The setup window (Setup.swift): at launch until finished, from the menu, when the app is
/// opened again from Finder, or when another copy asks (`show-setup`).
func showSetup() {
    guard !hostTestMode else { return }
    let ctl = SetupWindowController.shared ?? SetupWindowController(model: SetupModel(installer: nil, actions: .init(
        setDialTarget: { server.setDialTarget($0) },
        isDialing: { server.isDialing },
        openPairing: { pairing.openWindow(source: "setup window") },
        cancelPairing: { pairing.cancelWindow(source: "setup window") },
        showSettings: { showSettings() })))
    SetupWindowController.shared = ctl
    ctl.show()
}
/// The Settings window (Settings.swift): menu bar → Settings… (⌘,), or the setup window.
func showSettings() {
    guard !hostTestMode else { return }
    let ctl = SettingsWindowController.shared ?? SettingsWindowController(model: SettingsModel(actions: .init(
        setDialTarget: { server.setDialTarget($0) },
        isDialing: { server.isDialing },
        openPairing: { pairing.openWindow(source: "settings window") },
        cancelPairing: { pairing.cancelWindow(source: "settings window") },
        removeViewer: { v in
            let gone: [PairedViewer]
            do { gone = try TrustStore.shared.remove(matching: v.key) } catch {
                // Fails closed: removed from memory and disconnected anyway; only the file is stale.
                let removed = (error as? TrustStore.NotSaved)?.removed ?? []
                log("pairing: removing “\(v.name)” via settings window not saved: \(error); refused until the host restarts")
                HostStatus.shared.note("Couldn't save the removal of “\(v.name)”: \(error). It is disconnected and refused until Glide Host restarts, then paired again. Fix the file or move it away, then remove it again.", warning: true)
                server.endSessions(of: removed.compactMap(\.keyData))
                return
            }
            for g in gone { log("pairing: removed viewer “\(g.name)” (\(g.fingerprint)) via settings window") }
            server.endSessions(of: gone.compactMap(\.keyData))
        },
        sharingChanged: { c in
            server.updateSharing(c)
            statusMenu.downloadDir = HostFileConfig(c.files).downloadDir
        },
        tailscaleChanged: { c in server.updateTailscale(c) },
        showSetup: { showSetup() })))
    SettingsWindowController.shared = ctl
    ctl.show()
}
pairing.instanceCommand = { line in
    Instance.handle(line, showSetup: showSetup, quit: { reason in
        log("instance: \(reason)")
        shutdown(reason: reason)
    })
}
/// Reopening the running app (Finder, Dock, `open`) shows the setup window.
/// The installer role's app delegate: no quitting halfway through an install.
final class InstallerAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if Instance.installing.isSet { log("quit: ignored while installing"); return .terminateCancel }
        return .terminateNow
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        showSetup()
        return false
    }

    /// Not halfway through installing (Instance.installAndRelaunch): the old host may be stopped
    /// and the new copy not yet in place.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if Instance.installing.isSet { log("quit: ignored while installing"); return .terminateCancel }
        // Cmd-Q, logout, shutdown: the same steps as every exit (Shutdown.swift); AppKit exits.
        HostShutdown.prepare(reason: "application quit")
        return .terminateNow
    }
}
let appDelegate = AppDelegate()
app.delegate = appDelegate
if showSetupAtLaunch { DispatchQueue.main.async { showSetup() } }

// Tailscale (docs/TAILSCALE.md): probed in the background now and every 60 s, so one that starts
// or signs in after Glide Host (common at login) is picked up. Never on the main thread.
/// The Tailscale re-probe timer (a global, so it lives as long as the process).
var tailscaleTimer: DispatchSourceTimer?
if !hostTestMode {
    let t = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
    t.schedule(deadline: .now(), repeating: 60)
    t.setEventHandler { server.refreshTailscale() }
    t.resume()
    tailscaleTimer = t
}

// Always listen; also dial the PC when its address is known. Whichever direction the network
// allows connects (the dialer stays idle while a viewer that dialed in is connected).
if config.listensAtLaunch(cli: cliConnect, noListenFlag: noListenFlag) { server.start() } else { log("server: not listening (listen: false); dialing only") }
// After an update the login item may be registered but refused by launchd (Instance.swift).
if !hostTestMode { DispatchQueue.main.async { Instance.reviveLoginItemIfNeeded() } }
if let target = config.launchDialTarget(cli: cliConnect) { server.setDialTarget(target) }
else if let saved = config.connect { log("dialer: not dialing \(saved) at launch (connectAtLaunch is off); menu bar → Connect to PC, or Settings → Connection, dials it") }
if !hostTestMode { managed.start(server: server) }
// Graceful signals: the usual exit steps (Shutdown.swift: control socket, displays back, managed
// sessions ended and audit sent). A mirror set whose master vanishes is dissolved by macOS, which
// can leave the monitor in another mode, so the displays are restored first. Deferred while this
// host is installing itself (Instance.finishInstall exits; a failed install runs the deferred
// shutdown).
HostShutdown.installSignalHandlers()
app.run()
