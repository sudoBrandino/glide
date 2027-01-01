import AppKit
import GlideCore
import SwiftUI
import UserNotifications

extension Notification.Name {
    /// Something about updates changed (main thread).
    static let glideUpdates = Notification.Name("dev.brandino.glide.updates")
}

/// Updating this Mac's Glide (docs/design/UPDATES.md): the daily look, what the windows show, what the
/// user chooses, and requests of the computer that controls this one.
final class AppUpdates: UpdateSystem, @unchecked Sendable {
    static let shared = AppUpdates()
    static let keys = read(Bundle.main.url(forResource: "update-keys", withExtension: "txt").flatMap { try? Data(contentsOf: $0) })

    /// The key file in the app. The one place that decides what a list needs: `UpdateKeys($0)` one signature,
    /// `UpdateKeys(pairs: $0)` both. Address, limits, reader and the helper's check follow from it.
    static func read(_ file: Data?) -> UpdateKeys { file.map { UpdateKeys($0) } ?? UpdateKeys() }

    /// This copy updates itself: it knows both keys, and it isn't the administrator who runs it. If not,
    /// it asks nobody anything and touches no update that it finds.
    static let isOn = keys.isComplete && geteuid() != 0
    static let store = UpdateStore(file: HostConfig.dir.appendingPathComponent(UpdateMemory.fileName), second: UpdatePreferences())

    private let updater = Updater(store: store, running: GlideVersion.version,
                                  keys: AppUpdates.keys, now: UInt64(Date().timeIntervalSince1970))
    private var folder: UpdateFolder { UpdateFolder(app: Bundle.main.bundleURL) }
    private let lock = NSLock()
    /// The last update isn't over: its folder has the way back.
    private let settling = AtomicBool()
    /// "Not now": hidden until Glide starts again.
    private var later = false
    /// The session whose viewer asked, so it hears how it goes.
    private weak var asker: Session?
    /// The last direct session, and its viewer's key.
    private var viewer: UpdateViewer?
    /// The update (its time) a viewer was told about.
    private var told: UInt64 = 0

    // MARK: Who updates this copy

    private static let copy: MacCopy = {
        var c = MacCopy()
        let app = Instance.bundlePath
        c.homebrew = ["/opt/homebrew/Caskroom/glide-host", "/usr/local/Caskroom/glide-host"].contains { FileManager.default.fileExists(atPath: $0) }
        c.installed = Instance.isAppBundle && Instance.isInApplications && !Instance.isTranslocated
        c.signed = UpdateSignature.isStable
        c.updatable = isOn
        var st = stat()
        let owned = lstat(app, &st) == 0 && st.st_uid == getuid()
        c.writable = owned && access((app as NSString).deletingLastPathComponent, W_OK) == 0
        return c
    }()

    /// Settings of an organization may come while Glide runs.
    var by: UpdatedBy {
        var c = Self.copy
        c.managed = Instance.hasSystemAgent || ManagedConfig.read() != ManagedConfig()
        let by = c.updatedBy
        return by == .itself && !updater.memory.allowsViewers ? .notFromViewers : by
    }

    // MARK: UpdateSystem

    var keys: UpdateKeys { Self.isOn ? Self.keys : UpdateKeys() }
    var now: UInt64 { UInt64(Date().timeIntervalSince1970) }

    func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data {
        try UpdateFetch.get(url, max: max, progress: progress)
    }

    func inUse(_ asked: UpdateAsked) -> Bool {
        // The last update may still have to go back.
        if settling.isSet { return true }
        // Files of another computer are on their way, in a session or on a connection that is only for them.
        let s = HostStatus.shared.snapshot, live = Instance.live, host = live.host, copying = live.hostFiles
        let windows = Instance.windowsToOthers
        let busy = host == .cloud || s.pendingApproval != nil || s.pairingUntil.map { $0 > Date() } == true || Instance.installing.isSet
        switch asked {
        case .here: return busy || host != .none || windows || copying
        case .hereNow: return busy || host != .none || copying
        // Not if somebody else has connected since, or files are on their way.
        case .viewer(_, let key):
            let v = lock.withLock { viewer }
            return busy || windows || UpdateViewer.isAnother(s.viewer?.sessionId, asker: key, known: v) || copying
        }
    }

    func prepare(_ text: Data, _ list: UpdateList, zip: Data, asked: UpdateAsked) throws {
        guard let own = UpdateSignature.own else { throw UpdateFailure(.noRoom, "this Glide has no signature") }
        let f = folder
        guard !settling.isSet else { throw UpdateFailure(.noRoom, "the last update isn’t finished yet") }
        // Before anything of it is unpacked.
        if let p = UpdateZip.problem(zip) { throw UpdateFailure(.badDownload, p) }
        do {
            try f.make()
            // Rights that /Applications hands down would let others in.
            guard Instance.run("/bin/chmod", ["-R", "-N", f.url.path]).status == 0 else { throw UpdateFolder.Problem("the folder for the update isn’t private") }
            try f.write(zip, to: f.zip)
            let r = Instance.run("/usr/bin/ditto", ["-x", "-k", f.zip.path, f.unpacked.path])
            guard r.status == 0 else { throw UpdateFolder.Problem("unpacking failed: \(r.output.trimmingCharacters(in: .whitespacesAndNewlines))") }
            unlink(f.zip.path)
            try f.keep(list: text)
            let job = UpdateJob(from: GlideVersion.version, to: list.version, app: Instance.bundlePath, before: Self.standing(), by: asked.viewer, byKey: asked.viewerKey)
            do { try UpdateHelper.check(f.other, f, job: job, keys: keys.without(updater.memory.withdrawn), requirement: own) } catch { throw UpdateFailure(.badDownload, error.localizedDescription) }
            try f.note(job)
        } catch {
            try? f.clear()
            throw error as? UpdateFailure ?? UpdateFailure(.noRoom, error.localizedDescription)
        }
    }

    func forget() {
        do { try folder.clear() } catch { log(error.localizedDescription) }
    }

    func restart(_ asked: UpdateAsked) throws -> Bool {
        let f = folder
        guard var job = f.job else { throw UpdateFolder.Problem("the prepared update is gone") }
        // As it stands now, not as it stood when the download began.
        job.before = Self.standing()
        try f.note(job)
        if asked == .hereNow {
            DispatchQueue.main.async { GlideAppDelegate.shared?.closeSessions() }
            let end = Date().addingTimeInterval(5)
            while Instance.windowsToOthers, Date() < end { Thread.sleep(forTimeInterval: 0.1) }
        }
        // The viewer that asked is told first.
        Thread.sleep(forTimeInterval: 0.5)
        guard !inUse(asked) else { return false }
        let helper = try UpdateHelper.start(from: Bundle.main.bundleURL, f, pid: getpid())
        log("Glide closes for \(job.to)")
        Self.background("glide.update.helper") { [self] in
            helper.waitUntilExit()
            // It ends Glide before anything else, so this is only reached if that didn't work.
            Thread.sleep(forTimeInterval: 3)
            settling.set(true)
            updater.stillHere(self, why: f.job?.why ?? "the helper didn’t start")
            if settle() { settling.set(false) }
        }
        return true
    }

    func changed() {
        let d = updater.doing
        if let step = d.step { lock.withLock { asker }?.send(.updateState(step, percent: d.percent, version: d.version)) }
        tell()
    }

    func log(_ line: String) { updateLog(line.hasPrefix("update: ") ? line : "update: \(line)") }

    private func tell() {
        DispatchQueue.main.async {
            NotificationCenter.default.post(name: .glideUpdates, object: nil)
            GlideAppDelegate.shared?.updatePresence()
        }
    }

    private static func background(_ name: String, _ work: @escaping @Sendable () -> Void) {
        let t = Thread(block: work)
        t.name = name
        t.start()
    }

    // MARK: What the windows show and the user chooses

    /// The app must not quit under it.
    var isBusy: Bool { updater.doing.isBusy }

    private var known: UpdateKnown {
        var k = UpdateKnown(by: by, running: GlideVersion.version, clock: Self.clock)
        k.doing = updater.doing
        k.memory = updater.memory
        k.newer = updater.newer(offer: false)
        k.failed = updater.newer(offer: true) == nil
        k.windows = Instance.windowsToOthers && Instance.live.host == .none
        k.later = lock.withLock { later }
        return k
    }

    var banner: UpdateShown? { known.banner }
    var card: UpdateCard { known.card }
    /// The switch in This Computer. nil: viewers can't update Glide here anyway.
    var fromViewers: Bool? { let b = by; return b.isGlide ? b == .itself : nil }
    /// The newest version this Mac knows of, for a viewer window.
    var newest: String { HostGlide.newest(own: GlideVersion.version, memory: updater.memory) }

    func configure(_ item: NSMenuItem) {
        let button = known.menu
        item.title = button.label
        item.representedObject = button.choice
    }

    func openFromMenu(_ item: NSMenuItem) {
        // Honor the action the menu actually displayed, even if the update finished meanwhile.
        let choice = item.representedObject as? UpdateChoice
        GlideAppDelegate.shared?.showSettings(tab: .general)
        if choice == .look { choose(.look) }
    }

    /// "14:05" today, else "15 January at 14:05", as this Mac writes it.
    static func clock(_ at: UInt64) -> String {
        let d = Date(timeIntervalSince1970: TimeInterval(at))
        return Calendar.current.isDateInToday(d) ? d.formatted(date: .omitted, time: .shortened) : d.formatted(.dateTime.day().month(.wide).hour().minute())
    }

    func choose(_ what: UpdateChoice) {
        // An organization can take over while a window or menu is open.
        switch what {
        case .look, .install, .daily, .fromViewers:
            guard by.isGlide else { return tell() }
        default: break
        }
        do {
            switch what {
            case let .daily(on): try updater.remember { $0.look = on }
            case let .fromViewers(on): try updater.remember { $0.fromViewers = on }
            case .dismiss:
                updater.dismiss()
                try updater.remember { $0.news = nil }
            default: break
            }
        } catch { log("not saved: \(error.localizedDescription)") }
        switch what {
        case .later: lock.withLock { later = true }
        case .cancel: updater.cancel()
        case .now: updater.now()
        // The first look comes with the yes.
        case .daily(true): Self.background("glide.update") { [self] in updater.look(self, quiet: true) }
        case .look: Self.background("glide.update") { [self] in updater.look(self, quiet: false) }
        case .install: Self.background("glide.update") { [self] in updater.install(self, .here) }
        case .site: NSWorkspace.shared.open(URL(string: "https://getglide.dev")!)
        case .showUpdates: DispatchQueue.main.async { GlideAppDelegate.shared?.showSettings(tab: .general) }
        default: break
        }
        tell()
    }

    // MARK: The computer that controls this one (PROTOCOL.md §3.11)

    /// A direct session said hello.
    func joined(_ s: Session, key: Data?) {
        let who = UpdateViewer(session: s.id, key: Self.name(key))
        lock.withLock { viewer = who }
        s.send(.hostApp(by: by, version: GlideVersion.version))
        guard let n = updater.memory.news, who.hears(n, now: now) else { return }
        let first = lock.withLock { () -> Bool in defer { told = n.at }; return told != n.at }
        if first { s.send(.updateState(.wentBack, percent: 0, version: n.version)) }
    }

    func asked(by s: Session, viewer: String, key: Data?) {
        let who = UpdateAsked.viewer(viewer, key: Self.name(key))
        guard by == .itself else {
            updater.log(self, "“\(viewer)” asks to update Glide on this Mac; refused, it isn’t updated that way here")
            return s.send(.updateState(.refused, percent: 0, version: ""))
        }
        updater.log(self, "“\(viewer)” asks to update Glide on this Mac")
        lock.withLock { asker = s }
        // Asking often costs nothing: only what has to be found out gets a thread.
        if updater.answer(self, who) { return }
        Self.background("glide.update") { [self] in updater.install(self, who) }
    }

    /// A key, in the note and the memory.
    private static func name(_ key: Data?) -> String { key?.base64EncodedString() ?? "" }

    // MARK: Before and after the exchange

    /// How this Mac stands, for the helper: before the exchange, and as the answer to `health`.
    static func standing() -> UpdateStanding {
        var s = UpdateStanding()
        let h = HostStatus.shared.snapshot
        s.version = GlideVersion.version
        s.allow = Hosting.shared.state.on
        s.port = h.listenPort ?? 0
        s.address = Hosting.shared.server?.listensOnlyOn
        s.key = h.hostFingerprint ?? ""
        s.paired = ((try? ConfigFile.read(HostConfig.self, from: HostConfig.url)) ?? nil)?.pairedViewers?.count ?? 0
        s.checkSigners(enabled: SessionSigner.viewer.enabled, host: HostIdentity.url, viewer: ViewerPaths.key)
        s.login = [.on, .onViaScript, .managed].contains(Instance.loginItem)
        s.screenRecording = CGPreflightScreenCaptureAccess()
        s.accessibility = AXIsProcessTrusted()  // what macOS could take back; not `ControlAccess`, which older versions don't have
        return s
    }

    /// Glide was opened while the helper is about to exchange it: the helper starts it afterwards.
    static var mustWait: Bool {
        guard isOn, Instance.isAppBundle, case let .helper(job) = UpdateFolder(app: Bundle.main.bundleURL).found(running: GlideVersion.version) else { return false }
        return job?.phase == .ready
    }

    /// At the app's start, once its control socket is there.
    func begin() {
        guard Self.isOn, Instance.isAppBundle else { return }
        settling.set(true)
        Self.background("glide.update.end") { [self] in if settle() { settling.set(false) } }
        if by.isGlide { Self.background("glide.update.daily") { [self] in daily() } }
    }

    /// Waits until the helper is through, says how it went and tidies up. False: the old version is still
    /// needed, and the next start of Glide goes on.
    private func settle() -> Bool {
        let f = folder, end = Date().addingTimeInterval(180)
        var helpers = 0
        while Date() < end {
            switch f.found(running: GlideVersion.version) {
            case .nothing: return true
            case .helper: Thread.sleep(forTimeInterval: 0.5)
            case let .over(end):
                tell(end?.news(at: now))
                do { try f.clear() } catch { log(error.localizedDescription) }
                return true
            case var .unproved(job):
                // It has just tried, and this start is its last step.
                if job.phase == .back, let t = job.tried, max(now, t) - min(now, t) < 300 {
                    tell(job.end(job.why ?? "it couldn’t be finished", .later).news(at: t))
                    return false
                }
                guard helpers < 3, let own = UpdateSignature.own else {
                    log("the update can’t be finished now")
                    return false
                }
                helpers += 1
                if UpdateSignature.isWhole(f.other, requirement: own) {
                    log("the update isn’t over; the old version does the rest")
                    do { _ = try UpdateHelper.start(from: f.other, f, pid: 0) } catch { log(error.localizedDescription) }
                    Thread.sleep(forTimeInterval: 5)
                } else {
                    log("the old version is damaged")
                    if job.phase == .back { (job.why, job.old) = (job.why ?? "it couldn’t be finished", .gone) }
                    job.phase = .done
                    do { try f.note(job) } catch { log(error.localizedDescription) }
                }
            }
        }
        return false
    }

    private func tell(_ news: UpdateMemory.News?) {
        guard let news else { return }
        do { try updater.ended(news) } catch { log("not saved: \(error.localizedDescription)") }
        let (title, text) = UpdateWords.news(news, clock: Self.clock(news.at))
        log("\(title). \(text)")
        HostStatus.shared.note(title, warning: news.why != nil)
        Self.notify(title, text)
        tell()
    }

    /// The daily look, if the user said yes.
    private func daily() {
        // Not everybody at the full hour, and not while the Mac is still starting.
        Thread.sleep(forTimeInterval: 60 + Double(getpid() % 540))
        var tried: Date?
        while true {
            if by.isGlide, updater.memory.isDue(now: now), tried.map({ -$0.timeIntervalSinceNow >= 4 * 3600 }) ?? true {
                tried = Date()
                updater.look(self, quiet: true)
                if let l = updater.newer(offer: true), updater.memory.told != l.version {
                    try? updater.remember { $0.told = l.version }
                    Self.notify("Glide \(l.version) is here", "Open Glide to see what is new and to install it.")
                }
            }
            Thread.sleep(forTimeInterval: 15 * 60)
        }
    }

    private static func notify(_ title: String, _ text: String) {
        guard HostNotifier.shared.available else { return }
        DispatchQueue.main.async {
            HostNotifier.shared.setUp()
            let c = UNUserNotificationCenter.current()
            c.requestAuthorization(options: [.alert, .sound]) { granted, _ in
                guard granted else { return }
                let content = UNMutableNotificationContent()
                content.title = title
                content.body = text
                c.add(UNNotificationRequest(identifier: "dev.brandino.glide.update", content: content, trigger: nil)) { _ in }
            }
        }
    }
}

// MARK: - Views

/// The model of the views: redrawn whenever something about updates changes.
final class UpdatesModel: ObservableObject {
    @Published var banner: UpdateShown?
    @Published private(set) var card: UpdateCard
    @Published private(set) var fromViewers: Bool?
    private var observer: NSObjectProtocol?

    init() {
        card = AppUpdates.shared.card
        refresh()
        observer = NotificationCenter.default.addObserver(forName: .glideUpdates, object: nil, queue: .main) { [weak self] _ in self?.refresh() }
    }

    /// Fixed contents, for previews and tests.
    init(card: UpdateCard, banner: UpdateShown?, fromViewers: Bool? = true) { self.card = card; self.banner = banner; self.fromViewers = fromViewers }

    deinit { if let observer { NotificationCenter.default.removeObserver(observer) } }

    func refresh() {
        let u = AppUpdates.shared
        (banner, card, fromViewers) = (u.banner, u.card, u.fromViewers)
    }
}

/// Title, text, progress and buttons: the banner over the computer list, and the first row in Settings.
struct UpdateShownView: View {
    let shown: UpdateShown
    /// The first button is the one to choose.
    var prominent = true
    var choose: (UpdateChoice) -> Void = { AppUpdates.shared.choose($0) }

    var body: some View {
        HStack(alignment: .center, spacing: 10) {
            if shown.problem { Image(systemName: "exclamationmark.triangle").foregroundStyle(.orange).accessibilityLabel("Problem") }
            VStack(alignment: .leading, spacing: 3) {
                Text(shown.title).fontWeight(.semibold)
                if !shown.text.isEmpty { Text(shown.text).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
                switch shown.busy {
                case let .share(p)?: ProgressView(value: p).accessibilityLabel(shown.title)
                case .unknown?: ProgressView().controlSize(.small)
                case nil: EmptyView()
                }
            }
            .accessibilityElement(children: .combine)
            Spacer(minLength: 8)
            ForEach(Array(shown.buttons.enumerated()), id: \.element) { i, b in
                if i == 0, prominent { Button(b.label) { choose(b.choice) }.buttonStyle(.borderedProminent) } else { Button(b.label) { choose(b.choice) } }
            }
            if let c = shown.close {
                Button { choose(c) } label: { Image(systemName: "xmark") }.buttonStyle(.borderless).help("Close").accessibilityLabel("Close")
            }
        }
    }
}

/// Over the computer list. Takes no room while there is nothing to say, but is as wide as the window even then: an empty
/// view is at most 0 points wide, and its hosting view holds the whole window to that.
struct UpdateBanner: View {
    @ObservedObject var model: UpdatesModel
    @StateObject private var place = Place()

    /// The window asks for its height without a width, which is that of one line, whatever has to wrap.
    private final class Place: ObservableObject { @Published var width: CGFloat? }

    var body: some View {
        VStack(spacing: 0) {
            if let b = model.banner {
                UpdateShownView(shown: b).padding(.horizontal, 20).padding(.vertical, 10).frame(maxWidth: .infinity, alignment: .leading).background(.quaternary.opacity(0.5))
            }
        }
        .frame(idealWidth: place.width, maxWidth: .infinity)
        .onGeometryChange(for: CGFloat.self, of: \.size.width) { [place] in place.width = $0 }
    }
}

/// Settings → General → Updates.
struct UpdateSection: View {
    @ObservedObject var model: UpdatesModel
    let hosting: Bool
    let copyCommand: (String) -> Void

    var body: some View {
        Section("Updates") {
            UpdateShownView(shown: model.card.state, prominent: model.card.state.buttons.first?.choice != .site)
            if let command = model.card.brewCommand(hosting: hosting) {
                HStack {
                    Text(command).font(.system(.callout, design: .monospaced)).textSelection(.enabled)
                    Spacer()
                    Button("Copy Command") { copyCommand(command) }
                }
                Text(hosting ? "Homebrew removes Glide’s login item. After the upgrade, glide-setup restores it and starts hosting again."
                             : "Open Glide again after the upgrade.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if let title = model.card.newIn {
                VStack(alignment: .leading, spacing: 4) {
                    Text(title).fontWeight(.medium)
                    ForEach(Array(model.card.notes.enumerated()), id: \.offset) { _, n in Text("• \(n)").font(.callout).foregroundStyle(.secondary) }
                }
                .textSelection(.enabled)
            }
            if let on = model.card.daily {
                Toggle("Look for new versions once a day", isOn: Binding(get: { on }, set: { AppUpdates.shared.choose(.daily($0)) }))
                Text(UpdateWords.daily).font(.callout).foregroundStyle(.secondary)
            }
        }
    }
}

/// Settings → This Computer.
struct UpdateFromViewersToggle: View {
    @ObservedObject var model: UpdatesModel

    var body: some View {
        if let on = model.fromViewers {
            Toggle("Let paired computers update Glide here", isOn: Binding(get: { on }, set: { AppUpdates.shared.choose(.fromViewers($0)) }))
            Text(UpdateWords.fromViewers).font(.callout).foregroundStyle(.secondary)
        }
    }
}
