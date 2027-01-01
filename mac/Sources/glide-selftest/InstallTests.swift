import Foundation
import GlideCore

// Mac host install and config persistence: instance roles, installing over a running host
// (HostInstance, used by glide-host Instance.swift) and host.json read-modify-write (ConfigFile).

/// Every role at launch, and the `instance` reply round trip (the bundle's version has a space).
func instanceRoleTests() {
    // Login item / LaunchAgent vs an app opened by hand (Launch Services sets XPC_SERVICE_NAME too).
    check(HostInstance.launchdLabel(xpcServiceName: "io.github.sudobrandino.glide.host") == "io.github.sudobrandino.glide.host", "launchd: login item label")
    check(HostInstance.launchdLabel(xpcServiceName: "com.example.old.glide.host") == "com.example.old.glide.host", "launchd: script LaunchAgent label")
    check(HostInstance.launchdLabel(xpcServiceName: "application.io.github.sudobrandino.glide.host.220495140.220495149") == nil, "launchd: opened from Finder is not a launchd job")
    check(HostInstance.launchdLabel(xpcServiceName: "0") == nil && HostInstance.launchdLabel(xpcServiceName: "") == nil && HostInstance.launchdLabel(xpcServiceName: nil) == nil, "launchd: none")

    print("host instance roles:")
    let me = "/Applications/Glide Host.app", v = "0.3.0 (abc1234)"
    let token = HostInstance.versionToken(v)
    check(!token.contains(" ") && token == "0.3.0+abc1234", "version token has no space (\(token))")
    let r = HostInstance.reply(version: v, agent: true, path: me)
    check(HostInstance.parse(r) == .init(version: token, agent: true, path: me), "instance reply round trip with a commit and a path with spaces")
    check(HostInstance.parse("error unknown command") == nil, "a host before 0.3 parses as unknown")
    check(HostInstance.parse("instance 0.2.0 x /a.app") == nil, "a malformed agent flag is rejected")
    for s in [HostInstance.LiveSessions(host: .none, viewer: false),
              HostInstance.LiveSessions(host: .direct, viewer: false),
              HostInstance.LiveSessions(host: .cloud, viewer: true),
              HostInstance.LiveSessions(hostFiles: true),
              HostInstance.LiveSessions(viewerFiles: true)] {
        let rep = HostInstance.sessionsReply(s)
        check(HostInstance.parseSessions(rep) == s, "sessions reply round trip (\(rep))")
    }
    check(!HostInstance.LiveSessions(host: .none, viewer: false).any && HostInstance.LiveSessions(host: .cloud, viewer: false).any, "LiveSessions.any")
    check(HostInstance.parseSessions("error unknown command") == nil && HostInstance.parseSessions("sessions host=bogus viewer=none") == nil, "unknown or malformed sessions reply rejected")

    func decide(launchd: Bool = false, _ running: HostInstance.Info?, answered: Bool = true, path: String = me) -> HostInstance.Decision {
        HostInstance.decide(launchd: launchd, answered: answered, running: running, version: v, path: path)
    }
    let same = HostInstance.Info(version: token, agent: false, path: me)
    let old = HostInstance.Info(version: "0.2.0", agent: false, path: me)
    check(decide(nil, answered: false) == .primary, "nothing running -> primary")
    check(decide(same) == .showRunning, "opened by hand, same app running -> show its window")
    check(decide(same, path: me + "/") == .showRunning, "same app, path spelled with a trailing slash")
    check(decide(old) == .installer, "opened by hand, old version at the same path (replaced on disk) -> installer")
    check(decide(.init(version: token, agent: false, path: "/Users/you/Downloads/Glide Host.app")) == .installer, "same version, another copy -> installer")
    check(decide(nil) == .installer, "opened by hand, a host too old to say -> installer")
    check(decide(launchd: true, old) == .askHandoff, "login item, host opened by hand -> ask it to hand over")
    check(decide(launchd: true, .init(version: "0.2.0", agent: true, path: me)) == .waitThenExit, "login item, another launchd job -> wait and exit")
    check(decide(launchd: true, nil) == .waitThenExit, "login item, a host too old to say -> wait and exit")
}

/// Installing over a running host ends with exactly one host: the new version.
func installPlanTests() {
    print("host install / takeover:")
    let app = "/Applications/Glide Host.app", dl = "/Users/you/Downloads/Glide Host.app"
    check(HostInstance.installPlan(destination: app, bundlePath: app, otherHostRunning: true) == .restartInPlace,
          "dragged over the running host's app -> restart in place (no copy, no 'already installed' error)")
    check(HostInstance.installPlan(destination: app, bundlePath: app + "/", otherHostRunning: true) == .restartInPlace, "in place, path normalized")
    check(HostInstance.installPlan(destination: app, bundlePath: app, otherHostRunning: false) == .alreadyInstalled, "in place with nothing else running -> nothing to do")
    check(HostInstance.installPlan(destination: app, bundlePath: dl, otherHostRunning: true) == .copy, "a download -> copy over the running host's app")
    check(HostInstance.installPlan(destination: app, bundlePath: dl, otherHostRunning: false) == .copy, "moving itself into Applications -> copy")

    let id = "io.github.sudobrandino.glide.host"
    check(HostInstance.keepsAgent(label: id, program: app + "/Contents/MacOS/glide-host", bundleID: id, installedApp: app),
          "the script's LaunchAgent for the installed copy is kept (it starts the new version)")
    check(!HostInstance.keepsAgent(label: id, program: "/Users/you/Applications/Glide Host.app/Contents/MacOS/glide-host", bundleID: id, installedApp: app),
          "a LaunchAgent starting another copy is removed")
    check(!HostInstance.keepsAgent(label: "com.example.glide.host", program: app + "/Contents/MacOS/glide-host", bundleID: id, installedApp: app),
          "a LaunchAgent under an earlier bundle id is removed")
    check(!HostInstance.keepsAgent(label: id, program: nil, bundleID: id, installedApp: app), "a LaunchAgent without a program is removed")

    // Across the bundle-id change (0.4.x io.github… → dev.brandino…): the old script agent that
    // starts the installed copy moves to the new label instead of disappearing.
    let home = "/Users/you"
    check(HostInstance.isInApplications("/Applications/Glide Host.app", home: home), "Applications: /Applications")
    check(HostInstance.isInApplications("/Applications/Utilities/Glide Host.app", home: home), "Applications: a folder inside /Applications")
    check(HostInstance.isInApplications("/Users/you/Applications/Tools/Glide Host.app", home: home), "Applications: a folder inside ~/Applications")
    check(!HostInstance.isInApplications("/Users/you/Downloads/Glide Host.app", home: home), "Applications: Downloads is not")
    check(!HostInstance.isInApplications("/ApplicationsX/Glide Host.app", home: home) && !HostInstance.isInApplications("/Applications", home: home),
          "Applications: a look-alike folder, or the folder itself, is not")
    check(!HostInstance.isInApplications("/Applications/../tmp/Glide Host.app", home: home), "Applications: .. is resolved first")

    let newID = "dev.brandino.glide.host", bin = app + "/Contents/MacOS/glide-host"
    check(HostInstance.migratesAgent(label: id, program: bin, bundleID: newID, installedApp: app, alreadyKept: false),
          "an earlier release's LaunchAgent for the installed copy moves to the new bundle id")
    check(!HostInstance.migratesAgent(label: id, program: bin, bundleID: newID, installedApp: app, alreadyKept: true),
          "not when the new bundle id already has its own LaunchAgent")
    check(!HostInstance.migratesAgent(label: id, program: "/Users/you/Downloads/Glide Host.app/Contents/MacOS/glide-host", bundleID: newID, installedApp: app, alreadyKept: false),
          "not one that starts another copy")
    check(!HostInstance.migratesAgent(label: "com.example.glide.host", program: bin, bundleID: newID, installedApp: app, alreadyKept: false),
          "not a developer build's label (only known earlier bundle ids)")
    check(!HostInstance.migratesAgent(label: newID, program: bin, bundleID: newID, installedApp: app, alreadyKept: false), "not this app's own label")
    let printed = "gui/501/dev.brandino.glide.host = {\n\tactive count = 1\n\tpath = /Users/you/Library/LaunchAgents/dev.brandino.glide.host.plist\n\ttype = LaunchAgent\n}"
    check(HostInstance.launchctlPath(printed) == "/Users/you/Library/LaunchAgents/dev.brandino.glide.host.plist", "launchctl print: the job's plist path")
    check(HostInstance.launchctlPath("gui/501/x = {\n\tstate = running\n}") == nil, "launchctl print without a path (a login item from the app bundle)")

    let v = "0.3.0 (abc1234)", token = HostInstance.versionToken(v)
    let old = HostInstance.Seen.host(.init(version: "0.2.0", agent: true, path: app))
    let new = HostInstance.Seen.host(.init(version: token, agent: true, path: app))
    /// Runs the takeover over a timeline of (seconds, what the socket shows); returns the steps
    /// that aren't `wait`, up to the first final one.
    func run(launchd: Bool, oldGone: Bool = false, _ timeline: [(Double, HostInstance.Seen)]) -> [HostInstance.Step] {
        var t = HostInstance.Takeover(version: v, installedPath: app, launchdStartsIt: launchd, oldHostGone: oldGone)
        var out: [HostInstance.Step] = []
        for (at, seen) in timeline {
            let s = t.step(seen, at: at)
            if s != .wait { out.append(s) }
            if s != .wait && s != .forceQuit { break }
        }
        return out
    }
    check(run(launchd: false, [(0, old), (0.25, old), (0.5, .nothing)]) == [.openNew],
          "host opened by hand quits, nothing restarts it -> open this copy")
    check(run(launchd: true, [(0, old), (0.25, .nothing), (1, .nothing), (1.5, new)]) == [.showNew],
          "login item quits, launchd restarts the new binary -> show its window (no second host)")
    check(run(launchd: true, [(0, old), (0.25, .nothing), (7.0, .nothing), (7.5, .nothing)]) == [.openNew],
          "launchd doesn't restart it within the grace -> open this copy (a later launchd start takes over by handoff)")
    check(run(launchd: false, [(0, .host(nil)), (2, .host(nil)), (4, .host(nil)), (4.25, .nothing)]) == [.forceQuit, .openNew],
          "a host too old for 'quit' is terminated, then this copy opens")
    check(run(launchd: false, [(0, old), (4, old), (6, old), (8.5, old)]) == [.forceQuit, .fail],
          "an old host that won't die -> fail (it keeps running, error shown)")
    check(run(launchd: true, [(0, old), (0.25, .nothing), (3, old), (3.25, .nothing), (7.5, .nothing), (8, new)]) == [.showNew],
          "the gone-timer restarts if a host shows up again")
    check(run(launchd: false, [(0, .host(.init(version: token, agent: false, path: "/Users/you/Glide Host.app"))), (4, .host(.init(version: token, agent: false, path: "/Users/you/Glide Host.app")))]) == [.forceQuit],
          "the same version from another path is not the new host")
    check(run(launchd: true, [(0, old), (0.25, .nothing), (4.5, .host(nil)), (4.6, new)]) == [.showNew],
          "a host answering before it can say what it is (after the old one went) is not terminated")
    check(run(launchd: true, [(0, old), (0.25, .nothing), (1, old), (5, old), (9.1, old)]) == [.fail],
          "another host that starts after the old one went -> fail, never terminated (launchd would restart it)")
    check(run(launchd: true, oldGone: true, [(0, .nothing), (2, new)]) == [.showNew],
          "copy install: launchd starts the kept LaunchAgent's new version -> show its window")
    check(run(launchd: false, oldGone: true, [(0, .nothing)]) == [.openNew],
          "copy install, nothing starts it -> open the copy")
    check(run(launchd: true, oldGone: true, [(0, .host(nil)), (5, .host(nil)), (8, .host(nil))]) == [.fail],
          "copy install: an unknown host that stays -> fail, not terminated")
}

/// host.json read-modify-write never replaces a file it can't decode (review finding 2).
func configFileTests() throws {
    print("config file (host.json) read-modify-write:")
    struct Viewer: Codable, Equatable { var name: String }
    struct Config: Codable, Equatable {
        var connect: String?
        var listen: Bool?
        var pairedViewers: [Viewer]?
    }
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-config-\(getpid())", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let url = dir.appendingPathComponent("host.json")

    // The reproduction: "listen" is a string, and a viewer is paired.
    let bad = #"{"listen": "false", "pairedViewers": [{"name": "Gaming PC"}]}"#
    try Data(bad.utf8).write(to: url)
    var threw: ConfigFile.Failure?
    do { try ConfigFile.update(url, defaults: { Config() }) { $0.connect = "192.168.50.9" } } catch let e as ConfigFile.Failure { threw = e }
    check(threw.map { if case .undecodable = $0 { return true } else { return false } } ?? false, "undecodable file -> update throws")
    check(threw?.description.contains("listen") == true, "the error names the bad key (\(threw?.description ?? "-"))")
    check(String(decoding: try Data(contentsOf: url), as: UTF8.self) == bad, "undecodable file left byte for byte (paired viewer kept)")
    check(try FileManager.default.contentsOfDirectory(atPath: dir.path).allSatisfy { !$0.hasPrefix(".host.json.") && !$0.hasSuffix(".tmp") }, "no temporary file left behind")

    try Data("not json".utf8).write(to: url)
    check((try? ConfigFile.update(url, defaults: { Config() }) { $0.connect = "x" }) == nil, "invalid JSON -> refused")
    try Data().write(to: url)
    check((try? ConfigFile.update(url, defaults: { Config() }) { $0.connect = "x" }) == nil, "empty file -> refused")

    try FileManager.default.removeItem(at: url)
    check((try ConfigFile.read(Config.self, from: url)) == nil, "missing file reads as nil")
    let created = try ConfigFile.update(url, defaults: { Config() }) { $0.connect = "pc" }
    let reread = try ConfigFile.read(Config.self, from: url)
    check(created == Config(connect: "pc") && reread == created, "missing file -> created from defaults")
    let mode = (try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? NSNumber)?.intValue
    check(mode == 0o600, "written with mode 0600 (\(String(mode ?? 0, radix: 8)))")

    try Data(#"{"listen": false, "pairedViewers": [{"name": "Gaming PC"}], "futureKey": 1}"#.utf8).write(to: url)
    let changed = try ConfigFile.update(url, defaults: { Config() }) { $0.connect = "192.168.50.9" }
    check(changed == Config(connect: "192.168.50.9", listen: false, pairedViewers: [Viewer(name: "Gaming PC")]),
          "valid file -> only the changed key differs, paired viewers kept")

    let sub = dir.appendingPathComponent("folder.json", isDirectory: true)
    try FileManager.default.createDirectory(at: sub, withIntermediateDirectories: true)
    check((try? ConfigFile.update(sub, defaults: { Config() }) { $0.connect = "x" }) == nil, "a folder in the file's place -> refused")
    try FileManager.default.removeItem(at: sub)

    try configUnknownKeyTests(dir)
    try configNullKeyTests(dir)
    try configModeTests(dir)
    try configPrivacyTests(dir)
    try configLockTests(dir)
}

/// A key the config knows that is `null` in the file is not "unknown": a later change to it is written.
private func configNullKeyTests(_ dir: URL) throws {
    print("config file: null known keys:")
    let host = dir.appendingPathComponent("host-null.json")
    try Data(#"{"connect": null, "listen": true, "future": 1}"#.utf8).write(to: host)
    try ConfigFile.update(host, defaults: { HostConfig() }) { $0.connect = "pc" }
    var h = try JSONSerialization.jsonObject(with: try Data(contentsOf: host)) as? [String: Any] ?? [:]
    check(h["connect"] as? String == "pc" && h["future"] as? Int == 1, "host.json: {connect: null} then connect = pc writes pc (\(h["connect"] ?? "-"))")
    try ConfigFile.update(host, defaults: { HostConfig() }) { $0.listen = nil }
    h = try JSONSerialization.jsonObject(with: try Data(contentsOf: host)) as? [String: Any] ?? [:]
    check(h["listen"] == nil && h["connect"] as? String == "pc", "host.json: a known key set to nil is removed")
    // A type without ConfigKeys: the change still wins over the stale null.
    struct Plain: Codable { var connect: String?; var listen: Bool? }
    let plain = dir.appendingPathComponent("plain-null.json")
    try Data(#"{"connect": null, "listen": true}"#.utf8).write(to: plain)
    try ConfigFile.update(plain, defaults: { Plain() }) { $0.connect = "pc" }
    let p = try ConfigFile.read(Plain.self, from: plain)
    check(p?.connect == "pc" && p?.listen == true, "any config: {connect: null} then connect = pc writes pc")
    let fields = Set(Mirror(reflecting: HostConfig()).children.compactMap(\.label))
    check(fields == HostConfig.knownKeys, "HostConfig.knownKeys lists every field (missing: \(fields.subtracting(HostConfig.knownKeys).sorted()))")
    // The bitratePreset property is stored as videoBitrateMbps. Empty wake and identity maps are omitted.
    let key = String(repeating: "ab", count: 32)
    let hash = String(repeating: "cd", count: 32)
    let paired = """
    {"pinnedHosts":{"pc:7420":{"key":"\(key)","name":"Studio","paired":"2026-12-01T00:00:00Z"}},
     "identityKeys":{"\(key)":{"mldsa65":"\(hash)","required":true}}}
    """
    var viewer = try JSONDecoder().decode(ViewerConfig.self, from: Data(paired.utf8))
    viewer.bitratePreset = .highDetail
    viewer.wake = ["pc:7420": PowerCards([])]
    let data = try JSONEncoder().encode(viewer)
    let encoded = try JSONSerialization.jsonObject(with: data) as? [String: Any] ?? [:]
    let keys = Set(encoded.keys)
    check(keys.count == Mirror(reflecting: viewer).children.count, "viewer.json: every stored field is encoded")
    check(keys == ViewerConfig.knownKeys, "ViewerConfig.knownKeys matches viewer.json (difference: \(keys.symmetricDifference(ViewerConfig.knownKeys).sorted()))")
}

/// Folder and files that hold keys and pairings: private, owned by this user, never created
/// through a dangling symlink.
private func configPrivacyTests(_ dir: URL) throws {
    print("config file: folder and file privacy:")
    let fm = FileManager.default
    func mode(_ p: String) -> Int { var st = stat(); return lstat(p, &st) == 0 ? Int(st.st_mode & 0o777) : -1 }
    let folder = dir.appendingPathComponent("private", isDirectory: true)
    try fm.createDirectory(at: folder, withIntermediateDirectories: true)
    chmod(folder.path, 0o755)
    try ConfigFile.secureDirectory(folder)
    check(mode(folder.path) == 0o700, "a 0755 config folder becomes 0700")
    try ConfigFile.secureDirectory(folder.appendingPathComponent("missing"))
    check(true, "a missing folder is fine (created later)")
    let notDir = folder.appendingPathComponent("file")
    try Data().write(to: notDir)
    check((try? ConfigFile.secureDirectory(notDir)) == nil, "a file in the folder's place is refused")
    // Owned by someone else: /var/root's parent can't be used, /usr/bin stands in (root-owned).
    check((try? ConfigFile.secureDirectory(URL(fileURLWithPath: "/usr/bin"))) == nil, "a folder owned by another user is refused")

    let loose = folder.appendingPathComponent("host.json")
    try Data("{}".utf8).write(to: loose)
    chmod(loose.path, 0o644)
    check(ConfigFile.tighten(loose) && mode(loose.path) == 0o600, "a 0644 file an older build wrote becomes 0600")
    check(!ConfigFile.tighten(loose), "a 0600 file is left alone")
    let target = folder.appendingPathComponent("target")
    try Data().write(to: target)
    chmod(target.path, 0o644)
    let link = folder.appendingPathComponent("link")
    try fm.createSymbolicLink(at: link, withDestinationURL: target)
    check(!ConfigFile.tighten(link) && mode(target.path) == 0o644, "tighten never follows a symlink")
    check(!ConfigFile.tighten(folder.appendingPathComponent("nothing")), "a missing file is left alone")

    // A dangling symlink where the key should be: an error, not endless retries.
    let dangling = folder.appendingPathComponent("viewer-key")
    try fm.createSymbolicLink(atPath: dangling.path, withDestinationPath: folder.appendingPathComponent("gone").path)
    check(ConfigFile.entryExists(dangling) && !fm.fileExists(atPath: dangling.path), "entryExists sees a dangling symlink")
    var threw = false
    do { _ = try ViewerIdentity.loadOrCreate(at: dangling) } catch { threw = true }
    check(threw && !fm.fileExists(atPath: folder.appendingPathComponent("gone").path), "a dangling key symlink -> error; nothing created through it")
    check(try !ConfigFile.writeAtomically(Data("k".utf8), to: dangling, replace: false), "a new key is never published over a dangling symlink")
}

/// Keys a newer release wrote survive a change made by this one (a downgrade, or the CLI of
/// another version), and a known key set to nil really goes away.
private func configUnknownKeyTests(_ dir: URL) throws {
    print("config file: unknown keys:")
    struct Config: Codable, Equatable { var connect: String?; var listen: Bool?; var rate: Double? }
    let url = dir.appendingPathComponent("unknown.json")
    let doc = #"{"connect": "pc", "listen": false, "rate": 59.94, "futureKey": 1, "futureBig": 18446744073709551615, "futureNested": {"a": [1, 2.5, "x/y", null, true]}, "futureNull": null}"#
    try Data(doc.utf8).write(to: url)
    try ConfigFile.update(url, defaults: { Config() }) { $0.connect = nil; $0.listen = true }
    let obj = try JSONSerialization.jsonObject(with: try Data(contentsOf: url)) as? [String: Any] ?? [:]
    check((obj["futureKey"] as? NSNumber)?.intValue == 1, "unknown integer key kept")
    check((obj["futureBig"] as? NSNumber)?.uint64Value == UInt64.max, "unknown UInt64 key kept exactly")
    let nested = (obj["futureNested"] as? [String: Any])?["a"] as? [Any]
    check(nested?.count == 5 && (nested?[1] as? NSNumber)?.doubleValue == 2.5 && nested?[2] as? String == "x/y" && nested?[3] is NSNull,
          "unknown nested object kept as it was")
    check(obj.keys.contains("futureNull"), "unknown null key kept")
    check(obj["connect"] == nil, "a known key set to nil is removed, not kept as unknown")
    check((obj["listen"] as? Bool) == true, "the change itself is written")
    let text = String(decoding: try Data(contentsOf: url), as: UTF8.self)
    check(text.contains("59.94") && !text.contains("59.939"), "numbers keep their short form")
    // Changing it again keeps them again (and doesn't duplicate anything).
    try ConfigFile.update(url, defaults: { Config() }) { $0.listen = false }
    let again = try JSONSerialization.jsonObject(with: try Data(contentsOf: url)) as? [String: Any] ?? [:]
    check(Set(again.keys) == ["listen", "rate", "futureKey", "futureBig", "futureNested", "futureNull"], "a second change keeps the same keys (\(again.keys.sorted()))")

    // The real files: host.json and viewer.json.
    let host = dir.appendingPathComponent("host-unknown.json")
    try Data(#"{"connect": "pc", "pairedViewers": [], "future": {"x": 1}}"#.utf8).write(to: host)
    try ConfigFile.update(host, defaults: { HostConfig() }) { $0.listen = false }
    let h = try JSONSerialization.jsonObject(with: try Data(contentsOf: host)) as? [String: Any] ?? [:]
    check(h["future"] != nil && h["connect"] as? String == "pc" && h["listen"] as? Bool == false, "host.json: unknown key kept through a change")
    let viewer = dir.appendingPathComponent("viewer-unknown.json")
    try Data(#"{"connections": [], "pinnedHosts": {}, "videoBitrateMbps": null, "futureViewerKey": "v"}"#.utf8).write(to: viewer)
    try ConfigFile.update(viewer, defaults: { ViewerConfig() }) { $0.startFullScreen = true; $0.bitratePreset = .highDetail }
    let v = try JSONSerialization.jsonObject(with: try Data(contentsOf: viewer)) as? [String: Any] ?? [:]
    check(v["futureViewerKey"] as? String == "v" && v["startFullScreen"] as? Bool == true, "viewer.json: unknown key kept through a change")
    check(v["videoBitrateMbps"] as? Int == BitratePreset.highDetail.rawValue && v["bitratePreset"] == nil,
          "viewer.json: a bitrate change replaces null under the saved key")
}

/// Config and key files are 0600 from the moment they exist, under any umask, and no temporary
/// file is left behind.
private func configModeTests(_ dir: URL) throws {
    print("config file: modes:")
    struct Config: Codable { var n: Int }
    let sub = dir.appendingPathComponent("modes", isDirectory: true)
    try FileManager.default.createDirectory(at: sub, withIntermediateDirectories: true)
    let old = umask(0o022)
    defer { umask(old) }
    let url = sub.appendingPathComponent("host.json")
    func mode(_ u: URL) -> Int { (try? FileManager.default.attributesOfItem(atPath: u.path)[.posixPermissions] as? NSNumber)??.intValue ?? -1 }
    // Watch the folder while writing: every file seen, temporary or final, must be 0600.
    let stop = AtomicFlag()
    var loose: [String] = []
    let watcher = Thread {
        while !stop.isSet {
            for name in (try? FileManager.default.contentsOfDirectory(atPath: sub.path)) ?? [] {
                var st = stat()
                if lstat(sub.appendingPathComponent(name).path, &st) == 0, st.st_size > 0, st.st_mode & 0o077 != 0 { loose.append(name) }
            }
        }
    }
    watcher.start()
    for i in 0..<300 { try ConfigFile.update(url, defaults: { Config(n: 0) }) { $0.n = i } }
    stop.set()
    while !watcher.isFinished { usleep(1000) }
    check(loose.isEmpty, "no config file is ever readable by others while written (\(Set(loose).sorted()))")
    check(mode(url) == 0o600, "host.json is 0600")
    let left = try FileManager.default.contentsOfDirectory(atPath: sub.path).sorted()
    check(left == ["host.json", "host.json.lock"], "no temporary file left behind (\(left))")
    check(mode(sub.appendingPathComponent("host.json.lock")) == 0o600, "the lock file is 0600")

    let key = sub.appendingPathComponent("key")
    check(try ConfigFile.writeAtomically(Data("one".utf8), to: key, replace: false), "a key file is created")
    check(try !ConfigFile.writeAtomically(Data("two".utf8), to: key, replace: false), "an existing key file is never replaced")
    check(String(decoding: try Data(contentsOf: key), as: UTF8.self) == "one" && mode(key) == 0o600, "the first key stays, mode 0600")
}

/// Concurrent read-modify-writes lose nothing: threads in this process and other processes
/// (the app and the CLI both write host.json).
private func configLockTests(_ dir: URL) throws {
    print("config file: locking:")
    let url = dir.appendingPathComponent("counter.json")
    try ConfigFile.write(LockCounter(), to: url)
    let threads = 8, perThread = 40
    DispatchQueue.concurrentPerform(iterations: threads) { t in
        for _ in 0..<perThread { _ = try? ConfigFile.update(url, defaults: { LockCounter() }) { $0.count += 1; $0.marks.append("t\(t)") } }
    }
    var c = try ConfigFile.read(LockCounter.self, from: url)
    check(c?.count == threads * perThread && c?.marks.count == threads * perThread, "threads: \(threads * perThread) updates, none lost (\(c?.count ?? -1))")

    let procs = 4, perProc = 25
    let me = URL(fileURLWithPath: CommandLine.arguments[0])
    var running: [Process] = []
    for p in 0..<procs {
        let pr = Process()
        pr.executableURL = me
        pr.arguments = ["--config-lock-worker", url.path, "\(perProc)", "p\(p)"]
        try pr.run()
        running.append(pr)
    }
    // This process writes at the same time.
    for _ in 0..<perProc { try ConfigFile.update(url, defaults: { LockCounter() }) { $0.count += 1; $0.marks.append("main") } }
    running.forEach { $0.waitUntilExit() }
    check(running.allSatisfy { $0.terminationStatus == 0 }, "worker processes finished")
    c = try ConfigFile.read(LockCounter.self, from: url)
    let want = threads * perThread + (procs + 1) * perProc
    check(c?.count == want && c?.marks.count == want, "processes: \((procs + 1) * perProc) more updates from \(procs + 1) processes, none lost (\(c?.count ?? -1) of \(want))")
}

struct LockCounter: Codable { var count = 0; var marks: [String] = [] }

/// `glide-selftest --config-lock-worker FILE N TAG`: N locked increments (configLockTests).
func runConfigLockWorker(_ args: [String]) -> Never {
    guard args.count == 3, let n = Int(args[1]) else { exit(2) }
    let url = URL(fileURLWithPath: args[0])
    for _ in 0..<n {
        do { try ConfigFile.update(url, defaults: { LockCounter() }) { $0.count += 1; $0.marks.append(args[2]) } } catch { print("worker: \(error)"); exit(1) }
    }
    exit(0)
}

final class AtomicFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false
    var isSet: Bool { lock.lock(); defer { lock.unlock() }; return value }
    func set() { lock.lock(); value = true; lock.unlock() }
}
