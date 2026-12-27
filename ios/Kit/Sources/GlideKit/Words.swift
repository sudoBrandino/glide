import Foundation
import GlideCore

/// GlideCore's texts say "this Mac". Here it is an iPhone or iPad.
public struct DeviceWords: Equatable, Sendable {
    /// "iPhone", "iPad".
    public var device: String
    public init(device: String) { self.device = device }

    public func fit(_ text: String) -> String {
        text.replacingOccurrences(of: "this Mac", with: "this \(device)").replacingOccurrences(of: "This Mac", with: "This \(device)")
    }

    public func hostKeyChanged(_ label: String, presented: Data, type: HostType) -> String {
        "\(label) answered with a different key than the one it was paired with (now \(GlideHandshake.fingerprint(presented))). "
            + "Someone may be in between. If you reinstalled Glide on \(type.theOther), remove the pairing here and pair again."
    }

    /// Before a computer is taken out of the list. `twin`: another entry for the same one.
    public func removing(twin: String?) -> String {
        if let twin { return "“\(twin)” is the same computer. It stays, and stays paired." }
        return "This \(device) also forgets its key, for every address it was reached at. To connect again, you pair again with six digits."
    }

    public var unpairing: String { "This \(device) forgets its key, for every address it was reached at. To connect again, you pair again with six digits." }

    /// Nothing answers.
    public func unreachable(_ target: ViewerTarget, type: HostType) -> String {
        let there = target.portGiven || type != .unknown ? ViewerStatusText.portHint(target.port, type: type)
            : "On the other computer “Allow this computer to be controlled” must be on (Linux: “glide host on”), and the firewall must let Glide through."
        return there + " " + Self.network
    }

    /// Connected, but nothing to see. Some Linux desktops ask somebody there before they show anything.
    public func noPicture(_ name: String, type: HostType) -> String {
        "\(name) hasn't sent a picture yet." + (type == .linux ? " Its desktop may be asking somebody there to allow this." : "")
    }

    /// iOS asks once whether an app may reach the local network. Until that is allowed, nothing there answers.
    public var localNetworkOff: String {
        "iOS doesn't let Glide reach devices in your network. Allow it in Settings → Apps → Glide → Local Network."
    }

    /// The pairing prompt. A PC and a Linux computer ask for the digits and never show them; a Mac shows them, too.
    public func pairing(_ label: String, type: HostType) -> (title: String, yes: String, no: String) {
        switch type {
        case .windows, .linux: return ("Type these digits on \(label). Were they accepted?", "Yes, accepted", "No")
        case .mac: return ("Does \(label) show these digits?", "Yes, the same", "No")
        case .unknown: return ("Type these digits on \(label), or check that it shows the same ones. Do they match?", "Yes, they match", "No")
        }
    }

    /// Confirmed here, not there yet.
    public func pairingWaits(for type: HostType) -> String {
        switch type {
        case .windows, .linux: return "Now type the digits on \(type.theOther)."
        case .mac: return "Now confirm it on the Mac."
        case .unknown: return "Now confirm it on the other computer, or type the digits there."
        }
    }

    /// What to do on a computer before it shows up here.
    public func start(on type: HostType) -> [(title: String, text: String)] {
        let install = ("Install Glide there", "It is free: getglide.dev")
        let then = ("Come back here", "The computer shows up by itself if it is in the same network. Then "
            + (type == .mac ? "you compare six digits, once." : "you type six digits there, once.") + " If it doesn’t show up, enter its address: that page has it.")
        switch type {
        case .mac:
            return [install, ("Allow it to be controlled", "Glide → Settings → This Computer: turn on “Allow this computer to be controlled”, and give Glide the two permissions it asks for."), ("Start pairing", "Choose Pair New Viewer… on the same page."), then]
        case .linux:
            return [install, ("Allow it to be controlled", "Open Glide → This computer and turn on “Allow this computer to be controlled”. If you see Allow Glide…, choose it: it opens the firewall. (In a terminal: glide host on)"),
                    ("Start pairing", "Choose Pair a computer on the same page. (In a terminal: glide host pair)"), then]
        case .windows, .unknown:
            return [install, ("Allow it to be controlled", "Open Glide → This computer and turn on “Allow this computer to be controlled”. If Windows asks about the firewall, allow Glide on private networks. If the page offers Repair, choose that."), ("Start pairing", "Choose Pair a computer on the same page."), then]
        }
    }

    // How a computer is reached, all of it here and in ios/AppStore.md. Glide has no public server: from anywhere only
    // with one that somebody set up.
    public static let network = "Both devices must be in the same network, or connected with a VPN or through a Glide server of your own."
    public static let address = "Glide shows it in its settings on that computer."
    public static let away = "Away from home, turn on your VPN and use the computer’s address there, or use a Glide server of your own (Settings → From anywhere)."

    /// Under the switch "Connect from anywhere".
    public var fromAnywhere: String {
        "Away from home, Glide can reach your paired computers through a small server that you or somebody you know runs. Glide has none of its own. "
            + "Paste its link here, or on one of your computers: this \(device) gets it from there the next time they are connected. Without a server, nothing is contacted."
    }
    /// A computer said where it can be reached.
    public static let learnedServer = "The computer said that it can be reached through this server. You can turn that off in Glide’s settings, under From anywhere."

    /// Under the switch for the kept pictures.
    public var keepsPicture: String { "The list shows it. Only on this \(device), and never of a lock or sign-in screen. Other windows can be in it, also one that asks for a password." }

    public var offline: String { "This \(device) has no connection. Glide goes on as soon as it is back." }
}
