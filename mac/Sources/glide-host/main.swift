import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network

struct HostSettings {
    var port: UInt16 = 7420
    /// This Mac's static key (host-key, see HostIdentity).
    var identity: Curve25519.KeyAgreement.PrivateKey
    var proofs = SessionProofs.off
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
    /// host.json `securityKeys.enabled` (PROTOCOL.md §7.8): offer the SSH agent kind to viewers.
    var securityKeysEnabled = false
    /// host.json `usb` (PROTOCOL.md §8): nil or off = no UsbCaps. Applies to running sessions too.
    var usb: USBSettings?
    /// host.json `power` and `privacyScreen` (PROTOCOL.md §12.5). They apply to running sessions too.
    var powerEnabled = true
    var privacyScreenEnabled = true
    /// host.json `udp.enabled` and not `GLIDE_UDP=0` (PROTOCOL.md §9.9): offer the UDP video path.
    var udpEnabled = true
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
        securityKeysEnabled = c.offersSecurityKeys
        usb = c.usb
        powerEnabled = c.power?.isEnabled ?? true
        privacyScreenEnabled = c.privacyScreen?.isEnabled ?? true
        udpEnabled = c.offersUdpVideo(env: ProcessInfo.processInfo.environment)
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
    Glide.app: control other computers, and (Settings → This Computer) let them control this Mac.
    `glide-viewer` is the same app under its viewer name (glide-viewer --help).
    usage: glide-host [--port N] [--fps N] [--bitrate-kbps N] [--max-width PX] [--display ID]
                      [--connect HOST[:PORT]] [--no-listen] [--tailscale-only] [--no-tailscale]
                                    (open Glide; the options apply while this computer may be controlled)
           glide-host --allow-control on|off|status (Settings → This Computer → "Allow this computer to be
                                             controlled"; in the running app when Glide runs)
           glide-host --tailscale-status    (print local Tailscale status and discovered peers)
           glide-host --agent-socket-path   (print the SSH agent socket a session forwards the PC's agent on)
           glide-host --ssh-agent-setup     (print the SSH_AUTH_SOCK line and the ~/.ssh/config lines that
                                             use it; Glide never changes SSH_AUTH_SOCK itself. Settings →
                                             Sharing → "Let a connected PC lend its security keys (SSH)")
           glide-host --pair                (open the 2-minute pairing window of the running host;
                                             in a terminal, wait for the viewer and type its code)
           glide-host --pair-code NNNNNN    (confirm the viewer that is waiting to pair, if the code
                                             matches what the PC shows; else decline it)
           glide-host --paired              (list paired viewers)
           glide-host --unpair NAME|KEY     (remove a paired viewer: name, key or fingerprint prefix)
           glide-host --identity            (print this Mac's key fingerprint)
           glide-host --version             (print the version and protocol version)
           glide-host --check-update-list [FILE] (print the keys that updates need and what this Glide makes
                                             of a signed list, as JSON; installs and changes nothing)
           glide-host --request-permissions (prompt for Screen Recording + Accessibility, wait, exit)
           glide-host --permission-status   (print whether both are granted, without prompting; run it
                                             with `open -W -a Glide --stdout F --args …` so
                                             the answer is about Glide, not the terminal)
           glide-host --input-monitoring-status (check optional viewer input access without prompting)
           glide-host --set-connect HOST[:PORT] (save the PC's address: the host dials it as well as listening;
                                                "" forgets it)
           glide-host --set-listen on|off      (off: nothing listens while an address to connect to is set; host.json "listen")
           glide-host --login-item on|off|unregister|status (start this app at login (the switch above
                      does this too); off also removes install.sh's LaunchAgent, unregister only
                      the app's own login item)
           glide-host --setup-preview OUT.png [--installer] (render the setup window to a PNG; no server)
           glide-host --settings-preview OUT.png [--tab NAME] [--dark] (render a Settings tab to a PNG: general,
                                                this-computer, display, sharing, advanced; no server)
           glide-host --drag-helper-preview     (open System Settings' Screen Recording list with the
                                                drag-into-the-list panel for 90 s; no server)
           glide-host --selftest-ui [--out DIR] (print the status menu per state + display-mode picks; no capture)
           glide-host --encode-bench [SECONDS]  (offline VideoToolbox encode timing, normal vs low-latency RC,
                                                synthetic 2560x1440 desktop content; no capture, no network;
                                                --held: pictures each encoder keeps back)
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

// The second process of the privacy screen (PrivacyHost.swift), before this one becomes an app.
if CommandLine.arguments.dropFirst().first == PrivacyGuard.argument { PrivacyHost.guardMain() }

// Started through a link outside the app (Homebrew's glide-host and glide-viewer in
// /opt/homebrew/bin): Bundle.main would be the link's folder (no bundle id, and the one-Glide check
// below would be skipped, so a second host could start). Run as the same command inside Glide.app
// instead: same process, arguments and terminal.
if let current = Bundle.main.executablePath,
   let inApp = GlideAppBundle.inAppCommand(resolvedExecutable: URL(fileURLWithPath: current).resolvingSymlinksInPath().path,
                                           invokedAs: CommandLine.arguments[0], currentExecutable: current),
   FileManager.default.isExecutableFile(atPath: inApp) {
    var cArgs: [UnsafeMutablePointer<CChar>?] = ([inApp] + CommandLine.arguments.dropFirst()).map { strdup($0) } + [nil]
    execv(inApp, &cArgs)
    FileHandle.standardError.write(Data("warning: couldn't run \(inApp) (\(String(cString: strerror(errno)))); continuing outside the app\n".utf8))
}

#if GLIDE_SECURE_SCREENS
// Packaging runs the signed viewer before distribution. Exercise ClientHello without
// opening the user's settings, pairing store, control socket or a network connection.
if GlideAppBundle.command(argv0: CommandLine.arguments[0]) == .viewer,
   CommandLine.arguments.dropFirst().elementsEqual([SecureScreensRelease.checkArgument]) {
    func bit23(managed: Bool, away: Bool) -> Int {
        let hello = ViewerHello.message(viewW: 1920, viewH: 1080, maxFps: 60, name: "mac",
                                        clipboard: false, files: false, udp: false, managed: managed, away: away)
        guard case let .hello(_, caps, _, _, _, _, _)? = try? ClientMessage.decode(hello.encoded) else { exit(1) }
        return Int((caps.rawValue >> 23) & 1)
    }
    print("direct=\(bit23(managed: false, away: false)) managed=\(bit23(managed: true, away: false)) away=\(bit23(managed: false, away: true))")
    exit(0)
}
#endif

// Reads nothing of this user's and creates nothing (UpdateMac.swift).
if CommandLine.arguments.dropFirst().first == UpdateListCheck.flag { exit(UpdateListCheck.main(Array(CommandLine.arguments.dropFirst(2)))) }

// Before anything can create it: whether host.json was already there decides the switch on an
// upgrade (AllowControl.initial).
let hostConfigExisted = FileManager.default.fileExists(atPath: HostConfig.url.path)

// `glide-viewer …` (the symlink in Contents/MacOS, Homebrew's link): the viewer's command line.
var viewerOptions = ViewerOptions()
if GlideAppBundle.command(argv0: CommandLine.arguments[0]) == .viewer {
    viewerOptions = ViewerCLI.run(Array(CommandLine.arguments.dropFirst()))
}
var args = GlideAppBundle.command(argv0: CommandLine.arguments[0]) == .viewer ? [] : Array(CommandLine.arguments.dropFirst())
func takeValue(_ flag: String) -> String? {
    guard let i = args.firstIndex(of: flag) else { return nil }
    guard i + 1 < args.count else { usage() }
    let v = args[i + 1]
    args.removeSubrange(i...i + 1)
    return v
}
if args.contains("-h") || args.contains("--help") { usage() }
if args.contains("--version") || args.contains("-V") { print(GlideVersion.banner("glide-host")); exit(0) }
// Security-key forwarding (PROTOCOL.md §7, docs/SECURITY_KEYS.md "Using it"): print only.
if args.contains("--agent-socket-path") { print(SSHAgentForwarding.path); exit(0) }
if args.contains("--ssh-agent-setup") { print(SSHAgentForwarding.setupText); exit(0) }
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
        print(Tailscale.formatStatusReport(probe: Tailscale.probe(allowUserPaths: true)), terminator: "")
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

// Separate from the two host permissions: install.sh treats any missing grant as a host problem.
if args.contains("--input-monitoring-status") {
    print("input-monitoring=\(CGPreflightListenEventAccess() ? "granted" : "missing")")
    exit(0)
}
if args.contains("--permission-status") {
    // Read-only, for install.sh: a fresh process sees a new Screen Recording grant, which the
    // --request-permissions process only sees after a relaunch.
    let control = switch ControlAccess.settled() { case .all: "granted"; case .someApps: "some-apps"; case .missing: "missing" }
    print("screen-recording=\(CGPreflightScreenCaptureAccess() ? "granted" : "missing") accessibility=\(control)")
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
        // own registration whatever else starts the host (install.sh, the .pkg), line 3 only what 1.0
        // and later registered (its own label).
        print("login-item=\(Instance.loginItem)")
        print("app-login-item=\(Instance.appLoginItemStatus)")
        print("own-login-item=\(Instance.ownLoginItemStatus)")
        exit(0)
    } catch { print("error: \(error.localizedDescription)"); exit(1) }
}
if args.contains("--request-permissions") {
    // Run from the app bundle so macOS attributes the grants to Glide itself. One after the other:
    // macOS 27.3 shows no question for the second, so Glide opens its page, with the steps beside it.
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let screen0 = CGPreflightScreenCaptureAccess(), ax0 = ControlAccess.settled() == .all
    print("Screen Recording: \(screen0 ? "granted" : "missing"), \(MacPermission.control.name): \(ax0 ? "granted" : "missing")")
    if !screen0, !CGRequestScreenCaptureAccess() {
        // After a denial macOS may skip the question. Always give the installer a way back.
        let page = MacPermission.screen(on: ProcessInfo.processInfo.operatingSystemVersion, installer: Instance.scriptIsAsking())
        PermissionDragHelper.openPrivacy(page)
        PermissionDragHelper.shared.show(page) { .missing }  // closed by the fresh check below
    }
    Thread.detachNewThread {
        var screen = screen0, asked = ax0
        var again = PageAgain(question: !screen0)
        var askedAt = Date()
        let deadline = Date().addingTimeInterval(600)
        while Date() < deadline {
            // Only a fresh process sees a new Screen Recording grant.
            if !screen {
                let r = Instance.run(Bundle.main.executablePath ?? CommandLine.arguments[0], ["--permission-status"])
                screen = PermissionProbe.answer(r, key: "screen-recording") == true
                if screen { DispatchQueue.main.async { PermissionDragHelper.shared.close() } }
            }
            if screen, ControlAccess.all { break }
            if screen, !asked {
                asked = true; askedAt = Date()
                DispatchQueue.main.async {
                    app.setActivationPolicy(.regular)  // for ⌘Tab and VoiceOver: the steps have a button
                    ControlAccess.request()
                }
            } else if screen, asked, again.due(at: Date().timeIntervalSince(askedAt), windows: DispatchQueue.main.sync { PermissionDragHelper.settingsWindows().count }),
                      ControlAccess.now == .missing {
                DispatchQueue.main.async { PermissionDragHelper.openPrivacy(MacPermission.control, retry: true) }
            }
            Thread.sleep(forTimeInterval: 1)
        }
        print("\(MacPermission.control.name): \(ControlAccess.all ? "granted" : "missing"); Screen Recording: \(screen ? "granted" : "missing")")
        exit(0)
    }
    app.run()
}

for legacy in ["--password", "--password-file", "--set-password-file"] where args.contains(legacy) {
    _ = takeValue(legacy)
    print("note: \(legacy) is ignored: Glide v2 pairs viewers instead of using a password (glide-host --pair)")
}

if let out = takeValue("--setup-preview") {  // offscreen render; never listens or captures
    let installer = args.contains("--installer")
    _ = NSApplication.shared
    let m = SetupModel(installer: installer ? ("0.8.0", "/Applications/Glide Host.app") : nil, actions: .init())
    m.refresh()
    Thread.sleep(forTimeInterval: 0.5)  // the Screen Recording check runs in a child process
    RunLoop.main.run(until: Date().addingTimeInterval(0.3))
    print(SetupWindowController.renderPreview(m, to: out, dark: args.contains("--dark")) ? "wrote \(out)" : "render failed")
    exit(0)
}

if let out = takeValue("--settings-preview") {  // offscreen render; never listens, captures or writes
    _ = NSApplication.shared
    let tab = takeValue("--tab").flatMap(SettingsModel.Tab.named) ?? .general
    TrustStore.shared.load(((try? ConfigFile.read(HostConfig.self, from: HostConfig.url)) ?? nil) ?? HostConfig())
    HostStatus.shared.update { $0.listenPort = 7420; $0.hostFingerprint = "eed3 85a2 4ef7 976a" }
    let m = SettingsModel(actions: .init())
    m.viewerFingerprint = "6b1f 09c2 d4e8 31a7"
    m.tab = tab
    m.refresh()
    print(SettingsWindowController.renderPreview(m, to: out, dark: args.contains("--dark")) ? "wrote \(out)" : "render failed")
    exit(0)
}

if args.contains("--drag-helper-preview") {  // opens System Settings' Screen Recording list; never listens or captures
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    PermissionDragHelper.openPrivacy(MacPermission.screen)
    PermissionDragHelper.shared.show(MacPermission.screen) { .missing }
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
        print(v == "off" ? "saved listen: false (nothing listens while an address to connect to is set)" : "listening (the default)")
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
if let v = takeValue("--allow-control") {  // Settings → This Computer, for scripts, install.sh and the .pkg
    guard ["on", "off", "status"].contains(v) else { usage() }
    // The running app changes it (and starts or stops hosting); else host.json, applied at launch.
    // A host from before 0.8 answers "error unknown …": then save it, as when nothing runs.
    if let reply = Instance.send(v == "status" ? "allow-control" : "allow-control \(v)"), !reply.hasPrefix("error unknown") {
        if reply.hasPrefix("error ") { print(reply); exit(1) }
        print(reply.replacingOccurrences(of: "ok ", with: "")); exit(0)
    }
    if v == "status" {
        let saved = ((try? ConfigFile.read(HostConfig.self, from: HostConfig.url)) ?? nil)?.allowControl
        print("allow-control \(saved == true || Instance.hasSystemAgent ? "on" : saved == false ? "off" : "unset")")
        exit(0)
    }
    do {
        try HostConfig.update { $0.allowControl = v == "on" }
        print("allow-control \(v) (saved; applies when Glide opens)")
        exit(0)
    } catch {
        FileHandle.standardError.write(Data("error: \(HostConfig.notSavedText(error, what: "the setting"))\n".utf8))
        exit(1)
    }
}

if args.first == UpdateHelper.flag { exit(UpdateHelper.main(Array(args.dropFirst()))) }  // started by Glide itself (UpdateMac.swift)

Instance.redirectLogIfNeeded()
// Anything still printed (rather than logged) reaches the log a line at a time: stdout to a file
// (redirected above, or launchd's StandardOutPath) is otherwise block-buffered until exit.
setvbuf(stdout, nil, _IOLBF, 0)
log("starting \(GlideVersion.banner("Glide")) (pid \(getpid()))\(Instance.launchdLabel.map { " by launchd (\($0))" } ?? "")")

var hostOptions = HostLaunchOptions()
if let v = takeValue("--port"), let n = UInt16(v) { hostOptions.port = n }
if let v = takeValue("--fps"), let n = Int(v) { hostOptions.fps = n }
if let v = takeValue("--bitrate-kbps"), let n = Int(v) { hostOptions.bitrateKbps = n }
if let v = takeValue("--max-width"), let n = Int(v) { hostOptions.maxWidth = n }
if let v = takeValue("--display"), let n = UInt32(v) { ActiveDisplay.pinned = n }
hostOptions.connect = takeValue("--connect")
hostOptions.noListen = args.contains("--no-listen")
args.removeAll { $0 == "--no-listen" }
hostOptions.tailscaleOnly = args.contains("--tailscale-only")
args.removeAll { $0 == "--tailscale-only" }
hostOptions.noTailscale = args.contains("--no-tailscale")
args.removeAll { $0 == "--no-tailscale" }
// `glide-viewer HOST` started Glide through Launch Services (below) and passed the connection on.
if let v = takeValue("--open-viewer") {
    guard let o = ViewerOptions(command: "open-viewer \(v)") else { usage() }
    viewerOptions = o
}
// -NSDocumentRevisionsDebugMode etc. (Xcode) and -psn_… (old Finder launches): AppKit's own.
args = args.enumerated().filter { i, a in
    !(a.hasPrefix("-NS") || a.hasPrefix("-Apple") || a.hasPrefix("-psn_")) && !(i > 0 && (args[i - 1].hasPrefix("-NS") || args[i - 1].hasPrefix("-Apple")))
}.map(\.element)
guard args.isEmpty else { print("unknown arguments: \(args)"); usage() }

/// GLIDE_HOST_TEST_MODE=1: protocol-only test instance (used with $GLIDE_HOST_CONFIG_DIR and
/// another --port to exercise handshake/pairing against the real viewer without disturbing a
/// running host): no capture, no display-mode changes, no power assertions, no status item, no
/// windows, no alerts; hosting is on whatever the switch says; an authenticated viewer gets a
/// ServerHello and nothing else.
let hostTestMode = ProcessInfo.processInfo.environment["GLIDE_HOST_TEST_MODE"] == "1"
if hostTestMode { log("TEST MODE: protocol only (no capture, no display changes, no UI)") }
HostShutdown.testMode = hostTestMode
let hosting = Hosting.shared
hosting.options = hostOptions
hosting.testMode = hostTestMode
let pairing = PairingController.shared
pairing.pairingAllowed = { Hosting.shared.isOn && ManagedHost.shared.policy.localPairingAllowed }
if !hostTestMode { pairing.announcement = PairingAnnouncement() }
pairing.refusalText = { Hosting.shared.isOn ? PairingController.pairingOffText : PairingController.hostingOffText }

let app = NSApplication.shared
if hostTestMode {
    let delegate = TestModeAppDelegate()
    app.setActivationPolicy(.prohibited)
    app.delegate = delegate
    pairing.startControlSocket()
    pairing.instanceCommand = { line in
        Instance.handle(line, showSetup: {}, quit: { reason in log("instance: \(reason)"); shutdown(reason: reason) })
    }
    hosting.start(reason: "test mode")
    SSHAgentForwarding.shared.removeStale()  // a socket a crashed Glide left (SSHAgentForwarding.swift)
    HostShutdown.installSignalHandlers()
    withExtendedLifetime(delegate) { app.run() }
    exit(0)
}

// `glide-viewer` from a terminal (or Homebrew's link) never becomes the Glide that hosts: macOS
// would attribute Screen Recording and Accessibility to the terminal. It hands the connection to
// the running Glide, or starts Glide.app through Launch Services with it; only when neither can
// take it (no app around this binary, or a Glide Host before 0.8 runs) does the session run here,
// viewer only (Hosting.viewerOnly: no hosting, no control socket, no login item).
var viewerOnly = false
if GlideAppBundle.command(argv0: CommandLine.arguments[0]) == .viewer {
    switch ViewerLaunch.decide(running: Instance.queryRunning().answered, inApp: Instance.isAppBundle) {
    case .handToRunning:
        let line = viewerOptions.target == nil ? "show-setup" : viewerOptions.command ?? "show-setup"
        log("instance: Glide is already running; \(viewerOptions.target.map { "handing it the connection to \($0)" } ?? "showing its window")")
        switch ViewerLaunch.refusal(reply: Instance.send(line)) {
        case nil: exit(0)
        case .runHere:
            log("instance: the running Glide has no viewer (an earlier release); connecting from this process, viewer only")
            viewerOnly = true
        case let .fail(reply)?:
            print("error: the running Glide didn't take the connection (\(reply)); quit it and try again")
            exit(1)
        }
    case .openApp:
        if Instance.openApp(viewer: viewerOptions) { exit(0) }
        viewerOnly = true
    case .viewerOnly:
        log("instance: not inside Glide.app; connecting from this process, viewer only")
        viewerOnly = true
    }
}

if viewerOnly {
    // Never the host: its exit must not unlink the running Glide's control socket, restore
    // displays or release input it never touched, or end the sessions of that Glide.
    HostShutdown.steps = HostShutdown.viewerOnly
}

if !viewerOnly, AppUpdates.mustWait {
    log("instance: an update is about to replace this copy of Glide; the new one starts by itself")
    exit(0)
}

// One Glide per user (Instance.swift). Only for the app bundle: a bare binary from `swift build`
// keeps the old behaviour.
let role: Instance.Role = Instance.isAppBundle && !viewerOnly ? Instance.resolveRole() : .primary
switch role {
case .primary: break
case .defer_:
    if viewerOptions.target != nil, let command = viewerOptions.command {
        log("instance: Glide is already running; handing it the connection to \(viewerOptions.target ?? "")")
        let reply = Instance.send(command)
        if reply != "ok" { print("error: the running Glide didn't take the connection (\(reply ?? "no answer")); quit it and try again"); exit(1) }
    } else {
        log("instance: Glide is already running; showing its window")
        Instance.send("show-setup")
    }
    exit(0)
case let .installer(version, path):
    // A new download (or another copy) while Glide runs: only offer to replace it.
    log("instance: Glide \(version ?? "(older)") is running from \(path ?? "?"); opening the installer")
    // This process has no control socket, displays or cloud connection of its own: an exit
    // must never unlink the running copy's socket. While it installs (the running copy may be
    // stopped and the new one not yet in place) Cmd-Q and signals wait for the install.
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
HostLog.shared.manageStandardLog()

if !viewerOnly, viewerOptions.target == nil, MoveToApplications.isNeeded { MoveToApplications.offer() }

// "Allow this computer to be controlled" (Hosting.swift): decided once, from host.json, or on an
// upgrade from what was there before.
hosting.viewerOnly = viewerOnly
hosting.loadSwitch(hostConfigExisted: hostConfigExisted)
let launchMode: AppLaunch.Mode = viewerOnly ? .window : AppLaunch.mode(launchd: Instance.launchdLabel != nil, allowControl: hosting.state.on,
                                                                          unreadable: hosting.state.source == .unreadable)
if launchMode == .removeLoginItem {
    // launchd started Glide but the switch is off: that job shouldn't exist (turned off while
    // another copy ran, or host.json changed). Remove it; that also stops this process.
    log("login item: started at login, but this computer isn't allowed to be controlled; removing the login item")
    do { try Instance.disableLoginItem() } catch { log("login item: \(error.localizedDescription)") }
    exit(0)
}
app.setActivationPolicy(launchMode == .background && !Instance.showWindowAfterHandoff ? .accessory : .regular)
let appDelegate = GlideAppDelegate(options: viewerOptions, launchMode: launchMode, showWindowAtLaunch: Instance.showWindowAfterHandoff)
app.delegate = appDelegate
// A viewer-only process isn't the Glide others hand connections to or ask to quit.
if !viewerOnly { pairing.startControlSocket() }
pairing.instanceCommand = { line in
    if let r = appDelegate.instanceCommand(line) { return r }
    return Instance.handle(line, showSetup: { GlideAppDelegate.shared?.handOver(ViewerOptions()) }, quit: { reason in
        log("instance: \(reason)")
        shutdown(reason: reason)
    })
}
if hosting.state.on { hosting.start(reason: launchMode == .background ? "started at login" : "opened") }
// An SSH agent socket a crashed (or killed) Glide left behind goes, unless something still serves
// it; a viewer-only process leaves it to the Glide that hosts.
if !viewerOnly { SSHAgentForwarding.shared.removeStale() }
if !viewerOnly { AppUpdates.shared.begin() }
// Graceful signals: the usual exit steps (Shutdown.swift: control socket, displays back, managed
// sessions ended and audit sent). A mirror set whose master vanishes is dissolved by macOS, which
// can leave the monitor in another mode, so the displays are restored first. Deferred while this
// copy is installing itself (Instance.finishInstall exits; a failed install runs the deferred
// shutdown).
HostShutdown.installSignalHandlers()
withExtendedLifetime(appDelegate) { app.run() }
