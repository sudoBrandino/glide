import AppKit
import CryptoKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

// MARK: The session controls of the Mac viewer: menu model, connection bar, stream limits, stats

@Suite struct SessionMenuTests {
    private func state(_ change: (inout SessionMenuState) -> Void = { _ in }) -> SessionMenuState {
        var s = SessionMenuState(computer: "Gaming PC", streaming: true)
        change(&s)
        return s
    }

    private func commands(_ items: [SessionMenuItem]) -> [SessionCommand] {
        items.flatMap { i -> [SessionCommand] in
            switch i {
            case let .command(c, _, _, _): return [c]
            case let .submenu(_, sub): return commands(sub)
            case .info, .separator: return []
            }
        }
    }

    private func item(_ c: SessionCommand, _ items: [SessionMenuItem]) -> (title: String, checked: Bool, enabled: Bool)? {
        for i in items {
            switch i {
            case let .command(x, t, checked, enabled) where x == c: return (t, checked, enabled)
            case let .submenu(_, sub): if let r = item(c, sub) { return r }
            default: break
            }
        }
        return nil
    }

    @Test func orderFollowsTheWindowsViewer() {
        let items = SessionMenu.build(state())
        #expect(items.first == .info("Connected to Gaming PC"))
        let titles = items.compactMap { i -> String? in
            switch i {
            case let .command(_, t, _, _): return t
            case let .submenu(m, _): return m.title
            default: return nil
            }
        }
        #expect(titles == ["Stream Resolution", "Frame Rate", "Video Bitrate", "Send to PC", "Stats Overlay", "Enter Full Screen", "Release Keyboard", "Input",
                           "Refresh Picture", "Reconnect", "Disconnect", "Computers…", "Settings…"])
        // No separator at either end, none doubled.
        #expect(items.last != .separator)
        #expect(!zip(items, items.dropFirst()).contains { $0 == .separator && $1 == .separator })
    }

    @MainActor @Test func shortcutReferenceBelongsOnlyToTheControlsPopup() throws {
        _ = NSApplication.shared
        let items = SessionMenu.build(state { $0.secureScreens = true; $0.inputReachesScreen = false })
        let menu = SessionMenuBuilder.menu(items) { _ in Issue.record("The reference must not run a session command") }
        let title = "Session Shortcuts…"
        let reference = try #require(menu.item(withTitle: title))
        #expect(reference.isEnabled && reference.keyEquivalent.isEmpty)
        #expect(reference.target === menu)
        #expect(menu.items.compactMap(\.submenu).allSatisfy { $0.item(withTitle: title) == nil })
        #expect(menu.item(withTitle: SecureScreensText.menu)?.state == .on)
        let quit = try #require(menu.item(withTitle: "Disconnect"))
        #expect(quit.keyEquivalent == ViewerShortcut.disconnect.character)
        #expect(quit.keyEquivalentModifierMask == [.control, .option, .shift])
    }

    @Test func bitrateChoicesMatchTheRequestedRates() {
        #expect(BitratePreset.allCases.map(\.kbps) == [0, 6_000, 20_000, 60_000])
        for selected in BitratePreset.allCases {
            let items = SessionMenu.build(state { $0.bitrate = selected })
            for preset in BitratePreset.allCases {
                let choice = item(.bitrate(preset), items)
                #expect(choice?.checked == (preset == selected))
                #expect(choice?.title == preset.title)
                if preset != .automatic { #expect(preset.title.contains("\(preset.kbps / 1000) Mbps")) }
            }
        }
    }

    @Test func showsTheCurrentChoices() {
        let items = SessionMenu.build(state { $0.resolution = .max1920; $0.frameRate = .fps30; $0.statsShown = true; $0.mapsModifiers = false })
        #expect(item(.resolution(.max1920), items)?.checked == true)
        #expect(item(.resolution(.display), items)?.checked == false)
        #expect(item(.frameRate(.fps30), items)?.checked == true)
        #expect(item(.toggleStats, items)?.checked == true)
        #expect(item(.toggleModifierMapping, items)?.checked == false)
    }

    @Test func anotherMacsModifierKeysAreTheSame() {
        for type in HostType.allCases {
            #expect(commands(SessionMenu.build(state { $0.hostType = type })).contains(.toggleModifierMapping) == (type != .mac))
        }
        #expect(SessionMenu.submenu(.input, state { $0.hostType = .mac; $0.relativeMouse = nil }) == nil, "no empty submenu")
        #expect(commands(SessionMenu.build(state { $0.hostType = .mac; $0.relativeMouse = false })).contains(.toggleRelativeMouse))
    }

    @Test func viewOnlySessionsOfferNoInput() {
        let all = commands(SessionMenu.build(state { $0.control = false }))
        #expect(!all.contains(.toggleKeyboard) && !all.contains(.toggleModifierMapping))
        #expect(!all.contains { if case .sendShortcut = $0 { return true } else { return false } })
        #expect(all.contains(.toggleStats) && all.contains(.resolution(.max2560)) && all.contains(.disconnect))
    }

    @Test func powerAndThePrivacyScreenOnlyIfOffered() {
        #expect(SessionMenu.submenu(.power, state()) == nil)
        let offered = state { $0.power = PowerMenu(actions: [(.lock, false), (.restart, true)], hidden: true) }
        let items = SessionMenu.build(offered)
        #expect(item(.power(.lock), items)?.title == "Lock")
        #expect(item(.power(.restart), items)?.title == "Restart…")
        #expect(item(.power(.sleep), items) == nil)
        #expect(item(.togglePrivacyScreen, items)?.checked == true)
        var watching = offered
        watching.control = false
        let all = commands(SessionMenu.build(watching))
        #expect(!all.contains(.power(.lock)) && !all.contains(.togglePrivacyScreen))
        #expect(item(.togglePrivacyScreen, SessionMenu.build(state { $0.power = PowerMenu(actions: [], hidden: nil) })) == nil)
    }

    @Test func pcShortcutsOnlyForAPC() {
        #expect(SessionMenu.submenu(.sendToPC, state { $0.hostType = .mac }) == nil)
        #expect(SessionMenu.submenu(.sendToPC, state { $0.hostType = .linux }) == nil)
        #expect(SessionMenu.submenu(.sendToPC, state { $0.hostType = .unknown }) == nil)
        #expect(SessionMenu.submenu(.sendToPC, state())?.count == PCShortcut.allCases.count)
        #expect(SessionMenuState.guessedType(platform: "Windows", port: 7420) == .windows)
        #expect(SessionMenuState.guessedType(platform: "mac", port: 7421) == .mac)
        #expect(SessionMenuState.guessedType(platform: "macos", port: 0) == .mac)
        #expect(SessionMenuState.guessedType(platform: nil, port: 7421) == .windows)
        #expect(SessionMenuState.guessedType(platform: "", port: 7420) == .mac)
        #expect(SessionMenuState.guessedType(platform: "amiga", port: 7421) == .unknown)
        #expect(SessionMenuState.guessedType(platform: "windows", port: 7421, known: .linux) == .linux)
    }

    @Test func displayModesOnlyFromAComputerThatHasThem() {
        #expect(SessionMenu.submenu(.displayMode, state()) == nil)
        let smooth = HostDisplay(preference: 2, width: 1920, height: 1080, hidpi: false)
        #expect(SessionMenu.submenu(.displayMode, state { $0.hostDisplay = smooth; $0.control = false }) == nil)
        let items = SessionMenu.build(state { $0.hostDisplay = smooth })
        for p in DisplayModePreference.allCases {
            let i = item(.displayMode(p), items)
            #expect(i?.checked == (p == .smooth) && i?.enabled == true, "\(p)")
        }
        #expect(item(.displayMode(.smooth), items)?.title == "Fits, Text at 150%")
        #expect(SessionMenu.submenu(.displayMode, state { $0.hostDisplay = smooth })?.first == .info("Now: 1920 × 1080"))
        // Not while every display is shown; a Mac takes the choice for the one the main window shows.
        for (host, all, can) in [(HostType.windows, true, false), (.windows, false, true), (.mac, true, true)] {
            let m = SessionMenu.submenu(.displayMode, state { $0.hostType = host; $0.hostDisplay = smooth; $0.allDisplays = all }) ?? []
            #expect(item(.displayMode(.crisp), m)?.enabled == can && m.contains(.info("With all displays shown, each keeps its own")) != can, "\(host) \(all)")
        }
        // A Mac's keep their names, and a choice from a newer version checks nothing.
        let mac = SessionMenu.build(state { $0.hostType = .mac; $0.hostDisplay = HostDisplay(preference: 9, width: 0, height: 0, hidpi: true) })
        #expect(item(.displayMode(.retina), mac)?.title == "Retina (HiDPI 1:1)")
        #expect(!DisplayModePreference.allCases.contains { item(.displayMode($0), mac)?.checked == true })
    }

    @Test func theScreenFollowsTheStreamResolution() {
        #expect(StreamResolution.display.screen(w: 3024, h: 1964, scale: 2) == ViewerScreen(w: 3024, h: 1964, scale: 200))
        #expect(StreamResolution.max1920.screen(w: 3840, h: 2160, scale: 2) == ViewerScreen(w: 1920, h: 1080, scale: 100))
        #expect(StreamResolution.display.screen(w: 0, h: 0, scale: 1) == ViewerScreen(w: 0, h: 0, scale: 100))
    }

    @Test func reconnectingDisablesWhatNeedsAStream() {
        let items = SessionMenu.build(state { $0.streaming = false })
        #expect(items.first == .info("Not connected to Gaming PC"))
        for c in [SessionCommand.toggleKeyboard, .refreshPicture, .sendShortcut(.start)] { #expect(item(c, items)?.enabled == false) }
        for c in [SessionCommand.reconnect, .disconnect, .resolution(.display), .showComputers] { #expect(item(c, items)?.enabled == true) }
    }

    /// An administrator prompt or the lock screen on the PC: nothing is typed at it from the menu,
    /// and every way to leave or adjust the session keeps working.
    @Test func aScreenInputCantReachOnlyStopsInput() {
        let items = SessionMenu.build(state { $0.inputReachesScreen = false; $0.fullScreen = true })
        for s in PCShortcut.allCases { #expect(item(.sendShortcut(s), items)?.enabled == false) }
        for c in commands(items) {
            if case .sendShortcut = c { continue }
            #expect(item(c, items)?.enabled == true, "\(c)")
        }
        #expect(commands(items).contains(.disconnect) && commands(items).contains(.toggleFullScreen))
    }

    @Test func fullScreenTitlesAndPin() {
        #expect(!commands(SessionMenu.build(state())).contains(.togglePinBar))
        let items = SessionMenu.build(state { $0.fullScreen = true; $0.barPinned = true; $0.keyboardReleased = true })
        #expect(item(.toggleFullScreen, items)?.title == "Exit Full Screen")
        #expect(item(.togglePinBar, items)?.checked == true)
        #expect(item(.toggleKeyboard, items)?.title == "Capture Keyboard")
    }

    /// Every key pressed is released, modifiers last, and nothing Windows refuses from a program.
    @Test func pcShortcutKeys() {
        for s in PCShortcut.allCases {
            let down = s.events.filter(\.down).map(\.usage), up = s.events.filter { !$0.down }.map(\.usage)
            #expect(down == s.usages && up == s.usages.reversed())
            #expect(s.events.prefix(down.count).filter(\.down).count == down.count)
        }
        #expect(PCShortcut.taskManager.usages == [0xE0, 0xE1, 0x29])
        #expect(PCShortcut.start.usages == [0xE3])
    }
}

/// A bar in a window 1500 wide (a class: #expect can't call a mutating method).
private final class TestBar {
    static let frame = CGRect(x: 550, y: 0, width: 400, height: 40)
    var bar: ConnectionBar
    init(pinned: Bool = false) { bar = ConnectionBar(pinned: pinned) }
    var visible: Bool { bar.visible }
    var needsTimer: Bool { bar.needsTimer }
    func hit(_ x: CGFloat, _ y: CGFloat) -> Bool { bar.hit(CGPoint(x: x, y: y), bar: Self.frame) }
    /// These return true when the bar appeared or went away.
    func move(_ x: CGFloat, _ y: CGFloat, _ now: TimeInterval, dragging: Bool = false) -> Bool {
        bar.pointer(CGPoint(x: x, y: y), width: 1500, bar: Self.frame, dragging: dragging, now: now)
    }
    func leave(_ now: TimeInterval) -> Bool { bar.pointer(nil, width: 1500, bar: Self.frame, now: now) }
    func tick(_ now: TimeInterval) -> Bool { bar.tick(now: now) }
    func reveal(for seconds: TimeInterval = ConnectionBar.hideAfter, now: TimeInterval) -> Bool { bar.reveal(for: seconds, now: now) }
}

@Suite struct ConnectionBarTests {
    @Test func revealHoverHide() {
        let b = TestBar()
        #expect(!b.visible)
        #expect(!b.move(700, 300, 0))
        #expect(!b.move(100, 0, 0))  // top edge near a corner
        #expect(!b.hit(700, 10))  // hidden: takes no input
        #expect(b.move(720, 1, 0))
        #expect(b.visible && b.hit(700, 10))
        #expect(!b.move(700, 20, 0))
        #expect(!b.tick(10))
        #expect(!b.move(700, 400, 11))
        #expect(b.needsTimer)
        #expect(!b.tick(12.4))
        #expect(b.tick(12.5))
        #expect(!b.visible && !b.needsTimer)
        #expect(!b.move(700, 20, 14))  // where the bar was isn't the edge
    }

    @Test func returningCancelsTheHideAndAMenuHoldsIt() {
        let b = TestBar()
        _ = b.move(720, 0, 0)
        _ = b.move(720, 300, 0)
        _ = b.move(720, 43, 0.5)  // within the margin
        #expect(!b.tick(5))
        b.bar.hold()
        _ = b.leave(6)
        #expect(!b.tick(60))
        b.bar.release(now: 60)
        #expect(b.tick(62))
    }

    @Test func dragsDontRevealIt() {
        let b = TestBar()
        #expect(!b.move(720, 0, 0, dragging: true))
        #expect(b.move(720, 0, 1))
    }

    @Test func pinnedRevealAndReset() {
        let b = TestBar(pinned: true)
        _ = b.leave(0)
        #expect(!b.tick(9) && b.visible)
        let c = TestBar()
        #expect(c.reveal(for: 4, now: 0))
        #expect(!c.tick(3.9))
        #expect(c.tick(4))
        _ = c.reveal(now: 10)
        c.bar.reset()
        #expect(!c.visible && !c.needsTimer)
    }

    /// The microphone's sign stays, and the pointer on it brings the whole bar.
    @Test func theSignStays() {
        let b = TestBar()
        b.bar.kept = true
        #expect(b.visible && b.bar.small && b.hit(700, 10) && !b.needsTimer)
        _ = b.move(720, 20, 0)
        #expect(b.visible && !b.bar.small)
        _ = b.move(720, 300, 1)
        _ = b.tick(2.5)
        #expect(b.visible && b.bar.small)
        b.bar.kept = false
        #expect(!b.visible)
        #expect(TestBar(pinned: true).bar.small == false)
    }

    @Test func theNotchCountsAsTheEdge() {
        #expect(ConnectionBar.revealZone(width: 1500, top: 32) == CGRect(x: 500, y: 0, width: 500, height: 36))
    }
}

/// Choosing which of the PC's displays to see (PROTOCOL.md §3.5).
@Suite struct ViewerDisplaysTests {
    private static func display(_ id: UInt32, serial: UInt32, name: String, main: Bool = false) -> DisplayDescriptor {
        DisplayDescriptor(id: id, flags: main ? DisplayDescriptor.flagMain : 0, x: Int32(id) * 2560, width: 2560, height: 1440, pixelWidth: 2560,
                          pixelHeight: 1440, refresh: 14400, vendor: 7, model: 9, serial: serial, name: name)
    }

    private let three = [display(1, serial: 11, name: "DELL A", main: true), display(2, serial: 22, name: "LG B"), display(3, serial: 33, name: " ")]

    @Test func theMenuListsThemOnlyWhenThereIsAChoice() throws {
        var s = SessionMenuState(computer: "PC", streaming: true)
        #expect(SessionMenu.submenu(.display, s) == nil, "a PC that never said which it has")
        s.displays = ViewerDisplays(streamed: 1, selected: 0, list: [three[0]])
        #expect(SessionMenu.submenu(.display, s) == nil)
        #expect(s.barTitle == "PC")

        s.displays = ViewerDisplays(streamed: 2, selected: 2, list: three)
        let items = try #require(SessionMenu.submenu(.display, s))
        #expect(items.first == .command(.display(0), "Automatic (Main Display)", checked: false))
        #expect(items[1] == .command(.display(1), "DELL A — 2560×1440 @ 144 Hz · main", checked: false))
        #expect(items[2] == .command(.display(2), "LG B — 2560×1440 @ 144 Hz", checked: true))
        #expect(items[3] == .command(.display(3), "Display 3 — 2560×1440 @ 144 Hz", checked: false))
        #expect(s.barTitle == "PC · LG B (2/3)")
        #expect(SessionMenu.build(s).contains(.submenu(.display, items)))
    }

    /// Every display at once (PROTOCOL.md §13).
    @Test func allDisplaysAreOfferedWhereTheyCanBeShown() throws {
        let all = SessionCommand.toggleAllDisplays
        var s = SessionMenuState(computer: "PC", streaming: true)
        s.displays = ViewerDisplays(streamed: 1, selected: 0, list: three)
        #expect(try #require(SessionMenu.submenu(.display, s)).contains { if case .command(all, _, _, _) = $0 { return true } else { return false } } == false)

        s.allDisplays = false
        let one = try #require(SessionMenu.submenu(.display, s))
        #expect(one.contains(.command(all, "Show All Displays", checked: false)))
        #expect(one.first == .command(.display(0), "Automatic (Main Display)", checked: true))

        // Now the marks say which have a window, and each window names its own display.
        s.allDisplays = true
        s.openDisplays = [1, 3]
        s.windowDisplay = 3
        let items = try #require(SessionMenu.submenu(.display, s))
        #expect(items.contains(.command(all, "Show All Displays", checked: true)))
        #expect(items[0] == .command(.display(1), "DELL A — 2560×1440 @ 144 Hz · main", checked: true))
        #expect(items[1] == .command(.display(2), "LG B — 2560×1440 @ 144 Hz", checked: false))
        #expect(items[2] == .command(.display(3), "Display 3 — 2560×1440 @ 144 Hz", checked: true))
        #expect(s.barTitle == "PC · Display 3 (3/3)")
    }

    @Test func allDisplaysAreRememberedForEachComputer() throws {
        var c = ViewerConfig()
        let t = ViewerTarget(host: "PC", port: 7421)
        c.allDisplays[t.pinKey] = true
        c.allDisplays["gone:7421"] = true
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c)) == c)
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8)).allDisplays.isEmpty)
        c.pinnedHosts[t.pinKey] = PinnedHostEntry(key: "", name: "PC", paired: "")
        #expect(c.forgetRemovedDisplays() && c.allDisplays == [t.pinKey: true])
        c.forget(t)
        #expect(c.allDisplays.isEmpty)
    }

    /// Looking at another display isn't input: a view-only session has it too.
    @Test func viewOnlySessionsMayChoose() {
        var s = SessionMenuState(computer: "PC", streaming: true)
        s.control = false
        s.displays = ViewerDisplays(streamed: 1, selected: 0, list: three)
        #expect(SessionMenu.submenu(.display, s) != nil)
    }

    @Test func nextAndPreviousGoRound() {
        let last = ViewerDisplays(streamed: 3, selected: 3, list: three), first = ViewerDisplays(streamed: 1, selected: 0, list: three)
        #expect(last.next(1) == 1 && last.next(-1) == 2)
        #expect(first.next(-1) == 3 && first.next(1) == 2)
        #expect(ViewerDisplays(streamed: 1, selected: 0, list: [three[0]]).next(1) == nil)
        #expect(ShortcutBindings.ansi.match(keyCode: 0x7C, flags: ShortcutChord.shift | ShortcutChord.control | ShortcutChord.option | 0x800000) == .nextDisplay)
        #expect(ShortcutBindings.label(.previousDisplay) == "⌃⌥⇧←")
    }

    /// Two monitors of one model: their windows and menu items get a number.
    @Test func equalMonitorsGetANumber() {
        let two = [Self.display(1, serial: 11, name: "DELL A", main: true), Self.display(2, serial: 22, name: "LG B"), Self.display(3, serial: 33, name: "DELL A")]
        let d = ViewerDisplays(streamed: 1, selected: 0, list: two)
        #expect(two.map { d.distinctName($0.id) } == ["DELL A (1)", "LG B", "DELL A (2)"])
        #expect(d.distinctLabel(two[2]).hasPrefix("DELL A (2) — 2560×1440"))
        #expect(d.barLabel(of: 3) == "DELL A (3/3)")
    }

    @Test func aChoiceIsRememberedAndRestored() throws {
        var d = ViewerDisplays(streamed: 1, selected: 0, list: three)
        d.update(streamed: 2, selected: 2, list: three)
        let r = d.changed(to: 2, reason: .selected, requested: 2)
        #expect(r.toast == "Showing “LG B” (2/3)")
        guard case let .remember(identity) = r.memory else { Issue.record("not remembered"); return }

        // The next connection: the same monitor under another id, asked for once.
        var next = ViewerDisplays(streamed: 1, selected: 0, list: [three[0], Self.display(8, serial: 22, name: "LG B")])
        let ask = next.restore(identity)
        #expect(ask == 8)
        let answer = next.changed(to: 8, reason: .selected, requested: 8)
        #expect(answer.toast == "Showing “LG B”, as last time")
        // It isn't connected today: nothing is asked.
        var without = ViewerDisplays(streamed: 1, selected: 0, list: [three[0]])
        let none = without.restore(identity)
        #expect(none == nil)

        let automatic = next.changed(to: 1, reason: .selected, requested: 0)
        #expect(automatic.memory == .forget)

        var c = ViewerConfig()
        let t = ViewerTarget(host: "PC", port: 7421)
        c.lastDisplays[t.pinKey] = identity
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c)) == c)
        c.forget(t)
        #expect(c.lastDisplays.isEmpty)
    }

    /// Only a choice made here is remembered: not a cable that was pulled.
    @Test func displaysThatComeAndGo() {
        var d = ViewerDisplays(streamed: 2, selected: 2, list: three)
        d.update(streamed: 1, selected: 2, list: [three[0]])
        let gone = d.changed(to: 1, reason: .fallback, requested: 2)
        #expect(gone.toast == "“LG B” went away. Showing “DELL A”" && gone.memory == .keep)
        d.update(streamed: 2, selected: 2, list: three)
        let back = d.changed(to: 2, reason: .restored, requested: 2)
        #expect(back.toast == "“LG B” is back" && back.memory == .keep)
        let no = d.changed(to: 2, reason: .unavailable, requested: 77)
        #expect(no.toast == "That display isn't available. Still showing “LG B”" && no.memory == .keep)
    }
}

/// While the PC shows an administrator prompt or its lock screen (PROTOCOL.md §3.7).
@Suite struct ControlsDuringHostScreenTests {
    private let prompt = HostScreenState(screen: .adminPrompt, access: [])

    /// Shortcuts chosen in the menu pass the same gate as typed keys: none reach the PC while the
    /// prompt is up, none turn up afterwards, and the next one chosen works.
    @Test func menuShortcutsAreHeldBack() {
        var gate = HostInputGate()
        func sent(_ s: PCShortcut) -> [UInt16] { s.events.filter { gate.key($0.usage, down: $0.down) }.map(\.usage) }
        let closed = gate.setOpen(prompt.effective.access.contains(.input))
        #expect(closed)
        for s in PCShortcut.allCases {
            let usages = sent(s)
            #expect(usages.isEmpty, "\(s)")
        }
        _ = gate.setOpen(true)
        for s in PCShortcut.allCases {
            let usages = sent(s)
            #expect(usages == s.usages + s.usages.reversed(), "\(s)")
        }
    }

    /// The message has no buttons to press by accident, lies under the connection bar, and the bar
    /// and the menu's other items work as ever.
    @MainActor @Test func theMessageLeavesTheControlsUsable() throws {
        _ = NSApplication.shared
        var overlay = ViewerSessionOverlay()
        overlay.streamStarted()
        overlay.hostScreenChanged(prompt)
        #expect(overlay.card.isVisible && overlay.card.actions.isEmpty && overlay.streaming)

        // The session's window is made here but never shown.
        let session = ViewerSession(target: ViewerTarget(host: "127.0.0.1", port: 7421), connectionID: nil, label: "PC", identity: .init(),
                                    remap: true, forcePair: false, fullscreen: false, settings: ViewerConfig(), platform: "windows", kind: .windows)
        let layers = try #require(session.window.contentView).subviews
        let bar = try #require(layers.firstIndex { $0 is ConnectionBarView }), card = try #require(layers.firstIndex { $0 is SessionCardView })
        #expect(bar > card)
        #expect(bar == layers.count - 1)

        let b = TestBar()
        #expect(b.move(720, 0, 0) && b.hit(700, 10))
        var state = SessionMenuState(computer: "PC", streaming: overlay.streaming)
        state.inputReachesScreen = false
        state.fullScreen = true
        let items = SessionMenu.build(state)
        for c in [SessionCommand.toggleFullScreen, .disconnect, .reconnect, .toggleStats] {
            #expect(items.contains { if case .command(c, _, _, true) = $0 { return true } else { return false } }, "\(c)")
        }
    }
}

@Suite struct StreamLimitsTests {
    @Test func theWindowFitsThePictureAndTheCard() {
        let room = CGSize(width: 1512, height: 850), least = SessionWindowSizing.smallest
        func size(_ w: CGFloat, _ h: CGFloat, room r: CGSize? = nil) -> CGSize { SessionWindowSizing.content(for: CGSize(width: w, height: h), scale: 2, room: r ?? room) }
        #expect(size(1920, 1080) == CGSize(width: 960, height: 540), "one pixel for one")
        #expect(abs(size(3840, 2160).height - 850) < 0.01 && size(3840, 2160).width <= 1512, "as large as the screen")
        for (w, h) in [(320.0, 200.0), (640, 480), (2, 2), (1000, 100), (200, 800)] {
            let s = size(w, h)
            #expect(abs(s.width / s.height - w / h) < 0.001 * w / h, "its shape")
            #expect(s.width <= room.width + 0.01 && s.height <= room.height + 0.01)
        }
        for s in [size(320, 200), size(640, 480), size(2, 2)] { #expect(s.width >= least.width && s.height >= least.height) }
        #expect(size(320, 200, room: CGSize(width: 300, height: 300)).width <= 300, "a screen that small comes first")
        #expect(size(0, 0) == least)
    }

    @Test func displaySizeAndCaps() {
        #expect(StreamResolution.display.request(w: 3456, h: 2234) == (3456, 2234))
        #expect(StreamResolution.display.request(w: 1601, h: 901) == (1600, 900))
        #expect(StreamResolution.max2560.request(w: 3840, h: 2160) == (2560, 1440))
        #expect(StreamResolution.max2560.request(w: 3440, h: 1440) == (2560, 1072))
        #expect(StreamResolution.max2560.request(w: 1600, h: 900) == (1600, 900))
        #expect(StreamResolution.max1920.request(w: 2560, h: 1600) == (1920, 1200))
        #expect(StreamResolution.display.request(w: 0, h: 0) == (1920, 1080))
    }

    @Test func alwaysInRangeAndEven() {
        for (w, h) in [(1, 65535), (65535, 1), (641, 361), (15360, 4320), (999, 333)] {
            for r in StreamResolution.allCases {
                let s = r.request(w: w, h: h)
                #expect((640...7680).contains(s.w) && (360...4320).contains(s.h) && s.w % 2 == 0 && s.h % 2 == 0)
                #expect(s.w <= r.maxWidth ?? .max)
            }
        }
    }

    @Test func frameRates() {
        #expect(FrameRateLimit.display.request(screen: 120) == 120)
        #expect(FrameRateLimit.display.request(screen: 0) == 60)
        #expect(FrameRateLimit.display.request(screen: 360) == 255)  // one byte on the wire
        #expect(FrameRateLimit.fps60.request(screen: 120) == 60)
        #expect(FrameRateLimit.fps60.request(screen: 50) == 50)
        #expect(FrameRateLimit.fps30.request(screen: 144) == 30)
    }

    @Test func theWindowKeepsItsSizeWhenOnlyTheResolutionChanges() {
        let uhd = CGSize(width: 3840, height: 2160)
        #expect(SessionWindowSizing.shouldResize(from: nil, to: uhd))
        #expect(!SessionWindowSizing.shouldResize(from: uhd, to: CGSize(width: 1920, height: 1080)))
        #expect(!SessionWindowSizing.shouldResize(from: uhd, to: CGSize(width: 1920, height: 1088)))  // rounding
        #expect(SessionWindowSizing.shouldResize(from: uhd, to: CGSize(width: 1920, height: 1200)))
        #expect(SessionWindowSizing.shouldResize(from: uhd, to: CGSize(width: 2160, height: 3840)))
        #expect(!SessionWindowSizing.shouldResize(from: uhd, to: .zero))
    }
}

@Suite struct SessionStatsTests {
    @Test func rates() {
        let a = SessionCounters(timeUs: 1_000_000, frames: 10)
        let r = SessionRates.between(a, SessionCounters(timeUs: 1_500_000, frames: 40, bytes: 1_250_000, decodeUs: 60_000))
        #expect(r == SessionRates(fps: 60, mbps: 20, decodeMs: 2))
        #expect(SessionRates.between(a, a).decodeMs == nil)
        // A new connection starts its totals again.
        #expect(SessionRates.between(SessionCounters(timeUs: 5, frames: 9, bytes: 9), SessionCounters(timeUs: 1_000_005)).fps == 0)
    }

    @Test func meterAddsUp() {
        let m = SessionMeter()
        m.received(bytes: 100)
        m.received(bytes: 50)
        m.shown(decodeUs: 900)
        #expect(m.sample(at: 7) == SessionCounters(timeUs: 7, frames: 1, bytes: 150, decodeUs: 900))
    }

    @Test func text() {
        var s = SessionStats(computer: "GAMING-PC")
        #expect(s.lines == ["Glide · GAMING-PC", "not connected"])
        s.video = VideoConfig(width: 2560, height: 1440, codec: .hevc, chroma: .yuv420, scale: 1)
        s.rates = SessionRates(fps: 119.6, mbps: 24.31, decodeMs: 1.24)
        s.rttMs = 0.84
        s.view = (2560, 1440)
        s.maxFps = 120
        s.keyboardReleased = true
        #expect(s.lines == ["Glide · GAMING-PC", "120 fps   decode 1.2 ms   rtt 0.8 ms", "24.3 Mbps TCP   2560×1440 HEVC 4:2:0",
                            "asked for 2560×1440, up to 120 fps", "keyboard released (⌃⌥⇧K)"])
        s.udp = true
        #expect(s.lines[2] == "24.3 Mbps UDP   2560×1440 HEVC 4:2:0")
        s.sharp = false
        #expect(s.lines[2] == "24.3 Mbps UDP   2560×1440 HEVC 4:2:0")
        s.sharp = true
        #expect(s.lines[2] == "24.3 Mbps UDP   2560×1440 HEVC 4:2:0 + 4:4:4")
    }
}

@Suite struct SessionSettingsTests {
    @Test func roundTripAndDefaults() throws {
        let old = try JSONDecoder().decode(ViewerConfig.self, from: Data(#"{"remapModifiers":true}"#.utf8))
        #expect(old.streamResolution == .display && old.maxFrameRate == .display && !old.pinConnectionBar)
        #expect(old.bitratePreset == .automatic)
        var c = ViewerConfig()
        c.streamResolution = .max1920
        c.maxFrameRate = .fps30
        c.bitratePreset = .highDetail
        c.pinConnectionBar = true
        let back = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c))
        #expect(back == c)
    }

    @Test func limitsFromANewerVersionReadAsNone() throws {
        let c = try JSONDecoder().decode(ViewerConfig.self, from: Data(#"{"streamResolution":"8k","maxFrameRate":45,"videoBitrateMbps":99}"#.utf8))
        #expect(c.bitratePreset == .automatic)
        #expect(c.streamResolution == .display && c.maxFrameRate == .display)
        #expect(throws: (any Error).self) { try JSONDecoder().decode(ViewerConfig.self, from: Data(#"{"maxFrameRate":"60"}"#.utf8)) }
    }
}
