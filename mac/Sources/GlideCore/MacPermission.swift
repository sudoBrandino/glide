import Foundation

/// Glide's privacy settings, as this version of macOS names and grants them. Apple has
/// renamed the one for the mouse and keyboard twice, and since 27.3 it isn't a switch in a list any more, but several
/// confirmations (https://support.apple.com/en-us/149699). Its lists don't take a dragged app since macOS 27 either.
public struct MacPermission: Equatable, Sendable {
    /// One click there: the button, and the words around it.
    public struct Step: Equatable, Sendable {
        public let before: String, button: String, after: String
        init(_ before: String, _ button: String, _ after: String = "") { (self.before, self.button, self.after) = (before, button, after) }
        public var text: String { "\(before) \(button)\(after)" }
    }

    /// The page in System Settings → Privacy & Security.
    public let name: String
    /// The same page in a link (`x-apple.systempreferences:`).
    public var pane = "Privacy_Accessibility"
    /// What to do on that page. Empty: Glide's icon can be dragged into the list.
    public let steps: [Step]
    public let title: String
    /// For a row with a button that leads there.
    public let why: String
    /// Below the steps.
    public var note: String?

    public var path: String { "System Settings → Privacy & Security → \(name)" }

    /// Screen and input checks can keep the answer from before a change. A new copy of Glide
    /// sees the grant immediately. A failed check should never suggest restarting.
    public enum Grant: Equatable, Sendable {
        case missing, restart, allowed

        public init(current: Bool, fresh: Bool?) {
            if fresh == false { self = .missing }
            else if current { self = .allowed }
            else { self = fresh == true ? .restart : .missing }
        }

        public static let restartText = "Allowed. Restart Glide to use it. This ends any open sessions."
    }

    /// Since 27.3 the permission can be limited to some apps. macOS then says that Glide is trusted, although the mouse
    /// and keyboard do nothing in all the others.
    public enum Access: Sendable { case missing, someApps, all }
    var perApp = false

    /// Follows `Access`. One refusal can be an accident, and nobody should lose a good permission over it: it counts when
    /// there is another at least a second later.
    public struct Watch: Sendable {
        let perApp: Bool
        private var last: Access?
        private var since: Double?

        public init(_ permission: MacPermission) { perApp = permission.perApp }

        /// Refused once: ask again in a second to be sure.
        public var unsure: Bool { since != nil && last != .someApps }

        /// `refused`: whether an app that nobody chose refuses to answer; asked only when that can happen.
        public mutating func now(trusted: Bool, at t: Double, refused: () -> Bool) -> Access {
            guard trusted, perApp, refused() else {
                since = nil
                last = trusted ? .all : .missing
                return trusted ? .all : .missing
            }
            let first = since ?? t
            since = first
            if t - first >= 1 { last = .someApps }
            return last ?? .all
        }
    }

    /// What `tccutil reset` clears, so that macOS asks from the beginning. It keeps chosen apps as a permission of their own.
    /// All of it is Glide's entry, so it is gone from the list as well (`clearsFirst`).
    public var resets: [String] {
        guard pane == "Privacy_Accessibility" else { return [] }
        return ["Accessibility"] + (perApp ? ["AccessibilityPerTarget"] : [])
    }

    /// Whether "Allow…" clears it before it asks. Only from 27.3 on, where the steps add Glide with + in any case, and where
    /// what was allowed for chosen apps is in the way. In a list with switches Glide would disappear: macOS lists an app
    /// when it shows its question for it, one at a time, and Glide's first question is often still open then.
    public var clearsFirst: Bool { perApp }

    /// A grant of an earlier Glide with another signature looks switched on, and doesn't count for this one. The entry keeps
    /// the signature it was made for, also when it is switched off and on (seen on 27.3.1); only a new entry gets the new one.
    public static let alreadyOn = "Already on? Select it, click \u{2212}, then + and choose Glide."
    /// The same, where Glide's icon is dragged into the list.
    public static let alreadyOnDrag = "Already on? Select it and click \u{2212} first."

    /// Shown instead when it was allowed for some apps only.
    public static let someApps = MacPermission(
        name: control.name, steps: [], title: "Glide may only use some apps",
        why: "Glide may only use the apps that were chosen, so the other computer's mouse and keyboard do nothing in the others. "
            + "Click Allow… and then Override System Protections, not Choose Apps.",
        note: "The mouse and keyboard would do nothing in all the others. Click Done there, start again, and click Override System Protections instead of Choose Apps.")

    public static let missingKeys = "⌘Tab and ⌘Space stay on this Mac. To send them to the other computer, allow \(control.name) in Glide → Settings → General."

    /// In a session, when this Mac's own Glide may only use some apps: the key tap is there, but macOS keeps its shortcuts.
    public static let someAppsKeys = "⌘Tab and other system shortcuts stay on this Mac, because Glide may only use some apps. "
        + "To send them to the other computer, remove Glide in \(control.path), add it again and click Override System Protections."

    static let allow = "Allow Glide"
    static let switchOn = Step("Switch on", "Glide", ", and enter your Mac or an administrator’s password if macOS asks")

    /// To use the mouse and keyboard.
    public static func control(on v: OperatingSystemVersion) -> MacPermission {
        let why = "Needed for the other computer's mouse and keyboard. "
        switch (v.majorVersion, v.minorVersion) {
        case (..<27, _):
            return .init(name: "Accessibility", steps: [], title: "Glide not in the list?", why: why + "Switch on Glide in the list that opens, or drag it in if it isn't listed.")
        case (27, ..<3):
            return .init(name: "Device Control and Data Access", steps: [switchOn], title: allow, why: why + "Switch on Glide in the list that opens.",
                         note: alreadyOn + " Not in the list? Click + below it and choose Glide in Applications.")
        default:
            let name = "System & App Protection Override"
            return .init(name: name, steps: [
                Step("Click", "+", " below the list and choose Glide"),
                // The blue button beside it is for chosen apps only; the mouse and keyboard are for all of them.
                Step("Click", "Override System Protections", ", not Choose Apps"),
                Step("Click", "OK", " five times; scroll down for the last ones"),
                Step("Click", "Allow \(name)"),
                // Without administrator rights it has to be an administrator's. macOS has two names for the button.
                Step("Enter your Mac or an administrator’s password and click", "Modify Settings", " or Unlock"),
            ], title: allow, why: why + "It takes a few clicks. Glide shows them beside System Settings.",
               // A promise: docs/INSTALL.md 2.3 lists every use. Whoever adds one changes both.
               note: "macOS lists everything an app could do with this. Glide only uses it for the mouse and keyboard, yours and the other computer's.",
               perApp: true)
        }
    }

    public static func screen(on v: OperatingSystemVersion, installer: Bool = false) -> MacPermission {
        let name = "Screen Recording", why = "Needed to show this Mac's screen on the other computer. Switch on Glide in the list that opens"
        let pane = "Privacy_ScreenCapture"
        let repair = "Already on? The entry may be for another copy or an older version. Select Glide, click −, then click + and choose this copy."
        if v.majorVersion < 27 {
            return .init(name: name, pane: pane, steps: [], title: "Add this copy of Glide",
                         why: why + ", or drag it in if it isn't listed.", note: repair)
        }
        return .init(name: name, pane: pane, steps: [switchOn, Step("If asked, click", installer ? "Later" : "Quit & Reopen")], title: allow, why: why + ".",
                     note: repair + " Not listed? Use + below the first list.")
    }

    /// Optional. The viewer can still send ordinary keystrokes through its local event monitor.
    public static func input(on v: OperatingSystemVersion) -> MacPermission {
        let why = "If macOS asks to monitor input, switch on Glide so it can detect keys held as you switch to a session. Ordinary typing works without it."
        return .init(name: "Input Monitoring", pane: "Privacy_ListenEvent",
                     steps: v.majorVersion < 27 ? [] : [switchOn, Step("If asked, click", "Quit & Reopen")],
                     title: v.majorVersion < 27 ? "Glide not in the list?" : allow, why: why,
                     note: alreadyOn + " Not listed? Click + and choose Glide in Applications.")
    }

    public static let control: MacPermission = control(on: ProcessInfo.processInfo.operatingSystemVersion)
    public static let screen: MacPermission = screen(on: ProcessInfo.processInfo.operatingSystemVersion)
    public static let input: MacPermission = input(on: ProcessInfo.processInfo.operatingSystemVersion)
}

/// When to open the page for the mouse and keyboard again. Right after Screen Recording was allowed, macOS's question
/// whether to quit Glide lies over System Settings, and the page behind it doesn't change until somebody has answered.
public struct PageAgain: Sendable {
    /// Also without seeing the question.
    private var times: [Double]
    private var covered = false, answered: Bool

    /// `question`: Screen Recording was allowed just now.
    public init(question: Bool) { (times, answered) = (question ? [4, 8, 12, 16, 20] : [], !question) }

    /// Whether to open it now. `seconds`: since it was opened first. `windows`: how many windows and sheets System Settings
    /// shows; the first sheet that goes is the question, however long somebody took to read it.
    public mutating func due(at seconds: Double, windows: Int) -> Bool {
        if windows > 1 { covered = true } else if windows == 1, covered, !answered {
            answered = true
            return true
        }
        guard let next = times.first, seconds >= next else { return false }
        times.removeFirst()
        return true
    }
}

/// Where a small panel goes that helps with another app's window: beside it, and never over the sheet in front, whose
/// buttons somebody has to click.
public enum HelperPlace {
    /// `windows`: the other app's, front to back. Everything in Cocoa's coordinates (y goes up).
    public static func origin(_ size: CGSize, windows: [CGRect], visible: CGRect, gap: CGFloat = 8) -> CGPoint {
        guard let front = windows.first else { return visible.origin }
        let room = visible.insetBy(dx: gap, dy: gap)
        func inside(_ p: CGPoint) -> CGPoint {
            CGPoint(x: max(min(p.x, room.maxX - size.width), room.minX).rounded(), y: max(min(p.y, room.maxY - size.height), room.minY).rounded())
        }
        // Around all of them, else around the one in front.
        for w in [windows.dropFirst().reduce(front) { $0.union($1) }, front] {
            if w.minY - gap - size.height >= visible.minY { return inside(CGPoint(x: w.midX - size.width / 2, y: w.minY - gap - size.height)) }
            if w.maxX + gap + size.width <= visible.maxX { return inside(CGPoint(x: w.maxX + gap, y: w.minY)) }
            if w.minX - gap - size.width >= visible.minX { return inside(CGPoint(x: w.minX - gap - size.width, y: w.minY)) }
        }
        // No room: the corner that hides less of it.
        return inside(CGPoint(x: visible.maxX - front.maxX >= front.minX - visible.minX ? room.maxX : room.minX, y: room.minY))
    }
}
