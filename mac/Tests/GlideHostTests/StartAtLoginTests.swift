import Foundation
import GlideCore
import Testing

@Suite struct StartAtLoginTests {
    @Test func aLaunchAgentThatMacOSHasOffDoesNotCountAsOn() {
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: .off, own: .off) == .notStarting)
        #expect(StartAtLogin.item(systemAgent: .off, scriptAgent: nil, own: .off) == .notStarting)
        // macOS keeps one record per label: what the app's own item says doesn't make up for it.
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: .off, own: .on) == .notStarting)
    }

    @Test func aChoiceInSystemSettingsIsShownAsThat() {
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: .turnedOffByUser, own: .turnedOffByUser) == .needsApproval)
        #expect(StartAtLogin.item(systemAgent: .turnedOffByUser, scriptAgent: nil, own: .off) == .needsApproval)
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: nil, own: .turnedOffByUser) == .needsApproval)
    }

    @Test func aLaunchAgentWinsOverTheAppsOwnItem() {
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: .on, own: .on) == .onViaScript)
        #expect(StartAtLogin.item(systemAgent: .on, scriptAgent: .on, own: .on) == .managed)
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: .unknown, own: .off) == .onViaScript)
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: nil, own: .on) == .on)
        #expect(StartAtLogin.item(systemAgent: nil, scriptAgent: nil, own: .unknown) == .off)
    }

    /// "Can be controlled, but Glide won't start when you log in": also when nothing is set up.
    @Test func everythingThatDoesNotStartGlideIsWarnedAbout() {
        for i in [StartAtLogin.Item.on, .onViaScript, .managed] { #expect(i.startsGlide) }
        for i in [StartAtLogin.Item.off, .needsApproval, .notStarting] { #expect(!i.startsGlide) }
    }

    @Test func onlyWhatMacOSRefusedIsTriedAgain() {
        #expect(StartAtLogin.triesAgain(allowed: true, refused: true, item: .off, inUse: false))
        #expect(!StartAtLogin.triesAgain(allowed: false, refused: true, item: .off, inUse: false))
        #expect(!StartAtLogin.triesAgain(allowed: true, refused: false, item: .off, inUse: false))
        #expect(!StartAtLogin.triesAgain(allowed: true, refused: true, item: .off, inUse: true))
        // Turned off in System Settings: never overruled.
        for i in [StartAtLogin.Item.needsApproval, .notStarting, .on, .onViaScript, .managed] {
            #expect(!StartAtLogin.triesAgain(allowed: true, refused: true, item: i, inUse: false))
        }
    }

    @Test func theLogSaysWhatMacOSSays() {
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: nil, own: .on) == "on (the app's own login item)")
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: .off, own: .on) == "off in macOS's own record (the install script's LaunchAgent)")
        #expect(StartAtLogin.summary(systemAgent: .turnedOffByUser, scriptAgent: .on, own: .on)
            == "turned off in System Settings, or not allowed there yet (the organization's LaunchAgent)")
        // `item` counts this one as on: the plist is there. The log says that macOS didn't answer.
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: .unknown, own: .off) == "unknown, macOS doesn't say (the install script's LaunchAgent)")
    }

    /// The app's own item had the bundle id as its label up to 0.9. macOS has an entry for each.
    @Test func theItemOfAnEarlierGlideCounts() {
        #expect(S.ownLabel(bundleID: "dev.brandino.glide.host") == "dev.brandino.glide.host.login")
        #expect(S.own(now: .unknown, earlier: .on) == .on)
        #expect(S.own(now: .off, earlier: .on) == .on)
        #expect(S.own(now: .on, earlier: .off) == .on)
        #expect(S.own(now: .off, earlier: .off) == .off)
        #expect(S.own(now: .unknown, earlier: .unknown) == .unknown)
        // Turned off in System Settings before the update: Glide doesn't register the new one then.
        #expect(S.own(now: .unknown, earlier: .turnedOffByUser) == .turnedOffByUser)
        #expect(S.own(now: .turnedOffByUser, earlier: .on) == .turnedOffByUser)
        #expect(S.own(now: .on, earlier: .turnedOffByUser) == .on)
    }

    // MARK: After an update

    private typealias S = StartAtLogin

    /// What `launchctl print` says, as seen in a virtual Mac (27.3.1): the parts that count.
    @Test func theJobIsReadFromLaunchd() {
        let head = "gui/501/dev.brandino.glide.host = {\n\tactive count = 1\n\tpath = (submitted by smd.91)\n"
        #expect(S.job(nil) == .none)
        #expect(S.job(head + "\tstate = running\n\tpid = 812\n\tlast exit code = (never exited)\n}") == .running)
        #expect(S.job(head + "\tstate = spawn scheduled\n\tjob state = spawn failed\n\tlast exit code = 78: EX_CONFIG\n\tproperties = needs LWCR update | has LWCR\n}") == .refused)
        #expect(S.job(head + "\tstate = spawn scheduled\n\tlast exit code = 78: EX_CONFIG\n}") == .refused)
        #expect(S.job(head + "\tstate = spawn scheduled\n\tlast exit code = 0\n}") == .waiting)
        // It runs again after a refused start: what counts is now.
        #expect(S.job(head + "\tstate = running\n\tlast exit code = 78: EX_CONFIG\n}") == .running)
    }

    @Test func theAppsOwnItemIsRegisteredAgainUnlessLaunchdRunsIt() {
        for older in [true, false] {
            #expect(S.renewal(item: .on, byLaunchd: false, job: .none, agentIsOlder: older) == .register)
            #expect(S.renewal(item: .on, byLaunchd: false, job: .refused, agentIsOlder: older) == .register)
            #expect(S.renewal(item: .on, byLaunchd: false, job: .running, agentIsOlder: older) == .nothing)
            #expect(S.renewal(item: .on, byLaunchd: true, job: .running, agentIsOlder: older) == .nothing)
        }
    }

    @Test func aLaunchAgentIsWrittenAgainOncePerBuild() {
        #expect(S.renewal(item: .onViaScript, byLaunchd: true, job: .running, agentIsOlder: true) == .rewrite)
        #expect(S.renewal(item: .onViaScript, byLaunchd: true, job: .running, agentIsOlder: false) == .nothing)
        // The app's own item may be the one in charge: that is asked first.
        #expect(S.renewal(item: .onViaScript, byLaunchd: false, job: .none, agentIsOlder: true) == .ownItemElseRewrite)
        #expect(S.renewal(item: .onViaScript, byLaunchd: false, job: .refused, agentIsOlder: true) == .ownItemElseRewrite)
        #expect(S.renewal(item: .onViaScript, byLaunchd: false, job: .refused, agentIsOlder: false) == .rewriteAndStart)
        // Quit and opened by hand, the same build.
        #expect(S.renewal(item: .onViaScript, byLaunchd: false, job: .none, agentIsOlder: false) == .nothing)
        // Turned off by an installer of 0.5.0 to 0.9.6: another build brings it back, the same one doesn't.
        #expect(S.renewal(item: .notStarting, byLaunchd: false, job: .none, agentIsOlder: true) == .rewriteAndStart)
        #expect(S.renewal(item: .notStarting, byLaunchd: false, job: .refused, agentIsOlder: false) == .nothing)
    }

    @Test func whatAPersonOrAnOrganizationDecidedStays() {
        for item in [S.Item.needsApproval, .managed, .off] {
            for byLaunchd in [true, false] { for job in [S.Job.none, .running, .refused, .waiting] { for older in [true, false] {
                #expect(S.renewal(item: item, byLaunchd: byLaunchd, job: job, agentIsOlder: older) == .nothing)
            } } }
        }
    }

    @Test func theAgentIsTheInstallScripts() throws {
        let p = "/Applications/Glide.app/Contents/MacOS/Glide"
        let data = try PropertyListSerialization.data(fromPropertyList: S.agent(label: "dev.brandino.glide.host", program: p, log: "/tmp/x.log"), format: .xml, options: 0)
        let a = try #require(try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any])
        // The keys in install.sh's own text.
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let script = try String(contentsOf: root.appendingPathComponent("install.sh"), encoding: .utf8)
        let from = try #require(script.range(of: "cat > \"$new_plist\" <<PLIST")), to = try #require(script.range(of: "</plist>", range: from.upperBound..<script.endIndex))
        for key in a.keys { #expect(script[from.upperBound..<to.lowerBound].contains("<key>\(key)</key>"), "\(key)") }
        #expect(script[from.upperBound..<to.lowerBound].components(separatedBy: "\n  <key>").count - 1 == a.count)
        #expect(a["ProgramArguments"] as? [String] == [p])
        #expect((a["KeepAlive"] as? [String: Any])?["PathState"] as? [String: Bool] == [p: true])
    }
}
