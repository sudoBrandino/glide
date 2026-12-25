import dnssd
import Foundation
import GlideCore

/// Tells the local network that this Mac waits to be paired: `_glide._tcp` over Bonjour, with the computer's
/// name and port and nothing else (docs/PRIVACY.md). Only while the pairing window is open. If macOS doesn't
/// allow it, pairing works as before by typing the address. Main queue only.
final class PairingAnnouncement {
    /// Next to "Pairing is open": only then does macOS ask, and this says why.
    static func why(_ s: HostStatus.Snapshot) -> String {
        s.tailscaleOnly ? "" : " If macOS asks about the local network, allow it: the other device then finds this Mac by its name."
    }

    private var state = PairingAnnouncementState()
    private var service: DNSServiceRef?
    private var timer: DispatchSourceTimer?

    /// The window opened: announce until it is closed, by whatever closed it. Asks twice a second, and only
    /// while it is open, so a listener that starts, moves or stops meanwhile is followed too.
    func follow(_ window: PairingWindow) {
        guard timer == nil else { return }  // it sees that the window is open (again)
        let t = DispatchSource.makeTimerSource(queue: .main)
        t.schedule(deadline: .now(), repeating: 0.5)
        t.setEventHandler { [self] in
            let open = window.isOpen(), s = HostStatus.shared.snapshot
            switch state.step(open: open, port: s.listenPort, tailscaleOnly: s.tailscaleOnly) {
            case .none: break
            case .start(let port): start(port)
            case .stop: stop()
            }
            if !open { timer?.cancel(); timer = nil }
        }
        timer = t
        t.resume()
    }

    private func start(_ port: UInt16) {
        stop()
        var ref: DNSServiceRef?
        // No name given is the computer's name, as set in System Settings. No TXT record.
        let e = DNSServiceRegister(&ref, 0, 0, nil, "_glide._tcp", "local.", nil, port.bigEndian, 0, nil, nil, nil)
        guard e == kDNSServiceErr_NoError else {
            log("pairing: not announcing this Mac in the local network (error \(e)); type its address on the other device")
            return
        }
        service = ref
        log("pairing: announcing this Mac in the local network while pairing is open")
    }

    private func stop() {
        if let s = service { DNSServiceRefDeallocate(s) }
        service = nil
    }
}
