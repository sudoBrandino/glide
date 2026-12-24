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

    @Test func onlyWhatMacOSStopsIsAWarning() {
        #expect(StartAtLogin.Item.notStarting.isStopped && StartAtLogin.Item.needsApproval.isStopped)
        for i in [StartAtLogin.Item.on, .onViaScript, .managed, .off] { #expect(!i.isStopped) }
    }

    @Test func theLogSaysWhatMacOSSays() {
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: nil, own: .on) == "on (the app's own login item)")
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: .off, own: .on) == "off in macOS's own record (the install script's LaunchAgent)")
        #expect(StartAtLogin.summary(systemAgent: .turnedOffByUser, scriptAgent: .on, own: .on)
            == "turned off in System Settings, or not allowed there yet (the organization's LaunchAgent)")
        // `item` counts this one as on: the plist is there. The log says that macOS didn't answer.
        #expect(StartAtLogin.summary(systemAgent: nil, scriptAgent: .unknown, own: .off) == "unknown, macOS doesn't say (the install script's LaunchAgent)")
    }
}
