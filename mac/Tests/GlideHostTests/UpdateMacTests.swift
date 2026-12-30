import AppKit
import CryptoKit
import Foundation
import GlideCore
import Security
import SwiftUI
import Testing
@testable import glide_host

// What an update needs of macOS (UpdateMac.swift). The decisions are tested in glide-selftest.

@Suite struct UpdateMacTests {
    /// Made by the tests that need it.
    private let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-update-\(UUID().uuidString)", isDirectory: true)

    /// An app like Glide's: one program, its two other names, and a file that the signature covers.
    private func app(_ version: String, id: String = "dev.example.glide-test", in folder: String) throws -> URL {
        let app = dir.appendingPathComponent(folder).appendingPathComponent("Glide.app", isDirectory: true)
        let c = app.appendingPathComponent("Contents"), fm = FileManager.default
        for d in ["MacOS", "Resources"] { try fm.createDirectory(at: c.appendingPathComponent(d), withIntermediateDirectories: true) }
        try fm.copyItem(atPath: "/usr/bin/true", toPath: c.appendingPathComponent("MacOS/Glide").path)
        for n in ["glide-host", "glide-viewer"] { try fm.createSymbolicLink(atPath: c.appendingPathComponent("MacOS/\(n)").path, withDestinationPath: "Glide") }
        try Data("a key\n".utf8).write(to: c.appendingPathComponent("Resources/update-keys.txt"))
        let info: [String: Any] = ["CFBundleExecutable": "Glide", "CFBundleIdentifier": id, "CFBundleShortVersionString": version, "CFBundlePackageType": "APPL"]
        try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0).write(to: c.appendingPathComponent("Info.plist"))
        let r = Instance.run("/usr/bin/codesign", ["--force", "--sign", "-", "--identifier", id, app.path])
        #expect(r.status == 0, "\(r.output)")
        return app
    }

    private func requirement(_ text: String) throws -> SecRequirement {
        var r: SecRequirement?
        #expect(SecRequirementCreateWithString(text as CFString, [], &r) == errSecSuccess)
        return try #require(r)
    }

    @Test func onlyTheSameSignerWholeAndUnchanged() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let glide = try requirement("identifier \"dev.example.glide-test\"")
        let good = try app("1.0.1", in: "good")
        try UpdateSignature.check(good, requirement: glide)
        #expect(UpdateSignature.version(of: good) == "1.0.1")
        #expect(throws: (any Error).self) { try UpdateSignature.check(good, requirement: requirement("identifier \"dev.example.glide-test\" and anchor apple")) }
        #expect(throws: (any Error).self) { try UpdateSignature.check(try app("1.0.1", id: "dev.example.other", in: "other"), requirement: glide) }
        #expect(throws: (any Error).self) { try UpdateSignature.check(dir.appendingPathComponent("nothing.app"), requirement: glide) }

        let changed = try app("1.0.1", in: "changed")
        try Data("another key\n".utf8).write(to: changed.appendingPathComponent("Contents/Resources/update-keys.txt"))
        #expect(throws: (any Error).self) { try UpdateSignature.check(changed, requirement: glide) }

        let more = try app("1.0.1", in: "more")
        try Data("x".utf8).write(to: more.appendingPathComponent("Contents/Resources/more"))
        #expect(throws: (any Error).self) { try UpdateSignature.check(more, requirement: glide) }

        let renamed = try app("1.0.1", in: "renamed")
        let info = renamed.appendingPathComponent("Contents/Info.plist")
        try Data(String(decoding: Data(contentsOf: info), as: UTF8.self).replacingOccurrences(of: "1.0.1", with: "9.9.9").utf8).write(to: info)
        #expect(throws: (any Error).self) { try UpdateSignature.check(renamed, requirement: glide) }
    }

    @Test func aSignatureSurvivesTheDownload() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let a = try app("1.0.1", in: "made")
        let zip = dir.appendingPathComponent("Glide.zip"), out = dir.appendingPathComponent("out")
        // As tools/release.sh packs it, and as an update unpacks it.
        #expect(Instance.run("/usr/bin/ditto", ["-c", "-k", "--norsrc", "--noextattr", "--keepParent", a.path, zip.path]).status == 0)
        #expect(UpdateZip.problem(try Data(contentsOf: zip)) == nil)
        #expect(Instance.run("/usr/bin/ditto", ["-x", "-k", zip.path, out.path]).status == 0)
        try UpdateSignature.check(out.appendingPathComponent("Glide.app"), requirement: requirement("identifier \"dev.example.glide-test\""))
    }

    @Test func theOldAppIsKnownAsWhole() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let glide = try requirement("identifier \"dev.example.glide-test\"")
        let old = try app("1.0.0", in: "old")
        // The Finder writes such things; an app with them still runs.
        #expect(Instance.run("/usr/bin/xattr", ["-w", "dev.example.note", "x", old.path]).status == 0)
        #expect(UpdateSignature.isWhole(old, requirement: glide))
        #expect(!UpdateSignature.isWhole(old, requirement: try requirement("identifier \"dev.example.other\"")))
        try Data("another key\n".utf8).write(to: old.appendingPathComponent("Contents/Resources/update-keys.txt"))
        #expect(!UpdateSignature.isWhole(old, requirement: glide))
        #expect(!UpdateSignature.isWhole(dir.appendingPathComponent("nothing.app"), requirement: glide))
    }

    @Test func theAppAndItsFolderChangePlaces() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let installed = try app("1.0.0", in: "Applications")
        let folder = UpdateFolder(app: installed)
        try folder.make()
        #expect(Instance.run("/bin/chmod", ["-R", "-N", folder.url.path]).status == 0)
        try FileManager.default.moveItem(at: app("1.0.1", in: "new"), to: folder.other)
        let (oldID, newID) = (UpdateFolder.id(installed), UpdateFolder.id(folder.other))
        try folder.exchange()
        #expect(UpdateSignature.version(of: installed) == "1.0.1" && UpdateSignature.version(of: folder.other) == "1.0.0")
        #expect(UpdateFolder.id(installed) == newID && UpdateFolder.id(folder.other) == oldID && oldID != newID)
        let glide = try requirement("identifier \"dev.example.glide-test\"")
        for a in [installed, folder.other] { try UpdateSignature.check(a, requirement: glide) }
        try folder.exchange()
        #expect(UpdateSignature.version(of: installed) == "1.0.0")
        try folder.clear()
        #expect(!folder.exists)
    }

    @MainActor @Test func onlyAReleasedAppUpdatesItself() {
        // The tests run from no app at all.
        #expect(!AppUpdates.shared.by.isGlide)
        #expect(AppUpdates.shared.card.daily == nil && AppUpdates.shared.fromViewers == nil)
        let item = NSMenuItem()
        AppUpdates.shared.configure(item)
        #expect((item.representedObject as? UpdateChoice) == .showUpdates)
        #expect(!AppUpdates.mustWait && !AppUpdates.isOn && !AppUpdates.shared.keys.isComplete)
    }

    @Test func downloadsAreHttpsOnly() {
        for url in ["http://github.com/x", "file:///etc/hosts", "", "ftp://github.com/x"] {
            #expect(throws: (any Error).self) { try UpdateFetch.get(url, max: 10) { _ in true } }
        }
    }

    @Test func keysOutOfUseAreInThePreferences() throws {
        // Always the same name: macOS writes an empty file for it some seconds later, whoever deletes it here.
        let app = "dev.example.glide-test", p = UpdatePreferences(app: app)
        #expect(UpdatePreferences().app.hasSuffix(".bare"))  // not the installed Glide’s
        func clear() {
            CFPreferencesSetValue(UpdatePreferences.key as CFString, nil, app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
            CFPreferencesSynchronize(app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
        }
        clear()
        defer { clear() }
        #expect(try p.read() == [])
        try p.add(["a+/="])
        try p.add(["a+/=", "b"])
        try p.add([])
        #expect(try p.read() == ["a+/=", "b"])
        // Something else under this name: nothing is known, and the next key makes it right.
        CFPreferencesSetValue(UpdatePreferences.key as CFString, "x" as CFString, app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
        #expect(try p.read() == [])
        try p.add(["b"])
        #expect(try p.read() == ["b"])
        // What is a key in it still counts.
        CFPreferencesSetValue(UpdatePreferences.key as CFString, ["b", 1] as [Any] as CFArray, app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
        #expect(try p.read() == ["b"])
    }

    @Test func healthIsAnswered() throws {
        let reply = try #require(Instance.handle("health", showSetup: {}, quit: { _ in }))
        let s = try #require(UpdateStanding(reply: reply))
        #expect(s.version == GlideVersion.version)
    }

    @Test func theHelperTakesOnlyAnUpdatesFolder() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        #expect(UpdateHelper.main([]) == 2)
        #expect(UpdateHelper.main([dir.path, "x"]) == 2)
        #expect(UpdateHelper.main([dir.path, "0"]) == 1)
    }

    /// The banner takes no room while there is nothing to say, and has some when there is.
    @MainActor @Test func theBannerTakesRoomOnlyWithNews() {
        let card = UpdateCard(state: UpdateShown(title: "Glide 1.0.0"))
        func height(_ b: UpdateShown?) -> CGFloat {
            let v = NSHostingView(rootView: UpdateBanner(model: UpdatesModel(card: card, banner: b)))
            v.layoutSubtreeIfNeeded()
            return v.fittingSize.height
        }
        #expect(height(nil) == 0)
        #expect(height(UpdateShown(title: "Glide 1.0.1 is here", text: "New", buttons: [.init(.install, "Update")], close: .later)) > 20)
    }
}
