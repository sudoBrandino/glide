import Foundation
import GlideCore
import Testing

// MARK: What kind of computer it is, what to do about it, and forgetting it again

@Suite struct OtherComputerTests {
    private let when = Date(timeIntervalSince1970: 1_800_000_000)

    private func added(_ address: String) throws -> (ViewerConfig, SavedConnection, ViewerTarget) {
        var c = ViewerConfig()
        let s = try c.addConnection(ConnectionDraft(name: "Box", address: address)).get()
        return (c, s, try #require(s.target))
    }

    @Test func aTypedInComputerIsUnknownUntilItSaysWhatItIs() throws {
        var (c, s, t) = try added("10.0.0.92:7422")
        #expect(s.kind == .unknown)
        c.markConnected(id: s.id, target: t, at: when)
        c.markSystem(.linux, id: s.id, target: t)
        let back = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c))
        #expect(back == c)
        #expect(back.connections[0].kind == .linux)
        // Its address, and with it the pin's key, stay what they were.
        #expect(back.connections[0].target == t)
    }

    /// Without a port, the platform decides it: what a computer says must not move its pin.
    @Test func whatItSaysChangesNoPort() throws {
        var (c, s, t) = try added("studio.local")
        c.pin(t, key: Data(repeating: 7, count: 32), name: "Studio", at: when)
        for type in HostType.allCases {
            c.markSystem(type, id: s.id, target: t)
            #expect(c.connections[0].target == t)
            #expect(c.pairing(for: c.connections[0]) != nil)
        }
    }

    @Test func olderFiles() throws {
        // Connected before the computer could say what it is: a Windows PC. Never connected: anything.
        let json = #"{"connections":[{"name":"A","address":"a","platform":"windows","lastConnected":"2026-11-15T22:00:00Z"},{"name":"B","address":"b","platform":"windows"},{"name":"C","address":"c","platform":"mac"},{"name":"D","address":"d","system":"beos"}]}"#
        let c = try JSONDecoder().decode(ViewerConfig.self, from: Data(json.utf8))
        #expect(c.connections.map(\.kind) == [.windows, .unknown, .mac, .unknown])
    }

    @Test func adviceFitsTheComputer() {
        func words(_ t: HostType) -> String {
            ([AuthCode.unknownViewer, .pairingClosed, .declined, .timeout, .busy].map { ViewerStatusText.authResult($0, host: "Box", type: t) }
                + [ViewerStatusText.portHint(7421, type: t), ViewerStatusText.unpairing("box:7421", type: t),
                   ViewerStatusText.hostKeyChanged(host: "Box", presented: Data(repeating: 1, count: 32), type: t)]).joined(separator: "\n")
        }
        for t in HostType.allCases {
            #expect(!words(t).contains("Glide Host") && !words(t).contains("Pair New Mac"))
            #expect(words(t).contains("the PC") == (t == .windows))
            #expect(words(t).contains("Windows Firewall") == (t == .windows))
        }
        #expect(words(.linux).contains("glide host pair") && !words(.linux).contains("Windows"))
        #expect(words(.mac).contains("Pair New Viewer…") && !words(.mac).contains("Windows"))
        // Not known yet: every way to do it.
        for way in ["Pair a computer (Windows)", "Pair New Viewer… (Mac)", "“glide host pair” (Linux)", "Linux uses port 7422"] { #expect(words(.unknown).contains(way)) }
        #expect(!ViewerStatusText.portHint(7422, type: .unknown).contains("Linux uses port"))
    }

    @Test func connectionAdviceDistinguishesPolicyAndPairing() {
        let paused = ViewerStatusText.refused(status: GlideHandshake.statusPaused, version: 2, host: "Studio")
        #expect(paused.contains("Resume") && paused.contains("administrator"))
        for type in HostType.allCases {
            let timeout = ViewerStatusText.authResult(.timeout, host: "Studio", type: type)
            #expect(timeout.contains(ViewerStatusText.startPairing(type)) && timeout.contains("new code"))
            let declined = ViewerStatusText.authResult(.declined, host: "Studio", type: type)
            #expect(declined.contains("Check with") && !declined.contains(ViewerStatusText.startPairing(type)))
        }
    }

    /// Windows and Linux ask for the code, only a Mac shows it, too.
    @Test func pairingAsksForWhatTheOtherComputerDoes() {
        for t in HostType.allCases {
            let w = ViewerStatusText.pairing(t)
            #expect(w.text.contains("Type this code on") == (t != .mac))
            #expect(w.text.contains("shows the same") == (t == .mac || t == .unknown))
            #expect(w.text.contains("differ, or it refuses the code, cancel"))
            #expect(w.confirm == (t == .windows || t == .linux ? "Code Accepted — Pair" : "Codes Match — Pair"))
        }
    }

    @Test func tailscaleKnowsAComputerThatNeverSaid() throws {
        let (_, s, t) = try added("box")
        let box = TailscaleNode(id: "box", hostName: "box", dnsName: "box.example.ts.net", os: .linux, tailscaleIPs: ["100.64.0.22"], online: true)
        let me = TailscaleNode(id: "me", hostName: "Mac", dnsName: "mac.example.ts.net", os: .macOS, tailscaleIPs: ["100.64.0.20"], online: true)
        let status = TailscaleStatus(backendState: .running, magicDNSEnabled: true, selfNode: me, peers: [box])
        #expect(ViewerStatusText.kind(of: nil, target: ViewerTarget(host: "100.64.0.22", port: 7422), status: status) == .linux)
        #expect(ViewerStatusText.kind(of: s, target: t, status: nil) == .unknown)
        var said = s
        said.system = .windows
        #expect(ViewerStatusText.kind(of: said, target: ViewerTarget(host: "100.64.0.22", port: 7421), status: status) == .windows)
    }

    private let display = DisplayIdentity(id: 4, vendor: 1, model: 2, serial: 3, name: "LG")

    @Test func removingForgetsTheDisplayToo() throws {
        var (c, s, t) = try added("box")
        c.pin(t, key: Data(repeating: 7, count: 32), name: "Box", at: when)
        c.lastDisplays[t.pinKey] = display
        let copy = c.duplicateConnection(id: s.id)
        _ = c.removeConnection(id: try #require(copy))
        #expect(c.lastDisplays[t.pinKey] == display && c.pinnedKey(for: t) != nil)  // the other one still uses them
        _ = c.removeConnection(id: s.id)
        #expect(c == ViewerConfig())
    }

    @Test func leftoversOfRemovedComputersGo() throws {
        var (c, s, t) = try added("box")
        let paired = ViewerTarget(host: "typed", port: 7421)
        c.pin(paired, key: Data(repeating: 7, count: 32), name: "Typed", at: when)
        c.lastDisplays = [t.pinKey: display, paired.pinKey: display, "gone:7421": display]
        var changed = c.forgetRemovedDisplays()
        #expect(changed)
        #expect(Set(c.lastDisplays.keys) == [t.pinKey, paired.pinKey])
        changed = c.forgetRemovedDisplays()
        #expect(!changed)
        #expect(c.connections == [s])
    }

    /// Documented for troubleshooting (docs/WINDOWS_HOST.md): the next change to the file dropped it.
    @Test func udpVideoStaysOff() throws {
        let c = ViewerConfig(udpVideo: false)
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c)) == c)
    }

    /// Said after three seconds without a Pong, before the viewer gives up, and gone with the next one.
    @Test func anUnansweredConnectionIsUnsteady() {
        #expect(ConnectionSilence.text(after: 0, on: .windows) == nil)
        #expect(ConnectionSilence.text(after: 2.99, on: .windows) == nil)
        #expect(ConnectionSilence.text(after: 3, on: .windows) == "Connection unsteady: no answer from the PC for 3 s")
        #expect(ConnectionSilence.text(after: 5.9, on: .linux) == "Connection unsteady: no answer from the other computer for 5 s")
        #expect(ConnectionSilence.text(after: 4, on: .mac) == "Connection unsteady: no answer from the Mac for 4 s")
        #expect(ConnectionSilence.unsteady < ConnectionSilence.dead)
    }

    @Test func aLockScreenThatShowsIsNamed() {
        let usable = HostScreenState(screen: .lock, access: [.shown, .input])
        #expect(HostScreenText.shown(usable, on: .linux, control: true) == "The computer is showing its lock or sign-in screen. Unlock it here as you would there.")
        #expect(HostScreenText.shown(usable, on: .linux, control: false) == "The computer is showing its lock or sign-in screen.")
        #expect(HostScreenText.shown(usable, on: .windows, control: true) == "The PC is showing its lock or sign-in screen.")
        let seen = HostScreenState(screen: .lock, access: [.shown])
        #expect(HostScreenText.shown(seen, on: .windows, control: true) == HostScreenText.viewOnly(.lock, on: .windows))
        // The card says it, or there is nothing to say.
        #expect(HostScreenText.shown(HostScreenState(screen: .lock, access: []), on: .windows, control: true) == nil)
        #expect(HostScreenText.shown(.desktop, on: .linux, control: true) == nil)
        #expect(HostScreenText.shown(HostScreenState(screen: .adminPrompt, access: [.shown, .input]), on: .windows, control: true) == nil)
    }
}
