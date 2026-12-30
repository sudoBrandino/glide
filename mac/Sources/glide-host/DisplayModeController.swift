import AppKit
import CoreGraphics
import GlideCore

// DisplaySettings (host.json "display") lives in GlideCore/ModeRestore.swift.

extension HostConfig {
    /// Read-modify-write of host.json for callers with nobody to show an error to: the same locked
    /// `update` (serialized with every other writer, in this process and the CLI), which refuses to
    /// write over a file it can't read or decode; that is only logged.
    static func modify(_ f: (inout HostConfig) -> Void) {
        do { try update(f) } catch { log("config: \(error); not saved") }
    }
}

/// Sizes the served display for the viewer and restores it afterwards. All state lives on the
/// main queue.
///
/// Physical displays are left in their own mode unless the Mac user or the viewer explicitly picks
/// Crisp, Retina, Smooth or a session-only window match (docs/DISPLAY_MANAGEMENT.md):
/// Automatic sizes only Glide's virtual display, and the viewer scales the physical display's
/// picture. An explicit switch (CGConfigureDisplayWithDisplayMode) is always restored.
///
/// Sequencing: on connect the mode is switched *before* capture starts (one capture, one ServerHello).
/// Mid-session (ViewSize, menu change) the switch fires NSApplication.didChangeScreenParameters and
/// Session's existing observer re-captures once -> VideoConfig + keyframe.
/// Never fights the user: if the mode changes behind our back during a session, auto-switching stops
/// until the next session and the mode is not restored.
final class DisplayModeController: @unchecked Sendable {
    static let shared = DisplayModeController()

    /// Resolved on every use (ActiveDisplay): the session's selected display (PROTOCOL.md §3.5), the
    /// lid closing or a monitor swap changes it.
    var displayID: CGDirectDisplayID { ActiveDisplay.current() }
    /// The display the tracker's modes belong to; a different one is a new display, not a manual change.
    private var trackedDisplay: CGDirectDisplayID = 0
    private(set) var settings = DisplaySettings()
    private var loaded = false
    private var started = false
    private var exiting = false
    private static let bootSession: String? = {
        var bytes = [CChar](repeating: 0, count: 37)  // UUID plus its terminating NUL
        var length = bytes.count
        guard sysctlbyname("kern.bootsessionuuid", &bytes, &length, nil, 0) == 0, bytes.last == 0 else { return nil }
        return UUID(uuidString: String(cString: bytes))?.uuidString
    }()
    private var owner: Int?                    // session currently driving the policy
    /// Preference chosen by the owning session's viewer (SetDisplayPreference, PROTOCOL.md §3.3).
    /// Overrides `settings.preference` until the session ends or the menu bar changes the policy.
    private(set) var sessionPreference: DisplayModePreference?
    private var viewer: (w: Int, h: Int)?
    private(set) var userOverride = false
    /// Tells our own switches from the user's (GlideCore, unit-tested in glide-selftest).
    private var tracker = DisplayChangeTracker(current: nil)
    /// A screen-parameters notification arrived since the last switch began (it can arrive
    /// re-entrantly, before CGCompleteDisplayConfiguration returns).
    private var notifiedSinceSwitch = false
    private var pendingRestore: DispatchWorkItem?
    /// The physical display "keeping it in its current mode" was last logged for (once per
    /// display and session, not on every ViewSize).
    private var keptPhysicalLogged: CGDirectDisplayID?
    /// A restore is waiting for its display to come back online (lid closed, unplugged).
    private var awaitingDisplay = false
    /// A restore is waiting for its display to stop mirroring a Glide display (heldByMirror).
    private var awaitingUnmirror = false
    /// Monitors that just stopped mirroring the virtual display (GlideCore, unit-tested): macOS's
    /// own mode change on them is not a manual one, and other restores wait for restoreAfterMirror.
    private var mirrorSettle = MirrorSettle()
    private let matching = DisplayMatchSession()
    private var viewDebounce: DispatchWorkItem?
    private var settleWaiters: [() -> Void] = []
    /// Human-readable last action, for the menu.
    private(set) var lastAction: String?

    /// Posted (main queue) when the effective preference changes; sessions re-send DisplayInfo.
    static let preferenceChanged = Notification.Name("GlideDisplayPreferenceChanged")

    /// The preference in force: the viewer's per-session choice, else the persisted policy.
    var effectivePreference: DisplayModePreference { sessionPreference ?? settings.preference }

    static let restoreGrace: TimeInterval = 10      // reconnects within this keep the mode
    static let startupRestoreGrace: TimeInterval = 30
    static let viewSizeDebounce: TimeInterval = 0.6
    /// Longest wait for the virtual display before a session starts anyway: leftover removal (3 s),
    /// coming online (4 s), read-back with one re-apply (4 s) and the child probe (3 s).
    static let virtualDisplayTimeout: TimeInterval = 16

    // MARK: Setup

    /// Loads settings without side effects (also used by --selftest-ui).
    func loadSettings() {
        guard !loaded else { return }
        loaded = true
        if let d = try? Data(contentsOf: HostConfig.url), let c = try? JSONDecoder().decode(HostConfig.self, from: d) {
            settings = c.display ?? DisplaySettings()
        }
    }

    func start() {
        DispatchQueue.main.async { [self] in
            guard !started else { return }
            started = true
            loadSettings()
            discardRestoreFromEarlierBoot()
            trackedDisplay = displayID
            tracker.reset(current: currentMode())
            NotificationCenter.default.addObserver(forName: NSApplication.didChangeScreenParametersNotification, object: nil, queue: .main) { [weak self] _ in
                self?.screenParametersChanged()
            }
            log("display: policy \(settings.preference.rawValue) (4K viewers: \(settings.highDPIChoice.rawValue)), restore on disconnect \(settings.restoreEnabled ? "on" : "off"), current \(tracker.expected.map { "\($0)" } ?? "?")")
            if let r = settings.restore {
                // Left over from a previous run (crash/update mid-session). A reconnecting viewer cancels this.
                // Matched by identity: display IDs are reused after a reboot or replug.
                let on: String
                switch restoreDestination() {
                case let .display(id): on = " on display \(id)"
                case .notConnected: on = " (its display isn't connected; restored when it is)"
                case .served: on = ""
                }
                log("display: pending restore to \(r)\(on) from a previous run (in \(Int(Self.startupRestoreGrace))s unless a viewer connects)")
                scheduleRestore(after: Self.startupRestoreGrace, reason: "previous run")
            }
        }
    }

    // MARK: Session hooks (any thread)

    /// A viewer authenticated. Switches the mode if the policy says so, then calls `then` (on main)
    /// once the display has settled.
    func sessionBegan(id: Int, viewW: Int, viewH: Int, viewerHz: Int, then: @escaping () -> Void) {
        DispatchQueue.main.async { [self] in
            matching.end()
            pendingRestore?.cancel(); pendingRestore = nil
            keptPhysicalLogged = nil
            viewDebounce?.cancel(); viewDebounce = nil
            owner = id
            sessionPreference = nil
            userOverride = false
            viewer = (viewW, viewH)
            // The virtual display (on by default) is created first, sized to this viewer's pixels
            // and refresh rate; once it is online it is `displayID` and the policy below applies to
            // it like to any display.
            // Answered once: by the virtual display, or by the fallback timeout if it never answers
            // (the session must start streaming either way).
            var answered = false
            let proceed = { [self] in
                guard !answered else { return }
                answered = true
                guard !exiting, owner == id else { return }
                trackedDisplay = displayID
                tracker.reset(current: currentMode())
                if settings.restore != nil, case let .display(rd) = restoreDestination(), rd != displayID {
                    // Left by a session that streamed another display (§3.5): that display isn't watched now.
                    // A mirror's saved mode is the monitor's own: restored regardless (after it settles).
                    if settings.restoreEnabled || fromMirror { restore(reason: "display \(rd) not streamed now") } else { setRestoreTarget(nil) }
                }
                if applyPolicy(reason: "viewer connected") { waitForSettle(then) } else { then() }
            }
            VirtualDisplayManager.shared.sessionBegan(viewerHz: viewerHz) { _ in proceed() }
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.virtualDisplayTimeout) {
                guard !answered else { return }
                log("display: the virtual display didn't answer within \(Int(Self.virtualDisplayTimeout)) s; starting the session with display \(ActiveDisplay.current())")
                proceed()
            }
        }
    }

    /// The viewer's view size changed. Debounced; `then(switched)` runs on main with whether the mode
    /// was switched (if so, Session's display-change observer performs the re-capture).
    func viewSizeChanged(id: Int, viewW: Int, viewH: Int, then: @escaping (_ switched: Bool) -> Void) {
        DispatchQueue.main.async { [self] in
            guard owner == id else { then(false); return }
            viewer = (viewW, viewH)
            viewDebounce?.cancel()
            let work = DispatchWorkItem { [weak self] in
                guard let self, self.owner == id else { return }
                self.viewDebounce = nil
                then(self.applyPolicy(reason: "viewer view size \(viewW)x\(viewH)"))
            }
            viewDebounce = work
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.viewSizeDebounce, execute: work)
        }
    }

    func sessionEnded(id: Int) {
        DispatchQueue.main.async { [self] in
            guard owner == id else { return }
            matching.end()
            owner = nil
            sessionPreference = nil
            viewer = nil
            viewDebounce?.cancel(); viewDebounce = nil
            VirtualDisplayManager.shared.sessionEnded()
            guard settings.restore != nil else { return }
            if ModeRestore.onSessionEnd(restoreEnabled: settings.restoreEnabled, userOverride: userOverride, restoreFromMirror: fromMirror) {
                // A mirror's saved mode waits for the mirror to end (restoreAfterMirror) instead.
                scheduleRestore(after: Self.restoreGrace, reason: "viewer disconnected")
            } else {
                setRestoreTarget(nil)  // keep whatever mode is current
            }
        }
    }

    // MARK: Menu actions (main thread)

    var sessionActive: Bool { owner != nil }
    /// The connected viewer's view size (pixels), if a session is active.
    var viewerSize: (w: Int, h: Int)? { viewer.map { (w: $0.w, h: $0.h) } }
    var restoreTarget: DisplayModeInfo? { settings.restore }

    func setPreference(_ p: DisplayModePreference) {
        matching.end()
        persist { $0.mode = p.rawValue }
        sessionPreference = nil  // the Mac user's explicit choice wins over the viewer's
        // A manual change this session is kept unless the new choice switches physical displays;
        // with no viewer connected there is nothing to keep.
        userOverride = owner != nil && DisplayModePolicy.manualOverride(userOverride, afterPicking: effectivePreference)
        log("display: policy set to \(p.rawValue)")
        _ = applyPolicy(reason: "policy changed to \(p.rawValue)")
        NotificationCenter.default.post(name: Self.preferenceChanged, object: nil)
    }

    /// The viewer of session `id` picked a preference for this session (not persisted). Applied
    /// immediately; `then(switched)` runs on main. If the mode switched, Session's display-change
    /// observer re-captures.
    func setSessionPreference(id: Int, _ p: DisplayModePreference, then: @escaping (_ switched: Bool) -> Void) {
        DispatchQueue.main.async { [self] in
            guard owner == id else { then(false); return }
            matching.end()
            sessionPreference = p
            userOverride = DisplayModePolicy.manualOverride(userOverride, afterPicking: effectivePreference)
            log("display: viewer chose \(p.rawValue) for this session")
            let switched = applyPolicy(reason: "viewer chose \(p.rawValue)")
            NotificationCenter.default.post(name: Self.preferenceChanged, object: nil)
            then(switched)
        }
    }

    /// The session's selected display changed (SelectDisplay / menu bar, §3.5). Gives the previous
    /// display its pre-session mode back, applies the policy to the new one and calls
    /// `then(switched)` on main once the display has settled. If the mode switched, Session's
    /// display-change observer re-captures as well.
    func servedDisplayChanged(then: @escaping (_ switched: Bool) -> Void) {
        DispatchQueue.main.async { [self] in
            guard displayID != trackedDisplay else { then(false); return }
            if followServedDisplay(reason: "display selected") { waitForSettle { then(true) } } else { then(false) }
        }
    }

    func setHighDPIChoice(_ c: HighDPIViewerChoice) {
        persist { $0.highDPIViewer = c.rawValue }
        // Not a Crisp/Retina/Smooth choice: a manual change this session stays in force.
        log("display: 4K viewers -> \(c.rawValue)")
        _ = applyPolicy(reason: "4K choice changed to \(c.rawValue)")
        NotificationCenter.default.post(name: Self.preferenceChanged, object: nil)
    }

    func setRestoreOnDisconnect(_ on: Bool) {
        if !on, matching.current?.request.kind == .physical { matching.end() }
        persist { $0.restoreOnDisconnect = on }
        NotificationCenter.default.post(name: Self.preferenceChanged, object: nil)
    }

    /// Settings → Reset: the policy back to its defaults (automatic, Retina on 4K viewers, restore
    /// on disconnect). A mode still to be restored is kept.
    func resetPreferences() {
        matching.end()
        persist { $0.mode = nil; $0.highDPIViewer = nil; $0.restoreOnDisconnect = nil }
        sessionPreference = nil
        userOverride = owner != nil && DisplayModePolicy.manualOverride(userOverride, afterPicking: effectivePreference)
        log("display: policy reset to defaults")
        _ = applyPolicy(reason: "settings reset")
        NotificationCenter.default.post(name: Self.preferenceChanged, object: nil)
    }

    /// Restore the pre-Glide mode immediately (menu action). Mid-session this also stops
    /// auto-switching for the rest of the session.
    func restoreNow(reason: String) {
        matching.end()
        if owner != nil { userOverride = true }
        restore(reason: reason)
    }

    /// What the policy would pick for the current viewer (for the menu).
    func describeChoice() -> String? {
        guard let v = viewer else { return nil }
        if matching.current != nil { return "matching the viewer’s window" }
        if ActiveDisplay.isVirtual(displayID) { return VirtualDisplayManager.shared.plan.map { "virtual display \($0)" } }
        if !DisplayModePolicy.switchesPhysicalDisplay(effectivePreference) { return "physical display kept in its own mode" }
        let style = DisplayModePolicy.resolve(effectivePreference, viewerW: v.w, viewerH: v.h, highDPIChoice: settings.highDPIChoice)
        guard let m = DisplayModePolicy.choose(preference: effectivePreference, viewerW: v.w, viewerH: v.h, modes: modes().map(\.info), current: currentMode(), highDPIChoice: settings.highDPIChoice) else { return nil }
        return "\(style.rawValue): \(m)"
    }

    // MARK: Core

    /// Applies the policy for the current viewer. Returns true if the mode was switched.
    private func applyPolicy(reason: String) -> Bool {
        guard !exiting, owner != nil, let v = viewer else { return false }
        let served = displayID
        if served != trackedDisplay { return followServedDisplay(reason: reason) }
        // ViewSize is an encoder limit while the viewer matches a window.
        if matching.current != nil { return false }
        if ActiveDisplay.isVirtual(served) {
            // Never CGConfigureDisplayWithDisplayMode a virtual display (VirtualDisplay.swift):
            // re-apply its own settings instead.
            let switched = VirtualDisplayManager.shared.applyPolicy(reason: reason)
            if switched { lastAction = "virtual display: " + (VirtualDisplayManager.shared.lastAction ?? "reconfigured") }
            return switched
        }
        // A physical display (external monitor or built-in panel) keeps its own mode unless Crisp,
        // Retina or Smooth was picked explicitly: the viewer scales the picture instead.
        if !DisplayModePolicy.switchesPhysicalDisplay(effectivePreference) {
            // Back to Automatic after an explicit switch on this display (this session, or a run
            // that ended mid-session): its own mode comes back now rather than at disconnect.
            if effectivePreference == .automatic, settings.restore != nil, restoreTargetID() == served,
               settings.restoreEnabled || fromMirror, !userOverride {
                let before = currentMode(of: served)
                if let back = restore(reason: "automatic leaves physical displays untouched") {
                    return before.map { !$0.sameSize(back.mode) } ?? true
                }
            }
            if keptPhysicalLogged != served {
                keptPhysicalLogged = served
                log("display: keeping physical display \(served) in its current mode (\(effectivePreference == .manual ? "Don't Change" : "automatic leaves physical displays untouched"))")
            }
            return false
        }
        keptPhysicalLogged = nil
        if userOverride { log("display: not switching (\(reason)) — mode was changed manually this session"); return false }
        let all = modes(of: served)
        let cur = currentMode(of: served)
        guard let target = DisplayModePolicy.choose(preference: effectivePreference, viewerW: v.w, viewerH: v.h,
                                                    modes: all.map(\.info), current: cur, highDPIChoice: settings.highDPIChoice) else { return false }
        if let cur, target.sameSize(cur) { return false }
        guard let mode = all.first(where: { $0.info == target })?.mode else { return false }
        let pending = settings.restore.map { _ in restoreDestination() }
        if pending == nil || pending == .notConnected {
            guard let cur, setRestoreTarget(cur, on: served) else { return false }
        } else if case let .display(savedDisplay) = pending, savedDisplay != served {
            log("display: keeping display \(served) in its current mode while another restore is pending")
            return false
        }
        let ok = configure(mode, on: served, from: cur)
        let msg = "\(ok ? "switched" : "FAILED to switch") \(cur.map { "\($0)" } ?? "?") -> \(target) for viewer \(v.w)x\(v.h) (\(effectivePreference.rawValue)\(sessionPreference != nil ? " [viewer]" : ""); \(reason))"
        log("display: " + msg)
        lastAction = msg
        return ok
    }

    private func scheduleRestore(after: TimeInterval, reason: String, evenInSession: Bool = false) {
        pendingRestore?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, evenInSession || self.owner == nil else { return }
            self.pendingRestore = nil
            self.restore(reason: reason)
        }
        pendingRestore = work
        DispatchQueue.main.asyncAfter(deadline: .now() + after, execute: work)
    }

    /// The virtual display is about to take over: put the physical display back into the mode it
    /// had before Glide switched it (while it is still `displayID`).
    func restorePhysicalBeforeVirtual() {
        guard settings.restore != nil, !ActiveDisplay.isVirtual(displayID) else { return }
        restore(reason: "virtual display takes over")
    }

    /// A monitor is about to mirror the virtual display (macOS gives a mirror slave a matching
    /// mode): remember its own mode, persisted, so it comes back even after a crash (startup restore).
    /// A restore already pending for this monitor is never overwritten: it holds the monitor's real
    /// mode, and the current one may already be Glide's (an earlier mirror whose restore failed or
    /// is still due, or a switch while the display was created).
    func rememberBeforeMirror(_ display: CGDirectDisplayID) -> Bool {
        loadSettings()
        discardRestoreFromEarlierBoot()
        switch ModeRestore.beforeMirror(pending: settings.restore == nil ? nil : restoreDestination(), display: display, served: displayID) {
        case .keepPending:
            if !fromMirror || settings.restoreBootSession == nil {
                guard persist({ $0.restoreFromMirror = true; $0.restoreBootSession = Self.bootSession }) else { return false }
            }
            log("display: display \(display) mirrors the virtual display; keeping its saved mode \(settings.restore.map { "\($0)" } ?? "?")")
        case .otherPending:
            log("display: keeping display \(display) extended while another restore is pending")
            return false
        case .remember:
            guard let m = currentMode(of: display), persist({
                $0.restore = m
                $0.restoreDisplay = display
                $0.restoreIdentity = Self.identity(of: display)
                $0.restoreFromMirror = true
                $0.restoreBootSession = Self.bootSession
            }) else { return false }
            awaitingDisplay = false
            awaitingUnmirror = false
            log("display: remembering display \(display)'s mode \(m) @ \(Int(m.refreshRate.rounded())) Hz while it mirrors the virtual display")
        }
        return true
    }

    /// `display` stopped mirroring the virtual display at `at` (uptime): until restoreAfterMirror
    /// has run (VirtualDisplayManager schedules it `afterMirrorSettle` later), the mode change macOS
    /// makes on it is not a manual one, and other restores of it wait for that one.
    func mirrorEnded(_ display: CGDirectDisplayID, at: TimeInterval) {
        mirrorSettle.mirrorEnded(display, at: at)
    }

    /// The mirror ended: give the monitor its own mode back if macOS didn't (this is the user's
    /// mode, so it is restored regardless of "restore on disconnect"). Checked once more after
    /// MirrorSettle.grace: if macOS changed the monitor again after the restore, it is re-applied.
    func restoreAfterMirror(_ display: CGDirectDisplayID) {
        guard !exiting else { return }
        mirrorSettle.restoreRan(display, at: ProcessInfo.processInfo.systemUptime)
        guard settings.restore != nil else { return }
        let applied: (display: CGDirectDisplayID, mode: DisplayModeInfo)?
        switch restoreDestination() {
        case let .display(id) where id == display: applied = restore(reason: "mirror ended", keepSaved: true)
        case .notConnected: applied = restore(reason: "mirror ended")  // went offline while mirroring: restored when it is back
        default: return
        }
        guard let a = applied else { return }
        let saved = settings.restore
        let end = mirrorSettle.endedAt(a.display)
        DispatchQueue.main.asyncAfter(deadline: .now() + MirrorSettle.grace) { [self] in
            guard !exiting, settings.restore == saved, restoreTargetID() == a.display,
                  mirrorSettle.endedAt(a.display) == end else { return }
            restore(reason: "verifying after mirror settled")
        }
    }

    /// Quit, Restart, SIGTERM, SIGINT, after `VirtualDisplayManager.shutdown` (which ended the
    /// mirror of `unmirrored`, if any): restores the saved mode now, synchronously, because the
    /// process exits right after. A monitor that just stopped mirroring first gets the time macOS
    /// takes to give it a mode of its own (else macOS undoes the restore); the wait is bounded.
    func restoreBeforeExit(reason: String, unmirrored: (display: CGDirectDisplayID, at: TimeInterval)?) {
        loadSettings()
        discardRestoreFromEarlierBoot()
        guard let r = settings.restore else { log("display: nothing to restore (\(reason))"); return }
        if case let .display(t) = restoreDestination() {
            // Waits from the latest time this monitor stopped mirroring: at shutdown, or earlier
            // (the session ended a moment ago and its restore is still due).
            let at = [unmirrored.flatMap { $0.display == t ? $0.at : nil }, mirrorSettle.endedAt(t)].compactMap { $0 }.max()
            let wait = ModeRestore.exitWait(unmirroredAt: at, now: ProcessInfo.processInfo.systemUptime)
            if wait > 0 {
                log("display: waiting \(String(format: "%.1f", wait)) s for display \(t) to settle after the mirror before restoring \(r)")
                Thread.sleep(forTimeInterval: wait)  // not the run loop: nothing else may run while exiting
            }
            mirrorSettle.restoreRan(t, at: ProcessInfo.processInfo.systemUptime)  // this is that restore
        }
        restore(reason: reason, freshCurrent: true)
    }

    func prepareForExit() -> Bool {
        guard !exiting else { return false }
        exiting = true
        viewDebounce?.cancel(); viewDebounce = nil
        pendingRestore?.cancel(); pendingRestore = nil
        return true
    }

    /// `display` currently mirrors a Glide virtual display (ours, or one whose removal macOS
    /// deferred while the displays slept): its mode follows the mirror, so a restore must wait
    /// for the mirror to end (restoreAfterMirror, or screenParametersChanged).
    private func heldByMirror(_ display: CGDirectDisplayID) -> Bool {
        let m = CGDisplayMirrorsDisplay(display)
        return ModeRestore.heldByMirror(recordedMirror: VirtualDisplayManager.shared.mirroredPhysical == display, mirrorOf: m,
                                        mirrorIsGlide: m != kCGNullDirectDisplay && VirtualDisplayManager.isGlideDisplay(m))
    }

    private var fromMirror: Bool { settings.restoreFromMirror == true }

    /// Where the saved restore applies now, by identity (display IDs are reused after a reboot or
    /// a replug; files without an identity use the saved ID).
    private func restoreDestination() -> ModeRestore.Target {
        ModeRestore.resolve(identity: settings.restoreIdentity, legacyID: settings.restoreDisplay, online: Self.onlineIdentities())
    }

    /// The resolved display, or the served one for files written before multi-display support.
    private func restoreTargetID() -> CGDirectDisplayID? {
        switch restoreDestination() {
        case let .display(id): return id
        case .served: return displayID
        case .notConnected: return nil
        }
    }

    /// Restores the saved mode on its display. Cleared (host.json) only once it is in place, so a
    /// failed switch is retried at the next start. Returns the display and mode it switched to.
    @discardableResult
    private func restore(reason: String, keepSaved: Bool = false, freshCurrent: Bool = false) -> (display: CGDirectDisplayID, mode: DisplayModeInfo)? {
        pendingRestore?.cancel(); pendingRestore = nil
        discardRestoreFromEarlierBoot()
        guard let r = settings.restore else { return nil }
        // The display Glide switched, which need not be the one served now (§3.5 selection).
        guard let target = restoreTargetID() else {
            // Kept (persisted) until the display is back: restored then, or at the next start.
            awaitingDisplay = true
            log("display: display for the saved mode \(r) isn't connected; restoring it when it is back"); return nil
        }
        if ActiveDisplay.isVirtual(target) {  // a saved mode belongs to a physical display
            setRestoreTarget(nil)
            log("display: not restoring \(r) onto the virtual display; dropped"); return nil
        }
        guard ActiveDisplay.isOnline(target) else {
            awaitingDisplay = true
            log("display: display \(target) is offline; restoring \(r) when it is back"); return nil
        }
        if heldByMirror(target) {
            awaitingUnmirror = true
            log("display: display \(target) mirrors the virtual display; restoring \(r) when the mirror ends"); return nil
        }
        if mirrorSettle.awaitingRestore(target, now: ProcessInfo.processInfo.systemUptime) {
            // A restore now would be undone by macOS; restoreAfterMirror runs once it has settled.
            log("display: display \(target) just stopped mirroring; restoring \(r) once it settles"); return nil
        }
        awaitingDisplay = false
        awaitingUnmirror = false
        let all = modes(of: target)
        let cur = freshCurrent ? DisplayModeProbe.current(of: target, timeout: 2) : currentMode(of: target)
        let alreadyThere = cur.map { $0.sameSize(r) && ModeRestore.sameRate($0.refreshRate, r.refreshRate) } ?? false
        guard !all.isEmpty || alreadyThere else {
            log("display: mode list for display \(target) is empty; keeping its saved mode")
            if !exiting { scheduleRestore(after: Self.startupRestoreGrace, reason: reason, evenInSession: true) }
            return nil
        }
        let rateText = { (m: DisplayModeInfo) in "\(m) @ \(Int(m.refreshRate.rounded())) Hz" }
        switch ModeRestore.choose(saved: r, current: cur, available: all.map(\.info)) {
        case .alreadyThere:
            if !keepSaved { clearRestore() }
            lastAction = "restored \(rateText(cur ?? r)) on display \(target) (already in that mode; \(reason))"
            log("display: " + lastAction!)
            return (target, cur ?? r)
        case .unavailable:
            let retain = exiting || keepSaved
            if !retain { clearRestore() }
            log("display: can't restore \(rateText(r)) on display \(target): mode no longer available; \(retain ? "keeping saved mode for retry" : "dropped")")
            return nil
        case let .switchTo(m):
            guard let mode = all.first(where: { $0.info == m })?.mode else { return nil }
            let ok = configure(mode, on: target, from: cur)
            let rate = ModeRestore.sameRate(m.refreshRate, r.refreshRate) ? "" : " (\(Int(r.refreshRate.rounded())) Hz is gone; \(Int(m.refreshRate.rounded())) Hz)"
            lastAction = "\(ok ? "restored" : "FAILED to restore") \(rateText(m))\(rate) on display \(target) (\(reason))"
            log("display: " + lastAction!)
            guard ok else {
                log("display: keeping the saved mode \(rateText(r)) for display \(target); retried at the next start or session end")
                return nil
            }
            if !keepSaved { clearRestore() }
            return (target, m)
        }
    }

    /// The saved mode is in place: forget it (host.json).
    private func clearRestore() {
        awaitingDisplay = false
        awaitingUnmirror = false
        let clear: (inout DisplaySettings) -> Void = {
            $0.restore = nil; $0.restoreDisplay = nil; $0.restoreIdentity = nil
            $0.restoreFromMirror = nil; $0.restoreBootSession = nil
        }
        if !persist(clear) { clear(&settings) }
    }

    private func discardRestoreFromEarlierBoot() {
        guard let saved = settings.restoreBootSession.flatMap(UUID.init(uuidString:)),
              let boot = Self.bootSession.flatMap(UUID.init(uuidString:)), saved != boot else { return }
        log("display: dropping saved mode from before the last reboot")
        clearRestore()
    }

    private func configure(_ mode: CGDisplayMode, on display: CGDirectDisplayID? = nil, from: DisplayModeInfo?) -> Bool {
        let display = display ?? displayID
        // The tracker follows the served display only; restoring another display isn't a change here.
        let tracked = display == trackedDisplay
        // Record the switch first: the screen-parameters notification can be delivered re-entrantly
        // inside CGCompleteDisplayConfiguration, before it returns.
        if tracked {
            tracker.willSwitch(from: from, to: DisplayModeInfo(mode), now: ProcessInfo.processInfo.systemUptime)
            notifiedSinceSwitch = false
        }
        var cfg: CGDisplayConfigRef?
        var ok = CGBeginDisplayConfiguration(&cfg) == .success
        if ok {
            if CGConfigureDisplayWithDisplayMode(cfg, display, mode, nil) == .success {
                ok = CGCompleteDisplayConfiguration(cfg, .forSession) == .success
            } else {
                CGCancelDisplayConfiguration(cfg)
                ok = false
            }
        }
        if tracked { tracker.didSwitch(ok: ok, actual: currentMode(of: display), now: ProcessInfo.processInfo.systemUptime) }
        return ok
    }

    /// The served display changed (selection, lid, monitor swap): the tracker's modes belong to the
    /// old display. Gives the old display its pre-session mode back while a viewer is connected
    /// (it is no longer being watched), then applies the policy to the new one. Returns true if
    /// the new display's mode was switched.
    private func followServedDisplay(reason: String) -> Bool {
        let old = trackedDisplay
        trackedDisplay = displayID
        matching.end()
        // A manual change on the old display says nothing about this one.
        userOverride = false
        log("display: now serving display \(displayID) (was \(old)), current \(currentMode().map { "\($0)" } ?? "?")")
        if settings.restore != nil {
            let target = restoreDestination()
            let rd: CGDirectDisplayID? = target == .served ? old : { if case let .display(id) = target { return id }; return nil }()
            if let rd, rd != displayID {
                if owner != nil && (settings.restoreEnabled || fromMirror) && ActiveDisplay.isOnline(rd) {
                    restore(reason: "display \(rd) no longer streamed")
                } else if owner != nil && ActiveDisplay.isOnline(rd) {
                    log("display: dropping pending restore (it was for display \(rd))")
                    pendingRestore?.cancel(); pendingRestore = nil
                    setRestoreTarget(nil)
                }  // else: no viewer, and the pending restore (grace period) still handles display rd;
                   // or display rd is offline: kept until it is back (screenParametersChanged)
            }
        }
        tracker.reset(current: currentMode())
        guard owner != nil else { return false }
        return applyPolicy(reason: reason)
    }

    private func screenParametersChanged() {
        guard !exiting else { return }
        if !settleWaiters.isEmpty {
            let w = settleWaiters; settleWaiters = []
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { w.forEach { $0() } }
        }
        notifiedSinceSwitch = true
        // The display a saved mode belongs to is back (lid opened, replugged): restore it once it settled.
        if awaitingDisplay, settings.restore != nil, case let .display(t) = restoreDestination(), ActiveDisplay.isOnline(t),
           !heldByMirror(t), owner == nil || t != displayID {
            awaitingDisplay = false
            log("display: display \(t) is back; restoring its saved mode")
            scheduleRestore(after: ModeRestore.afterMirrorSettle, reason: "display \(t) is back", evenInSession: owner != nil)
        }
        // The Glide display it mirrored is gone without a mirrorEnded (one left by an earlier
        // process, removed at a display wake): restore it once macOS has settled it.
        if awaitingUnmirror, settings.restore != nil, case let .display(t) = restoreDestination(), ActiveDisplay.isOnline(t), !heldByMirror(t) {
            awaitingUnmirror = false
            let now = ProcessInfo.processInfo.systemUptime
            if !mirrorSettle.awaitingRestore(t, now: now) {
                log("display: display \(t) no longer mirrors a Glide display; restoring its saved mode once it settles")
                mirrorEnded(t, at: now)
                DispatchQueue.main.asyncAfter(deadline: .now() + ModeRestore.afterMirrorSettle) { [weak self] in self?.restoreAfterMirror(t) }
            }
        }
        if displayID != trackedDisplay {
            // Lid closed/opened, monitor swapped or the selected display went away/came back:
            // modes of the old display mean nothing here.
            _ = followServedDisplay(reason: "display changed")
            return
        }
        // Our own virtual display changes mode only when Glide re-applies its settings; there is no
        // user mode to track (and CoreGraphics reports no modes for it to this process).
        if ActiveDisplay.isVirtual(displayID) { tracker.reset(current: currentMode()); return }
        let now = ProcessInfo.processInfo.systemUptime
        guard let cur = currentMode(), tracker.observe(current: cur, now: now) == .manual else { return }
        switch ModeRestore.manualChange(settling: mirrorSettle.isSettling(displayID, now: now), viewerConnected: owner != nil,
                                        restorePending: settings.restore != nil, restoreFromMirror: fromMirror) {
        case .settling:
            // macOS giving the monitor a mode of its own after the mirror (the tracker has taken it).
            log("display: display \(displayID) settled to \(cur) @ \(Int(cur.refreshRate.rounded())) Hz after the mirror ended (macOS, not a manual change)")
        case .ignore:
            return
        case let .pauseSession(drop):
            userOverride = true
            matching.end(manual: true)
            lastAction = "mode changed manually to \(cur); auto-switching paused until the next session"
            log("display: " + lastAction! + (drop ? "; dropping pending restore" : ""))
            if drop { pendingRestore?.cancel(); pendingRestore = nil; setRestoreTarget(nil) }
        case .dropRestore:
            log("display: mode changed manually to \(cur); dropping pending restore")
            pendingRestore?.cancel(); pendingRestore = nil
            setRestoreTarget(nil)
        case .keepRestore:
            log("display: mode changed to \(cur); keeping the saved mode \(settings.restore.map { "\($0)" } ?? "?") (saved before the mirror)")
        }
    }

    /// Calls `then` once the screen-parameters notification for a switch arrived (+300 ms), or after 2.5 s.
    private func waitForSettle(_ then: @escaping () -> Void) {
        var done = false
        let once = { if !done { done = true; then() } }
        if notifiedSinceSwitch {  // already delivered (re-entrantly, during the switch)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { once() }
            return
        }
        settleWaiters.append(once)
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.5) { once() }
    }

    @discardableResult
    private func setRestoreTarget(_ m: DisplayModeInfo?, on display: CGDirectDisplayID? = nil) -> Bool {
        // A monitor mirroring the virtual display keeps its remembered mode until the mirror ends.
        if m == nil, let rd = restoreTargetID(), heldByMirror(rd) { return false }
        let d = m == nil ? nil : display ?? trackedDisplay
        let ident = d.map(Self.identity(of:))
        guard settings.restore != m || settings.restoreDisplay != d || settings.restoreIdentity != ident else { return true }
        let saved = persist {
            $0.restore = m; $0.restoreDisplay = d; $0.restoreIdentity = ident
            $0.restoreFromMirror = nil; $0.restoreBootSession = m == nil ? nil : Self.bootSession
        }
        if saved { awaitingDisplay = false; awaitingUnmirror = false }
        return saved
    }

    /// The §3.5 identity a saved mode is matched by (the name is informational).
    static func identity(of id: CGDirectDisplayID) -> DisplayIdentity {
        DisplayIdentity(id: id, vendor: CGDisplayVendorNumber(id), model: CGDisplayModelNumber(id), serial: CGDisplaySerialNumber(id),
                        name: ActiveDisplay.descriptor(id)?.name ?? "")
    }

    /// Every online display except Glide's virtual ones, mirrored ones included (a monitor that
    /// mirrors the virtual display is still the display a saved mode belongs to).
    static func onlineIdentities() -> [DisplayIdentity] {
        VirtualDisplayManager.physicalDisplays(excluding: nil).map {
            DisplayIdentity(id: $0, vendor: CGDisplayVendorNumber($0), model: CGDisplayModelNumber($0), serial: CGDisplaySerialNumber($0), name: "")
        }
    }

    @discardableResult
    private func persist(_ f: (inout DisplaySettings) -> Void) -> Bool {
        loadSettings()
        var updated = settings
        f(&updated)
        do {
            try HostConfig.update { $0.display = updated }
            settings = updated
            return true
        } catch {
            log("display: could not save display settings: \(error)")
            return false
        }
    }

    // MARK: CoreGraphics

    struct Mode { let mode: CGDisplayMode; let info: DisplayModeInfo }

    func modes(of display: CGDirectDisplayID? = nil) -> [Mode] {
        let opts = [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary
        let all = (CGDisplayCopyAllDisplayModes(display ?? displayID, opts) as? [CGDisplayMode]) ?? []
        return all.filter { $0.isUsableForDesktopGUI() }.map { Mode(mode: $0, info: DisplayModeInfo($0)) }
    }

    func currentMode(of display: CGDirectDisplayID? = nil) -> DisplayModeInfo? {
        ActiveDisplay.mode(of: display ?? displayID)
    }
}

/// Quit, Restart and graceful termination signals (main thread): end the mirror and remove the virtual display
/// first, then give the monitor its own mode back synchronously, so the restore isn't deferred
/// behind a mirror that is about to end. A failed restore stays pending for the next startup.
/// The wait for the monitor to settle runs from the last time it
/// stopped mirroring: at this shutdown, or earlier (a session that ended just before).
func restoreDisplaysBeforeExit(reason: String) {
    let controller = DisplayModeController.shared
    guard controller.prepareForExit() else { return }
    log("display: \(reason): restoring the displays before exiting")
    let vdm = VirtualDisplayManager.shared
    let unmirrored = vdm.shutdown(reason: reason) ?? vdm.lastUnmirror
    controller.restoreBeforeExit(reason: reason, unmirrored: unmirrored)
}

extension DisplayModeInfo {
    init(_ m: CGDisplayMode) {
        self.init(width: m.width, height: m.height, pixelWidth: m.pixelWidth, pixelHeight: m.pixelHeight, refreshRate: m.refreshRate)
    }
}

// MARK: Matching a window (§3.3)

extension DisplayModeController {
    /// Checked again at the point of use. A virtual display must already be in service.
    func matchOptions(id: Int) -> (physical: Bool, virtual: Bool) {
        guard owner == id, !exiting, settings.preference != .manual, effectivePreference != .manual else { return (false, false) }
        return (settings.restoreEnabled && !userOverride, VirtualDisplayManager.shared.acceptsWindowSize)
    }

    func endMatch(id: Int, failed: Bool = false) {
        guard owner == id else { return }
        matching.end(failed ? .refused : .overridden)
    }

    /// Main queue, after the session checks permission and which display is captured.
    func match(id: Int, _ request: DisplayMatch, answer: @escaping (DisplayMatch.Result) -> Void) {
        let served = request.display
        guard owner == id, !exiting, matching.current == nil || matching.current?.request.display == served else {
            answer(.refused); return
        }
        guard let size = request.size else {
            answer(matching.end(.released) ? .released : .refused)
            return
        }
        let options = matchOptions(id: id)
        guard served == displayID, served == trackedDisplay, ActiveDisplay.isOnline(served),
              CGDisplayIsInMirrorSet(served) == 0,
              ActiveDisplay.isVirtual(served) == (request.kind == .virtual),
              request.kind == .virtual ? options.virtual : options.physical else {
            matching.end(.refused)
            answer(.refused)
            return
        }
        let attempt = matching.begin(request, answer: answer)
        let v = VirtualDisplayManager.shared
        if request.kind == .virtual {
            guard let original = v.plan else { matching.end(.refused); return }
            let plan = VirtualDisplayPlan(modeWidth: size.width, modeHeight: size.height, hiDPI: true,
                                          refreshRate: original.refreshRate, style: .retina)
            matching.remember { !v.owns(served) || v.fitWindow(original, on: served) { _ in } }
            let ok = v.fitWindow(plan, on: served) { [weak self] success in
                self?.matching.verified(attempt, success: success)
            }
            if !ok { matching.end(.refused) }
            return
        }

        guard !fromMirror, let cur = currentMode(of: served),
              settings.restore == nil || restoreTargetID() == served else { matching.end(.refused); return }
        let all = modes(of: served)
        guard let target = size.choose(from: all.map(\.info), current: cur) else { matching.end(.unavailable); return }
        if target.sameSize(cur) { matching.verified(attempt, success: true); return }
        // No mode switch unless the old mode can be selected again and is safely on disk.
        guard all.contains(where: { $0.info.sameSize(cur) }),
              let mode = all.first(where: { $0.info == target })?.mode,
              settings.restore != nil || setRestoreTarget(cur, on: served) else { matching.end(.refused); return }
        matching.remember { [weak self] in
            guard let self, self.settings.restore != nil else { return true }
            return self.restore(reason: "window matching ended") != nil
        }
        guard configure(mode, on: served, from: cur) else { matching.end(.refused); return }
        waitForSettle { [weak self] in
            guard let self, self.matching.current === attempt else { return }
            let actual = self.currentMode()
            let ok = self.displayID == served && actual?.sameSize(target) == true
            // Returning to the previous mode after this point is a manual change.
            if ok { self.tracker.reset(current: actual) }
            self.matching.verified(attempt, success: ok)
        }
    }
}
