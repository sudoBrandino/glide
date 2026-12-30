import CoreGraphics
import Foundation
import GlideCore
import XCTest
@testable import GlideKit

final class MatchIPadTests: XCTestCase {
    private let pad = CGSize(width: 1024, height: 768)
    private let wide = DisplayModeInfo(width: 1920, height: 1080, pixelWidth: 3840, pixelHeight: 2160)

    func testPhysicalModeMatchesShapeAndReadableScale() throws {
        let target = try XCTUnwrap(PictureSize.matchWindow(pad))
        let retina = DisplayModeInfo(width: 1024, height: 768, pixelWidth: 2048, pixelHeight: 1536)
        let low = DisplayModeInfo(width: 1024, height: 768, pixelWidth: 1024, pixelHeight: 768)
        let tinyText = DisplayModeInfo(width: 2048, height: 1536, pixelWidth: 2048, pixelHeight: 1536)
        let stretched = DisplayModeInfo(width: 1024, height: 768, pixelWidth: 1920, pixelHeight: 1080)
        XCTAssertEqual(target.choose(from: [wide, low, retina], current: wide), retina)
        XCTAssertEqual(target.choose(from: [low], current: wide), low)
        XCTAssertEqual(target.choose(from: [], current: retina), retina)
        XCTAssertNil(target.choose(from: [wide, tinyText, stretched], current: wide))

        let inset = try XCTUnwrap(PictureSize.matchWindow(CGSize(width: 1024, height: 748)))
        let exact = DisplayModeInfo(width: 1024, height: 748, pixelWidth: 2048, pixelHeight: 1496)
        XCTAssertEqual(inset.choose(from: [retina, exact], current: wide), exact)
        XCTAssertEqual(inset.choose(from: [retina], current: wide), retina)
        XCTAssertNil(inset.choose(from: [wide], current: wide))
    }

    func testSafeWindowKeyboardAndLocalZoom() throws {
        let c = SessionControls(mode: .direct, fillHeight: true)
        let whole = CGRect(x: 0, y: 0, width: 1024, height: 748)
        c.setBounds(whole)
        c.setContent(CGSize(width: 1920, height: 1080))
        XCTAssertTrue(c.viewport.overflows)
        c.fitDesktop(true)
        XCTAssertFalse(c.viewport.overflows)
        c.setContent(CGSize(width: 2048, height: 1536))
        XCTAssertEqual(c.viewport.rect.height, 748, accuracy: 0.01)
        XCTAssertEqual(c.viewport.rect.width, 748 * 4.0 / 3, accuracy: 0.01)
        XCTAssertFalse(c.viewport.overflows)
        let size = PictureSize.matchWindow(c.viewport.whole.size)
        c.setBounds(CGRect(x: 0, y: 0, width: 1024, height: 400), whole: whole)
        c.toggleZoom()
        XCTAssertTrue(c.viewport.isZoomed)
        XCTAssertEqual(PictureSize.matchWindow(c.viewport.whole.size), size)
        c.toggleZoom()
        c.setBounds(CGRect(x: 0, y: 0, width: 380, height: 920))
        XCTAssertFalse(c.viewport.overflows)
        XCTAssertEqual(c.viewport.zoom, 1)
        XCTAssertNil(PictureSize.matchWindow(.zero))
        XCTAssertNil(PictureSize.matchWindow(CGSize(width: CGFloat.infinity, height: 1000)))
        let split = try XCTUnwrap(PictureSize.matchWindow(CGSize(width: 400, height: 900)))
        XCTAssertEqual(split.width, 640)
        XCTAssertEqual(split.height, 1440)
    }

    func testReferenceAndInvalidRequests() throws {
        let data = try Data(contentsOf: repository.appendingPathComponent("docs/display-vectors.json"))
        let doc = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let v = try XCTUnwrap(doc["window_match"] as? [String: String])
        let physical = DisplayMatch(token: 1, display: 5, virtual: false, size: PictureSize.matchWindow(pad))
        let virtual = DisplayMatch(token: 2, display: 9, virtual: true, size: .init(width: 820, height: 1180))
        let restore = DisplayMatch(token: 3, display: 9, virtual: false, size: nil)
        for (key, m) in [("physical", physical), ("virtual", virtual), ("restore", restore)] {
            let bytes = ClientMessage.matchDisplay(m).encoded
            XCTAssertEqual(bytes.hex, v[key])
            guard case let .matchDisplay(decoded) = try ClientMessage.decode(bytes) else { return XCTFail(key) }
            XCTAssertEqual(decoded, m)
            for n in 1..<bytes.count { XCTAssertThrowsError(try ClientMessage.decode(bytes.prefix(n))) }
        }
        let answer = HostMessage.displayMatchResult(token: 2, result: .matched).encoded
        XCTAssertEqual(answer.hex, v["matched"])
        XCTAssertEqual(try HostMessage.decode(answer).encoded, answer)
        XCTAssertThrowsError(try HostMessage.decode(answer + Data([0])))
        XCTAssertThrowsError(try HostMessage.decode(answer.dropLast() + Data([255])))
        for index in [6, 10, 12, 14] {
            var bytes = ClientMessage.matchDisplay(physical).encoded
            bytes[index] = 0
            XCTAssertThrowsError(try ClientMessage.decode(bytes))
        }
    }

    func testChoiceFollowsThePairingButNotAnotherMonitor() throws {
        var config = ViewerConfig()
        let key = Data(repeating: 7, count: 32)
        let a = ViewerTarget(host: "first.local", port: 7420), b = ViewerTarget(host: "second.local", port: 7420)
        config.pin(a, key: key, name: "Mac", at: Date())
        var d = DisplayDescriptor(id: 1, flags: DisplayDescriptor.flagMatch, width: 1024, height: 768, pixelWidth: 2048, pixelHeight: 1536, name: "Display")
        let choice = IPadDisplayChoice.physical(d.identity)
        config.setIPadDisplay(choice, for: key)
        _ = config.recognize(b, key: key)
        config = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(config))
        XCTAssertEqual(config.pinnedHosts[b.pinKey]?.ipadDisplay, choice)
        XCTAssertTrue(choice.applies(to: d))
        d.id = 5
        XCTAssertFalse(choice.applies(to: d))
        d.id = 1
        d.flags |= DisplayDescriptor.flagVirtual
        XCTAssertFalse(choice.applies(to: d))
        config.setIPadDisplay(.whole, for: key)
        XCTAssertEqual(config.pinnedHosts[a.pinKey]?.ipadDisplay, .whole)
        _ = config.forget(a)
        XCTAssertNil(config.pinnedHosts[b.pinKey])
    }

    private func session(_ options: [String] = [], isPad: Bool = true) throws -> (MockHost, Client) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes", "--displays", "4", "--no-audio"] + options)
        let c = Client(host, isPad: isPad)
        c.link.setIPadWindow(pad)
        XCTAssertTrue(c.pair(), host.log)
        XCTAssertTrue(until(5) { c.state.shownDisplay != nil && c.state.host == .mac }, host.log)
        return (host, c)
    }

    func testMatchesOnlyOnRequestThenFollowsSettledWindow() throws {
        let (host, c) = try session()
        let d = try XCTUnwrap(c.state.shownDisplay)
        XCTAssertFalse(host.log.contains("MatchWindow"))
        c.link.setIPadWindow(CGSize(width: 1024, height: 748))
        c.link.chooseIPadDisplay(.physical(d.identity), on: d)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched }, host.log)
        XCTAssertTrue(host.log.contains("MatchWindow 1 kind=1 1024x748"), host.log)
        XCTAssertEqual(c.state.shownDisplay?.width, 1024)
        XCTAssertEqual(c.state.shownDisplay?.height, 768)
        XCTAssertEqual(c.state.shownDisplay?.pixelWidth, 2048)
        XCTAssertEqual(c.state.shownDisplay?.pixelHeight, 1536)
        host.clearLog()
        c.link.setZoom(3)
        c.link.setIPadWindow(CGSize(width: 820, height: 1180))
        c.link.setIPadWindow(CGSize(width: 1200, height: 900))
        XCTAssertTrue(until(5) { c.state.shownDisplay?.width == 1200 && c.state.matchResult == .matched }, host.log)
        XCTAssertEqual(host.log.components(separatedBy: "MatchWindow").count, 2, host.log)
        XCTAssertFalse(host.log.contains("ViewSize"), host.log)
        host.clearLog()
        c.link.reconnect()
        XCTAssertTrue(until(10) { host.log.contains("MatchWindow 1 kind=1 1200x900") && c.state.matchResult == .matched }, host.log)
        c.link.chooseIPadDisplay(.whole)
        XCTAssertTrue(until(5) { host.log.contains("MatchWindow 1 kind=0") && c.state.shownDisplay?.width == d.width }, host.log)
    }

    func testUnmatchedPhysicalNeedsSeparateChoiceForExtendedWorkspace() throws {
        let (host, c) = try session()
        c.link.setIPadWindow(CGSize(width: 820, height: 1180))
        let d = try XCTUnwrap(c.state.shownDisplay)
        c.link.chooseIPadDisplay(.physical(d.identity), on: d)
        XCTAssertTrue(until(5) { c.state.matchResult == .unavailable }, host.log)
        XCTAssertEqual(c.state.shownDisplay, d)
        XCTAssertFalse(host.log.contains("SelectDisplay 9"))
        let workspace = try XCTUnwrap(c.state.fittedWorkspace)
        c.link.chooseIPadDisplay(.virtual, on: workspace)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched && c.state.shownDisplay?.id == 9 }, host.log)
        XCTAssertEqual(c.state.shownDisplay?.height, 1180)
        c.link.selectDisplay(d.id)
        XCTAssertTrue(until(5) { c.state.shownDisplay?.id == d.id && c.state.ipadDisplay == .whole }, host.log)
    }

    func testLegacyHostAndPhoneNeverRequestAMode() throws {
        for pad in [true, false] {
            let (host, c) = try session(pad ? ["--no-display-match"] : [], isPad: pad)
            let d = try XCTUnwrap(c.state.shownDisplay)
            XCTAssertFalse(d.offersMatch)
            c.link.chooseIPadDisplay(.physical(d.identity), on: d)
            c.link.chooseIPadDisplay(.whole)
            c.link.queue.sync {}
            XCTAssertEqual(c.state.ipadDisplay, pad ? .whole : nil)
            XCTAssertFalse(host.log.contains("MatchWindow"))
        }
    }

    func testRepeatedChoicesAndFailedRelease() throws {
        let (host, c) = try session(["--display-match-failure", "restore"])
        let d = try XCTUnwrap(c.state.shownDisplay)
        let choice = IPadDisplayChoice.physical(d.identity)
        c.link.chooseIPadDisplay(choice, on: d)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched }, host.log)
        c.link.chooseIPadDisplay(choice, on: d)
        c.link.queue.sync {}
        XCTAssertEqual(c.state.matchResult, .matched)

        // Make a new size request while the mock cannot send its reply.
        host.freeze(true)
        defer { host.freeze(false) }
        c.link.setIPadWindow(CGSize(width: 1200, height: 900))
        XCTAssertTrue(until(5) { c.state.matchResult == nil }, host.log)
        c.link.chooseIPadDisplay(choice, on: d)
        c.link.queue.sync {}
        host.freeze(false)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched && c.state.shownDisplay?.width == 1200 }, host.log)
        c.link.chooseIPadDisplay(.whole)
        XCTAssertTrue(until(5) { c.notices.contains { $0.contains("restore its previous resolution") } }, host.log)
        XCTAssertEqual(c.notices.filter { $0.contains("couldn’t") }.count, 1)
        XCTAssertEqual(c.state.ipadDisplay, .whole)
        XCTAssertNil(c.state.matchResult)
        XCTAssertEqual(host.log.components(separatedBy: "MatchWindow").count - 1, 3, host.log)
    }

    func testLateReleaseRepliesCannotUndoANewerChoice() throws {
        let (host, c) = try session(["--display-match-failure", "late-restore"])
        let d = try XCTUnwrap(c.state.shownDisplay)
        c.link.chooseIPadDisplay(.physical(d.identity), on: d)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched }, host.log)
        let workspace = try XCTUnwrap(c.state.fittedWorkspace)
        c.link.chooseIPadDisplay(.virtual, on: workspace)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched && c.state.shownDisplay?.id == workspace.id }, host.log)
        // The reply to this selection follows both stale failures on the same channel.
        let shown = { c.notices.filter { $0.hasPrefix("Showing ") }.count }
        let before = shown()
        c.link.selectDisplay(workspace.id)
        XCTAssertTrue(until(5) { shown() > before }, host.log)
        XCTAssertEqual(c.state.ipadDisplay, .virtual)
        XCTAssertEqual(c.state.matchResult, .matched)
        XCTAssertFalse(c.notices.contains { $0.contains("couldn’t") })
        XCTAssertEqual(host.log.components(separatedBy: "MatchWindow").count - 1, 3, host.log)
    }

    func testFailedVirtualResizeRollsBackSelectionAndAllowsRetry() throws {
        let (host, c) = try session(["--display-match-failure", "virtual"])
        let original = try XCTUnwrap(c.state.shownDisplay)
        let workspace = try XCTUnwrap(c.state.fittedWorkspace)
        c.link.chooseIPadDisplay(.virtual, on: workspace)
        XCTAssertTrue(until(5) { c.state.ipadDisplay == .whole && c.state.shownDisplay == original }, host.log)
        XCTAssertEqual(c.state.displays?.selected, 0)
        XCTAssertTrue(host.log.contains("SelectDisplay automatic"), host.log)
        c.link.chooseIPadDisplay(.virtual, on: workspace)
        XCTAssertTrue(until(5) { c.state.matchResult == .matched && c.state.shownDisplay?.id == workspace.id }, host.log)
        XCTAssertEqual(c.state.ipadDisplay, .virtual)
    }
}
