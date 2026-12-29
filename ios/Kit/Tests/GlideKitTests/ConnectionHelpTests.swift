import GlideCore
import GlideKit
import XCTest

final class ConnectionHelpTests: XCTestCase {
    private let words = DeviceWords(device: "iPad")
    private let local = ViewerTarget(host: "Studio.LOCAL.", port: 7420)

    private func state(_ trouble: Trouble) -> LinkState {
        var s = LinkState()
        s.overlay.retrying(title: "Connecting", detail: "", until: 10, now: 0)
        s.trouble = trouble
        return s
    }

    private func help(_ s: LinkState, _ target: ViewerTarget, paired: Bool = true) -> String {
        words.help(s, target: target, paired: paired).map { $0.title + " " + $0.text }.joined(separator: "\n")
    }

    func testLocalNameOverVPN() {
        let s = state(.silent)
        let text = help(s, local)
        XCTAssertTrue(text.contains(".local") && text.contains("VPN"))
        XCTAssertTrue(text.contains("once on home Wi-Fi") && text.contains("remember"))
        XCTAssertFalse(text.contains(local.host))
        XCTAssertTrue(text.contains("Optional meeting point") && text.contains("Settings → From anywhere"))
        XCTAssertFalse(help(s, local, paired: false).contains("meeting point"))
    }

    func testNumericAddressesAndDNS() throws {
        let s = state(.silent)
        for address in ["192.0.2.5:7420", "[2001:db8::2]:7421", "2001:db8::3"] {
            let text = help(s, try XCTUnwrap(ViewerTarget.parse(address)))
            XCTAssertTrue(text.contains("IP address") && text.contains("your VPN"))
            XCTAssertFalse(text.contains("DNS") || text.contains(".local"))
        }
        for name in ["studio", "studio.local.example.org"] {
            let text = help(s, try XCTUnwrap(ViewerTarget.parse(name)))
            XCTAssertTrue(text.contains("DNS") && text.contains("look up"))
            XCTAssertFalse(text.contains(name) || text.contains("home Wi-Fi"))
        }
    }

    func testMeetingPointFailureDoesNotRepeatSystemErrors() {
        let diagnostic = "private.example.org"
        for why in [AwayNoCall.failed(diagnostic), .line(.network(diagnostic))] {
            let s = state(.away(why))
            XCTAssertFalse(words.page(s)!.detail.contains(diagnostic))
            let text = help(s, local)
            XCTAssertTrue(text.hasPrefix("Meeting point") && text.contains("From anywhere"))
            XCTAssertFalse(text.contains(diagnostic) || text.contains("Optional"))
        }
        XCTAssertTrue(help(state(.away(.busy)), local).contains("Wait"))
        XCTAssertTrue(help(state(.away(.notThere)), local).contains("Wake"))
    }

    func testTroubleTakesPriorityOverAddressAdvice() {
        for (trouble, hint) in [(Trouble.offline, "Reconnect to Wi-Fi"), (.closed, "both devices"), (.mute, "restart"), (.refused, "port")] {
            let s = state(trouble)
            XCTAssertEqual(words.page(s)?.hasHelp, true)
            let text = help(s, local)
            XCTAssertTrue(text.contains(hint))
            XCTAssertFalse(text.contains(".local") || text.contains("meeting point"))
            XCTAssertTrue(text.contains("Try now"))
        }
    }

    func testRetryMatchesThePageAndNeverReplacesKeyHelp() {
        var s = state(.silent)
        XCTAssertEqual(words.page(s)?.action, .tryNow)
        XCTAssertTrue(help(s, local).contains("Try now"))
        s.phase = .stopped
        s.overlay.stopped(title: "Stopped", detail: "")
        XCTAssertEqual(words.page(s)?.action, .tryAgain)
        XCTAssertTrue(help(s, local).contains("Try again"))
        XCTAssertFalse(help(s, local).contains("keeps trying"))
        s.trouble = .otherKey("Compare keys")
        XCTAssertEqual(words.page(s)?.action, .pairAgain)
        XCTAssertEqual(words.help(s, target: local, paired: true).map(\.text), ["Compare keys"])
        s.trouble = .keptOut
        XCTAssertEqual(words.page(s)?.action, .allowInSettings)
        XCTAssertFalse(words.page(s)!.hasHelp)
    }
}
