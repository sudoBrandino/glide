import Foundation
@testable import glide_host
@testable import GlideCore
import Testing

/// Apple's names for the permission to use the mouse and keyboard (https://support.apple.com/en-us/149699).
@Suite struct MacPermissionTests {
    @Test(arguments: [(14, 0, "Accessibility", 0), (26, 9, "Accessibility", 0), (27, 0, "Device Control and Data Access", 1), (27, 2, "Device Control and Data Access", 1),
                      (27, 3, "System & App Protection Override", 5), (27, 10, "System & App Protection Override", 5), (28, 0, "System & App Protection Override", 5)])
    func theMouseAndKeyboardHaveTheNameThatTheMacShows(major: Int, minor: Int, name: String, steps: Int) {
        let p = MacPermission.control(on: .init(majorVersion: major, minorVersion: minor, patchVersion: 1))
        #expect(p.name == name && p.path.hasSuffix("→ " + name) && p.steps.count == steps)
        #expect(p.why.contains("Switch on Glide") == (steps < 5), "a switch before 27.3")
        #expect(p.why.contains("drag") == (major < 27), "the lists don't take a dragged app since 27")
    }

    /// "Choose Apps" instead of "Override System Protections": macOS says "trusted", and the clicks do nothing.
    @Test func someAppsAreNotEnough() {
        let new = MacPermission.control(on: .init(majorVersion: 27, minorVersion: 3, patchVersion: 1))
        var w = MacPermission.Watch(new)
        #expect(w.now(trusted: false, at: 0) { Issue.record("asked without the permission"); return true } == .missing)
        #expect(w.now(trusted: true, at: 1) { true } == .missing && w.unsure, "never \"allowed\" in between")
        #expect(w.now(trusted: true, at: 1.5) { true } == .missing)
        #expect(w.now(trusted: true, at: 2.1) { true } == .someApps && !w.unsure)
        #expect(w.now(trusted: true, at: 2.2) { true } == .someApps)
        #expect(w.now(trusted: true, at: 2.3) { false } == .all)
        #expect(new.resets == ["Accessibility", "AccessibilityPerTarget"])
        for (major, minor) in [(14, 0), (26, 4), (27, 2)] {
            let old = MacPermission.control(on: .init(majorVersion: major, minorVersion: minor, patchVersion: 0))
            var w = MacPermission.Watch(old)
            #expect(w.now(trusted: true, at: 0) { Issue.record("asked where it can't be limited"); return true } == .all && old.resets == ["Accessibility"])
        }
    }

    /// The key tap can be installed then, but macOS keeps ⌘Tab: the session says so, once it is sure.
    @Test @MainActor func aSessionSaysWhySystemShortcutsStay() async throws {
        func says(_ answers: [(MacPermission.Access, Bool)]) async throws -> (said: Int, asked: Int) {
            let k = KeyCapture(remap: false)
            var said = 0, asked = 0
            k.onShortcutIssue = { if $0 != nil { said += 1 } }
            k.access = {
                asked += 1
                return answers[min(asked, answers.count) - 1]
            }
            k.checkAccess(again: 0.01)
            let end = Date() + 5
            while asked < answers.count, Date() < end { try await Task.sleep(for: .milliseconds(10)) }
            return (said, asked)
        }
        #expect(try await says([(.missing, false)]) == (1, 1))
        #expect(try await says([(.someApps, false)]) == (1, 1))
        #expect(try await says([(.all, false)]) == (0, 1))
        #expect(try await says([(.all, true), (.someApps, false)]) == (1, 2))
        #expect(try await says([(.all, true), (.all, false)]) == (0, 2), "one refusal was an accident")
        #expect(MacPermission.someAppsKeys.contains(MacPermission.control.path))
    }

    @Test @MainActor func fixingAccessClearsThePendingShortcutHint() {
        let keys = KeyCapture(remap: false)
        var messages: [String?] = []
        keys.onShortcutIssue = { messages.append($0) }
        for access in [MacPermission.Access.missing, .someApps, .all] {
            keys.access = { (access, false) }
            keys.checkAccess()
        }
        #expect(messages == [MacPermission.missingKeys, MacPermission.someAppsKeys, nil])
        #expect(MacPermission.missingKeys.contains(MacPermission.control.name))
    }

    @Test func oneRefusalTakesNothingAway() {
        var w = MacPermission.Watch(MacPermission.control(on: .init(majorVersion: 27, minorVersion: 3, patchVersion: 1)))
        #expect(w.now(trusted: true, at: 0) { true } == .all && w.unsure)
        #expect(w.now(trusted: true, at: 0.9) { true } == .all && w.unsure)
        #expect(w.now(trusted: true, at: 1.1) { false } == .all && !w.unsure)
        #expect(w.now(trusted: true, at: 1.3) { true } == .all, "begins anew")
        #expect(w.now(trusted: true, at: 2.4) { true } == .someApps)
    }

    /// "Allow…" once took Glide off the list that it opened.
    @Test func onlyAPageWithoutSwitchesIsCleared() {
        for (major, minor) in [(14, 0), (26, 9), (27, 0), (27, 2), (27, 3), (28, 0)] {
            let v = OperatingSystemVersion(majorVersion: major, minorVersion: minor, patchVersion: 0), p = MacPermission.control(on: v)
            #expect(!MacPermission.screen(on: v).clearsFirst)
            #expect(p.clearsFirst == (p.steps.first?.button == "+"), "Glide is added there in any case")
            if !p.steps.isEmpty && !p.clearsFirst { #expect(p.note?.contains(MacPermission.alreadyOn) == true) }
        }
    }

    /// macOS doesn't take the password of an account without administrator rights.
    @Test func theStepsSayWhosePassword() {
        let whose = "your Mac or an administrator’s password"
        for minor in [0, 3] {
            let v = OperatingSystemVersion(majorVersion: 27, minorVersion: minor, patchVersion: 0)
            for p in [MacPermission.control(on: v), .screen(on: v)] {
                #expect(p.steps.filter { $0.text.contains("password") }.count == 1 && p.steps.contains { $0.text.contains(whose) })
                #expect(p.steps.allSatisfy { !$0.button.isEmpty && !$0.text.contains("  ") && $0.text == $0.text.trimmingCharacters(in: .whitespaces) })
            }
        }
        #expect(MacPermission.control(on: .init(majorVersion: 27, minorVersion: 3, patchVersion: 0)).steps.last?.text
            == "Enter your Mac or an administrator’s password and click Modify Settings or Unlock")
    }

    @Test func theScreenIsStillASwitch() {
        for major in [14, 26, 27, 28] {
            let p = MacPermission.screen(on: .init(majorVersion: major, minorVersion: 3, patchVersion: 0))
            #expect(p.why.contains("Switch on Glide") && p.why.contains("drag") == p.steps.isEmpty && p.steps.isEmpty == (major < 27))
        }
    }

    @Test func screenRepairPointsToTheRunningCopy() throws {
        for major in [15, 26, 27, 28] {
            let v = OperatingSystemVersion(majorVersion: major, minorVersion: 3, patchVersion: 0)
            let screen = MacPermission.screen(on: v)
            let note = try #require(screen.note)
            #expect(note.contains("Already on?") && note.contains("another copy") && note.contains("this copy"))
            #expect(note.contains("−") && note.contains("+") && !note.contains("Applications"))
            #expect(MacPermission.screen(on: v, installer: true).note == note)
        }
    }

    @Test func aNewGrantNeedsARestartOnlyWhileTheRunningCopyCannotUseIt() {
        typealias Grant = MacPermission.Grant
        #expect(Grant(current: false, fresh: nil) == .missing)
        #expect(Grant(current: false, fresh: false) == .missing)
        #expect(Grant(current: false, fresh: true) == .restart)
        #expect(Grant(current: true, fresh: true) == .allowed)
        #expect(Grant(current: true, fresh: nil) == .allowed)
        #expect(Grant(current: true, fresh: false) == .missing, "revoked while Settings was open")
    }

    @Test func aFailedOrUnrelatedProbeIsNotAGrant() {
        let host = "screen-recording=granted accessibility=some-apps\n"
        #expect(PermissionProbe.answer((0, host), key: "screen-recording") == true)
        #expect(PermissionProbe.answer((1, host), key: "screen-recording") == nil)
        #expect(PermissionProbe.answer((0, host), key: "input-monitoring") == nil)
        #expect(PermissionProbe.answer((0, "input-monitoring=missing\n"), key: "input-monitoring") == false)
        #expect(PermissionProbe.answer((0, "input-monitoring=granted\n"), key: "input-monitoring") == true)
        #expect(PermissionProbe.answer((0, "screen-recording=granted-later"), key: "screen-recording") == nil)
    }

    @Test func inputMonitoringHasItsOwnPageAndNeverResetsControl() {
        for major in [14, 26, 27, 28] {
            let version = OperatingSystemVersion(majorVersion: major, minorVersion: 3, patchVersion: 0)
            let input = MacPermission.input(on: version)
            #expect(input.pane == "Privacy_ListenEvent" && input.path.hasSuffix("→ Input Monitoring"))
            #expect(input.steps.isEmpty == (major < 27))
            #expect(!input.clearsFirst && input.resets.isEmpty && MacPermission.screen(on: version).resets.isEmpty)
            if major >= 27 {
                #expect(input.steps.first?.button == "Glide" && input.note?.contains(MacPermission.alreadyOn) == true)
                #expect(MacPermission.screen(on: version, installer: true).steps.last?.button == "Later")
                #expect(MacPermission.screen(on: version).steps.last?.button == "Quit & Reopen")
            }
        }
    }

    /// Behind macOS's question whether to quit Glide, System Settings stays on the page for the screen.
    @Test func theRightPageComesHoweverLongTheQuestionIsRead() {
        var a = PageAgain(question: true)
        var opened = (0...60).filter { a.due(at: Double($0), windows: $0 < 45 ? 2 : 1) }
        #expect(opened == [4, 8, 12, 16, 20, 45])
        // Another sheet belongs to the steps.
        #expect(!a.due(at: 61, windows: 2) && !a.due(at: 62, windows: 1))
        a = PageAgain(question: true)
        opened = (0...60).filter { a.due(at: Double($0), windows: $0 < 6 ? 2 : 1) }
        #expect(opened == [4, 6, 8, 12, 16, 20])
        a = PageAgain(question: true)
        opened = (0...60).filter { a.due(at: Double($0), windows: $0 < 30 ? 2 : $0 < 40 ? 0 : 1) }
        #expect(opened == [4, 8, 12, 16, 20, 40], "not while System Settings is hidden")
        a = PageAgain(question: false)
        #expect(!(0...60).contains { a.due(at: Double($0), windows: $0 % 9 == 0 ? 2 : 1) })
    }

    @Test func theStepsOpenTheirOwnPage() {
        #expect(MacPermission.control.pane == "Privacy_Accessibility" && MacPermission.someApps.pane == "Privacy_Accessibility")
        for major in [14, 27] { #expect(MacPermission.screen(on: .init(majorVersion: major, minorVersion: 3, patchVersion: 0)).pane == "Privacy_ScreenCapture") }
    }

    /// Glide's window would take the keyboard from the terminal.
    @Test func glideWaitsWhileTheInstallScriptAsks() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-asks-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        func asks(_ text: String, now: Date = Date()) throws -> Bool {
            try text.write(to: dir.appendingPathComponent("installer-asks"), atomically: true, encoding: .utf8)
            return Instance.scriptIsAsking(dir, now: now)
        }
        #expect(!Instance.scriptIsAsking(dir))
        #expect(try asks("\(getpid())\n"))
        #expect(try !asks("\(getpid())\n", now: Date() + 3601), "killed, and another program has its number")
        #expect(try !asks("99999999\n") && !asks("") && !asks("-1\n"))
    }

    /// The sizes from a Mac with macOS 27.3.1 and a small screen.
    @Test func theHelperLeavesTheButtonsFree() {
        let screen = CGRect(x: 0, y: 80, width: 1280, height: 690), window = CGRect(x: 270, y: 108, width: 740, height: 624)
        let sheet = CGRect(x: 370, y: 84, width: 540, height: 596), size = CGSize(width: 250, height: 330)
        for windows in [[window], [sheet, window], [window.offsetBy(dx: 262, dy: 0)], [window.offsetBy(dx: -262, dy: 0)]] {
            let place = CGRect(origin: HelperPlace.origin(size, windows: windows, visible: screen), size: size)
            #expect(screen.contains(place) && !windows.contains { $0.intersects(place) }, "\(windows)")
        }
        // Too wide to fit beside the window, but beside the sheet.
        let wide = CGSize(width: 300, height: 330), at = CGRect(origin: HelperPlace.origin(wide, windows: [sheet, window], visible: screen), size: wide)
        #expect(screen.contains(at) && !at.intersects(sheet))
        // A window over the whole screen: it stays on the screen.
        #expect(screen.contains(CGRect(origin: HelperPlace.origin(size, windows: [screen], visible: screen), size: size)))
    }
}
