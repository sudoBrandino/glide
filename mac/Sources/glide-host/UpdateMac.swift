import AppKit
import GlideCore
import Security

// Updating Glide on this Mac (docs/design/UPDATES.md): what the update needs of macOS, and the
// helper that exchanges the app. The decisions are in GlideCore (Updater, UpdateFolder, UpdateFinish).

/// Signatures: an app is taken for Glide only if it satisfies what this running app requires of
/// itself (same certificate, same identifier). macOS keeps the privacy permissions by the same rule.
enum UpdateSignature {
    /// This app's designated requirement.
    static let own: SecRequirement? = {
        var code: SecCode?, still: SecStaticCode?, r: SecRequirement?
        guard SecCodeCopySelf([], &code) == errSecSuccess, let code, SecCodeCopyStaticCode(code, [], &still) == errSecSuccess, let still,
              SecCodeCopyDesignatedRequirement(still, [], &r) == errSecSuccess else { return nil }
        return r
    }()

    /// It names a certificate. A build of one's own (signed ad hoc) names only itself, and no other
    /// version can ever satisfy that.
    static var isStable: Bool {
        guard let own else { return false }
        var s: CFString?
        guard SecRequirementCopyString(own, [], &s) == errSecSuccess, let text = s as String? else { return false }
        return text.contains("certificate") && !text.contains("cdhash")
    }

    /// Whole, unchanged, and signed as `requirement` says: every file of it, for every kind of Mac.
    static func check(_ app: URL, requirement: SecRequirement, flags: SecCSFlags = SecCSFlags(rawValue: kSecCSCheckAllArchitectures | kSecCSCheckNestedCode | kSecCSStrictValidate | kSecCSRestrictSymlinks)) throws {
        var code: SecStaticCode?
        guard SecStaticCodeCreateWithPath(app as CFURL, [], &code) == errSecSuccess, let code else { throw UpdateFolder.Problem("the new app can’t be read") }
        let r = SecStaticCodeCheckValidity(code, flags, requirement)
        guard r == errSecSuccess else {
            throw UpdateFolder.Problem("the new app isn’t signed like this one (\(SecCopyErrorMessageString(r, nil) as String? ?? "error \(r)"))")
        }
    }

    /// The old app, as it was: it may have been moved in by hand, with what the Finder adds to an app.
    static func isWhole(_ app: URL, requirement: SecRequirement) -> Bool {
        (try? check(app, requirement: requirement, flags: SecCSFlags(rawValue: kSecCSCheckNestedCode))) != nil
    }

    /// The version in its Info.plist, read afresh.
    static func version(of app: URL) -> String? {
        (NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist")) as? [String: Any])?["CFBundleShortVersionString"] as? String
    }
}

/// The second place for keys that are out of use: this app's preferences.
struct UpdatePreferences: UpdateSecond {
    static let key = "WithdrawnUpdateKeys"
    /// Whose preferences. A bare binary (tests, `swift build`) stays away from those of the installed Glide.
    var app = Instance.isAppBundle ? Instance.bundleID : "\(Instance.bundleID).bare"
    private struct Problem: LocalizedError { var errorDescription: String? { "macOS can’t read or save Glide’s preferences" } }

    // By name, for this user on every Mac: not what an organization or another program set.
    private func value() -> CFPropertyList? {
        CFPreferencesCopyValue(Self.key as CFString, app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
    }

    private func synchronize() throws {
        guard CFPreferencesSynchronize(app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost) else { throw Problem() }
    }

    func read() throws -> [String] {
        try synchronize()
        guard let v = value() else { return [] }
        let all = v as? [Any], keys = (all ?? []).compactMap { $0 as? String }
        // Nothing that Glide wrote: as with a settings file that is broken.
        if keys.count != all?.count { updateLog("update: the list of old keys in the preferences is broken") }
        return keys
    }

    func add(_ keys: [String]) throws {
        let had = try read(), new = keys.filter { !had.contains($0) }
        if new.isEmpty { return }
        CFPreferencesSetValue(Self.key as CFString, (had + new) as CFArray, app as CFString, kCFPreferencesCurrentUser, kCFPreferencesAnyHost)
        try synchronize()
    }
}

/// Downloads. They say nothing about this Mac or its user: no cookies, no cache, no language, and
/// `Glide` as the only name.
final class UpdateFetch: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private let max: Int, progress: (Int) -> Bool
    private let done = DispatchSemaphore(value: 0)
    private var data = Data()
    private var problem: String?
    private var hops = 0

    private init(max: Int, progress: @escaping (Int) -> Bool) { self.max = max; self.progress = progress }

    /// The time for all of it, however slowly it comes: a list, or an app.
    static func seconds(_ max: Int) -> TimeInterval { max <= UpdateList.maxBytes ? 60 : 30 * 60 }

    /// The whole answer. Blocks; never on the main thread.
    static func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data {
        guard let u = URL(string: url), u.scheme == "https" else { throw UpdateFolder.Problem("not an https address") }
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.urlCredentialStorage = nil
        c.requestCachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        c.httpAdditionalHeaders = ["User-Agent": "Glide", "Accept-Language": "en"]
        c.timeoutIntervalForRequest = 30
        c.timeoutIntervalForResource = seconds(max)
        let f = UpdateFetch(max: max, progress: progress)
        let s = URLSession(configuration: c, delegate: f, delegateQueue: nil)
        defer { s.invalidateAndCancel() }
        s.dataTask(with: u).resume()
        f.done.wait()
        if let p = f.problem { throw UpdateFolder.Problem(p) }
        return f.data
    }

    func urlSession(_: URLSession, task: URLSessionTask, willPerformHTTPRedirection _: HTTPURLResponse, newRequest: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        hops += 1
        guard newRequest.url?.scheme == "https", hops <= 5 else {
            problem = "GitHub sent us to an address that isn’t used"
            task.cancel()
            return completionHandler(nil)
        }
        completionHandler(newRequest)
    }

    func urlSession(_: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse, completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        if status == 200, response.expectedContentLength <= Int64(max) { return completionHandler(.allow) }
        problem = problem ?? (status == 404 ? "GitHub has no such file" : status == 200 ? "the file is larger than it should be" : "GitHub answered with error \(status)")
        completionHandler(.cancel)
    }

    func urlSession(_: URLSession, dataTask: URLSessionDataTask, didReceive d: Data) {
        guard problem == nil else { return }
        if data.count + d.count > max { problem = "the file is larger than it should be" } else {
            data.append(d)
            if !progress(data.count) { problem = "cancelled" }
        }
        if problem != nil { dataTask.cancel() }
    }

    func urlSession(_: URLSession, task _: URLSessionTask, didCompleteWithError error: Error?) {
        if let error, problem == nil { problem = error.localizedDescription }
        done.signal()
    }
}

/// `Glide --finish-update FOLDER PID`: the helper, the version that ran until now. It ends Glide,
/// exchanges the app, starts the new one and makes it prove itself, or puts the old one back. launchd
/// or `open` starts the app, never the helper itself, so macOS sees Glide and not a child of something.
final class UpdateHelper: UpdateHands {
    static let flag = "--finish-update"

    private let app: URL
    private let program: String
    /// The Glide that asked. 0: none.
    private let pid: pid_t
    // Read at the start, from the version that runs now: later another app is in its place.
    private let keys: UpdateKeys
    private let requirement: SecRequirement
    /// install.sh's LaunchAgent that starts the app.
    private let agent: Instance.ScriptAgent?

    private init(app: URL, pid: pid_t, keys: UpdateKeys, requirement: SecRequirement) {
        self.app = app; self.pid = pid; self.keys = keys; self.requirement = requirement
        program = app.appendingPathComponent("Contents/MacOS/\(GlideAppBundle.executable)").path
        agent = Instance.scriptAgents().first { a in a.label == Instance.bundleID && a.program.map { GlideAppBundle.startsApp(program: $0, app: app.path) } == true }
    }

    /// Starts the helper from `bundle` (this app, or the old one in the folder).
    static func start(from bundle: URL, _ folder: UpdateFolder, pid: pid_t) throws -> Process {
        let p = Process()
        p.executableURL = bundle.appendingPathComponent("Contents/MacOS/\(GlideAppBundle.executable)")
        p.arguments = [flag, folder.url.path, "\(pid)"]
        var env = ProcessInfo.processInfo.environment
        env["XPC_SERVICE_NAME"] = nil  // it isn't launchd's job
        p.environment = env
        p.currentDirectoryURL = URL(fileURLWithPath: "/")
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = FileHandle.nullDevice
        p.standardError = FileHandle.nullDevice
        try p.run()
        return p
    }

    static func main(_ args: [String]) -> Int32 {
        guard args.count == 2, let pid = pid_t(args[1]), pid >= 0 else { return 2 }
        Instance.redirectLogIfNeeded()
        guard AppUpdates.isOn else {
            updateLog("update: this Glide doesn’t update itself")
            return 1
        }
        let url = URL(fileURLWithPath: args[0], isDirectory: true)
        // The folder's place doesn't depend on the app's name, which the note has.
        guard let job = UpdateFolder(app: url.deletingLastPathComponent().appendingPathComponent(GlideAppBundle.fileName)).job else {
            updateLog("update: nothing to do")
            return 1
        }
        let app = URL(fileURLWithPath: job.app, isDirectory: true), mine = UpdateFolder(app: app)
        guard HostInstance.samePath(mine.url.path, url.path), [app, mine.other].contains(where: { HostInstance.samePath($0.path, Instance.bundlePath) }),
              let own = UpdateSignature.own else {
            updateLog("update: this isn’t an update’s helper")
            return 1
        }
        guard let lock = mine.lock() else { return 0 }
        defer { close(lock) }
        // launchd ends what is left of a job's group when the job ends.
        _ = setsid()
        // Not known which keys count: then none does, and nothing new is installed.
        let keys = (try? AppUpdates.store.read()).map { AppUpdates.keys.without($0.withdrawn) } ?? UpdateKeys()
        let h = UpdateHelper(app: app, pid: pid, keys: keys, requirement: own)
        do { try UpdateFinish(mine, h) { UpdateSignature.version(of: app) }.run() } catch { updateLog("update: \(error.localizedDescription)"); return 1 }
        return 0
    }

    // MARK: UpdateHands

    func check(_ new: URL, _ folder: UpdateFolder, _ job: UpdateJob) throws { try Self.check(new, folder, job: job, keys: keys, requirement: requirement) }

    func isWhole(_ app: URL) -> Bool { UpdateSignature.isWhole(app, requirement: requirement) }

    static func check(_ new: URL, _ folder: UpdateFolder, job: UpdateJob, keys: UpdateKeys, requirement: SecRequirement, store: UpdateStore = AppUpdates.store,
                      running: String = GlideVersion.version, now: UInt64 = UInt64(Date().timeIntervalSince1970)) throws {
        let list = try checkedList(folder, job: job, keys: keys, store: store, running: running, now: now)
        try UpdateSignature.check(new, requirement: requirement)
        guard UpdateSignature.version(of: new) == list.version else { throw UpdateFolder.Problem("the new app isn’t Glide \(list.version)") }
    }

    static func checkedList(_ folder: UpdateFolder, job: UpdateJob, keys: UpdateKeys, store: UpdateStore, running: String, now: UInt64) throws -> UpdateList {
        // Read again after Glide quits. A viewer may have lost permission or Glide may have seen a newer list.
        let saved = keys.form == .paired || job.by != nil ? (try? store.read()) : nil
        if job.by != nil {
            guard let saved else { throw UpdateFolder.Problem("the settings can’t be read right now") }
            guard saved.allowsViewers else { throw UpdateFolder.Problem("paired computers may no longer update Glide here") }
        }
        switch keys.form {
        case .single:
            guard let text = folder.list, let l = try? UpdateList.open(text, keys: keys) else { throw UpdateFolder.Problem("the list isn’t signed by the Glide project") }
            guard ReleaseVersion.older(running, l.version) else { throw UpdateFolder.Problem("Glide \(l.version) isn’t newer") }
            return l
        case .paired:
            guard let text = folder.list else { throw UpdateFolder.Problem("the list is gone") }
            guard let saved else { throw UpdateFolder.Problem("the settings can’t be read right now") }
            return try saved.check(prepared: text, version: job.to, keys: keys, running: running, now: now)
        }
    }

    /// launchd would start Glide again.
    private func stopJobs() {
        for label in Instance.jobLabels where Instance.isLoaded(label) { Instance.run("/bin/launchctl", ["bootout", "gui/\(getuid())/\(label)"]) }
    }
    private var isPidGone: Bool { pid == 0 || kill(pid, 0) != 0 }

    /// One question to the running Glide. One that hangs is asked no longer than this.
    private func ask(_ line: String, seconds: Double = 5) -> String? {
        guard let c = try? ControlClient(path: PairingController.socketPath) else { return nil }
        let timer = DispatchWorkItem { c.close() }
        DispatchQueue.global().asyncAfter(deadline: .now() + seconds, execute: timer)
        defer { timer.cancel(); c.close() }
        return c.send(line) ? c.readLine() : nil
    }

    func quit() -> Bool {
        stopJobs()
        _ = ask("quit")
        let end = Date().addingTimeInterval(30)
        while Date() < end {
            if isPidGone, ask("instance", seconds: 1) == nil { return true }
            Thread.sleep(forTimeInterval: 0.25)
        }
        return false
    }

    func end() {
        stopJobs()
        _ = ask("quit")
        for (signal, seconds) in [(nil, 8.0), (SIGTERM, 5.0), (SIGKILL, 5.0)] as [(Int32?, Double)] {
            if let signal { Self.running(program).forEach { kill($0, signal) } }
            let end = Date().addingTimeInterval(seconds)
            while Date() < end { if !runs { return }; Thread.sleep(forTimeInterval: 0.2) }
        }
    }

    /// The programs that run from the app, not this one.
    private static func running(_ program: String) -> [pid_t] {
        var pids = [pid_t](repeating: 0, count: Int(proc_listallpids(nil, 0)) + 256)
        let n = proc_listallpids(&pids, Int32(pids.count * MemoryLayout<pid_t>.stride))
        var buf = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        return pids.prefix(Swift.max(0, Int(n))).filter { p in
            p > 0 && p != getpid() && proc_pidpath(p, &buf, UInt32(buf.count)) > 0 && HostInstance.samePath(String(cString: buf), program)
        }
    }

    var runs: Bool { !Self.running(program).isEmpty }

    func start() {
        // macOS ties "open at login" to one build: the same LaunchAgent in a new file, loaded again, as
        // install.sh does. One that the user has switched off isn't loaded, and stays off.
        if let agent, let plist = try? Data(contentsOf: agent.url), (try? plist.write(to: agent.url, options: .atomic)) != nil {
            for _ in 0..<5 {
                if Instance.bootstrap(agent) { return }
                Thread.sleep(forTimeInterval: 1)
            }
        }
        // The app's own login item is registered again by the app (Hosting.ensureLoginItem).
        var a = ["-n", app.path]
        for (k, v) in ProcessInfo.processInfo.environment.sorted(by: { $0.key < $1.key }) where k.hasPrefix("GLIDE_") { a += ["--env", "\(k)=\(v)"] }
        let r = Instance.run("/usr/bin/open", a)
        if r.status != 0 { log("update: open failed (\(r.status)): \(r.output.trimmingCharacters(in: .whitespacesAndNewlines))") }
    }

    func standing() -> UpdateStanding? { ask("health").flatMap(UpdateStanding.init(reply:)) }
    func locked(out s: UpdateStanding) -> String? { UpdateKnock.locked(out: s) }
    var clock: Double { ProcessInfo.processInfo.systemUptime }
    var now: UInt64 { UInt64(Date().timeIntervalSince1970) }
    func wait(_ seconds: Double) { Thread.sleep(forTimeInterval: seconds) }
    func log(_ line: String) { updateLog(line) }
}

/// `Glide --check-update-list [FILE]`: the keys that this Glide trusts, and what it would make of a list if it
/// had seen none before. One line of JSON, the same as from Glide.exe (windows/src/update/list.rs), because
/// the check of a release reads both. No settings, no network, and nothing that it says changes what Glide installs.
enum UpdateListCheck {
    static let flag = "--check-update-list"

    static func main(_ args: [String]) -> Int32 {
        guard args.count <= 1 else {
            FileHandle.standardError.write(Data("usage: glide-host \(flag) [FILE]\n".utf8))
            return 2
        }
        // On a thread like the one that looks for updates, so that this also shows that its stack is large enough.
        let done = DispatchSemaphore(value: 0), good = AtomicBool()
        Thread.detachNewThread {
            let r = report(AppUpdates.keys, args.first, running: GlideVersion.version, now: UInt64(Date().timeIntervalSince1970))
            print(r.json)
            good.set(r.good)
            done.signal()
        }
        done.wait()
        return good.isSet ? 0 : 1
    }

    static func report(_ keys: UpdateKeys, _ path: String?, running: String, now: UInt64) -> (json: String, good: Bool) {
        var out: [String: Any] = ["file": keys.listName, "keys": keys.entries.map { ["name": $0.name, "ed25519": $0.ed25519, "mldsa65": $0.mldsa65 ?? NSNull()] as [String: Any] }]
        var good = keys.isComplete
        if let path {
            good = false
            do {
                let list = try UpdateList.open(try read(path, keys.maxBytes), keys: keys)
                out["result"] = try list.isNewer(than: running, seenNumber: 0, seenVersion: "", now: now) ? "newer" : "current"
                (out["version"], out["signer"], good) = (list.version, list.key, true)
            } catch let e as UpdateList.Refused {
                out["result"] = e.rawValue
            } catch {
                FileHandle.standardError.write(Data("Glide: \(path): \(error.localizedDescription)\n".utf8))
                out["result"] = "unreadable"
            }
        }
        let json = try? JSONSerialization.data(withJSONObject: out, options: [.sortedKeys, .withoutEscapingSlashes])
        return (json.map { String(decoding: $0, as: UTF8.self) } ?? "{}", good && json != nil)
    }

    /// One byte more than a list can have shows that it is too long.
    private static func read(_ path: String, _ max: Int) throws -> Data {
        let h = try FileHandle(forReadingFrom: URL(fileURLWithPath: path))
        defer { try? h.close() }
        return try h.read(upToCount: max + 1) ?? Data()
    }
}

/// The host's global `log` (HostLog.swift), reachable from types that define their own `log`.
func updateLog(_ s: String) { log(s) }
