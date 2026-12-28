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
        // Nothing is lost: it's missing.
        if MacPermission.control.clearsFirst { for service in MacPermission.control.resets { Instance.run("/usr/bin/tccutil", ["reset", service, Instance.bundleID]) } }
        _ = AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
        SetupModel.openPrivacy("Privacy_Accessibility")
        PermissionDragHelper.shared.show(MacPermission.control, again: request) { now }
    }
}

/// The permission to show the screen (`MacPermission.screen`).
enum ScreenAccess {
    /// Opens the list, with the steps beside it. It never clears what is there: that would take Glide off the list
    /// (`MacPermission.clearsFirst`), and leave nothing to switch on.
    static func request(granted: @escaping () -> Bool) {
        if !CGRequestScreenCaptureAccess() {
            SetupModel.openPrivacy(MacPermission.screen.pane)
            PermissionDragHelper.shared.show(MacPermission.screen) { granted() ? .all : .missing }
        }
    }
}
