import AppKit
import GlideCore

/// Glide opened from its disk image, or as a download that macOS runs from a place of its own: the first
/// thing it does is offer to move to Applications (main.swift), before a window, the switch or a permission.
/// A login item and permissions given to such a copy would point at an app that is gone once the image is.
enum MoveToApplications {
    static let isNeeded = Instance.isAppBundle && Instance.launchdLabel == nil
        && (Instance.isTranslocated || (!Instance.isInApplications && onReadOnlyVolume(Instance.bundlePath)))

    /// Why this copy can't be controlled, or nil. Settings asks to move instead (`toBeControlled`).
    static var refusal: String? {
        isNeeded ? "Glide must be in Applications before this Mac can be controlled. Quit Glide, open it again and choose Move to Applications." : nil
    }

    static func onReadOnlyVolume(_ path: String) -> Bool {
        var s = statfs()
        return statfs(path, &s) == 0 && s.f_flags & UInt32(MNT_RDONLY) != 0
    }

    /// At the start, on the main thread, before anything of Glide runs. Doesn't return when the one in
    /// Applications takes over; does when the user would rather go on from here.
    static func offer() {
        NSApp.setActivationPolicy(.regular)
        var over = false
        guard ask(done: { problem in
            let a = NSAlert()
            a.messageText = "Glide couldn't be moved"
            a.informativeText = "\(problem)\n\nYou can also drag Glide to Applications in the Finder."
            a.runModal()
            over = true
        }) else { return log("move: not now") }
        // The app's own loop doesn't run yet; moving needs this thread for the exit steps.
        while !over { RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.1)) }
    }

    /// The user switched on "Allow this computer to be controlled" in a copy that can't be. Moving takes the
    /// switch along: Glide in Applications starts with it on.
    static func toBeControlled(failed: @escaping (String) -> Void) { ask(toBeControlled: true, done: failed) }

    /// False when the user would rather not. `done` gets the problem when moving failed; otherwise the
    /// Glide in Applications takes over from this one.
    @discardableResult
    private static func ask(toBeControlled: Bool = false, done: @escaping (String) -> Void) -> Bool {
        let choice = HostInstance.moveOffer(version: GlideVersion.display, installed: installed())
        var old: String?
        let a = NSAlert()
        var text = toBeControlled ? "This Mac can only be controlled by a Glide that stays on it: macOS gives its permissions to the app at its place. After the move it is switched on." : ""
        switch choice {
        case let .openInstalled(same):
            if !toBeControlled { openInstalled(same.path) }
            a.messageText = "Open the Glide in Applications?"
            a.addButton(withTitle: "Open")
        case let .move(beside: other?):
            a.messageText = "Move Glide to your own Applications folder?"
            text += (text.isEmpty ? "" : " ") + "Only an administrator can replace the Glide \(other.version) in this Mac's Applications folder. This is \(GlideVersion.display); it goes to the one in your home folder, just for you."
            a.addButton(withTitle: "Move to Applications")
        case .move:
            a.messageText = "Move Glide to Applications?"
            if !toBeControlled { text = "Glide isn't installed yet. In Applications it stays on this Mac, can start when you log in, and keeps the permissions you give it." }
            a.addButton(withTitle: "Move to Applications")
        case let .replace(other):
            old = other.path
            a.messageText = "Replace the Glide in Applications?"
            text += (text.isEmpty ? "" : " ") + "There is Glide \(other.version). This is \(GlideVersion.display). Your settings and paired devices stay."
            a.addButton(withTitle: "Replace")
        }
        if let ends = Instance.live.replacingEnds { text += " \(ends)" }
        a.informativeText = text
        a.addButton(withTitle: "Not Now")
        NSApp.activate(ignoringOtherApps: true)
        guard a.runModal() == .alertFirstButtonReturn else { return false }
        if toBeControlled {
            do { try HostConfig.update { $0.allowControl = true } } catch {
                done(HostConfig.notSavedText(error, what: "the setting"))
                return true
            }
        }
        if case let .openInstalled(same) = choice { openInstalled(same.path) }
        let dest = Instance.installDestination(existing: old)
        DispatchQueue.global().async {
            let problem = Instance.installAndRelaunch(to: dest, stopRunning: false, runningPath: nil)  // returns only on failure
            DispatchQueue.main.async {
                if toBeControlled { try? HostConfig.update { $0.allowControl = false } }
                done(problem)
            }
        }
        return true
    }

    private static func openInstalled(_ path: String) -> Never {
        log("move: this version is in Applications already; opening \(path)")
        HostShutdown.prepare(reason: "opening the one in Applications")
        Instance.openOnceGone(URL(fileURLWithPath: path))
        exit(0)
    }

    /// Glide in Applications, then the one in the user's home. Without administrator rights only the second can
    /// be replaced.
    private static func installed() -> [HostInstance.Installed] {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return [URL(fileURLWithPath: "/Applications"), home.appendingPathComponent("Applications")].compactMap { folder in
            let app = folder.appendingPathComponent(GlideAppBundle.fileName)
            guard Instance.bundleID(at: app) == Instance.bundleID else { return nil }
            return .init(path: app.path, version: version(at: app) ?? "?", replaceable: FileManager.default.isWritableFile(atPath: folder.path),
                         opensInPlace: HostInstance.opensInPlace(quarantine: quarantine(at: app)))
        }
    }

    private static func version(at app: URL) -> String? {
        let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) as? [String: Any]
        guard let v = info?["CFBundleShortVersionString"] as? String else { return nil }
        return (info?["GlideCommit"] as? String).flatMap { $0.isEmpty ? nil : "\(v) (\($0))" } ?? v
    }

    private static func quarantine(at app: URL) -> String? {
        var b = [UInt8](repeating: 0, count: 256)
        let n = getxattr(app.path, "com.apple.quarantine", &b, b.count, 0, 0)
        return n > 0 ? String(decoding: b[..<n], as: UTF8.self) : nil
    }
}
