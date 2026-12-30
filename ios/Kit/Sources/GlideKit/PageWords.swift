import Foundation
import GlideCore
import Network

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
        case .offline: return PageWords(title: "This \(device) is offline", detail: "Glide goes on as soon as it has a network.", action: again, hasHelp: true)
        case let .ended(e):
            guard s.phase != .stopped else { return PageWords(title: SessionCardText.stopped(s.name, wasStreaming: true), detail: e.line(s.name, wakes: false), action: again) }
            return PageWords(title: "\(s.name) is restarting", detail: "Waiting for it to come back. This can take a few minutes.", action: again)
        case .keptOut: return PageWords(title: "iOS keeps Glide out of your network", detail: "Allow it under Local Network in Glide’s settings.", action: .allowInSettings)
        case .otherKey:
            return PageWords(title: "\(s.name) has another key", detail: "This may be a different computer. If you installed Glide there again, pair it again.", action: .pairAgain, hasHelp: true)
        case .pairingClosed:
            let step = s.host == .linux ? "In Glide, open This computer and choose Pair a computer, or run “glide host pair”" : ViewerStatusText.startPairing(s.host)
            let instruction = step.hasSuffix("…") ? step : step + "."
            return PageWords(title: "Start pairing on \(s.name)", detail: "\(instruction) Leave this screen open. Glide will try again automatically.", action: again)
        case .otherDigits:
            return PageWords(title: "Not paired", detail: "If the digits weren’t the same, someone may be in between. Try it in your own network.", action: .tryAgain)
        case let .away(why):
            // A system error can include the server address.
            let e: String
            switch why {
            case .line(.network), .failed: e = "the server connection failed"
            default: e = why.description
            }
            return PageWords(title: "\(s.name) doesn’t answer", detail: "Not at its address, and not through the server: \(e)." + goesOn, action: again, hasHelp: true)
        case let .other(why): return PageWords(title: card.isBusy ? s.name : card.title, detail: why, action: again)
        }
    }

    /// "More help": only what fits this computer.
    public func help(_ s: LinkState, target: ViewerTarget, paired: Bool = false) -> [(title: String, text: String)] {
        let retry = ("Retry", s.phase == .stopped ? "Close this sheet and tap “Try again”." : "Glide keeps trying. Close this sheet and tap “Try now” between attempts.")
        switch s.trouble {
        case let .otherKey(text): return [("Its key", text)]
        case .offline:
            return [("On this \(device)", "Reconnect to Wi-Fi or cellular data. If you just changed networks, give it a moment."), retry]
        case .closed:
            return [("Connection interrupted", "Check that both devices are still online. If you switched networks, give the new connection a moment."), retry]
        case .mute:
            return [("On \(s.host.theOther)", "The connection opened, but Glide didn’t answer in time. If Glide is frozen, restart it."), retry]
        case .refused:
            return [hostHelp(s.host), ("Check the port", "In Computers, tap the computer’s name. If Address includes a port, compare it with the port in Glide on the computer."), retry]
        case let .away(why):
            let step: String
            switch why {
            case .busy, .notNow, .line(.tooMany): step = "Wait a moment before trying the server again."
            case .notThere, .noAnswer: step = "Wake the computer and check that it’s online and connected to the server."
            default: step = "Check that both devices use the same server under Settings → From anywhere."
            }
            return [("Meeting point", step), addressHelp(target), retry]
        case .silent:
            var steps = [addressHelp(target), hostHelp(s.host)]
            if paired || s.hasStreamed {
                steps.append(("Optional meeting point", "If you have a Glide server, check Settings → From anywhere on both devices."))
            }
            return steps + [retry]
        default: return []
        }
    }

    private func hostHelp(_ host: HostType) -> (String, String) {
        let there: String
        switch host {
        case .mac: there = "Open Glide and check that “Allow this computer to be controlled” is on."
        case .windows: there = "Open Glide and check that “Allow this computer to be controlled” is on. Check that Windows Firewall allows Glide."
        case .linux: there = "Run “glide host” to check that Glide is on. Check that the firewall allows Glide."
        case .unknown: there = "Check that Glide is running and allows control. On Linux, check with “glide host”."
        }
        return ("On \(host.theOther)", there)
    }

    private func addressHelp(_ target: ViewerTarget) -> (String, String) {
        if FindAgain.isLocalName(target.host) {
            return ("A local name", "Names ending in .local may not work over a VPN. If you use one, check that it reaches your home network. Connect once on home Wi-Fi so Glide can remember other addresses to try.")
        }
        let details = "In Computers, tap the computer’s name to check Address."
        switch NWEndpoint.Host(target.host) {
        case .ipv4, .ipv6:
            return ("Its IP address", "Check that \(target.typed) is still correct and reachable from this network or your VPN. " + details)
        default:
            return ("Its DNS name", "Check that this network or your VPN can look up the computer’s name. " + details)
        }
    }
}

private extension SessionCard {
    var isBusy: Bool { if case .busy = self { true } else { false } }
}
