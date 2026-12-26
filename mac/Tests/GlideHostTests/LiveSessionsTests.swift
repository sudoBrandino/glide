import Foundation
@testable import GlideCore
import Testing
@testable import glide_host

/// What counts as "Glide is in use" (`HostInstance.LiveSessions`): what installers, the login item and the switch are
/// told before they stop something. No connection, no window and no socket. (Serialized: the running Glide's state is
/// one for the process.)
@Suite(.serialized) struct LiveSessionsTests {
    typealias Live = HostInstance.LiveSessions

    struct Case: CustomTestStringConvertible, Sendable {
        let live: Live, reply: String, any: Bool, delays: Bool, asks: Bool
        var testDescription: String { reply }
    }

    static let cases: [Case] = [
        .init(live: .init(), reply: "sessions host=none viewer=none", any: false, delays: false, asks: false),
        .init(live: .init(screen: .direct), reply: "sessions host=direct viewer=none", any: true, delays: false, asks: true),
        .init(live: .init(screen: .cloud), reply: "sessions host=cloud viewer=none", any: true, delays: false, asks: true),
        .init(live: .init(session: true), reply: "sessions host=none viewer=open", any: true, delays: true, asks: false),
        // Files without a screen, on this side, on the other and on both.
        .init(live: .init(hostFiles: true), reply: "sessions host=direct viewer=none files=host", any: true, delays: true, asks: true),
        .init(live: .init(viewerFiles: true), reply: "sessions host=none viewer=open files=viewer", any: true, delays: true, asks: false),
        .init(live: .init(hostFiles: true, viewerFiles: true), reply: "sessions host=direct viewer=open files=both", any: true, delays: true, asks: true),
        .init(live: .init(screen: .cloud, viewerFiles: true), reply: "sessions host=cloud viewer=open files=viewer", any: true, delays: true, asks: true),
        .init(live: .init(hostFiles: true, session: true), reply: "sessions host=direct viewer=open files=host", any: true, delays: true, asks: true),
    ]

    @Test(arguments: cases) func whatCounts(_ c: Case) {
        #expect(HostInstance.sessionsReply(c.live) == c.reply)
        #expect(HostInstance.parseSessions(c.reply) == c.live)
        #expect(c.live.any == c.any && c.live.delaysHandoff == c.delays && (c.live.turningOffEnds != nil) == c.asks)
        // All that installers before 1.0 look at: these words, with a space on both sides.
        let words = c.reply.split(separator: " ")
        #expect(words.contains("host=direct") || words.contains("host=cloud") || words.contains("viewer=open") ? c.any : !c.any)
    }

    /// Files in a session with the screen: the session is what is said, but the login item waits for them.
    @Test func filesBesideTheScreen() {
        let live = Live(screen: .direct, hostFiles: true, session: true, viewerFiles: true)
        #expect(HostInstance.sessionsReply(live) == "sessions host=direct viewer=open")
        #expect(Live(screen: .direct, hostFiles: true).delaysHandoff)
        #expect(live.turningOffEnds == Live(screen: .direct).turningOffEnds && live.turningOffEnds != Live(hostFiles: true).turningOffEnds)
    }

    @Test func repliesOfOtherVersions() {
        #expect(HostInstance.parseSessions("sessions host=direct viewer=open") == Live(host: .direct, viewer: true))
        #expect(HostInstance.parseSessions("sessions host=none viewer=none later=word") == Live())
        // A word that says more than the ones that count is not believed.
        #expect(HostInstance.parseSessions("sessions host=none viewer=none files=both") == Live())
        #expect(HostInstance.parseSessions("sessions host=cloud viewer=none files=host") == Live(screen: .cloud))
        #expect(HostInstance.parseSessions("sessions files=both") == nil && HostInstance.parseSessions("error unknown command") == nil)
    }

    private final class S: @unchecked Sendable { let moves = FilesGoOnTests.Box(false) }

    /// Another computer on this Mac: a connection for files counts while it copies, not while it is only open.
    @Test func whoUsesThisMac() {
        let r = SessionRegistry<S>(), files = S(), screen = S()
        r.isMoving = { $0.moves.now }
        let now = { Live(screen: r.use.screen, hostFiles: r.use.files) }
        r.admit(files, source: "a")
        #expect(now() == Live())
        guard case .entered = r.enterFiles(files, id: 1, viewer: Data([1])) else { Issue.record("no place"); return }
        #expect(!now().any)
        files.moves.with { $0 = true }
        #expect(now() == Live(hostFiles: true) && now().host == .direct)
        r.admit(screen, source: "b"); r.authenticated(screen)
        #expect(now() == Live(screen: .direct, hostFiles: true))
        files.moves.with { $0 = false }
        #expect(now() == Live(screen: .direct))
        r.ended(screen); r.ended(files)
        #expect(now() == Live() && r.reserveManaged() && now() == Live(screen: .cloud))
    }

    /// The commands on the control socket, asked as the socket asks them.
    @Test func whatTheRunningGlideAnswers() {
        let ask = { Instance.handle($0, showSetup: {}, quit: { _ in }) }
        // One that launchd started never hands over, and the program that runs the tests can be such a one.
        let hands = Instance.launchdLabel == nil
        let goes = { !hands || ask("handoff")?.hasPrefix("ok handoff") == true }, waits = { !hands || ask("handoff") == "error busy" }
        let copies = FilesGoOnTests.Box(false), host = FilesGoOnTests.Box(false)
        defer { Instance.setFilesWindows([]); Instance.setHostUse { (.none, false) } }

        Instance.setFilesWindows([{ false }, { copies.now }])
        #expect(Instance.windowsToOthers && !Instance.live.any)
        #expect(ask("sessions") == "sessions host=none viewer=none" && ask("viewer-sessions") == "viewer-sessions none")
        #expect(goes())

        copies.with { $0 = true }
        #expect(ask("sessions") == "sessions host=none viewer=open files=viewer" && ask("viewer-sessions") == "viewer-sessions open")
        #expect(waits())

        Instance.setFilesWindows([])
        Instance.setHostUse { (.none, host.now) }
        #expect(!Instance.windowsToOthers && ask("sessions") == "sessions host=none viewer=none")
        host.with { $0 = true }
        #expect(ask("sessions") == "sessions host=direct viewer=none files=host" && ask("viewer-sessions") == "viewer-sessions none")
        #expect(waits())
        // A computer with the screen connects to the next Glide by itself.
        Instance.setHostUse { (.direct, false) }
        #expect(ask("sessions") == "sessions host=direct viewer=none" && goes())
    }

    /// A window with another computer's files: from the first moment of a transfer until it is over, and while it
    /// waits for the connection (`FilesGoOnTests.waitsOnlySoLong`: not for ever).
    @Test(arguments: [true, false]) func aFilesWindow(toHost: Bool) async throws {
        let r = try FilesGoOnTests.Rig()
        var s = r.connect(.holdsData)
        #expect(!s.viewer.moves && r.window.isEmpty)
        r.send(s, toHost)
        if toHost { #expect(s.viewer.moves) }
        try await FilesGoOnTests.eventually("it runs") { s.held.now && s.viewer.moves }
        await r.hangUp(s, lost: true)
        #expect(!r.window.isEmpty)
        r.window.forget(); r.hosts.forget()
        #expect(r.window.isEmpty)

        s = r.connect(.never)
        r.send(s, toHost)
        try await FilesGoOnTests.eventually("all arrived") { r.arrived(toHost ? "host" : "viewer") && !s.viewer.moves }
        await r.hangUp(s, lost: true)
        #expect(r.window.isEmpty)
    }
}
