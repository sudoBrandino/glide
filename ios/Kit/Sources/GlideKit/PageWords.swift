import Foundation
import GlideCore

/// What a session says while there is no picture: a title, the likely cause, and at most one thing to do.
public struct PageWords: Equatable, Sendable {
    public enum Action: Equatable, Sendable { case tryNow, tryAgain, allowInSettings, pairAgain }
    public var title: String
    public var detail: String
    public var action: Action?
    /// "More help" has something to add.
    public var hasHelp = false
}

extension DeviceWords {
    /// nil: the picture is there, or the digits are.
    public func page(_ s: LinkState) -> PageWords? {
        let card = s.overlay.card
        guard s.pairing == nil, card.isVisible else { return nil }
        if case let .hostScreen(title, detail) = card { return PageWords(title: title, detail: detail) }
        guard let t = s.trouble else { return PageWords(title: s.name, detail: card.title.hasPrefix("Connecting") ? card.detail.isEmpty ? "Connecting…" : "Connecting \(card.detail)…" : card.title) }
        var again = PageWords.Action.tryNow, goesOn = " Glide keeps trying."
        if s.phase == .stopped { (again, goesOn) = (.tryAgain, "") }
        switch t {
        case .silent:
            return PageWords(title: s.hasStreamed ? "\(s.name) stopped answering" : "\(s.name) doesn’t answer", detail: "It may be asleep." + goesOn, action: again, hasHelp: true)
        case .refused:
            return PageWords(title: "\(s.name) refused the connection", detail: "It is on, but Glide isn’t running there or doesn’t allow this." + goesOn, action: again, hasHelp: true)
        case .mute: return PageWords(title: "\(s.name) doesn’t answer", detail: "It is on, but Glide there says nothing. It may need a restart." + goesOn, action: again, hasHelp: true)
        case .closed: return PageWords(title: "The connection to \(s.name) broke", detail: goesOn.trimmingCharacters(in: .whitespaces), action: again, hasHelp: true)
        case .offline: return PageWords(title: "This \(device) is offline", detail: "Glide goes on as soon as it has a network.", action: again)
        case let .ended(e):
            guard s.phase != .stopped else { return PageWords(title: SessionCardText.stopped(s.name, wasStreaming: true), detail: e.line(s.name, wakes: false), action: again) }
            return PageWords(title: "\(s.name) is restarting", detail: "Waiting for it to come back. This can take a few minutes.", action: again)
        case .keptOut: return PageWords(title: "iOS keeps Glide out of your network", detail: "Allow it under Local Network in Glide’s settings.", action: .allowInSettings)
        case .otherKey:
            return PageWords(title: "\(s.name) has another key", detail: "This may be a different computer. If you installed Glide there again, pair it again.", action: .pairAgain, hasHelp: true)
        case .otherDigits:
            return PageWords(title: "Not paired", detail: "If the digits weren’t the same, someone may be in between. Try it in your own network.", action: .tryAgain)
        case let .away(why):
            // What the system says about a network can end with a full stop.
            var e = "\(why)"
            while e.hasSuffix(".") { e.removeLast() }
            return PageWords(title: "\(s.name) doesn’t answer", detail: "Not at its address, and not through the server: \(e)." + goesOn, action: again, hasHelp: true)
        case let .other(why): return PageWords(title: card.isBusy ? s.name : card.title, detail: why, action: again)
        }
    }

    /// "More help": only what fits this computer.
    public func help(_ s: LinkState, target: ViewerTarget) -> [(title: String, text: String)] {
        if case let .otherKey(text) = s.trouble { return [("Its key", text)] }
        let there: String
        switch s.host {
        case .mac: there = "Glide has to be running, with “Allow this computer to be controlled” on."
        case .windows: there = "Glide has to be running, with “Allow this computer to be controlled” on. Windows Firewall has to let it through."
        case .linux: there = "Run “glide host”. It has to be on, and the firewall has to let port \(target.port) through."
        case .unknown: there = "Glide has to be running and allow this computer to be controlled. On Linux, run “glide host on”."
        }
        return [
            ("On \(s.host.theOther)", there),
            ("On this \(device)", "Use the same network as \(s.host.theOther), turn on your VPN, or use a Glide server of your own (Settings → From anywhere)."),
            ("Its address", "Glide tries \(target.typed). If the computer has another one now, change it in the list."),
        ]
    }
}

private extension SessionCard {
    var isBusy: Bool { if case .busy = self { true } else { false } }
}
