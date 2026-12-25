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
        return "This \(device) also forgets its key, for every address it was reached at. To connect again, you compare the six digits again."
    }

    public var unpairing: String { "This \(device) forgets its key, for every address it was reached at. To connect again, you compare the six digits again." }

    /// Nothing answers.
    public func unreachable(_ target: ViewerTarget, type: HostType) -> String {
        ViewerStatusText.portHint(target.port, type: type) + " " + Self.network
    }

    /// Connected, but nothing to see. Some Linux desktops ask somebody there before they show anything.
    public func noPicture(_ name: String, type: HostType) -> String {
        "\(name) hasn't sent a picture yet." + (type == .linux ? " Its desktop may be asking somebody there to allow this." : "")
    }

    /// iOS asks once whether an app may reach the local network. Until that is allowed, nothing there answers.
    public var localNetworkOff: String {
        "iOS doesn't let Glide reach devices in your network. Allow it in Settings → Apps → Glide → Local Network."
    }

    /// The pairing prompt. A Linux computer asks for the digits; the others show them, too.
    public func pairing(_ label: String, type: HostType) -> (title: String, hint: String, confirm: String) {
        type == .linux
            ? ("Type this code on \(label)", "Confirm here when it was accepted there. If it wasn't, cancel: someone may be in between.", "The Code Was Accepted")
            : ("Does \(label) show the same code?", "If the codes differ, cancel: someone may be in between.", "Codes Match")
    }

    /// How a computer is paired, above the field for its address.
    public func firstTime(_ type: HostType) -> String {
        let there = ViewerStatusText.startPairing(type)
        return there + (there.hasSuffix("…") ? " " : ". ")
            + (type == .linux ? "Then connect here: this \(device) shows six digits, which you type there." : "Then connect here: both screens show six digits to compare.")
    }

    /// Under the computers that announce themselves.
    public static let nearby = "A computer shows up here when you choose Pair a computer (Windows) or Pair New Viewer… (Mac) on it, or run “glide host pair” (Linux). If yours doesn't, type its address below."

    // How a computer is reached, all of it here and in ios/AppStore.md: this changes when Glide connects from
    // anywhere by itself.
    public static let network = "Both devices must be in the same network, or connected with a VPN such as Tailscale."
    public static let address = "Glide shows the address in its settings on that computer. Away from home, use a VPN such as Tailscale and its address there."

    public var offline: String { "This \(device) has no connection. Glide goes on as soon as it is back." }
}
