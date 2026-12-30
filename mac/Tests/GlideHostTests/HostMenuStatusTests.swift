import Foundation
import GlideCore
import Testing
@testable import glide_host

/// Status shown without opening the menu, independent of the Mac's actual settings and permissions.
@Suite struct HostMenuStatusTests {
    @Test func waitingAndRetrying() {
        var s = HostStatus.Snapshot(hostingOn: true)
        #expect(s.menuHeadline == "No viewer connected")
        s.listenPort = 7420
        s.tailscaleOnly = true
        #expect(s.menuHeadline == "Waiting for a viewer")
        #expect(s.menuToolTip.contains("Listening on Tailscale port 7420"))

        s.dialTarget = "desktop.local:7420"
        s.dialDetail = Server.waitingForPairingText
        #expect(s.menuHeadline == "Waiting for pairing")
        #expect(s.menuToolTip.contains("Pair New Viewer…") && s.menuToolTip.contains("desktop.local:7420"))
        s.managed = .init(summary: "Managed", pairingAllowed: false)
        #expect(!s.menuToolTip.contains("Pair New Viewer") && s.menuToolTip.contains("disabled by your organization"))
        s.managed = nil
        s.dialDetail = "connection refused"
        #expect(s.menuHeadline == "Connecting to desktop.local:7420…")
        #expect(s.menuToolTip.contains("connection refused"))
        s.paused = true
        #expect(s.menuHeadline == "Hosting paused" && s.pauseTitle == "Resume Hosting")
        #expect(s.menuToolTip.contains("desktop.local:7420") && !s.menuToolTip.contains("connection refused"))
    }

    @Test func screenAndFileVisitors() {
        var s = HostStatus.Snapshot(hostingOn: true)
        s.filesOpen = [.init(id: 2, key: Data([2]), name: "Laptop"), .init(id: 3, key: Data([3]), name: "Tablet")]
        #expect(s.phase == .connected && s.menuHeadline == "Connected for files only")
        #expect(s.menuToolTip.contains("Laptop") && s.menuToolTip.contains("1 more"))
        #expect(s.pauseTitle == "Disconnect All and Pause Hosting")

        s.viewer = .init(sessionId: 1, name: "Desktop", address: "192.168.1.50", viewW: 1920, viewH: 1080)
        #expect(s.menuHeadline == "Desktop is connected")
        #expect(s.menuToolTip.contains("Desktop") && s.menuToolTip.contains("Laptop"))
        s.viewer?.captureError = "Screen Recording not granted"
        #expect(s.phase == .error && s.menuToolTip.contains("Screen Recording not granted"))
        #expect(s.menuToolTip.contains("Desktop"))
        s.viewer = nil
        s.filesOpen = []
        #expect(s.phase == .idle && s.pauseTitle == "Pause Hosting")
        #expect(!s.menuToolTip.contains("Desktop") && !s.menuToolTip.contains("Laptop"))
    }

    @Test func approvalAndManagedSession() {
        var s = HostStatus.Snapshot(hostingOn: true)
        s.pendingApproval = "Sam"
        #expect(s.menuToolTip.contains("Sam is asking to connect"))
        s.pendingApproval = nil
        let user = CloudUser(id: "1", email: "sam@example.com", name: "Sam")
        s.viewer = .init(sessionId: 1, name: "Desktop", address: "Glide Cloud", viewW: 1920, viewH: 1080, cloudUser: user)
        #expect(s.menuToolTip.contains("\(user.label) is connected"))
        #expect(!s.menuToolTip.contains("Desktop"))
    }

    @Test func startupFailure() {
        let s = HostStatus.Snapshot(serverError: "This Mac's key can't be read")
        #expect(s.phase == .error && s.menuHeadline == "Hosting couldn’t start")
        #expect(s.menuToolTip.contains("This Mac's key can't be read"))
    }
}
