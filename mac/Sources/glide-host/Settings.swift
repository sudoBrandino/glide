import AppKit
import GlideCore
import SwiftUI

/// Glide → Settings… (⌘,): the viewer's preferences (viewer.json) under General, and under This
/// Computer the switch "Allow this computer to be controlled" (Hosting.swift) with everything about
/// being controlled: status, paired devices, permissions. The rest of host.json is under Display,
/// Sharing and Advanced. Display and virtual-display choices go through their controllers (they
/// apply at once, like the menu); clipboard, audio and file transfer apply to the next connection;
/// listening applies after a restart. The setup window stays as an optional checklist.
final class SettingsModel: ObservableObject {
    struct Actions {
        /// Dial this PC now (nil stops dialing). The listener is unaffected.
        var setDialTarget: (String?) -> Void = { _ in }
        var isDialing: () -> Bool = { false }
        var openPairing: () -> Void = {}
        var cancelPairing: () -> Void = {}
        var removeViewer: (PairedViewer) -> Void = { _ in }
        /// Clipboard/audio/files changed: the next session uses them.
        var sharingChanged: (HostConfig) -> Void = { _ in }
        /// Tailscale preference changed.
        var tailscaleChanged: (HostConfig) -> Void = { _ in }
        var showSetup: () -> Void = {}
        /// viewer.json changed (the modifier mapping applies to running sessions at once).
        var viewerChanged: (ViewerConfig) -> Void = { _ in }
        /// Sign in to the organization (Glide Cloud) as a viewer.
        var signIn: () -> Void = {}
    }

    enum Tab: String, CaseIterable, Identifiable {
        case general, thisComputer = "this-computer", display, sharing, advanced
        var id: String { rawValue }
        var title: String { self == .thisComputer ? "This Computer" : rawValue.prefix(1).uppercased() + rawValue.dropFirst() }
        var symbol: String {
            switch self {
            case .general: return "gearshape"
            case .thisComputer: return "desktopcomputer"
            case .display: return "display"
            case .sharing: return "arrow.left.arrow.right"
            case .advanced: return "slider.horizontal.3"
            }
        }

        /// `--settings-preview --tab NAME`; the tab names of earlier releases still work.
        static func named(_ s: String) -> Tab? {
            switch s {
            case "connection": return .advanced
            case "viewers", "this", "host": return .thisComputer
            default: return Tab(rawValue: s)
            }
        }
    }

    let actions: Actions
    @Published var tab: Tab = .general
    /// Opening Updates explicitly should bring the top of General back into view.
    @Published var generalID = UUID()
    /// host.json as last read (defaults when there is none).
    @Published private(set) var config = HostConfig()
    /// host.json exists but can't be read: nothing is saved until it's fixed.
    @Published private(set) var configProblem: String?
    @Published private(set) var loginItem = Instance.loginItem
    @Published private(set) var status = HostStatus.shared.snapshot
    @Published private(set) var display = DisplaySettings()
    @Published private(set) var virtual = VirtualDisplayConfig()
    /// The connected viewer's session began with another "with a physical display" choice
    /// (`virtualMainPending`: "make it the main display"); it applies from the next connection.
    @Published private(set) var virtualModePending = false
    @Published private(set) var virtualMainPending = false
    /// The PC address field (saved with Save / Return).
    @Published var connectDraft = ""
    @Published var downloadDirDraft = ""
    @Published var error: String?
    /// What the last change does and when it applies.
    @Published var notice: String?
    /// The listen setting was changed: it only applies after a restart.
    @Published private(set) var needsRestart = false
    /// "Allow this computer to be controlled" and whether it can be changed here.
    @Published private(set) var allowControl = Hosting.shared.state.on
    @Published private(set) var allowLocked = Hosting.shared.state.locked
    /// DisableUSBRedirection is set (read every refresh): the USB switches are disabled.
    @Published private(set) var usbManagedOff = ManagedConfig.usbRedirectionDisabled()
    @Published private(set) var screen: MacPermission.Grant = .missing
    @Published private(set) var input: MacPermission.Grant = .missing
    @Published private(set) var control: MacPermission.Access = .missing
    @Published private(set) var addresses: [(address: String, interface: String)] = []
    /// viewer.json (General): nil while it can't be read.
    @Published private(set) var viewer: ViewerConfig? = ViewerConfig()
    @Published private(set) var viewerProblem: String?
    @Published private(set) var viewerManaged = ManagedViewer.shared.isManaged
    /// away.json (This Computer → From anywhere); nil while it can't be read.
    @Published private(set) var away: AwaySettings? = AwaySettings()
    /// The computer whose server went with it, while Settings still shows that.
    @Published private(set) var awayGone: String?
    @Published var awayDraft = ""
    @Published private(set) var awayError: String?
    /// This Mac's viewer key (the PC shows it when pairing); nil until known.
    var viewerFingerprint: String?
    /// Command-line flags of this run that override viewer.json.
    var noRemapFlag = false
    var fullscreenFlag = false

    private var timer: Timer?
    private var shownConnect: String??
    private var shownDownloadDir: String??

    init(actions: Actions) {
        self.actions = actions
    }

    func start() {
        refresh()
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.refresh() }
    }

    func stop() { timer?.invalidate(); timer = nil }

    func refresh() {
        do {
            let c = try ConfigFile.read(HostConfig.self, from: HostConfig.url) ?? HostConfig()
            if c != config { config = c }
            if configProblem != nil { configProblem = nil }
        } catch {
            let p = "\(error)"
            if p != configProblem { configProblem = p }
        }
        // Only replace a field's text when the saved value changed (the user may be typing).
        if shownConnect != .some(config.connect) { shownConnect = .some(config.connect); connectDraft = config.connect ?? "" }
        let dir = config.files?.downloadDir
        if shownDownloadDir != .some(dir) { shownDownloadDir = .some(dir); downloadDirDraft = dir ?? FileSettings.defaultDownloadDir }
        let li = Instance.loginItem
        if li != loginItem { loginItem = li }
        status = HostStatus.shared.snapshot
        let st = Hosting.shared.state
        if st.on != allowControl { allowControl = st.on }
        if st.locked != allowLocked { allowLocked = st.locked }
        let usbOff = ManagedConfig.usbRedirectionDisabled()
        if usbOff != usbManagedOff { usbManagedOff = usbOff }
        if ManagedViewer.shared.isManaged != viewerManaged { viewerManaged = ManagedViewer.shared.isManaged }
        refreshViewer()
        refreshAway()
        let ts = status.managed?.lanAllowed == false ? nil : status.tailscale
        let a = Tailscale.orderedLocalAddresses(tailscale: ts, lan: Instance.localAddresses(), preferTailscale: config.prefersTailscale)
        if a.map(\.address) != addresses.map(\.address) { addresses = a }
        refreshPermissions()
        let dm = DisplayModeController.shared
        dm.loadSettings()
        if dm.settings != display { display = dm.settings }
        let vd = VirtualDisplayManager.shared
        vd.loadConfig()
        if vd.config != virtual { virtual = vd.config }
        if vd.monitorModePending != virtualModePending { virtualModePending = vd.monitorModePending }
        if vd.makeMainPending != virtualMainPending { virtualMainPending = vd.makeMainPending }
    }

    func refreshPermissions(force: Bool = false) {
        let access = ControlAccess.now
        if access != control { control = access }
        if allowControl {
            let grant = PermissionProbe.screen.refresh(force: force)
            if screen != grant { screen = grant }
        }
        if tab == .general, !Hosting.shared.viewerOnly {
            let grant = PermissionProbe.input.refresh(force: force)
            if input != grant { input = grant }
        }
    }

    private func refreshViewer() {
        do {
            let c = try ViewerStore.load()
            if c != viewer { viewer = c }
            if viewerProblem != nil { viewerProblem = nil }
        } catch {
            let p = "\(error)"
            if viewer != nil { viewer = nil }
            if p != viewerProblem { viewerProblem = p }
        }
    }

    // MARK: From anywhere

    private func refreshAway() {
        let a = try? AwaySettings.load(HostAway.file)
        if a != away { away = a }
    }

    func setAway() {
        guard let link = AwayLink(awayDraft) else {
            awayError = "This isn’t the link of a Glide server. It looks like https://meet.example.org/#KEY."
            return
        }
        do { try AwaySettings.set(HostAway.file, link) } catch {
            awayError = "Couldn't save it: \(error)."
            return
        }
        log("away: server \(link.name) set in Settings")
        (awayError, awayDraft, awayGone) = (nil, "", nil)
        HostAway.shared.changed()
        refreshAway()
    }

    func turnAwayOff() {
        error = HostAway.shared.turnOff()
        refreshAway()
    }

    /// The section says it itself, once it is on the screen.
    func sawAway() {
        guard let a = away, a.unseen || a.gone != nil else { return }
        awayGone = a.gone
        HostAway.shared.seen()
        refreshAway()
    }

    var awayStatus: String {
        guard let a = away, a.link != nil else { return "" }
        if !allowControl { return "Used to reach your other computers. This one can’t be controlled." }
        if status.away == .off, config.tailscaleBindOnly, a.from != nil { return "Not used here: this Mac listens on Tailscale only." }
        return status.away.text ?? "Connecting to the server…"
    }

    // MARK: This Computer

    func setAllowControl(_ on: Bool) {
        if !on, let ends = Instance.live.turningOffEnds {
            let a = NSAlert()
            a.messageText = "Stop allowing this computer to be controlled?"
            a.informativeText = "\(ends) Paired devices stay paired."
            a.addButton(withTitle: "Turn Off")
            a.addButton(withTitle: "Cancel")
            guard a.runModal() == .alertFirstButtonReturn else { return }
        }
        if on, MoveToApplications.isNeeded {
            MoveToApplications.toBeControlled { [weak self] in self?.error = $0 }
            return refresh()
        }
        let problem = Hosting.shared.setAllowed(on, from: "Settings")
        error = problem
        notice = problem == nil && !on ? "This Mac can't be controlled now. Paired devices stay paired. Turn it on again to let them connect." : nil
        refresh()
    }

    // MARK: Viewer preferences (General)

    func setViewer(_ what: String, _ change: @escaping (inout ViewerConfig) -> Void) {
        var saved: ViewerConfig?
        let err = ViewerStore.update { c in change(&c); saved = c }
        if let err {
            error = "Couldn't save \(what): \(err). Fix viewer.json or move it away (it holds the computers you pinned)."
        } else if let saved {
            error = nil
            viewer = saved
            actions.viewerChanged(saved)
        }
    }

    func copyViewerFingerprint() {
        guard let f = viewerFingerprint else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(f, forType: .string)
        notice = "Copied this Mac's viewer key."
    }

    func revealViewerFile() {
        let url = ViewerPaths.config
        if FileManager.default.fileExists(atPath: url.path) { NSWorkspace.shared.activateFileViewerSelecting([url]) }
        else { NSWorkspace.shared.open(url.deletingLastPathComponent()) }
    }

    /// Read-modify-write of host.json; false (and `error` says why) when the file can't be used.
    @discardableResult
    private func save(_ what: String, _ change: (inout HostConfig) -> Void) -> HostConfig? {
        do {
            let c = try HostConfig.update(change)
            config = c
            error = nil
            return c
        } catch {
            self.error = HostConfig.notSavedText(error, what: what)
            return nil
        }
    }

    // MARK: General

    var startsAtLogin: Bool { loginItem == .on || loginItem == .onViaScript || loginItem == .needsApproval || loginItem == .managed }

    func openLog() { NSWorkspace.shared.open(StatusMenu.logURL()) }

    // MARK: Connection

    var connectProblem: String? { DialPolicy.validateTarget(connectDraft) }
    var connectDraftChanged: Bool { connectDraft.trimmingCharacters(in: .whitespaces) != (config.connect ?? "") }

    func saveConnect() {
        guard connectProblem == nil else { return }
        let t = connectDraft.trimmingCharacters(in: .whitespaces)
        guard let c = save("the address", { $0.connect = t.isEmpty ? nil : t }) else { return }
        shownConnect = .some(c.connect)
        connectDraft = c.connect ?? ""
        if let target = c.connect {
            // Dial the new address now only if Glide would anyway (at launch, or already dialing).
            if c.dialsAtLaunch || actions.isDialing() {
                actions.setDialTarget(target)
                notice = "Saved. Glide is connecting to \(target)."
            } else {
                notice = "Saved. Glide connects to \(target) when you click Connect Now (or choose Connect in the menu bar)."
            }
        } else {
            actions.setDialTarget(nil)
            notice = "Address removed. Glide only waits for the other computer to connect."
        }
    }

    func clearConnect() {
        connectDraft = ""
        saveConnect()
    }

    func setConnectAtLaunch(_ on: Bool) {
        guard save("the connect-at-launch setting", { $0.connectAtLaunch = on ? nil : false }) != nil else { return }
        notice = on ? "Glide connects to the other computer whenever it starts."
            : "Glide won't connect on its own when it starts. Use Connect Now, or choose Connect in the menu bar."
    }

    func connectNow() {
        guard let t = config.connect else { return }
        actions.setDialTarget(t)
        notice = "Connecting to \(t)…"
    }

    func stopConnecting() {
        actions.setDialTarget(nil)
        notice = "Stopped connecting. Glide still waits for the other computer to connect" + (config.dialsAtLaunch ? ", and connects out again when it restarts." : ".")
    }

    func setListen(_ on: Bool) {
        guard save("the listen setting", { $0.listen = on ? nil : false }) != nil else { return }
        needsRestart = true
        notice = "Takes effect when Glide restarts."
    }

    func setPreferTailscale(_ on: Bool) {
        guard let c = save("the Tailscale preference", {
            var t = $0.tailscale ?? TailscaleSettings()
            t.preferTailscale = on ? nil : false
            $0.tailscale = (t.preferTailscale == nil && t.bindOnly == nil) ? nil : t
        }) else { return }
        actions.tailscaleChanged(c)
        notice = on ? "Glide prefers Tailscale addresses when showing addresses and dialing out."
            : "Glide uses configured LAN/DNS addresses directly."
    }

    func setTailscaleBindOnly(_ on: Bool) {
        guard save("the Tailscale-only setting", {
            var t = $0.tailscale ?? TailscaleSettings()
            t.bindOnly = on ? true : nil
            $0.tailscale = (t.preferTailscale == nil && t.bindOnly == nil) ? nil : t
        }) != nil else { return }
        needsRestart = true
        notice = "Takes effect when Glide restarts."
    }

    func restart() { Instance.relaunch(reason: "Settings window") }

    // MARK: Display (through the controllers, like the menu: applied at once)

    func setPreference(_ p: DisplayModePreference) { DisplayModeController.shared.setPreference(p); refresh() }
    func setHighDPIChoice(_ c: HighDPIViewerChoice) { DisplayModeController.shared.setHighDPIChoice(c); refresh() }
    func setRestoreOnDisconnect(_ on: Bool) { DisplayModeController.shared.setRestoreOnDisconnect(on); refresh() }
    func setVirtualEnabled(_ on: Bool) { VirtualDisplayManager.shared.setEnabled(on); refresh() }
    func setMonitorMode(_ m: VirtualDisplayMonitorMode) { VirtualDisplayManager.shared.setMonitorMode(m); refresh() }
    func setMakeMain(_ on: Bool) { VirtualDisplayManager.shared.setMakeMain(on); refresh() }
    func setAlwaysOn(_ on: Bool) { VirtualDisplayManager.shared.setAlwaysOn(on); refresh() }

    // MARK: Viewers

    func pair() { actions.openPairing() }
    func cancelPairing() { actions.cancelPairing() }

    func unpair(_ v: PairedViewer) {
        let a = NSAlert()
        a.messageText = "Unpair “\(v.name)”?"
        a.informativeText = "This viewer will no longer be able to connect until it is paired again (Pair New Viewer…). If it is connected now, it is disconnected.\n\nKey \(v.fingerprint), paired \(Self.pairedDate(v.paired))"
        a.addButton(withTitle: "Unpair")
        a.addButton(withTitle: "Cancel")
        guard a.runModal() == .alertFirstButtonReturn else { return }
        actions.removeViewer(v)
        notice = "Unpaired “\(v.name)”."
        refresh()
    }

    static func pairedDate(_ iso: String) -> String {
        guard let d = ISO8601DateFormatter().date(from: iso) else { return iso }
        return DateFormatter.localizedString(from: d, dateStyle: .medium, timeStyle: .short)
    }

    // MARK: Sharing (next connection)

    private func saveSharing(_ what: String, _ change: (inout HostConfig) -> Void) {
        guard let c = save(what, change) else { return }
        actions.sharingChanged(c)
        notice = status.viewer == nil ? "Saved. Applies to the next connection." : "Saved. Applies from the next connection (disconnect the viewer to apply it now)."
    }

    func setClipboard(_ on: Bool) {
        saveSharing("the clipboard setting") { c in var s = c.clipboard ?? ClipboardSettings(); s.enabled = on ? nil : false; c.clipboard = s }
    }

    func setSyncConcealed(_ on: Bool) {
        saveSharing("the clipboard setting") { c in var s = c.clipboard ?? ClipboardSettings(); s.syncConcealed = on ? true : nil; c.clipboard = s }
    }

    func setAudio(_ on: Bool) {
        saveSharing("the audio setting") { c in var s = c.audio ?? AudioSettings(); s.enabled = on ? nil : false; c.audio = s }
    }

    func setFiles(_ on: Bool) {
        saveSharing("the file transfer setting") { c in var s = c.files ?? FileSettings(); s.enabled = on ? nil : false; c.files = s }
    }

    func setReceive(_ on: Bool) {
        saveSharing("the file transfer setting") { c in var s = c.files ?? FileSettings(); s.receive = on ? nil : false; c.files = s }
    }

    /// host.json `files.folders` (PROTOCOL.md §15.5). Counts at once, also for a window that is open.
    func setShowFiles(_ on: Bool) {
        guard let c = save("the setting for this Mac's files", { c in var s = c.files ?? FileSettings(); s.folders = on ? nil : false; c.files = s }) else { return }
        actions.sharingChanged(c)
        notice = on ? "Saved. Paired computers can look through this Mac's files." : "Saved. Nobody can look through this Mac's files any more."
    }

    /// host.json `securityKeys.enabled` (PROTOCOL.md §7.8). Unlike the rest of Sharing it applies
    /// at once: a connected PC is offered (or loses) the SSH agent with SkCaps.
    func setSecurityKeys(_ on: Bool) {
        guard let c = save("the security keys setting", { $0.securityKeys = on ? SecurityKeySettings(enabled: true) : nil }) else { return }
        actions.sharingChanged(c)
        notice = on ? "Saved. A connected PC can now lend its SSH agent; it is turned on there, for each session."
            : "Saved. Security-key forwarding is off, also for the connected PC."
    }

    /// host.json `usb` (PROTOCOL.md §8.7). Applies at once, like security keys: a connected PC
    /// gets a new UsbCaps, and a narrower one detaches what it no longer covers.
    func setUSB(_ on: Bool) {
        guard let c = save("the USB setting", { $0.usb = ($0.usb ?? USBSettings()).enabling(on) }) else { return }
        actions.sharingChanged(c)
        notice = !on ? "Saved. USB sharing is off, also for the connected PC."
            : VirtualUSBController.status == .ready ? "Saved. A connected PC can now share its USB devices with this Mac."
            : "Saved. This Mac can't present USB devices until Glide has Apple's approval."
    }

    /// host.json `usb.allow`: `hid_input` (keyboards and pointers) in or out.
    func setUSBInput(_ on: Bool) {
        guard let c = save("the USB setting", { $0.usb = ($0.usb ?? USBSettings()).allowingInput(on) }) else { return }
        actions.sharingChanged(c)
        notice = on ? "Saved. A PC can also share keyboards and mice: they type and click on this Mac."
            : "Saved. Keyboards and mice from the PC are no longer presented."
    }

    /// host.json `power` (PROTOCOL.md §12.5). Applies at once: a connected viewer gets a new PowerCaps.
    func setPower(_ on: Bool) {
        guard let c = save("the setting", { $0.power = on ? nil : SwitchSettings(enabled: false) }) else { return }
        actions.sharingChanged(c)
        notice = on ? "Saved. A connected device can lock, sleep, restart and shut down this Mac." : "Saved. The power commands are off, also for the connected device."
    }

    /// host.json `privacyScreen`. Applies at once: if this Mac's screens are black, it locks first.
    func setPrivacyScreen(_ on: Bool) {
        guard let c = save("the setting", { $0.privacyScreen = on ? nil : SwitchSettings(enabled: false) }) else { return }
        actions.sharingChanged(c)
        notice = on ? "Saved. A connected device can hide this Mac’s screen." : "Saved. Nobody can hide this Mac’s screen."
    }

    /// Settings → Sharing: whether this build can present USB devices (read when the tab draws).
    var usbStatus: String {
        if usbManagedOff { return "Turned off by your organization" }
        return VirtualUSBController.status.summary
    }

    /// The SSH_AUTH_SOCK and ~/.ssh/config lines (Glide never sets them itself).
    func copyAgentSetup() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(SSHAgentForwarding.setupText + "\n", forType: .string)
        notice = "Copied the SSH setup lines. Paste them in a terminal or at the top of ~/.ssh/config."
    }

    var resolvedDownloadDir: URL { HostFileConfig(config.files).downloadDir }

    func chooseDownloadDir() {
        let p = NSOpenPanel()
        p.title = "Received Files Folder"
        p.prompt = "Choose"
        p.message = "Files the viewer sends to this Mac are saved here."
        p.canChooseFiles = false
        p.canChooseDirectories = true
        p.canCreateDirectories = true
        p.allowsMultipleSelection = false
        p.directoryURL = resolvedDownloadDir
        guard p.runModal() == .OK, let u = p.url else { return }
        setDownloadDir(u.path)
    }

    /// `~` is kept (host.json is easier to read and survives a renamed home folder).
    func setDownloadDir(_ path: String?) {
        var value = path?.trimmingCharacters(in: .whitespaces)
        if let v = value {
            let home = FileManager.default.homeDirectoryForCurrentUser.path
            if v == home { value = "~" } else if v.hasPrefix(home + "/") { value = "~" + v.dropFirst(home.count) }
        }
        if value == FileSettings.defaultDownloadDir || value?.isEmpty == true { value = nil }
        saveSharing("the received files folder") { c in var s = c.files ?? FileSettings(); s.downloadDir = value; c.files = s }
        shownDownloadDir = nil
        refresh()
    }

    func revealDownloadDir() {
        let d = resolvedDownloadDir
        try? FileManager.default.createDirectory(at: d, withIntermediateDirectories: true)
        NSWorkspace.shared.activateFileViewerSelecting([d])
    }

    // MARK: Advanced

    func revealConfig() { NSWorkspace.shared.activateFileViewerSelecting([HostConfig.url]) }

    func resetSettings() {
        let a = NSAlert()
        a.alertStyle = .warning
        a.messageText = "Reset Glide's settings?"
        a.informativeText = "Every setting goes back to its default: the address to connect to is removed and connecting out stops, the display mode is Automatic, the virtual display is on, clipboard, audio and file transfer are on, and security-key forwarding is off.\n\nYour paired viewers, this Mac's key and the login item are kept."
        a.addButton(withTitle: "Reset")
        a.addButton(withTitle: "Cancel")
        guard a.runModal() == .alertFirstButtonReturn else { return }
        let wasListening = config.listen != false
        guard let c = save("the reset", { $0 = $0.resettingPreferences() }) else { return }
        DisplayModeController.shared.resetPreferences()
        VirtualDisplayManager.shared.resetPreferences()
        actions.setDialTarget(nil)
        actions.sharingChanged(c)
        if !wasListening { needsRestart = true }
        notice = "Settings reset." + (wasListening ? "" : " Listening starts when Glide restarts.")
        shownConnect = nil
        shownDownloadDir = nil
        refresh()
    }
}

// MARK: - View

struct SettingsView: View {
    @ObservedObject var m: SettingsModel
    @StateObject private var updates = UpdatesModel()

    var body: some View {
        VStack(spacing: 0) {
            if let p = m.configProblem {
                Text("Settings can't be saved: \(p). Glide won't overwrite it, so your paired viewers are kept. Fix the file, or move it away to start over.")
                    .foregroundStyle(.red).font(.callout).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding([.horizontal, .top], 16)
            }
            TabView(selection: $m.tab) {
                general.id(m.generalID).tabItem { Label("General", systemImage: SettingsModel.Tab.general.symbol) }.tag(SettingsModel.Tab.general)
                thisComputer.tabItem { Label("This Computer", systemImage: SettingsModel.Tab.thisComputer.symbol) }.tag(SettingsModel.Tab.thisComputer)
                displayTab.tabItem { Label("Display", systemImage: SettingsModel.Tab.display.symbol) }.tag(SettingsModel.Tab.display)
                sharing.tabItem { Label("Sharing", systemImage: SettingsModel.Tab.sharing.symbol) }.tag(SettingsModel.Tab.sharing)
                advanced.tabItem { Label("Advanced", systemImage: SettingsModel.Tab.advanced.symbol) }.tag(SettingsModel.Tab.advanced)
            }
            .tabsAboveContent()
            .onChange(of: m.tab) { _, _ in m.refreshPermissions(force: true) }
            .padding(.top, 8)
            if m.error != nil || m.notice != nil || m.needsRestart { footer }
        }
        .frame(width: 620, height: 560)
        .background(Color(nsColor: .windowBackgroundColor))
        .tint(Brand.accentColor)
    }

    private var footer: some View {
        HStack(spacing: 8) {
            if let e = m.error {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
                Text(e).foregroundStyle(.red).font(.callout).textSelection(.enabled).lineLimit(3)
            } else if let n = m.notice {
                Image(systemName: "info.circle").foregroundStyle(.secondary)
                Text(n).foregroundStyle(.secondary).font(.callout).lineLimit(3)
            }
            Spacer(minLength: 8)
            if m.needsRestart { Button("Restart Glide") { m.restart() } }
        }
        .frame(minHeight: 28)
        .padding(.horizontal, 20).padding(.vertical, 10)
    }

    private func toggle(_ title: String, _ value: Bool, _ set: @escaping (Bool) -> Void) -> some View {
        Toggle(title, isOn: Binding(get: { value }, set: set))
    }

    private func note(_ s: String) -> some View {
        Text(s).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
    }

    // MARK: General

    /// Glide Cloud (ENTERPRISE.md): who manages this Mac and what that changes.
    @ViewBuilder private var organization: some View {
        if let g = m.status.managed {
            Section {
                LabeledContent("Status", value: g.summary)
                if let d = g.deviceName { LabeledContent("This Mac in the console", value: d) }
                if let u = g.cloudURL { LabeledContent("Glide Cloud", value: u) }
                if let e = g.enrolledAt { LabeledContent("Enrolled", value: SettingsModel.pairedDate(e)) }
                if g.updateRequired {
                    Text("This version (\(GlideVersion.version)) is older than your organization's minimum (\(g.minAppVersion ?? "?")). Update Glide to accept sessions through Glide Cloud.")
                        .foregroundStyle(.red).font(.callout).fixedSize(horizontal: false, vertical: true)
                }
                if !g.lanAllowed { note("LAN connections are \(g.lanOffReason ?? "off"): viewers connect through Glide Cloud only.") }
                else if !g.pairingAllowed { note("Pairing new viewers on the local network is turned off by \(g.orgName ?? "your organization").") }
                ForEach(g.problems, id: \.self) { p in Text(p).font(.callout).foregroundStyle(.orange) }
            } header: {
                Text(g.orgName.map { "Managed by \($0)" } ?? "Organization")
            } footer: {
                note("People your organization allows connect through Glide Cloud with their work account. You see who is connected in the menu bar and can end the session there at any time.")
            }
        }
    }

    /// Glide Cloud as a viewer (ENTERPRISE.md): sign in to connect to the organization's computers.
    @ViewBuilder private var viewerOrganization: some View {
        let mv = ManagedViewer.shared
        if m.viewerManaged {
            Section {
                LabeledContent("Status", value: mv.status?.summary ?? "Managed")
                if let u = mv.user { LabeledContent("Signed in as", value: u.label) } else if mv.isEnrolled { LabeledContent("Signed in as", value: "Not signed in") }
                if let why = mv.lanBlockedReason { note("LAN connections are \(why).") }
                if mv.policy.updateRequired { Text("Update required: \(mv.orgName) requires \(mv.policy.minAppVersion ?? "?") or later.").font(.callout).foregroundStyle(.red) }
                HStack {
                    Spacer()
                    if mv.isSignedIn { Button("Sign Out") { mv.signOut(); m.refresh() } }
                    else { Button("Sign In…") { m.actions.signIn() }.disabled(!mv.isEnrolled) }
                }
            } header: {
                Text("Your organization")
            }
        }
    }

    private var keyboardPermissions: some View {
        Section {
            if Hosting.shared.viewerOnly {
                note("Open Glide from Applications to change keyboard permissions for Glide.")
            } else {
                permissionRow(MacPermission.control, m.control == .all ? .allowed : .missing,
                              why: m.control == .someApps
                                ? "Glide can control only chosen apps. To send system shortcuts, click Allow… and choose Override System Protections."
                                : "Send ⌘Tab, ⌘Space and media keys to the other computer while the session has focus.") {
                    ControlAccess.request()
                }
                permissionRow(MacPermission.input, m.input) { PermissionProbe.input.request() }
            }
        } header: {
            Text("Keyboard permissions (optional)")
        } footer: {
            note("You can connect and type without these permissions. If system shortcuts stay on this Mac, check \(MacPermission.control.name) first.")
        }
    }

    private var general: some View {
        let v = m.viewer
        return Form {
            UpdateSection(model: updates, hosting: m.allowControl) { command in
                NSPasteboard.general.clearContents()
                m.notice = NSPasteboard.general.setString(command, forType: .string)
                    ? "Copied the Homebrew command." : "Couldn’t copy the command. Select it and press ⌘C."
            }
            .onAppear { updates.refresh() }
            viewerOrganization
            Section {
                if let p = m.viewerProblem {
                    Text("Can't read viewer.json (\(p)). Fix or move the file; these can't be changed until then.")
                        .foregroundStyle(.red).font(.callout).fixedSize(horizontal: false, vertical: true)
                }
                toggle("Map Mac modifier keys to PC keys", v?.remapModifiers ?? true) { on in m.setViewer("the modifier mapping") { $0.remapModifiers = on } }
                    .disabled(v == nil)
                note("For Windows and Linux computers: Command → Control, Control → Windows, Option → Alt, so ⌘C, ⌘V and ⌘Z do what they do on the Mac. Off: keys are sent as they are (Command → Windows)."
                     + (m.noRemapFlag ? " This run was started with --no-remap, which turns mapping off until Glide restarts." : ""))
                toggle("Open sessions in full screen", v?.startFullScreen ?? false) { on in m.setViewer("the full screen setting") { $0.startFullScreen = on } }
                    .disabled(v == nil)
                if m.fullscreenFlag { note("This run was started with --fullscreen.") }
                Picker("Stream resolution", selection: Binding(get: { v?.streamResolution ?? .display },
                                                               set: { r in m.setViewer("the stream resolution") { $0.streamResolution = r } })) {
                    ForEach(StreamResolution.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                .disabled(v == nil)
                Picker("Frame rate", selection: Binding(get: { v?.maxFrameRate ?? .display },
                                                        set: { r in m.setViewer("the frame rate") { $0.maxFrameRate = r } })) {
                    ForEach(FrameRateLimit.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                .disabled(v == nil)
                note("Glide matches this Mac's display. A limit uses less data, for a slow or metered connection. Both are also under Controls in a session.")
                Picker("Video bitrate", selection: Binding(get: { v?.bitratePreset ?? .automatic },
                                                           set: { r in m.setViewer("the video bitrate") { $0.bitratePreset = r } })) {
                    ForEach(BitratePreset.allCases, id: \.self) { Text($0.title).tag($0) }
                }
                .disabled(v == nil)
                note((v?.bitratePreset ?? .automatic).help)
                toggle("Sync the clipboard with the other computer", v?.clipboard ?? true) { on in m.setViewer("the clipboard setting") { $0.clipboard = on } }
                    .disabled(v == nil)
                toggle("Also sync passwords from password managers", v?.clipboardSecrets ?? false) { on in m.setViewer("the clipboard setting") { $0.clipboardSecrets = on } }
                    .disabled(v == nil || v?.clipboard == false)
                note("For computers that you control from this Mac. While another computer controls this Mac, the clipboard switches under Sharing count instead. To never sync, turn it off in both places.")
                toggle("Exchange files with the other computer", v?.files ?? true) { on in m.setViewer("the file transfer setting") { $0.files = on } }
                    .disabled(v == nil)
                note("Drop files on the session to send them. What you receive is saved in the folder chosen under Sharing. Applies from the next connection.")
                toggle("Use game controllers on the other computer", v?.controllers ?? true) { on in m.setViewer("the controller setting") { $0.controllers = on } }
                    .disabled(v == nil)
                toggle("Prefer Tailscale when connecting", v?.preferTailscale ?? false) { on in m.setViewer("the Tailscale preference") { $0.preferTailscale = on } }
                    .disabled(v == nil)
                note("Resolve Tailscale MagicDNS names and prefer Tailscale addresses, with the LAN as fallback. Key pinning still applies.")
            } header: {
                Text("Controlling other computers")
            }
            keyboardPermissions
            Section {
                ForEach(ViewerShortcut.allCases, id: \.self) { s in
                    LabeledContent {
                        Text(s.help).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.trailing)
                    } label: {
                        Text(ShortcutBindings.label(s)).font(.system(.body, design: .monospaced))
                    }
                }
            } header: {
                Text("Session shortcuts")
            } footer: {
                note("Control + Option + Shift + key, on this Mac's keys whatever the modifier mapping. They are never sent to the other computer, also in full screen.")
            }
            Section {
                LabeledContent("This Mac's viewer key") {
                    HStack(spacing: 6) {
                        Text(m.viewerFingerprint ?? "?").font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        Button { m.copyViewerFingerprint() } label: { Image(systemName: "doc.on.doc") }.buttonStyle(.borderless).help("Copy")
                    }
                }
                note("The other computer shows this key in its pairing dialog: compare it there. It is kept in viewer-key next to viewer.json, apart from this Mac's key as a host.")
                if let problem = SessionProofs.ownViewerProblem { note("Identity · " + problem) }
                LabeledContent("Connections file") { Button("Show viewer.json in Finder") { m.revealViewerFile() } }
            }
            Section {
                LabeledContent("Version", value: GlideVersion.display)
                LabeledContent("Log") {
                    Button("Open Log") { m.openLog() }
                }
            }
        }
        .formStyle(.grouped)
    }

    // MARK: Connection

    private var connectionStatus: String {
        let s = m.status
        if let v = s.viewer, let u = v.cloudUser { return "Connected through Glide Cloud: \(u.label)." }
        if let v = s.viewer { return "Connected: \(v.name) (\(v.address))." }
        var parts: [String] = []
        if s.paused { parts.append("Paused from the menu bar: not accepting or dialing connections.") }
        if let p = s.listenPort { parts.append("Waiting for the other computer on port \(p).") }
        else if m.config.connect != nil && m.config.listen == false { parts.append("Not listening (only this Mac connects).") }
        if let e = s.serverError { parts.append(e) }
        if let t = s.dialTarget { parts.append("Connecting to \(t)" + (s.dialDetail.map { ": \($0)." } ?? ".")) }
        else if m.config.connect != nil { parts.append("Not connecting out right now.") }
        return parts.joined(separator: " ")
    }

    @ViewBuilder private var connectionSections: some View {
            if !connectionStatus.isEmpty || m.status.managed?.lanAllowed == false {
                Section {
                    if !connectionStatus.isEmpty { note(connectionStatus) }
                    if let g = m.status.managed, !g.lanAllowed {
                        Text("LAN connections are \(g.lanOffReason ?? "off"). These settings apply again if that changes.")
                            .font(.callout).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            Section {
                HStack {
                    TextField("Address", text: $m.connectDraft, prompt: Text("e.g. 192.168.1.20 or 192.168.1.20:7420"))
                        .onSubmit { m.saveConnect() }
                    Button("Save") { m.saveConnect() }
                        .disabled(!m.connectDraftChanged || m.connectProblem != nil)
                    if m.config.connect != nil { Button("Clear") { m.clearConnect() } }
                }
                if let p = m.connectProblem { Text(p).font(.callout).foregroundStyle(.red) }
                toggle("Connect out automatically when Glide starts", m.config.dialsAtLaunch) { m.setConnectAtLaunch($0) }
                    .disabled(m.config.connect == nil)
                HStack {
                    if m.status.dialTarget != nil {
                        Button("Stop Connecting") { m.stopConnecting() }
                    } else {
                        Button("Connect Now") { m.connectNow() }.disabled(m.config.connect == nil || m.status.paused)
                    }
                    Spacer()
                }
            } header: {
                Text("Reverse connect: this Mac connects out")
            } footer: {
                note("Only needed when the network lets this Mac reach the other computer but not the other way round. Glide retries every few seconds until it answers. Turn the automatic connection off if you'd rather connect only when you ask.")
            }
            Section {
                toggle("Accept connections", m.config.listen != false || m.config.connect == nil) { m.setListen($0) }
                    .disabled(m.config.connect == nil)
                LabeledContent("Port", value: "\(m.status.listenPort.map(String.init) ?? "7420")")
            } header: {
                Text("Listen")
            } footer: {
                note("Turning this off needs an address above: then nothing on this Mac accepts connections, and only this Mac connects. Takes effect when Glide restarts. The port is set with glide-host --port; the viewer must use the same one.")
            }
            if m.status.managed?.lanAllowed != false { tailscaleSection }
    }

    /// Hidden while the organization turns LAN mode off: Tailscale connections are LAN ones.
    @ViewBuilder private var tailscaleSection: some View {
            Section {
                toggle("Prefer Tailscale addresses", m.config.prefersTailscale) { m.setPreferTailscale($0) }
                toggle("Listen on Tailscale only", m.config.tailscaleBindOnly) { m.setTailscaleBindOnly($0) }
            } header: {
                Text("Tailscale")
            } footer: {
                note("When Tailscale is running, Glide displays this Mac's MagicDNS name and Tailscale IP first and prefers Tailscale when dialing out. Turn on “Listen on Tailscale only” (takes effect on restart) to accept direct connections only over your tailnet. Noise XX key pinning still applies.")
            }
    }

    // MARK: Display

    private static let prefs: [(DisplayModePreference, String, String)] = [
        (.automatic, "Automatic", StatusMenu.automaticDescription + " The virtual display is Crisp for most viewers; for 4K-class viewers, the choice below."),
        (.crisp, "Crisp — native 1x (switches resolution)", "Opt-in resolution switching: physical displays switch to a non-HiDPI mode matching the viewer pixel for pixel, restored on disconnect."),
        (.retina, "Retina — HiDPI 1:1 (switches resolution)", "Opt-in resolution switching: physical displays switch to a HiDPI mode whose pixels match the viewer (4K looks like 1920×1080), restored on disconnect."),
        (.smooth, "Smooth — HiDPI scaled (switches resolution)", "Opt-in resolution switching: physical displays switch to a HiDPI mode that looks like about two-thirds of the viewer, restored on disconnect."),
        (.manual, "Don't Change", "Never change any display's mode."),
    ]

    private var displayTab: some View {
        Form {
            Section {
                Picker("Display mode", selection: Binding(get: { m.display.preference }, set: { m.setPreference($0) })) {
                    ForEach(Self.prefs, id: \.0) { p in Text(p.1).tag(p.0) }
                }
                note(Self.prefs.first { $0.0 == m.display.preference }?.2 ?? "")
                Picker("Automatic on 4K viewers", selection: Binding(get: { m.display.highDPIChoice }, set: { m.setHighDPIChoice($0) })) {
                    Text("Retina — looks like 1920×1080").tag(HighDPIViewerChoice.retina)
                    Text("More Space — looks like 2560×1440").tag(HighDPIViewerChoice.smooth)
                }
                .disabled(m.display.preference != .automatic)
                toggle("Restore the Mac's display mode when the viewer disconnects", m.display.restoreEnabled) { m.setRestoreOnDisconnect($0) }
            } header: {
                Text("Display mode")
            } footer: {
                note("Applies right away, also to a connected viewer. A viewer's own per-session choice is replaced.")
            }
            Section {
                toggle("Use a virtual display sized to the viewer", m.virtual.isEnabled) { m.setVirtualEnabled($0) }
                if let why = VirtualDisplayManager.unavailableReason {
                    Text("Not available on this Mac: \(why)").font(.callout).foregroundStyle(.red)
                }
                Picker("With a physical display attached", selection: Binding(get: { m.virtual.monitorMode }, set: { m.setMonitorMode($0) })) {
                    ForEach(VirtualDisplayMonitorMode.allCases, id: \.self) { mode in Text(StatusMenu.monitorModeShort(mode).title).tag(mode) }
                }
                .disabled(!m.virtual.isEnabled)
                note(StatusMenu.monitorModeShort(m.virtual.monitorMode).note)
                if m.virtual.isEnabled && m.virtualModePending { note(StatusMenu.appliesNextConnection) }
                if m.virtual.monitorMode == .extend {
                    toggle("Make it the main display", m.virtual.wantsMain) { m.setMakeMain($0) }
                        .disabled(!m.virtual.isEnabled)
                    if m.virtual.isEnabled && m.virtualMainPending && !m.virtualModePending { note(StatusMenu.appliesNextConnection) }
                }
                toggle("Keep it when no viewer is connected", m.virtual.alwaysOn) { m.setAlwaysOn($0) }
                    .disabled(!m.virtual.isEnabled)
            } header: {
                Text("Virtual display")
            } footer: {
                note("Glide never mirrors or rearranges your physical displays. By default it streams them as they are and creates a virtual display with the viewer's exact pixels and refresh rate only when this Mac is headless (no monitor, or the lid closed); it is removed half a second after a physical display is back. “Add an extra virtual display” puts one beside your displays instead. Turning it on or off applies now when no viewer is connected; the physical-display choice and “Make it the main display” apply from the next connection.")
            }
        }
        .formStyle(.grouped)
    }

    // MARK: This Computer

    private var hostingStatus: String {
        let s = m.status
        if !m.allowControl { return "Off. Other computers can't connect to this Mac, and Glide doesn't start at login for this." }
        if let v = s.viewer, let u = v.cloudUser { return "Connected through Glide Cloud: \(u.label)." }
        if let v = s.viewer { return "\(v.name) is connected (\(v.address))." }
        if s.paused { return "Paused from the menu bar: not accepting connections." }
        if let e = s.serverError { return e }
        if m.screen == .restart { return "Restart Glide to start sharing the screen." }
        if m.screen == .missing { return "Allow Screen Recording below so other computers can see this Mac." }
        if m.control == .missing { return "Allow \(MacPermission.control.name) below for remote mouse and keyboard control." }
        if m.control == .someApps { return "The other computer can only control the apps you chose." }
        if let p = s.listenPort { return "Ready: waiting for a paired computer on port \(p)." }
        return "Starting…"
    }

    @ViewBuilder private func permissionRow(_ permission: MacPermission, _ grant: MacPermission.Grant,
                                            why: String? = nil, _ fix: @escaping () -> Void) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Image(systemName: grant == .allowed ? "checkmark.circle.fill" : "circle")
                .foregroundStyle(grant == .allowed ? Color.green : (m.tab == .general && grant == .missing ? Color.secondary : Color.orange))
            VStack(alignment: .leading, spacing: 2) {
                Text(permission.name)
                switch grant {
                case .allowed: note("Allowed.")
                case .restart: note(MacPermission.Grant.restartText)
                case .missing:
                    note(why ?? permission.why)
                    if permission == MacPermission.screen { ScreenRecordingRepair() }
                }
            }
            Spacer()
            if grant == .restart { Button("Restart Glide") { m.restart() } }
            else if grant == .missing { Button("Allow…", action: fix).accessibilityLabel("Allow \(permission.name)") }
        }
    }

    @ViewBuilder private var fromAnywhere: some View {
        if m.status.managed == nil {
            Section {
                if m.away == nil {
                    Text("Can't read away.json. Fix the file, or move it away to start over.").foregroundStyle(.red).font(.callout)
                } else if let a = m.away, let link = a.link {
                    HStack(alignment: .firstTextBaseline) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Through \(link.name)")
                            note(m.awayStatus + (a.from.map { " “\($0)” gave it to this Mac." } ?? ""))
                        }
                        Spacer()
                        Button("Turn Off") { m.turnAwayOff() }
                    }
                    .onAppear { m.sawAway() }
                    .onChange(of: a.unseen) { _, _ in m.sawAway() }
                } else {
                    if let from = m.away?.gone ?? m.awayGone {
                        Text("This Mac can no longer be reached from anywhere. It used the server of “\(from)”, which was removed.")
                            .font(.callout).fixedSize(horizontal: false, vertical: true)
                            .onAppear { m.sawAway() }
                    }
                    HStack {
                        TextField("Server link", text: $m.awayDraft, prompt: Text(verbatim: "https://meet.example.org/#KEY")).onSubmit { m.setAway() }
                        Button("Use") { m.setAway() }.disabled(m.awayDraft.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                    if let e = m.awayError { Text(e).font(.callout).foregroundStyle(.red).fixedSize(horizontal: false, vertical: true) }
                    note("Paste the link of your Glide server. Your paired computers then reach each other away from home too.")
                }
            } header: {
                Text("From anywhere")
            }
        }
    }

    private var thisComputer: some View {
        let s = m.status
        let firstPair = m.allowControl && s.pairedViewers.isEmpty
        return Form {
            Section {
                Toggle("Allow this computer to be controlled", isOn: Binding(get: { m.allowControl }, set: { m.setAllowControl($0) }))
                    .disabled(m.allowLocked)
                note(hostingStatus)
                if m.allowLocked { note("Your organization's installer starts Glide at login for every user of this Mac; this can't be turned off here.") }
                if m.allowControl {
                    switch m.loginItem {
                    case .needsApproval:
                        HStack {
                            note("Glide starts at login once you allow it in System Settings → General → Login Items.")
                            Spacer()
                            Button("Open Login Items") { SMAppServiceHelper.openLoginItems() }
                        }
                    case .notStarting:
                        note(Hosting.notStartingText)
                    case .off:
                        if !Instance.isAppBundle || !Instance.isInApplications || Instance.isTranslocated {
                            note("Move Glide to Applications so it can start at login; until then open it by hand after you log in.")
                        } else {
                            note(Hosting.refusedText)
                        }
                    case .onViaScript:
                        note("Started at login by the LaunchAgent the install script set up.")
                    case .on, .managed:
                        EmptyView()
                    }
                }
            } footer: {
                note("While this is on, Glide keeps running in the menu bar when its windows are closed, starts when you log in, and keeps this Mac awake. Paired devices and settings stay when you turn it off.")
            }
            if m.allowControl {
                Section {
                    permissionRow(MacPermission.screen, m.screen) { PermissionProbe.screen.request() }
                    permissionRow(MacPermission.control, m.control == .all ? .allowed : .missing,
                                  why: m.control == .someApps ? MacPermission.someApps.why : nil) { ControlAccess.request() }
                } header: {
                    Text("Permissions")
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        note("Allow one permission at a time.")
                        if m.control == .missing && !MacPermission.control.clearsFirst {
                            note("Already on for the mouse and keyboard? Remove Glide’s old entry with − and add it again with +.")
                        }
                    }
                }
                if firstPair { pairedDevices }
                Section {
                    ForEach(m.addresses.prefix(4), id: \.address) { a in
                        LabeledContent(a.interface.hasPrefix("utun") || a.interface == "tailscale" ? "Tailscale" : "Address (\(a.interface))") {
                            Text(a.address + (s.listenPort.map { $0 == 7420 ? "" : ":\($0)" } ?? "")).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        }
                    }
                    if m.status.managed?.lanAllowed != false {
                        if let ts = s.tailscale, ts.isRunning, let addr = ts.selfPreferredAddress {
                            LabeledContent("This Mac on Tailscale") {
                                HStack(spacing: 6) {
                                    Text(addr).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                                    Button { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(addr, forType: .string) } label: {
                                        Image(systemName: "doc.on.doc")
                                    }.buttonStyle(.borderless).help("Copy")
                                }
                            }
                        } else {
                            LabeledContent("Tailscale", value: "Not running (using LAN)")
                        }
                    }
                    if let g = m.status.managed, !g.lanAllowed {
                        note("LAN connections are \(g.lanOffReason ?? "off"): other computers connect through Glide Cloud only.")
                    }
                } header: {
                    Text("Address")
                } footer: {
                    note("Other computers connect to one of these. Reverse connect (this Mac connecting out) is under Advanced.")
                }
            }
            fromAnywhere
            if !firstPair { pairedDevices }
            Section { UpdateFromViewersToggle(model: updates) }
            Section {
                LabeledContent("Setup checklist") {
                    Button("Set Up This Computer…") { m.actions.showSetup() }.disabled(!m.allowControl)
                }
            }
        }
        .formStyle(.grouped)
    }

    private var pairedDevices: some View {
        let s = m.status
        let open = s.pairingUntil.map { $0 > Date() } ?? false
        return Section {
            if s.pairedViewers.isEmpty {
                note("No device is paired yet.")
            }
            ForEach(s.pairedViewers, id: \.key) { v in
                HStack(alignment: .center) {
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(v.name).font(.headline)
                            if s.viewer?.name == v.name { Text("connected").font(.caption).foregroundStyle(.green) }
                        }
                        Text(v.fingerprint).font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary).textSelection(.enabled)
                        if let key = v.keyData, let text = SessionSigner.host.hostDetails(key, name: v.name, config: m.configProblem == nil ? m.config : nil) {
                            Text("Identity · " + text).font(.caption).foregroundStyle(.secondary)
                                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                        }
                        Text("Paired \(SettingsModel.pairedDate(v.paired))").font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Unpair…") { m.unpair(v) }
                }
            }
            HStack {
                if !m.allowControl {
                    note("Turn on “Allow this computer to be controlled” to pair a new device.")
                } else if let g = s.managed, !g.pairingAllowed {
                    note("Pairing is turned off by \(g.orgName ?? "your organization").")
                } else if let who = s.pairingWith {
                    note("Pairing with “\(who)”: compare the code on both screens.")
                } else if open, let until = s.pairingUntil {
                    let left = max(0, Int(until.timeIntervalSinceNow.rounded(.up)))
                    note(String(format: "Pairing is open for %d:%02d. Connect to this Mac in Glide on the other computer. If it isn’t listed, choose Add Computer. Confirm only if the codes match.", left / 60, left % 60) + PairingAnnouncement.why(s))
                } else {
                    note("Open Glide on the other computer first. After you choose Pair New Viewer, you have two minutes to connect from there.")
                }
                Spacer()
                if open { Button("Stop Pairing") { m.cancelPairing() } }
                else { Button("Pair New Viewer…") { m.pair() }.disabled(!m.allowControl || s.pairingWith != nil || s.managed?.pairingAllowed == false) }
            }
            LabeledContent("This Mac's key") {
                if let key = s.hostFingerprint { Text(key).font(.system(.body, design: .monospaced)).textSelection(.enabled) }
                else { Text("Shown when sharing is on").foregroundStyle(.secondary) }
            }
            if let problem = SessionSigner.host.ownProblem { note("Identity · " + problem) }
        } header: {
            Text("Paired devices")
        }
    }

    // MARK: Sharing

    private var sharing: some View {
        let clip = m.config.clipboard ?? ClipboardSettings()
        let files = HostFileConfig(m.config.files)
        let usb = m.config.usb ?? USBSettings()
        return Form {
            Section {
                toggle("Sync the clipboard with the viewer", clip.isEnabled) { m.setClipboard($0) }
                toggle("Also sync passwords from password managers", clip.syncsConcealed) { m.setSyncConcealed($0) }
                    .disabled(!clip.isEnabled)
                toggle("Send this Mac's sound to the viewer", m.config.audio?.isEnabled ?? true) { m.setAudio($0) }
            } header: {
                Text("Clipboard and sound")
            } footer: {
                note("For computers that control this Mac. While you control another computer from here, the clipboard switches under General count instead. To never sync, turn it off in both places.")
            }
            Section {
                toggle("Lock, sleep, restart and shut down", m.config.power?.isEnabled ?? true) { m.setPower($0) }
                toggle("Hide this Mac’s screen", m.config.privacyScreen?.isEnabled ?? true) { m.setPrivacyScreen($0) }
            } header: {
                Text("What a connected device may do")
            } footer: {
                note("The first restart, shutdown or sign-out makes macOS ask at this Mac whether Glide may do that. While the screen is hidden, Esc or a double-click here takes it back and locks this Mac. Applies at once.")
            }
            Section {
                toggle("Allow file transfer", files.enabled) { m.setFiles($0) }
                toggle("Accept files sent from the viewer", files.receive) { m.setReceive($0) }
                    .disabled(!files.enabled)
                toggle("Show files to paired computers", files.folders) { m.setShowFiles($0) }
                    .disabled(!files.enabled)
                LabeledContent("Save received files in") {
                    HStack {
                        Text(m.resolvedDownloadDir.path.replacingOccurrences(of: FileManager.default.homeDirectoryForCurrentUser.path, with: "~"))
                            .lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                        Button("Choose…") { m.chooseDownloadDir() }
                        Button { m.revealDownloadDir() } label: { Image(systemName: "folder") }.help("Show in Finder")
                    }
                }
                .disabled(!files.enabled)
                if m.config.files?.downloadDir != nil {
                    HStack { Spacer(); Button("Use Default Folder") { m.setDownloadDir(nil) } }
                }
            } header: {
                Text("File transfer")
            } footer: {
                note("With “Show files to paired computers”, a paired computer can look through the folders and disks that you can open here, get files and put some there, even when it isn't showing this Mac's screen. You see it in the menu bar each time. That switch counts at once; the others apply from the next connection.")
            }
            Section {
                toggle("Let a connected PC lend its security keys (SSH)", m.config.offersSecurityKeys) { m.setSecurityKeys($0) }
                LabeledContent("Agent socket") {
                    HStack {
                        Text(SSHAgentForwarding.path.replacingOccurrences(of: FileManager.default.homeDirectoryForCurrentUser.path, with: "~"))
                            .lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                        Button("Copy Setup Lines") { m.copyAgentSetup() }
                    }
                }
            } header: {
                Text("Security keys (experimental)")
            } footer: {
                note("ssh on this Mac can sign with the keys of the PC's SSH agent (a YubiKey plugged into the PC) once the PC turns it on for the session; the PC asks you to confirm what gets signed. The socket exists only while it's on. Glide doesn't change SSH_AUTH_SOCK: point ssh at the socket with the setup lines. Applies at once. Not in Glide Cloud sessions yet.")
            }
            Section {
                toggle("Let the PC share USB devices", usb.isEnabled && !m.usbManagedOff) { m.setUSB($0) }
                    .disabled(m.usbManagedOff)
                toggle("Keyboards and pointers", usb.allowsInput) { m.setUSBInput($0) }
                    .disabled(!usb.isEnabled || m.usbManagedOff)
                LabeledContent("This Mac", value: m.usbStatus)
            } header: {
                Text("USB devices (experimental)")
            } footer: {
                note("A USB device plugged into the PC (a security key, a smart card reader) appears on this Mac as if it were plugged in here, once the PC shares it for the session. Keyboards and pointers are off unless you turn them on: they type and click on this Mac. Applies at once. Not in Glide Cloud sessions yet.")
            }
        }
        .formStyle(.grouped)
    }

    // MARK: Advanced

    private var advanced: some View {
        Form {
            connectionSections
            Section {
                LabeledContent("Settings file") {
                    HStack {
                        Text(HostConfig.url.path.replacingOccurrences(of: FileManager.default.homeDirectoryForCurrentUser.path, with: "~"))
                            .lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                        Button("Show in Finder") { m.revealConfig() }
                    }
                }
                note("host.json holds these settings and the paired viewers; host-key next to it is this Mac's identity. Other options (frame rate, bitrate, the default display) are command-line flags: glide-host --help.")
            }
            Section {
                HStack {
                    note("Every setting back to its default. Paired viewers, this Mac's key and the login item are kept.")
                    Spacer()
                    Button("Reset Settings…") { m.resetSettings() }
                }
                HStack {
                    note("Quit and start again, e.g. after changing Listen.")
                    Spacer()
                    Button("Restart Glide") { m.restart() }
                }
            }
        }
        .formStyle(.grouped)
    }
}

private extension View {
    /// The tabs stay in the window. Left to itself, macOS 27 moves them into the title bar, where they
    /// don't fit: it folded all five into a "»" menu.
    @ViewBuilder func tabsAboveContent() -> some View {
        tabViewStyle(.grouped)
    }
}

// MARK: - Window

final class SettingsWindowController: NSObject, NSWindowDelegate {
    static var shared: SettingsWindowController?
    let model: SettingsModel
    let window: NSWindow

    init(model: SettingsModel) {
        self.model = model
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 620, height: 560), styleMask: [.titled, .closable, .miniaturizable], backing: .buffered, defer: false)
        super.init()
        window.title = "Glide Settings"
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.contentView = NSHostingView(rootView: SettingsView(m: model))
        window.center()
    }

    func show(tab: SettingsModel.Tab? = nil) {
        if tab == .general { model.generalID = UUID() }
        if let tab { model.tab = tab }
        model.start()
        AppWindows.opened()
        window.makeKeyAndOrderFront(nil)
    }

    func windowDidBecomeKey(_ notification: Notification) { model.refreshPermissions(force: true) }

    func windowWillClose(_ notification: Notification) {
        model.stop()
        model.notice = nil
        model.error = nil
        AppWindows.closed(window)
    }

    /// Render one tab to a PNG without showing it (--settings-preview, docs).
    static func renderPreview(_ model: SettingsModel, to path: String, dark: Bool = false) -> Bool {
        let view = NSHostingView(rootView: SettingsView(m: model))
        view.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        view.frame = NSRect(x: 0, y: 0, width: 620, height: 560)
        let w = NSWindow(contentRect: view.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        w.contentView = view
        view.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return false }
        view.cacheDisplay(in: view.bounds, to: rep)
        guard let png = rep.representation(using: .png, properties: [:]) else { return false }
        return FileManager.default.createFile(atPath: path, contents: png)
    }
}

/// Glide's windows (Settings, setup) report here. In the app, GlideAppDelegate keeps the Dock icon
/// while any window is open and decides what happens when the last one closes (AppPresence); the
/// installer role (no app delegate of that kind) goes back to the menu bar.
enum AppWindows {
    static func opened() {
        if let app = GlideAppDelegate.shared { app.windowOpened(); return }
        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
    }

    static func closed(_ closing: NSWindow) {
        guard GlideAppDelegate.shared == nil else { return }  // it watches every window closing
        let others = [SetupWindowController.shared?.window, SettingsWindowController.shared?.window]
            .compactMap { $0 }.filter { $0 !== closing && $0.isVisible }
        if others.isEmpty { NSApp.setActivationPolicy(.accessory) }
    }
}
