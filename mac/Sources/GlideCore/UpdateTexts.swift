import Foundation

// What Glide says about updates. The Windows app says the same (windows/src/update/words.rs, shown.rs).

public enum UpdateWords {
    /// In the viewer, about the other computer.
    public static func there(_ name: String, _ step: UpdateStep, percent: UInt8, version: String) -> String {
        switch step {
        case .looking: return "Updating Glide on \(name)…"
        case .downloading: return "Updating Glide on \(name): \(percent) %"
        case .restarting: return "Glide restarts on \(name). You’ll be connected again in a moment."
        case .current: return "\(name) has the newest Glide (\(version))."
        case .unchecked: return "\(name) couldn’t find out about new versions. Nothing was changed there."
        case .badDownload: return "The download didn’t arrive whole on \(name). Nothing was changed there."
        case .inUse: return "Somebody is using Glide on \(name), so it wasn’t updated."
        case .refused: return "\(name) doesn’t let other computers update Glide."
        case .noRoom: return "Glide couldn’t be replaced on \(name). Is its disk full?"
        case .wentBack: return "The new Glide didn’t run well on \(name), so the old one is back."
        case .other: return step.failed ? "Glide wasn’t updated on \(name)." : "Updating Glide on \(name)…"
        }
    }

    /// On this Mac, why there is no update.
    public static func here(_ step: UpdateStep) -> String {
        switch step {
        case .current: return "Glide is up to date."
        case .unchecked: return "Couldn’t check for a new version."
        case .badDownload: return "The download didn’t arrive whole. Nothing was changed."
        case .inUse: return "Glide is being used, so it wasn’t updated."
        case .noRoom: return "Glide couldn’t be replaced."
        case .wentBack: return "The new version didn’t run well, so the old one is back."
        default: return "Glide wasn’t updated."
        }
    }

    /// Who updates Glide, when it isn't Glide.
    public static func owner(_ by: UpdatedBy) -> String? {
        switch by {
        case .itself, .notFromViewers: return nil
        case .homebrew: return "Homebrew updates Glide. Finish any sessions and file transfers, then quit Glide and run this command in Terminal."
        case .store: return "The Microsoft Store updates Glide."
        case .organization: return "Your organization updates Glide."
        case .packages: return "Your package manager updates Glide."
        case .byHand: return "New versions are at getglide.dev."
        }
    }

    /// In the viewer: who updates the Glide on the other computer. nil: this viewer can start it.
    public static func ownerThere(_ by: UpdatedBy) -> String? {
        switch by {
        case .itself: return nil
        case .notFromViewers: return "Its settings allow updates only from there."
        case .homebrew: return "Homebrew updates it there."
        case .store: return "The Microsoft Store updates it there."
        case .organization: return "Its organization updates it."
        case .packages: return "Its package manager updates it."
        case .byHand: return "It has to be updated by hand."
        }
    }

    /// The message after an update, on the computer that was updated. `clock`: "14:05".
    public static func news(_ n: UpdateMemory.News, clock: String) -> (title: String, text: String) {
        guard let why = n.why else { return ("Glide was updated to \(n.version)" + (n.by.map { " by “\(PairedViewer.displayName($0))”" } ?? ""), clock) }
        let old: String
        switch n.old {
        case nil: old = "The old version is back (\(why))."
        case .later: old = "The old version isn’t back yet (\(why)). Glide tries again the next time it starts."
        case .gone: old = "The old version can’t be put back (\(why)). Please get Glide again at getglide.dev."
        }
        return ("Glide \(n.version) didn’t run well here", "\(old) \(clock)")
    }

    /// In Settings: a version that is there, but went back the last time.
    public static let failedBefore = "It didn’t run well here before, so the old version came back."
    public static let daily = "Glide asks GitHub, which sees your IP address, as with any download. It sends nothing about you or this computer."
    public static let fromViewers = "They only start it: this computer gets the new version itself and checks that it comes from the Glide project."
}

/// What the user can choose.
public enum UpdateChoice: Hashable, Sendable {
    /// The answer to "Let Glide look for new versions?", also as a switch in Settings.
    case daily(Bool)
    case fromViewers(Bool)
    case look, install
    /// Close the windows to other computers and go on.
    case now
    case cancel
    /// Close the message.
    case dismiss
    /// Not now: hidden until Glide starts again.
    case later
    /// Open the Updates section in Settings.
    case showUpdates
    /// Open Glide’s page.
    case site
}

/// What a window shows about updates.
public struct UpdateShown: Equatable, Sendable {
    public struct Button: Equatable, Hashable, Sendable {
        public let choice: UpdateChoice, label: String
        public init(_ choice: UpdateChoice, _ label: String) { self.choice = choice; self.label = label }
        static let site = Button(.site, "Open Website")
    }
    public enum Busy: Equatable, Sendable { case unknown, share(Double) }
    public var title: String, text = ""
    /// Something went wrong.
    public var problem = false
    /// Working on it.
    public var busy: Busy?
    /// The first is the one to choose.
    public var buttons: [Button] = []
    /// What closes it with ×.
    public var close: UpdateChoice?

    public init(title: String, text: String = "", problem: Bool = false, busy: Busy? = nil, buttons: [Button] = [], close: UpdateChoice? = nil) {
        self.title = title; self.text = text; self.problem = problem; self.busy = busy; self.buttons = buttons; self.close = close
    }
}

/// The part of Settings.
public struct UpdateCard: Equatable, Sendable {
    public var state: UpdateShown
    /// "New in 1.0.1", and one line for each change.
    public var newIn: String?
    public var notes: [String] = []
    /// The daily look. nil: Glide isn't the one who updates.
    public var daily: Bool?
    fileprivate var homebrew = false

    /// The cask removes the login agent on upgrade. Running glide-setup turns on hosting,
    /// so never suggest it to somebody who only uses Glide as a viewer.
    public func brewCommand(hosting: Bool) -> String? {
        guard homebrew else { return nil }
        return "brew upgrade --cask glide-host" + (hosting ? " && glide-setup" : "")
    }

    public init(state: UpdateShown, daily: Bool? = nil) { self.state = state; self.daily = daily }
}

/// Everything there is to know, and what follows from it.
public struct UpdateKnown {
    public var by: UpdatedBy
    public var running: String
    public var doing = UpdateDoing()
    public var memory = UpdateMemory()
    public var newer: UpdateList?
    /// `newer` didn't run well here a few days ago: only Settings says that it is there.
    public var failed = false
    /// Waiting only for windows to other computers.
    public var windows = false
    public var later = false
    /// "14:05", or "15 January, 14:05".
    public var clock: (UInt64) -> String

    public init(by: UpdatedBy, running: String, clock: @escaping (UInt64) -> String) { self.by = by; self.running = running; self.clock = clock }

    /// Both Mac menus open Settings. Only an explicit check also asks GitHub.
    public var menu: UpdateShown.Button {
        if doing.isBusy { return .init(.showUpdates, "Show Update Progress…") }
        if by == .homebrew { return .init(.showUpdates, "Update with Homebrew…") }
        guard by.isGlide else { return .init(.showUpdates, "How to Update Glide…") }
        if let l = newer, !failed, doing.step?.failed != true { return .init(.showUpdates, "Update to Glide \(l.version)…") }
        return .init(.look, "Check for Updates…")
    }

    private var working: UpdateShown? {
        guard doing.isBusy, let step = doing.step else { return nil }
        let v = doing.version, cancel = UpdateShown.Button(.cancel, "Cancel")
        if doing.waiting {
            var s = UpdateShown(title: "Glide \(v) is ready", text: "It is installed as soon as nobody is using Glide on this computer.", buttons: [cancel])
            if windows {
                s.text = "It is installed when you have closed your windows to other computers."
                s.buttons = [.init(.now, "Close them now"), cancel]
            }
            return s
        }
        switch step {
        case .downloading: return UpdateShown(title: "Downloading Glide \(v)", text: "\(doing.percent) %", busy: .share(Double(doing.percent) / 100), buttons: [cancel])
        case .restarting: return UpdateShown(title: "Installing Glide \(v)", text: "Glide closes and opens again.", busy: .unknown)
        default: return UpdateShown(title: "Looking for a new version…", busy: .unknown)
        }
    }

    private var failure: UpdateShown? {
        guard let step = doing.step, step.failed else { return nil }
        let retry = doing.checkOnly || newer == nil ? UpdateShown.Button(.look, "Check Again") : .init(.install, "Retry Update")
        return UpdateShown(title: UpdateWords.here(doing.checkOnly ? .unchecked : step), text: doing.why, problem: true, buttons: [retry], close: .dismiss)
    }

    public var card: UpdateCard {
        let title = "Glide \(running)"
        guard by.isGlide else {
            var c = UpdateCard(state: UpdateShown(title: title, text: UpdateWords.owner(by) ?? "", buttons: by == .byHand ? [.site] : []))
            c.homebrew = by == .homebrew
            return c
        }
        let look = [UpdateShown.Button(.look, "Look now")]
        var state: UpdateShown
        if let w = working {
            state = w
        } else if var f = failure {
            f.close = nil
            state = f
        } else if let l = newer {
            let again = memory.failed?.version == l.version
            state = UpdateShown(title: "Glide \(l.version) is here", text: again ? UpdateWords.failedBefore : "You have \(running).",
                                buttons: [.init(.install, again ? "Try again" : "Update"), .init(.look, "Check Again")])
        } else {
            state = UpdateShown(title: title, text: memory.looked == 0 ? "" : "Up to date. Last looked: \(clock(memory.looked)).", buttons: look)
        }
        var c = UpdateCard(state: state, daily: memory.look == true)
        if let l = newer, !l.notes.isEmpty { c.newIn = "New in \(l.version)"; c.notes = l.notes.map(\.text) }
        return c
    }

    public var banner: UpdateShown? {
        // Looking is no news here, and nothing found neither: Settings says so.
        if let w = working, doing.step != .looking { return w }
        if let n = memory.news {
            let (title, text) = UpdateWords.news(n, clock: clock(n.at))
            return UpdateShown(title: title, text: text, problem: n.why != nil,
                               buttons: n.why != nil && n.old == .gone ? [.site] : [], close: .dismiss)
        }
        guard by.isGlide else { return nil }
        if let f = failure { return f }
        if let l = newer, !later, !failed {
            return UpdateShown(title: "Glide \(l.version) is here", text: l.notes.first?.text ?? "You have \(running).",
                               buttons: [.init(.install, "Update"), .init(.showUpdates, "What’s new")], close: .later)
        }
        guard memory.look == nil else { return nil }
        return UpdateShown(title: "Let Glide look for new versions?", text: "Once a day. \(UpdateWords.daily) You can change this in Settings.",
                           buttons: [.init(.daily(true), "Yes"), .init(.daily(false), "No thanks")])
    }
}

/// The Glide on the other computer (PROTOCOL.md §3.11), in the viewer: which version it is, who updates
/// it, and an update this viewer has asked for. That ends the connection, and the next one tells how it
/// went.
public struct HostGlide {
    /// The offer waits until "Connected" has been read.
    static let offerAfter: TimeInterval = 4
    /// The update that was asked for is over by then, one way or the other.
    static let patience: TimeInterval = 15 * 60

    private var version: String?
    private var by = UpdatedBy.byHand
    /// The newest Glide this Mac knows of: its own, or one it has seen on GitHub.
    private var newest = ""
    private var asked: (from: String, at: Date, step: UpdateStep?, percent: UInt8)?
    /// This connection's host said that the last update didn't run well.
    private var wentBack = false
    /// Offered once per window.
    private var offered = false
    private var offerAt: Date?

    /// The menu's part.
    public enum Item: Equatable, Sendable {
        /// From this version.
        case offer(String)
        /// Under way.
        case busy(String)
        /// Something else updates it there.
        case info(String)
    }

    public init() {}

    /// A new connection: this host hasn't said anything yet.
    public mutating func connected(now: Date = Date()) {
        (version, offerAt, wentBack) = (nil, nil, false)
        if let a = asked, now.timeIntervalSince(a.at) > Self.patience { asked = nil }
    }

    /// HostApp arrived. What to tell the user about an update this viewer had asked for.
    public mutating func isAt(_ v: String, by: UpdatedBy, newest: String, host: String, now: Date = Date()) -> String? {
        (version, self.by, self.newest) = (v, by, newest)
        if let a = asked {
            asked = nil
            return a.from != v ? "Glide on \(host) is now \(v)" : "Glide on \(host) is still \(v)"
        }
        if canUpdate, !offered { offered = true; offerAt = now.addingTimeInterval(Self.offerAfter) }
        return nil
    }

    private var canUpdate: Bool { by == .itself && version.map { ReleaseVersion.older($0, newest) } == true }

    /// Something to say now.
    public mutating func due(host: String, now: Date = Date()) -> String? {
        guard let t = offerAt, now >= t else { return nil }
        offerAt = nil
        guard asked == nil, let version else { return nil }
        return "Glide on \(host) is older (\(version)). You can update it from the menu."
    }

    /// The user wants it. False: nothing to ask for.
    public mutating func ask(now: Date = Date()) -> Bool {
        guard canUpdate, asked == nil, let version else { return false }
        asked = (version, now, nil, 0)
        return true
    }

    /// UpdateState arrived. nil: this viewer hasn't asked, and a host can't fill its window with
    /// messages. Only that the last update went back is said without being asked, once.
    public mutating func state(_ step: UpdateStep, percent: UInt8, version: String, host: String) -> String? {
        if asked == nil {
            guard step == .wentBack, !wentBack else { return nil }
            wentBack = true
        }
        if step.isBusy { asked?.step = step; asked?.percent = percent } else { asked = nil }
        return UpdateWords.there(host, step, percent: percent, version: version)
    }

    /// The connection ended because Glide restarts there.
    public func isRestarting(now: Date = Date()) -> Bool {
        asked.map { $0.step == .restarting && now.timeIntervalSince($0.at) < Self.patience } ?? false
    }

    public var item: Item? {
        guard let version else { return nil }
        if let a = asked { return .busy(a.step == .downloading ? "Updating Glide There: \(a.percent) %" : "Updating Glide There…") }
        guard ReleaseVersion.older(version, newest) else { return nil }
        if let who = UpdateWords.ownerThere(by) { return .info("It has an older Glide (\(version)). \(who)") }
        return .offer(version)
    }

    /// The newest version this Mac knows of.
    public static func newest(own: String, memory: UpdateMemory) -> String {
        ReleaseVersion.older(own, memory.newest) ? memory.newest : own
    }
}
