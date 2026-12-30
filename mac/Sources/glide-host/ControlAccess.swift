import AppKit
import GlideCore

/// The permission for the mouse and keyboard (`MacPermission.control`), as this Mac has granted it.
enum ControlAccess {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var watch = MacPermission.Watch(MacPermission.control)

    static var all: Bool { now == .all }

    /// `now` was refused once, which says nothing yet: ask again after a second (`MacPermission.Watch`).
    static var unsure: Bool { lock.withLock { watch.unsure } }

    /// For an answer that is needed once: takes a second longer when it isn't clear at first.
    static func settled() -> MacPermission.Access {
        let first = now
        guard unsure else { return first }
        Thread.sleep(forTimeInterval: 1.1)
        return now
    }

    /// Read live; a change needs no restart.
    static var now: MacPermission.Access {
        lock.withLock { watch.now(trusted: AXIsProcessTrusted(), at: ProcessInfo.processInfo.systemUptime) {
            // An app that nobody would choose there, and that always runs. Only the refusal counts.
            guard let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first else { return false }
            let app = AXUIElementCreateApplication(dock.processIdentifier)
            AXUIElementSetMessagingTimeout(app, 0.25)
            var role: CFTypeRef?
            return AXUIElementCopyAttributeValue(app, kAXRoleAttribute as CFString, &role) == .apiDisabled
        } }
    }

    /// Asks for it from the beginning, with the steps beside System Settings.
    static func request() {
        // The window may still show the state from before a grant. Never clear a working grant.
        guard now != .all, !unsure else { return }
        if MacPermission.control.clearsFirst { for service in MacPermission.control.resets { Instance.run("/usr/bin/tccutil", ["reset", service, Instance.bundleID]) } }
        _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
        PermissionDragHelper.openPrivacy(MacPermission.control)
        PermissionDragHelper.shared.show(MacPermission.control, again: request) { now }
    }
}

/// Shared by Setup, Settings and the floating helper. Only the Allow button requests access.
/// While waiting, ask a fresh copy of this app, since the running one can cache an old answer.
/// Main thread, including the helper timer.
final class PermissionProbe {
    static let screen: PermissionProbe = PermissionProbe(MacPermission.screen, check: CGPreflightScreenCaptureAccess, ask: CGRequestScreenCaptureAccess)
    static let input: PermissionProbe = PermissionProbe(MacPermission.input, check: CGPreflightListenEventAccess, ask: CGRequestListenEventAccess)

    private let permission: MacPermission
    private let check: () -> Bool
    private let ask: () -> Bool
    // Discard the child’s answer if the running process has since noticed a change.
    private var fresh: (current: Bool, answer: Bool)?
    private var checking = false
    private var recheck = false
    private var nextCheck = Date.distantPast
    private var requested = false

    private init(_ permission: MacPermission, check: @escaping () -> Bool, ask: @escaping () -> Bool) {
        (self.permission, self.check, self.ask) = (permission, check, ask)
    }

    var grant: MacPermission.Grant {
        let current = check()
        if fresh?.current != current { fresh = nil }
        return .init(current: current, fresh: fresh?.answer)
    }

    /// Recheck even a previously working permission when returning from System Settings.
    /// Don't launch a child for an unused optional permission every time Settings refreshes.
    func refresh(force: Bool = false) -> MacPermission.Grant {
        let state = grant
        let waiting = state != .allowed && (permission == MacPermission.screen || requested)
        guard Instance.isAppBundle, force || (waiting && Date() >= nextCheck) else { return state }
        if checking {
            // Returning from System Settings can race a probe launched before the change.
            if force { recheck = true }
            return state
        }
        checking = true
        let screen = permission == MacPermission.screen, current = check()
        DispatchQueue.global().async {
            let r = Instance.run(Bundle.main.executablePath ?? CommandLine.arguments[0],
                                 [screen ? "--permission-status" : "--input-monitoring-status"])
            let answer = Self.answer(r, key: screen ? "screen-recording" : "input-monitoring")
            DispatchQueue.main.async {
                self.checking = false
                if self.recheck {
                    self.recheck = false
                    _ = self.refresh(force: true)
                    return
                }
                self.nextCheck = Date().addingTimeInterval(2)
                if let answer {
                    self.fresh = (current, answer)
                } else if !current {
                    // A failed recheck can't justify asking for a restart. Keep
                    // any explicit denial when the running copy still says yes.
                    self.fresh = nil
                }
            }
        }
        return state
    }

    static func answer(_ result: (status: Int32, output: String), key: String) -> Bool? {
        guard result.status == 0 else { return nil }
        for field in result.output.split(whereSeparator: \.isWhitespace) {
            if field == "\(key)=granted" { return true }
            if field == "\(key)=missing" { return false }
        }
        return nil
    }

    func request() {
        guard grant == .missing else { return }
        requested = true
        if !ask() || grant == .missing {
            // A previous denial can suppress the system prompt altogether.
            PermissionDragHelper.openPrivacy(permission)
            PermissionDragHelper.shared.show(permission) { self.refresh() == .missing ? .missing : .all }
        }
        _ = refresh(force: true)
    }
}
