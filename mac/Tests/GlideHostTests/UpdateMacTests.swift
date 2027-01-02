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

    /// `paired` in docs/update-vectors.json.
    private struct Vectors: Decodable {
        struct Signer: Decodable { let ed25519: Data, mldsa65: Data }
        struct List: Decodable { let name: String, data: Data }
        struct Paired: Decodable { let signers: [String: Signer], cases: [List], key_files: [List] }
        let paired: Paired
        func list(_ name: String) throws -> Data { try #require(paired.cases.first { $0.name == name }).data }
        func keyFile(_ name: String) throws -> Data { try #require(paired.key_files.first { $0.name == name }).data }
    }
    private static let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    private func vectors() throws -> Vectors { try JSONDecoder().decode(Vectors.self, from: Data(contentsOf: Self.root.appendingPathComponent("docs/update-vectors.json"))) }

    @Test func shippedPairsMatchProofsAndRecord() throws {
        func file(_ name: String) throws -> Data { try Data(contentsOf: Self.root.appendingPathComponent("packaging/\(name).txt")) }
        let keys = AppUpdates.read(try file("update-keys"))
        try #require(keys.isComplete, "packaging/update-keys.txt needs two complete Ed25519 and ML-DSA-65 pairs")
        let rows = String(decoding: try file("update-key-sets"), as: UTF8.self).split(whereSeparator: \.isNewline)
            .map { $0.prefix { $0 != "#" }.split(separator: " ").map(String.init) }.filter { !$0.isEmpty }
        try #require(rows.count >= 2 && rows.allSatisfy { $0.count == 6 })
        let last = try #require(rows.last)
        #expect(last[0] == keys.listName && Updater.latest(keys).hasSuffix("/" + last[0]))
        let proofs = String(decoding: try file("update-keys-check"), as: UTF8.self).split(whereSeparator: \.isNewline)
        try #require(proofs.count == 2)
        for (i, k) in keys.entries.enumerated() {
            let column = 2 + 2 * i
            #expect(k.name == ["current", "spare"][i] && rows[0][column] == rows[1][column])
            let ml = try #require(Data(base64Encoded: k.mldsa65))
            let hash = SHA256.hash(data: ml).map { String(format: "%02x", $0) }.joined()
            #expect(last[column] == k.ed25519 && last[column + 1] == hash)
            let fields = proofs[i].split(separator: " ").map(String.init)
            try #require(fields.count == 2 && fields[0] == k.ed25519)
            let ed = try #require(Data(base64Encoded: k.ed25519)), sig = try #require(Data(base64Encoded: fields[1]))
            #expect(GlideMLDSA65.verify(publicKey: ml, message: ed, context: Data("glide-update-pair-v1".utf8), signature: sig))
        }
    }

    @Test func incompleteKeysDisableUpdates() throws {
        let v = try vectors()
        for f in [nil, try v.keyFile("two fields"), try v.keyFile("only the first converted"), try v.keyFile("short ML-DSA")] {
            #expect(AppUpdates.read(f).count == 0)
        }
    }

    @Test func aListHasAMinute() {
        #expect(UpdateFetch.seconds(UpdateKeys(pairs: Data()).maxBytes) == 60)
        #expect(UpdateList.maxInner == 64 * 1024 && UpdateList.maxBytes == 69973)
        #expect(UpdateFetch.seconds(UpdateList.maxBytes + 1) == 30 * 60)
    }

    private final class Second: UpdateSecond, @unchecked Sendable {
        var keys: [String]? = []
        func read() throws -> [String] { guard let keys else { throw CocoaError(.fileReadNoPermission) }; return keys }
        func add(_ new: [String]) throws { keys = try read() + new }
    }

    @Test func viewerUpdatesTurnedOffWhileGlideQuits() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let v = try vectors(), pairs = UpdateKeys(pairs: try v.keyFile("two pairs"))
        let folder = UpdateFolder(app: dir.appendingPathComponent("Glide.app"))
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let store = UpdateStore(file: dir.appendingPathComponent("updates.json"), second: Second())
        let text = try v.list("current key")
        let keys = pairs
        try folder.make()
        try folder.keep(list: text)
        var m = UpdateMemory()
        try store.save(m)
        func check() throws {
            let job = try #require(folder.job)
            _ = try UpdateHelper.checkedList(folder, job: job, keys: keys, store: store, running: "1.1.1", now: 1_800_000_000)
        }
        var job = UpdateJob(from: "1.1.1", to: "1.2.0", app: folder.app.path, before: UpdateStanding(), by: "Laptop")
        try folder.note(job)
        try check()
        m.fromViewers = false
        try store.save(m)
        let refusal = UpdateFailure(.refused, "paired computers may no longer update Glide here")
        #expect(throws: refusal) { try check() }
        #expect(refusal.localizedDescription == refusal.why)
        job.by = nil // Local and older job files omit the field.
        try folder.note(job)
        try check()
    }

    @Test func theHelperReadsTheSettingsAgain() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let v = try vectors(), keys = UpdateKeys(pairs: try v.keyFile("two pairs")), glide = try requirement("identifier \"dev.example.glide-test\"")
        let folder = UpdateFolder(app: try app("1.1.1", in: "Applications"))
        try folder.make()
        try FileManager.default.moveItem(at: app("1.2.0", in: "new"), to: folder.other)
        try folder.keep(list: v.list("current key"))
        let second = Second(), file = dir.appendingPathComponent("updates.json"), store = UpdateStore(file: file, second: second), now: UInt64 = 1_800_000_000
        func check(_ keys: UpdateKeys, _ version: String = "1.2.0") throws {
            let job = UpdateJob(from: "1.1.1", to: version, app: folder.app.path, before: UpdateStanding(), by: nil)
            try UpdateHelper.check(folder.other, folder, job: job, keys: keys, requirement: glide, store: store, running: "1.1.1", now: now)
        }
        var m = UpdateMemory()
        _ = try m.take(v.list("current key"), keys: keys, running: "1.1.1", now: now)
        try store.save(m)
        try check(keys)
        #expect(throws: UpdateFolder.Problem.self) { try check(keys, "1.2.1") }
        let staged = folder.url.appendingPathComponent("list.txt")
        try v.list("old file alone").write(to: staged)
        #expect(throws: UpdateFolder.Problem.self) { try check(keys) }
        try v.list("current key").write(to: staged)

        let first = keys.names[0]
        m.seen[first]?.number += 1
        try store.save(m)
        #expect(throws: UpdateFolder.Problem.self) { try check(keys) }
        m.seen[first]?.number -= 1
        try store.save(m)
        second.keys = [first]
        #expect(throws: UpdateFolder.Problem.self) { try check(keys) }
        second.keys = nil
        #expect(throws: UpdateFolder.Problem.self) { try check(keys) }
        second.keys = []
        try check(keys)
        // The app has to be the one in the list, too.
        try FileManager.default.removeItem(at: folder.other)
        try FileManager.default.moveItem(at: app("1.2.1", in: "newer"), to: folder.other)
        #expect(throws: UpdateFolder.Problem.self) { try check(keys) }
    }

    @Test func theCommandSaysWhatAListIsWorth() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let v = try vectors(), pairs = UpdateKeys(pairs: try v.keyFile("two pairs")), now: UInt64 = 1_800_000_000
        let a = try #require(v.paired.signers["A"]), file = dir.appendingPathComponent("list.txt")
        func said(_ keys: UpdateKeys, _ list: Data?) throws -> (NSDictionary, Bool) {
            if let list { try list.write(to: file) } else { try? FileManager.default.removeItem(at: file) }
            let r = UpdateListCheck.report(keys, file.path, running: "1.1.1", now: now)
            #expect(!r.json.contains("\n"))
            return (try #require(try JSONSerialization.jsonObject(with: Data(r.json.utf8)) as? NSDictionary), r.good)
        }
        let (good, fine) = try said(pairs, try v.list("current key"))
        let first = try #require((good["keys"] as? [NSDictionary])?.first)
        #expect(fine && good["file"] as? String == "glide-update-2.txt" && (good["keys"] as? [Any])?.count == 2)
        #expect(first["ed25519"] as? String == a.ed25519.base64EncodedString() && first["mldsa65"] as? String == a.mldsa65.base64EncodedString())
        #expect(first["name"] as? String == pairs.entries.first?.name && first.count == 3)
        #expect(good["result"] as? String == "newer" && good["version"] as? String == "1.2.0" && good["signer"] as? String == a.ed25519.base64EncodedString())
        for (list, says) in [(try v.list("old file alone"), "format"), (try v.list("other partner"), "signature"), (Data(count: UpdateList.maxBytes + 1), "format"), (nil, "unreadable")] {
            let (bad, fine) = try said(pairs, list)
            #expect(!fine && bad["result"] as? String == says && bad["version"] == nil && bad["signer"] == nil && bad.count == 3)
        }

        // Missing and two-field files both disable the updater.
        let none = UpdateListCheck.report(UpdateKeys(pairs: Data()), nil, running: "1.1.1", now: now)
        #expect(!none.good && none.json == #"{"file":"glide-update-2.txt","keys":[]}"#)
        let one = Data(pairs.entries.map { "\($0.name) \($0.ed25519)\n" }.joined().utf8)
        let old = UpdateListCheck.report(UpdateKeys(pairs: one), nil, running: "1.1.1", now: now)
        #expect(!old.good && old.json == none.json)

        // These tests run from no app, so there are no keys.
        #expect(UpdateListCheck.main([]) == 1)
        #expect(UpdateListCheck.main([file.path, "x"]) == 2)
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

    @Test func updateWithoutTheSigningCheck() throws {
        let reply = #"health {"accessibility":false,"allow":true,"key":"aa","login":false,"paired":2,"port":7421,"screenRecording":false,"version":"1.1.1"}"#
        var now = try #require(UpdateStanding(reply: reply))
        #expect(!now.checksSigningKeys)
        let saved = #"{"phase":"proving","from":"1.1.0","to":"1.1.1","app":"Glide.app","before":{"allow":true,"key":"aa","paired":2,"port":7421,"hostMLDSA65":"h","viewerMLDSA65":"v"}}"#
        let job = try JSONDecoder().decode(UpdateJob.self, from: Data(saved.utf8))
        #expect(now.wrong(before: job.before, version: job.to) == nil)
        now.port = 0
        #expect(now.wrong(before: job.before, version: job.to)?.contains("listen") == true)
        now.port = 7421
        now.checksSigningKeys = true
        #expect(now.wrong(before: job.before, version: job.to)?.contains("host") == true)
    }

    @Test func updateReopensOnlyUsableSigningKeys() throws {
        let fm = FileManager.default
        defer { try? fm.removeItem(at: dir) }
        let host = dir.appendingPathComponent("host-key"), viewer = dir.appendingPathComponent("viewer-key")
        func snapshot() -> UpdateStanding {
            var s = UpdateStanding()
            s.checkSigners(host: host, viewer: viewer)
            return s
        }
        let empty = snapshot()
        let job = UpdateJob(from: "1.0.0", to: "1.1.0", app: "Glide.app", before: empty, by: nil)
        let saved = try JSONEncoder().encode(job)
        #expect(!String(decoding: saved, as: UTF8.self).contains("MLDSA65"))
        #expect(!empty.reply.contains("MLDSA65"))
        #expect(UpdateStanding(reply: empty.reply)?.checksSigningKeys == true)
        #expect(!fm.fileExists(atPath: dir.path))
        let x = try ViewerIdentity.loadOrCreate(at: viewer).publicKey.rawRepresentation
        #expect(snapshot() == empty)
        #expect(try fm.contentsOfDirectory(atPath: dir.path) == ["viewer-key"])
        let v = try OwnSigningKey.file(beside: viewer, role: .viewer, xPublic: x)
        let one = snapshot()
        #expect(one.viewerMLDSA65 == Data(SHA256.hash(data: v.publicKey)).hex)
        #expect(one.hostMLDSA65 == nil)
        #expect(empty.wrong(before: one, version: "")?.contains("viewer") == true)
        #expect(one.wrong(before: empty, version: "") == nil)
        let h = try ViewerIdentity.loadOrCreate(at: host).publicKey.rawRepresentation
        let own = try OwnSigningKey.file(beside: host, role: .host, xPublic: h)
        let both = snapshot()
        #expect(both.hostMLDSA65 == Data(SHA256.hash(data: own.publicKey)).hex)
        // The updater checks both keys even if the new version turns session proofs off.
        let now = try #require(UpdateStanding(reply: snapshot().reply))
        #expect(now == both)
        #expect(now.wrong(before: both, version: "") == nil)
        #expect(one.wrong(before: both, version: "")?.contains("host") == true)
        #expect(both.wrong(before: one, version: "") == nil)
        let files = try fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
        let path = try #require(files.first { $0.lastPathComponent.hasPrefix("glide-mldsa65-viewer-") })
        try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: path.path)
        #expect(snapshot().viewerMLDSA65 == nil)
        let permissions = try fm.attributesOfItem(atPath: path.path)[.posixPermissions] as? NSNumber
        #expect(permissions?.intValue == 0o644)
        try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: path.path)
        try Data("damaged".utf8).write(to: path)
        let damaged = snapshot()
        #expect(damaged.viewerMLDSA65 == nil)
        #expect(try Data(contentsOf: path) == Data("damaged".utf8))
        #expect(both.wrong(before: damaged, version: "") == nil)
        #expect(damaged.wrong(before: both, version: "")?.contains("viewer") == true)
        try fm.removeItem(at: path)
        _ = try OwnSigningKey.file(beside: viewer, role: .viewer, xPublic: x)
        let changed = snapshot()
        #expect(changed.viewerMLDSA65 != nil)
        #expect(changed.wrong(before: both, version: "")?.contains("viewer") == true)
    }

    @Test func healthIsAnswered() throws {
        let reply = try #require(Instance.handle("health", showSetup: {}, quit: { _ in }))
        let s = try #require(UpdateStanding(reply: reply))
        #expect(s.version == GlideVersion.version)
        #expect(s.checksSigningKeys)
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
