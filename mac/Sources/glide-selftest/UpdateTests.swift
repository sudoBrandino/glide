import CryptoKit
import Foundation
import GlideCore

// Updates (docs/design/UPDATES.md): the signed list against docs/update-vectors.json (made by
// tools/glide_update.py --vectors, which the Rust tests check too), the way from the question to the
// restart with a made-up web, and what is said about it.

private struct UpdateVectors: Decodable {
    struct Note: Decodable { let kind: String, text: String }
    struct Case: Decodable {
        let name: String, data: Data, running: String, seen_number: UInt64, seen_version: String, now: UInt64, result: String
        let version: String?, date: String?, number: UInt64?, notes: [Note]?, names: [String: String]?
    }
    struct Message: Decodable { let name: String, hex: String }
    struct Seen: Decodable, Equatable { let number: UInt64, version: String }
    struct Step: Decodable { let data: Data, running: String, now: UInt64, result: String, withdrawn: [String], seen: [String: Seen] }
    struct History: Decodable { let name: String, steps: [Step] }
    struct MacZip: Decodable { let name: String, data: Data, good: Bool }
    struct KeyFile: Decodable { let name: String, data: Data, keys: [String] }
    struct Paired: Decodable {
        struct Contexts: Decodable { let list: String, proof: String }
        struct Signer: Decodable { let ed25519: Data, mldsa65: Data }
        struct List: Decodable { let name: String, keys: String, data: Data, running: String, now: UInt64, result: String, signer: String? }
        struct Proof: Decodable { let data: Data, keys: String, good: Bool }
        struct KeyFile: Decodable { let name: String, data: Data, keys: String }
        struct Step: Decodable { let data: Data, keys: String, running: String, now: UInt64, result: String, withdrawn: [String], seen: [String: Seen] }
        struct History: Decodable { let name: String, steps: [Step] }
        let contexts: Contexts, signers: [String: Signer], cases: [List], proofs: [Proof], key_files: [KeyFile], histories: [History]

        /// "AB": the pairs of A and B.
        func pairs(_ names: String) -> UpdateKeys {
            UpdateKeys(pairs: Data(names.map { n in "\(n) \(signers["\(n)"]!.ed25519.base64EncodedString()) \(signers["\(n)"]!.mldsa65.base64EncodedString())\n" }.joined().utf8))
        }
    }
    let paired: Paired
    let histories: [History], mac_zips: [MacZip], key_files: [KeyFile]
    let keys: String, cases: [Case], messages: [Message], versions_in_order: [String], not_versions: [String]
}

/// An ML-DSA-65 key for tests. Use CryptoKit as an independent signer on macOS 26.
private struct Partner {
    let key: Data, sign: (Data) -> Data

    init?() {
        guard #available(macOS 26, *), let k = try? MLDSA65.PrivateKey() else { return nil }
        key = k.publicKey.rawRepresentation
        sign = { try! k.signature(for: $0, context: Data("glide-update-mldsa65-v1".utf8)) }
    }
}

/// The partners of every `FakeRelease`'s two keys. nil: its lists have one signature.
private var partners: (key: Partner, spare: Partner)?

/// A release that GitHub could have, signed with a key of its own.
private final class FakeRelease: UpdateSystem {
    let zip = Data("the new app".utf8), key = Curve25519.Signing.PrivateKey(), spare = Curve25519.Signing.PrivateKey(), keys: UpdateKeys, second = partners
    var list = Data(), served: Data?
    var updater: Updater!
    private let lock = NSLock()
    private var _steps: [UpdateDoing] = [], _used = 0
    var steps: [UpdateDoing] { lock.withLock { _steps } }
    /// In use for so many questions.
    var used: Int { get { lock.withLock { _used } } set { lock.withLock { _used = newValue } } }
    var full = false, offline = false
    /// Questions to the web.
    var gets = 0
    /// The download that GitHub has, and the names it was asked for.
    var system = "macos-universal", got: [String] = []
    /// Somebody starts to use Glide in the last moment, so often.
    var late = 0
    /// Somebody here cancels while it is prepared.
    var cancels = false
    /// How much later it is.
    var later: UInt64 = 0
    /// The lists that it was asked for, and whether it has the one for these keys.
    var lists: [String] = [], hasList = true
    private(set) var prepared: String?, restarted: UpdateAsked?

    init(running: String, version: String = "1.2.0", store: UpdateStore? = nil) {
        let (a, b) = (key.publicKey.rawRepresentation.base64EncodedString(), spare.publicKey.rawRepresentation.base64EncodedString())
        keys = second.map { UpdateKeys(pairs: Data("current \(a) \($0.key.key.base64EncodedString())\nspare \(b) \($0.spare.key.base64EncodedString())\n".utf8)) }
            ?? UpdateKeys("current \(a)\nspare \(b)\n")
        list = make(version, number: UInt64(Date().timeIntervalSince1970))
        updater = Updater(store: store, running: running, keys: keys, now: now, quiet: 0.04)
    }

    /// `mac`: which downloads for Macs the list has.
    func make(_ v: String, number: UInt64, spare isSpare: Bool = false, mac: [String] = ["macos-universal"]) -> Data {
        let hash = SHA256.hash(data: zip).map { String(format: "%02x", $0) }.joined()
        let files = mac.map { #"{"for":"\#($0)","name":"Glide-\#(v)-\#($0).zip","size":\#(zip.count),"sha256":"\#(hash)"}"# }.joined(separator: ",")
        let body = Data(#"{"type":"glide-update","version":"\#(v)","date":"2027-01-15","number":\#(number),"files":[\#(files)],"notes":[{"kind":"new","text":"Several screens."}]}"#.utf8)
        let signature = try! (isSpare ? spare : key).signature(for: Data("glide-update-v1\n".utf8) + body)
        let inner = Data("glide-update-v1 \(signature.base64EncodedString())\n".utf8) + body
        guard let second else { return inner }
        return Data("glide-update-mldsa65-v1 \((isSpare ? second.spare : second.key).sign(inner).base64EncodedString())\n".utf8) + inner
    }

    var now: UInt64 { UInt64(Date().timeIntervalSince1970) + later }
    func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data {
        gets += 1
        if offline { throw UpdateFailure(.unchecked, "no network") }
        if url.contains("/latest/") {
            lists.append(String(url.split(separator: "/").last ?? ""))
            guard hasList, url == Updater.latest(keys) else { throw UpdateFailure(.unchecked, "GitHub has no such file") }
            if max != keys.maxBytes { check(false, "the limit for this list") }
            return list
        }
        got.append(String(url.split(separator: "/").last ?? ""))
        guard url == "https://github.com/sudoBrandino/glide/releases/download/v1.2.0/Glide-1.2.0-\(system).zip", progress(1) else { throw UpdateFailure(.badDownload, "not found") }
        return served ?? zip
    }
    func inUse(_ asked: UpdateAsked) -> Bool {
        lock.withLock {
            if asked == .hereNow || _used == 0 { return false }
            _used -= 1
            return true
        }
    }
    func prepare(_ text: Data, _ list: UpdateList, zip: Data, asked: UpdateAsked) throws {
        if full { throw CocoaError(.fileWriteOutOfSpace) }
        guard try UpdateList.open(text, keys: keys) == list, zip == self.zip else { throw UpdateFailure(.badDownload, "not what was signed") }
        prepared = list.version
        if cancels { updater.cancel() }
    }
    func restart(_ asked: UpdateAsked) throws -> Bool {
        if late > 0 { late -= 1; return false }
        restarted = asked
        return true
    }
    func forget() { check(prepared != nil, "only what was prepared is forgotten"); prepared = nil }
    func changed() { let d = updater.doing; lock.withLock { _steps.append(d) } }
    func log(_ line: String) {}

    var last: UpdateStep? { steps.last?.step }

    /// Installs in the background until it waits, and then does `then`.
    func waiting(_ then: () -> Void) {
        let done = DispatchSemaphore(value: 0)
        Thread.detachNewThread { self.updater.install(self, .here); done.signal() }
        let end = Date().addingTimeInterval(10)
        while !updater.doing.waiting, Date() < end { Thread.sleep(forTimeInterval: 0.005) }
        then()
        check(done.wait(timeout: .now() + 10) == .success, "waiting for an update ends")
    }
}

/// A Glide that doesn't know both keys: whoever asks what, it asks nobody.
private final class NoWeb: UpdateSystem {
    let keys: UpdateKeys
    var said: UpdateStep?
    var updater: Updater!
    init(_ keys: UpdateKeys) { self.keys = keys; updater = Updater(store: nil, running: "1.0.0", keys: keys, now: now, quiet: 0.01) }
    var now: UInt64 { UInt64(Date().timeIntervalSince1970) }
    func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data { check(false, "asked for \(url)"); throw CocoaError(.fileReadUnknown) }
    func inUse(_ asked: UpdateAsked) -> Bool { false }
    func prepare(_ text: Data, _ list: UpdateList, zip: Data, asked: UpdateAsked) throws { check(false, "prepared") }
    func restart(_ asked: UpdateAsked) throws -> Bool { check(false, "restarted"); return true }
    func forget() {}
    func changed() { said = updater.doing.step ?? said }
    func log(_ line: String) {}
}

private let laptop = UpdateAsked.viewer("Laptop", key: "the laptop’s key")

func updateTests(vectorsDir: URL) throws {
    print("Updates")
    try vectorTests(vectorsDir)
    let vectors = try JSONDecoder().decode(UpdateVectors.self, from: Data(contentsOf: vectorsDir.appendingPathComponent("update-vectors.json")))
    pairedTests(vectors)
    stackTests(vectors.paired)
    let releaseTests = { memoryTests(); unreadTests(); withdrawnTests(); flowTests(); lookTests() }
    releaseTests()
    // All of it again with lists that need both signatures, which no Glide asks for yet.
    if let key = Partner(), let spare = Partner() {
        print("Updates with both signatures")
        partners = (key, spare)
        releaseTests()
        preparedTests()
        partners = nil
    } else { print("  --   only macOS 26 and later can sign the lists for the tests with both signatures") }
    updateViewerTests()
    proofTests()
    ownerTests()
    exchangeTests()
    knockTests()
    textTests()
    offerTests()
}

private struct Wycheproof65: Decodable {
    struct Test: Decodable { let tcId: Int, msg: String, ctx: String?, sig: String, result: String }
    struct Group: Decodable { let publicKey: String, tests: [Test] }
    let numberOfTests: Int, testGroups: [Group]
}

private func signatureTests(_ dir: URL, _ paired: UpdateVectors.Paired) throws {
    let file = try Data(contentsOf: dir.appendingPathComponent("mldsa65-wycheproof.json"))
    let vectors = try JSONDecoder().decode(Wycheproof65.self, from: file)
    var wrong = [Int](), count = 0
    for group in vectors.testGroups {
        let key = Data(hex: group.publicKey)!
        for test in group.tests {
            let valid = GlideMLDSA65.verify(publicKey: key, message: Data(hex: test.msg)!,
                                            context: Data(hex: test.ctx ?? "")!, signature: Data(hex: test.sig)!)
            if (valid ? "valid" : "invalid") != test.result { wrong.append(test.tcId) }
            count += 1
        }
    }
    check(count == 210 && count == vectors.numberOfTests && wrong.isEmpty, "\(count) ML-DSA-65 Wycheproof cases \(wrong)")

    // Exercise both contexts with the reference signatures.
    let list = Data(paired.contexts.list.utf8), proof = Data(paired.contexts.proof.utf8)
    let signed = paired.cases.filter { $0.signer != nil }
    check(signed.count >= 4, "ML-DSA-65 signed lists from the reference")
    for c in signed {
        let key = paired.signers[c.signer!]!.mldsa65
        let lines = c.data.split(separator: 10, maxSplits: 1)
        let sig = Data(base64Encoded: lines[0].dropFirst(list.count + 1))!
        let message = lines[1]
        check(GlideMLDSA65.verify(publicKey: key, message: message, context: list, signature: sig)
              && !GlideMLDSA65.verify(publicKey: key, message: message, context: proof, signature: sig)
              && !GlideMLDSA65.verify(publicKey: key, message: message.dropLast(), context: list, signature: sig),
              "ML-DSA-65 covers the whole inner file and its context: \(c.name)")
    }
    let pair = paired.proofs.first { $0.good && $0.keys == "AB" }!
    let lines = pair.data.split(separator: 10)
    check(lines.count == 2, "proofs for both keys")
    for (name, line) in zip(pair.keys, lines) {
        let key = paired.signers[String(name)]!
        let fields = line.split(separator: 32)
        let sig = Data(base64Encoded: fields[1])!
        check(Data(base64Encoded: fields[0]) == key.ed25519
              && GlideMLDSA65.verify(publicKey: key.mldsa65, message: key.ed25519, context: proof, signature: sig)
              && !GlideMLDSA65.verify(publicKey: key.mldsa65, message: key.ed25519, context: list, signature: sig),
              "ML-DSA-65 proof for \(name) covers the raw Ed25519 key")
    }
}

private func result(_ body: () throws -> Bool) -> String {
    do { return try body() ? "newer" : "current" } catch { return (error as? UpdateList.Refused)?.rawValue ?? "\(error)" }
}

/// The reader for both signatures, against the reference: `paired` in the vectors.
private func pairedTests(_ v: UpdateVectors) {
    let p = v.paired
    func both(_ k: UpdateKeys) -> [[String?]] { k.entries.map { [$0.ed25519, $0.mldsa65] } }
    var wrong = p.key_files.filter { f in both(UpdateKeys(pairs: f.data)) != (f.keys.isEmpty ? [] : both(p.pairs(f.keys))) }.map(\.name)
    check(p.key_files.count >= 21 && p.pairs("AB").isComplete && wrong.isEmpty, "\(p.key_files.count) files with pairs as in the reference \(wrong)")
    // Neither parser takes the other's file, and what it can't read never leads to the other one.
    check(p.key_files.allSatisfy { !UpdateKeys($0.data).isComplete || $0.name == "two fields" } && UpdateKeys(pairs: Data(v.keys.utf8)).count == 0, "one form of key file each")
    for f in p.key_files where f.keys.isEmpty {
        let n = NoWeb(UpdateKeys(pairs: f.data))
        n.updater.look(n, quiet: false)
        n.updater.install(n, .here)
        check(n.keys.form == .paired && n.said == nil && n.updater.doing == UpdateDoing(), "asks nobody and installs nothing: \(f.name)")
    }
    check((p.pairs("AB").listName, p.pairs("AB").maxBytes) == ("glide-update-2.txt", 69973) && (UpdateKeys(v.keys).listName, UpdateKeys(v.keys).maxBytes) == ("glide-update.txt", 65536), "each form has its list and its limit")

    wrong = []
    for c in p.cases {
        var signer: String?
        let got = result {
            let l = try UpdateList.open(c.data, keys: p.pairs(c.keys))
            let isNewer = try l.isNewer(than: c.running, seenNumber: 0, seenVersion: "", now: c.now)
            signer = l.key
            return isNewer
        }
        if got != c.result || signer != c.signer.map({ p.signers[$0]!.ed25519.base64EncodedString() }) { wrong.append("\(c.name): \(got), not \(c.result)") }
        // The reader of today takes none of these files, whatever its keys are.
        if c.name != "old file alone", (try? UpdateList.open(c.data, keys: UpdateKeys(v.keys))) != nil { wrong.append("\(c.name): taken with one signature") }
    }
    check(p.cases.count >= 33 && wrong.isEmpty, "\(p.cases.count) lists with both signatures as in the reference \(wrong)")
    let old = v.cases.filter { (try? UpdateList.open($0.data, keys: p.pairs("AB"))) != nil }.map(\.name)
    check(old.isEmpty, "a list with one signature never counts \(old)")

    // The same with the settings on the disk and the second place, both read again before every step.
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    for h in p.histories {
        try? FileManager.default.removeItem(at: file)
        let kept = Kept(), store = UpdateStore(file: file, second: kept)
        var bad: [Int] = []
        for (i, s) in h.steps.enumerated() {
            guard var m = try? store.read() else { bad.append(i); break }
            let got = result { try m.take(s.data, keys: p.pairs(s.keys), running: s.running, now: s.now) != nil }
            try? store.save(m)
            let seen = s.seen.mapValues { UpdateMemory.Seen(number: $0.number, version: $0.version) }
            let saved = try? UpdateMemory.read(file)
            if got != s.result || saved?.seen != seen || saved?.withdrawn.sorted() != s.withdrawn || kept.keys?.sorted() != s.withdrawn { bad.append(i) }
        }
        check(bad.isEmpty, "both signatures, in the settings and the second place: \(h.name) \(bad)")
    }
    check(p.histories.count >= 10, "\(p.histories.count) histories with both signatures")
}

/// The longest list, on threads with half of the stack that macOS gives a new one: the list that was kept
/// (any thread may be the first to ask), the look, and what the helper does.
private func stackTests(_ p: UpdateVectors.Paired) {
    let c = p.cases.first { $0.name == "exactly 64 KiB inside" }!, keys = p.pairs(c.keys)
    func small(_ what: String, _ work: @escaping () -> Bool) {
        final class Answer: @unchecked Sendable { var ok = false }
        let done = DispatchSemaphore(value: 0), answer = Answer()
        let t = Thread { answer.ok = work(); done.signal() }
        t.stackSize = 256 << 10
        t.start()
        check(done.wait(timeout: .now() + 30) == .success && answer.ok, "256 KiB of stack are enough for \(what)")
    }
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    let store = UpdateStore(file: file, second: Kept())
    check(c.data.count == UpdateList.maxBytes, "the longest list")
    small("a look") {
        let web = OneList(c.data, now: c.now), u = Updater(store: store, running: c.running, keys: keys, now: c.now)
        (web.keys, web.updater) = (keys, u)
        u.look(web, quiet: false)
        return web.asked == ["https://github.com/sudoBrandino/glide/releases/latest/download/glide-update-2.txt"] && u.newer(offer: false)?.version == "1.2.0"
    }
    small("the list that was kept") { Updater(store: store, running: c.running, keys: keys, now: c.now).newer(offer: false)?.version == "1.2.0" }
    small("the helper") { (try? store.read().check(prepared: c.data, version: "1.2.0", keys: keys, running: c.running, now: c.now))?.version == "1.2.0" }
}

/// GitHub with one file, at a time of its own.
private final class OneList: UpdateSystem {
    let list: Data, now: UInt64
    var keys = UpdateKeys(), updater: Updater!, asked: [String] = []
    init(_ list: Data, now: UInt64) { self.list = list; self.now = now }
    func get(_ url: String, max: Int, progress: @escaping (Int) -> Bool) throws -> Data {
        asked.append(url)
        guard list.count <= max else { throw UpdateFailure(.unchecked, "too long") }
        return list
    }
    func inUse(_ asked: UpdateAsked) -> Bool { true }
    func prepare(_ text: Data, _ list: UpdateList, zip: Data, asked: UpdateAsked) throws { check(false, "prepared") }
    func restart(_ asked: UpdateAsked) throws -> Bool { check(false, "restarted"); return false }
    func forget() {}
    func changed() {}
    func log(_ line: String) {}
}

/// Which file is asked for, and what happens to a list that was kept but is no use.
private func lookTests() {
    let name = partners == nil ? "glide-update.txt" : "glide-update-2.txt"
    var f = FakeRelease(running: "1.1.0")
    f.hasList = false
    f.updater.look(f, quiet: false)
    f.updater.install(f, .here)
    check(f.last == .unchecked && f.lists == [name, name] && f.restarted == nil, "\(name) is missing: couldn’t check, and no other name is asked for")
    check(f.updater.memory == UpdateMemory(), "and nothing is remembered")

    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    for look in [true, false, nil] {
        f = FakeRelease(running: "1.1.0")
        var m = UpdateMemory()
        _ = try? m.take(f.list, keys: f.keys, running: "1.1.0", now: f.now)
        (m.look, m.fromViewers, m.told) = (look, false, "1.2.0")
        // With one signature, from a Glide that knew no partners. Else simply damaged.
        m.list = f.second == nil ? Data("rubbish".utf8) : m.list.dropFirst(4437)
        let store = UpdateStore(file: file, second: Kept())
        try? store.save(m)
        let u = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now)
        // Only with pairs: what is installed today waits for the next day.
        if partners != nil { m.looked = 0 }
        check(u.newer(offer: false) == nil && u.memory == m && m.isDue(now: f.now) == (partners != nil && look == true), "a kept list that is no use, look=\(look.map { "\($0)" } ?? "not asked")")
    }
}

/// The helper's last check, right before the exchange, with the settings as they are then.
private func preparedTests() {
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    /// Prepares 1.1.0, lets `meanwhile` happen, and lets the helper work. Why it didn't install it.
    func helped(_ f: FakeRelease, _ list: Data, to version: String = "1.1.0", _ meanwhile: @escaping (UpdateStore, Kept) -> Void = { _, _ in }) -> String? {
        try? FileManager.default.removeItem(at: file)
        let kept = Kept(), store = UpdateStore(file: file, second: kept), m = FakeMac(.good)
        var memory = UpdateMemory()
        _ = try? memory.take(list, keys: f.keys, running: "1.0.0", now: f.now)
        try? store.save(memory)
        m.list = list
        m.lastCheck = { folder, job in
            guard let text = folder.list else { throw UpdateFolder.Problem("no list") }
            _ = try store.read().check(prepared: text, version: job.to, keys: f.keys, running: job.from, appleSilicon: false, now: f.now)
        }
        try? m.prepare(to: version)
        // As late as it can be: Glide has just ended.
        m.onQuit = { meanwhile(store, kept) }
        try? m.help()
        let why = m.folder.job?.why
        check(why == nil ? m.installed == "1.1.0" : m.installed == "1.0.0" && m.running == "1.0.0", "all of it or nothing")
        return why
    }
    func saved(_ store: UpdateStore, _ f: FakeRelease, _ list: Data) {
        guard var m = try? store.read() else { return check(false, "the settings are read") }
        _ = try? m.take(list, keys: f.keys, running: "1.0.0", now: f.now)
        try? store.save(m)
    }
    let f = FakeRelease(running: "1.0.0"), now = f.now, good = f.make("1.1.0", number: now)
    check(helped(f, good) == nil, "what was prepared is installed")
    let not: [(String, String?, String)] = [
        ("a newer list was seen since", helped(f, good) { s, _ in saved(s, f, f.make("1.2.0", number: now + 1)) }, "out of date"),
        ("its key was withdrawn since", helped(f, good) { s, _ in saved(s, f, f.make("0.9.0", number: 5, spare: true)) }, "isn’t signed"),
        ("only the second place knows that", helped(f, good) { _, k in k.keys = [f.key.publicKey.rawRepresentation.base64EncodedString()] }, "isn’t signed"),
        ("the second place can’t be read", helped(f, good) { _, k in k.keys = nil }, ""),
        ("the note names another version", helped(f, good, to: "1.1.1"), "not for 1.1.1"),
        ("nothing for a Mac", helped(f, f.make("1.1.0", number: now, mac: ["linux-x64"])), "no download"),
        ("only for Apple silicon, on Intel", helped(f, f.make("1.1.0", number: now, mac: ["macos-arm64"])), "no download"),
        ("one signature", helped(f, good.dropFirst(4437)), "can’t be read"),
        ("the version that runs", helped(f, f.make("1.0.0", number: now), to: "1.0.0"), "isn’t newer"),
    ]
    for (what, why, says) in not { check(why.map { says.isEmpty || $0.contains(says) } == true, "not installed: \(what) (\(why ?? "it was"))") }

    // After the exchange nobody needs a list, or a key that still counts.
    for kind in [FakeMac.Kind.good, .deaf] {
        let m = FakeMac(kind)
        try? m.prepare()
        var cut = false
        m.hook = { _ in if !cut, m.installed == "1.1.0" { cut = true; throw UpdateFinish.PowerCut() } }
        try? m.help()
        unlink(m.folder.url.appendingPathComponent("list.txt").path)
        m.lastCheck = { _, _ in throw UpdateFolder.Problem("the key was withdrawn") }
        m.running = nil
        let news = try? m.boot()
        check(cut && m.folder.list == nil && m.installed == (kind == .good ? "1.1.0" : "1.0.0") && m.running == m.installed && news?.news == true && !m.folder.exists, "\(kind): the rest works without a list")
    }
}

private func vectorTests(_ dir: URL) throws {
    let v = try JSONDecoder().decode(UpdateVectors.self, from: Data(contentsOf: dir.appendingPathComponent("update-vectors.json")))
    try signatureTests(dir, v.paired)
    let keys = UpdateKeys(v.keys)
    check(keys.isComplete && !UpdateKeys(String(v.keys.split(separator: "\n")[0])).isComplete, "two keys, never one alone")
    check(UpdateKeys(v.keys + "third rubbish\n").count == 0, "a damaged keys file counts as none")
    var wrong = v.key_files.filter { UpdateKeys($0.data).names != $0.keys }.map(\.name)
    check(v.key_files.count >= 40 && wrong.isEmpty, "\(v.key_files.count) key files as in the reference \(wrong)")
    wrong = []
    for c in v.cases {
        var got: String, list: UpdateList?
        do {
            list = try UpdateList.open(c.data, keys: keys)
            got = try list!.isNewer(than: c.running, seenNumber: c.seen_number, seenVersion: c.seen_version, now: c.now) ? "newer" : "current"
        } catch { got = (error as? UpdateList.Refused)?.rawValue ?? "\(error)" }
        var ok = got == c.result
        if ok, got == "newer", let l = list {
            ok = l.version == c.version && l.date == c.date && l.number == c.number
                && l.notes == (c.notes ?? []).map { UpdateList.Note(kind: $0.kind, text: $0.text) }
                && Dictionary(l.files.map { ($0.system, $0.name) }, uniquingKeysWith: { a, _ in a }) == c.names
        }
        if !ok { wrong.append("\(c.name): \(got), not \(c.result)") }
    }
    check(v.cases.count >= 60 && wrong.isEmpty, "\(v.cases.count) lists as in the reference \(wrong)")

    // What one computer sees, one list after the other.
    let ids = Dictionary(uniqueKeysWithValues: v.keys.split(separator: "\n").map { $0.split(separator: " ").map(String.init) }.filter { $0.count == 2 }.map { ($0[0], $0[1]) })
    for h in v.histories {
        var m = UpdateMemory(), ok = true
        for s in h.steps {
            var got: String
            do { got = try m.take(s.data, keys: keys, running: s.running, now: s.now) == nil ? "current" : "newer" } catch { got = (error as? UpdateList.Refused)?.rawValue ?? "\(error)" }
            let seen = Dictionary(uniqueKeysWithValues: s.seen.map { (ids[$0]!, UpdateMemory.Seen(number: $1.number, version: $1.version)) })
            ok = ok && got == s.result && m.withdrawn == s.withdrawn.map { ids[$0]! } && m.seen == seen
        }
        check(ok, h.name)
    }
    check(v.histories.count >= 5, "\(v.histories.count) histories")

    wrong = v.mac_zips.filter { (UpdateZip.problem($0.data) == nil) != $0.good }.map(\.name)
    check(v.mac_zips.count >= 30 && v.mac_zips.contains { $0.good } && wrong.isEmpty, "\(v.mac_zips.count) downloads for the Mac \(wrong)")

    let order = v.versions_in_order.map { ReleaseVersion($0) }
    check(!order.contains(nil), "versions are read")
    check(order.indices.allSatisfy { i in order.indices.allSatisfy { k in (order[i]! < order[k]!) == (i < k) } }, "versions in order")
    check(v.not_versions.allSatisfy { ReleaseVersion($0) == nil }, "not versions")

    let hosts: [String: HostMessage] = [
        "HostAppItself": .hostApp(by: .itself, version: "1.2.3"), "HostAppStore": .hostApp(by: .store, version: "1.0.0-rc.1"),
        "UpdateStateLooking": .updateState(.looking, percent: 0, version: ""), "UpdateStateDownloading": .updateState(.downloading, percent: 40, version: "1.3.0"),
        "UpdateStateInUse": .updateState(.inUse, percent: 0, version: "1.3.0"),
    ]
    for m in v.messages {
        let bytes = Data(hex: m.hex) ?? Data()
        if m.name == "UpdateHost" {
            check(ClientMessage.updateHost.encoded == bytes && (try? ClientMessage.decode(bytes))?.encoded == bytes, "UpdateHost")
        } else if let h = hosts[m.name] {
            check(h.encoded == bytes && (try? HostMessage.decode(bytes)).map { "\($0)" == "\(h)" } == true, m.name)
        } else { check(false, "unknown vector \(m.name)") }
    }
}

/// A name says nothing: two computers may have the same one.
private func updateViewerTests() {
    let first = UpdateViewer(session: 1, key: "a"), second = UpdateViewer(session: 2, key: "b")
    check(!UpdateViewer.isAnother(1, asker: "a", known: first) && !UpdateViewer.isAnother(nil, asker: "a", known: first), "the session of the computer that asked may end for its update")
    check(UpdateViewer.isAnother(2, asker: "a", known: second), "another computer’s session doesn’t end for it")
    check(UpdateViewer.isAnother(2, asker: "a", known: first) && UpdateViewer.isAnother(2, asker: "a", known: nil), "nor one that hasn’t said yet who it is")
    var n = UpdateMemory.News(version: "1.2.0", by: "Laptop", byKey: "a", at: 1000, why: "it ended")
    check(first.hears(n, now: 1599) && !first.hears(n, now: 1600) && !second.hears(n, now: 1001), "only the computer that asked hears that it went back, for ten minutes")
    n.why = nil
    check(!first.hears(n, now: 1001), "and nothing if it worked")
}

private func memoryTests() {
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    check((try? UpdateMemory.read(file)) == UpdateMemory() && !UpdateMemory().isDue(now: 1_800_000_000), "nothing is asked before the user says yes")
    try? Data("{\"look\":true,\"something\":1}".utf8).write(to: file)
    check((try? UpdateMemory.read(file))?.look == true && (try? UpdateMemory.read(file))?.allowsViewers == true, "a file of another version is read")
    try? Data("rubbish".utf8).write(to: file)
    var broken = UpdateMemory()
    broken.fromViewers = false
    check((try? UpdateMemory.read(file)) == broken, "a broken file: nothing remembered, but other computers can’t update Glide")

    var m = UpdateMemory()
    (m.look, m.looked) = (true, 1_800_000_000)
    check(!m.isDue(now: m.looked + 86399) && m.isDue(now: m.looked + 86400) && m.isDue(now: m.looked - 1), "once a day")

    let store = UpdateStore(file: file, second: Kept())
    let f = FakeRelease(running: "1.1.0", store: store)
    f.updater.look(f, quiet: true)
    let again = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now)
    check(again.newer(offer: true)?.version == "1.2.0", "what was found is still there after a restart")
    check(Updater(store: store, running: "1.1.0", keys: UpdateKeys(), now: f.now).newer(offer: true) == nil, "and is checked again")
    check(Updater(store: store, running: "1.2.0", keys: f.keys, now: f.now).newer(offer: true) == nil, "not once it is installed")
    // An older list, correctly signed, is out of date.
    f.list = f.make("1.1.9", number: f.now + 5)
    f.updater.look(f, quiet: false)
    check(f.last == .unchecked && f.updater.newer(offer: true)?.version == "1.2.0", "an older list doesn’t count as up to date")
    var failedCheck = UpdateKnown(by: .itself, running: "1.1.0") { _ in "" }
    failedCheck.doing = f.updater.doing
    failedCheck.newer = f.updater.newer(offer: true)
    check(failedCheck.banner?.buttons.first?.choice == .look && failedCheck.card.state.buttons.first?.choice == .look,
          "retrying a check never installs a cached release")
    // One that failed isn't offered again by itself.
    try? f.updater.ended(.init(version: "1.2.0", by: nil, at: f.now, why: "it didn’t start"))
    check(f.updater.newer(offer: true) == nil && f.updater.newer(offer: false) != nil, "a version that failed here")
    check((try? UpdateMemory.read(file))?.news?.why != nil, "the news is saved")
    let mode = (try? FileManager.default.attributesOfItem(atPath: file.path))?[.posixPermissions] as? Int
    check(mode == 0o600 && !FileManager.default.fileExists(atPath: file.path + ".new"), "for this user alone")
    let gets = f.gets
    f.list = f.make("1.2.0", number: f.now + 10)
    f.updater = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now)
    f.updater.install(f, laptop)
    check(f.last == .wentBack && f.gets == gets + 1 && f.restarted == nil, "another computer can’t have it tried over and over")
    try? f.updater.ended(.init(version: "1.2.0", by: nil, at: f.now - 3 * 86400, why: "it didn’t start"))
    check(f.updater.newer(offer: true) != nil, "after some days it is offered again")
    m = UpdateMemory()
    m.failed = .init(version: "1.2.0", at: 1_800_000_000)
    check(!m.viewerMay("1.2.0", now: 1_800_000_000 + 86399) && m.viewerMay("1.2.0", now: 1_800_000_000 + 86400) && m.viewerMay("1.2.1", now: 1_800_000_000), "a day for other computers")
    check(!m.offers("1.2.0", now: 1_800_000_000 - 5) && m.offers("1.2.0", now: 1_700_000_000), "a clock that was set back")
}

/// The settings can't be opened when Glide starts, but could be replaced. What they say is never lost, and
/// nothing is done as if they said nothing.
private func unreadTests() {
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    for ended in [false, true] {
        let f = FakeRelease(running: "1.1.0")
        var before = UpdateMemory()
        _ = try? before.take(f.list, keys: f.keys, running: "1.1.0", now: f.now)
        (before.look, before.withdrawn) = (false, ["a key"])
        try? before.save(file)
        chmod(file.path, 0)
        // The administrator may read everything.
        guard (try? Data(contentsOf: file)) == nil else { return }
        f.updater = Updater(store: UpdateStore(file: file, second: Kept()), running: "1.1.0", keys: f.keys, now: f.now)
        check(!f.updater.memory.allowsViewers, "other computers can’t update it meanwhile")
        check((try? f.updater.remember { $0.look = true }) == nil, "nothing is saved")
        f.updater.install(f, .here)
        check(f.last == .noRoom && f.gets == 0 && f.prepared == nil && f.updater.newer(offer: true) == nil, "nor looked for: nobody knows which keys count")
        let news = UpdateMemory.News(version: "1.1.0", by: "Laptop", at: 7, why: nil)
        if ended {
            check((try? f.updater.ended(news)) == nil && f.updater.memory.news == news, "how it ended is said all the same")
        }
        chmod(file.path, 0o600)
        check((try? UpdateMemory.read(file)) == before, "nothing was saved over it")
        check(f.updater.newer(offer: true)?.version == "1.2.0", "now they are read")
        if ended { before.news = news }
        check(f.updater.memory == before && (try? UpdateMemory.read(file)) == before, "and are as they were")
        try? f.updater.remember { $0.look = true }
        before.look = true
        check((try? UpdateMemory.read(file)) == before, "what is chosen now is saved")
        f.updater.install(f, .here)
        check(f.restarted == .here, "and it can be updated")
    }
}

/// A second place that a test can look into. nil: it can't be read.
private final class Kept: UpdateSecond, @unchecked Sendable {
    var keys: [String]? = []
    func read() throws -> [String] {
        guard let keys else { throw CocoaError(.fileReadNoPermission) }
        return keys
    }
    func add(_ new: [String]) throws { let had = try read(); keys = had + new.filter { !had.contains($0) } }
}

/// A key that is out of use stays out of use when the settings file is gone, broken or an old one.
private func withdrawnTests() {
    let file = FileManager.default.temporaryDirectory.appendingPathComponent("glide-updates-\(UUID().uuidString).json")
    defer { try? FileManager.default.removeItem(at: file) }
    let kept = Kept(), store = UpdateStore(file: file, second: kept), f = FakeRelease(running: "1.1.0", store: store)
    f.updater.look(f, quiet: true)
    check(f.updater.newer(offer: true) != nil && kept.keys == [], "nothing is out of use")
    let first = f.list, old = try? Data(contentsOf: file), key = f.key.publicKey.rawRepresentation.base64EncodedString()
    f.list = f.make("1.0.0", number: 100, spare: true)
    f.updater.look(f, quiet: false)
    check(f.last == .unchecked && f.updater.newer(offer: false) == nil && kept.keys == [key], "the spare key withdraws the first one, in both places")
    f.list = first
    for (what, data) in [("gone", nil), ("broken", Data("{".utf8)), ("out of a backup", old)] {
        try? FileManager.default.removeItem(at: file)
        try? data?.write(to: file)
        check((try? UpdateMemory.read(file))?.withdrawn == [], "\(what): the file doesn’t know it")
        check((try? store.read()).map { $0.withdrawn == [key] && $0.seen[key] == nil } == true, "the helper does")
        f.updater = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now, quiet: 0.04)
        check((try? UpdateMemory.read(file))?.withdrawn == [key], "and it is put right")
        check(f.updater.newer(offer: false) == nil, "nothing of that key is offered")
        f.updater.install(f, .here)
        check(f.last == .unchecked && f.restarted == nil, "nor installed")
    }
    kept.keys = []
    f.updater = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now)
    check(kept.keys == [key], "the second place gets it again too")
    kept.keys = nil
    let gets = f.gets
    f.updater = Updater(store: store, running: "1.1.0", keys: f.keys, now: f.now)
    f.updater.install(f, .here)
    check(f.last == .noRoom && f.gets == gets && !f.updater.memory.allowsViewers, "one that can’t be read: nobody knows which keys count")
    var m = UpdateMemory()
    m.withdrawn = [key, "another"]
    check((try? store.save(m)) == nil && (try? UpdateMemory.read(file)) == m, "the file has it all the same")
}

private func flowTests() {
    var f = FakeRelease(running: "1.1.0")
    f.updater.install(f, .here)
    check(f.steps.map(\.step) == [.looking, .downloading, .restarting] && f.prepared == "1.2.0" && f.restarted == .here, "looks, downloads, restarts")
    f.updater.install(f, .here)
    check(f.steps.count == 3, "one at a time")
    f.updater.stillHere(f, why: "Glide was still running")
    check(f.last == .noRoom && !f.updater.doing.isBusy, "a restart that doesn’t happen is told")

    // Which download: the one for all Macs. One for Apple silicon alone is no use on Intel.
    let both = (try? UpdateList.open(f.make("1.2.0", number: f.now, mac: ["macos-arm64", "macos-universal"]), keys: f.keys))
    let silicon = (try? UpdateList.open(f.make("1.2.0", number: f.now, mac: ["macos-arm64"]), keys: f.keys))
    check([true, false].allSatisfy { both?.forMac(appleSilicon: $0)?.name == "Glide-1.2.0-macos-universal.zip" }, "the download for all Macs, on every Mac")
    check(silicon?.forMac(appleSilicon: true)?.name == "Glide-1.2.0-macos-arm64.zip" && silicon != nil && silicon?.forMac(appleSilicon: false) == nil, "one for Apple silicon alone, only there")
    f = FakeRelease(running: "1.1.0")
    (f.list, f.system) = (f.make("1.2.0", number: f.now, mac: ["macos-arm64"]), "macos-arm64")
    f.updater.install(f, .here)
    check(Updater.isAppleSilicon ? f.last == .restarting && f.got == ["Glide-1.2.0-macos-arm64.zip"] : f.last == .unchecked && f.got.isEmpty, "installs that one on Apple silicon, and asks for nothing on Intel")

    f = FakeRelease(running: "1.2.0")
    f.updater.install(f, laptop)
    check(f.last == .current && f.restarted == nil, "nothing newer")
    f.updater.stillHere(f, why: "")
    check(f.last == .current, "only a restart can fail to happen")
    let gets = f.gets, told = f.steps.count
    for _ in 0..<20 { f.updater.install(f, laptop) }
    check(f.gets == gets && f.steps.count == told + 20 && f.last == .current, "asking often gets the same answer, and asks GitHub nothing")
    f.updater.dismiss()
    check(f.updater.doing == UpdateDoing(), "the message is closed")

    f = FakeRelease(running: "1.1.0")
    f.used = 1
    f.updater.install(f, laptop)
    check(f.last == .inUse && f.prepared == nil, "a viewer is refused while somebody uses Glide")
    f.updater.install(f, laptop)
    check(f.last == .restarting, "and may try again soon")

    f = FakeRelease(running: "1.1.0")
    f.used = 9
    f.updater.install(f, .here)
    check(f.steps.contains { $0.waiting } && f.used == 0 && f.last == .restarting, "somebody here waits until nobody uses it")

    f = FakeRelease(running: "1.1.0")
    f.used = .max
    f.waiting { f.updater.cancel() }
    check(f.restarted == nil && f.updater.doing == UpdateDoing() && f.prepared == nil, "waiting can be cancelled, and nothing stays")
    f = FakeRelease(running: "1.1.0")
    f.used = .max
    f.waiting { f.updater.now() }
    check(f.restarted == .hereNow, "close them now")

    f = FakeRelease(running: "1.1.0")
    f.late = 2
    f.updater.install(f, .here)
    check(f.restarted == .here && f.steps.contains { $0.waiting } && f.last == .restarting, "somebody who came in the last moment is waited for")
    f = FakeRelease(running: "1.1.0")
    f.late = 1
    f.updater.install(f, laptop)
    check(f.restarted == nil && f.prepared == nil && f.last == .inUse, "and ends an update that a viewer asked for")
    var before = f.gets
    for _ in 0..<3 { f.updater.install(f, laptop) }
    check(f.gets == before && f.last == .inUse && f.restarted == nil, "which isn’t downloaded again and again")
    f.updater.install(f, .here)
    check(f.restarted == .here, "somebody here may at once")

    // Somebody here says no: other computers don't get it done by asking on and on.
    for asked in [laptop, .here] {
        f = FakeRelease(running: "1.1.0")
        f.cancels = true
        f.updater.install(f, asked)
        check(f.updater.doing == UpdateDoing() && f.prepared == nil && f.steps.contains { $0.step == .inUse } == (asked == laptop), "cancelled, and the computer that asked hears it")
        f.cancels = false
        before = f.gets
        for t in [0, 61, 3599] as [UInt64] { f.later = t; f.updater.install(f, laptop) }
        check(f.gets == before && f.last == .inUse && f.restarted == nil, "for an hour no other computer can start it")
        f.later = 3602
        f.updater.install(f, laptop)
        check(f.restarted == laptop, "and then it can")
    }
    f = FakeRelease(running: "1.1.0")
    (f.cancels, f.full) = (true, false)
    f.updater.install(f, laptop)
    (f.cancels, f.full) = (false, true)
    f.updater.install(f, .here)
    check(f.last == .noRoom, "somebody here changes their mind")
    f.updater.install(f, laptop)
    check(f.last == .noRoom, "and that counts for the others too")

    let one = "current \(Data(repeating: 1, count: 32).base64EncodedString())\n"
    for (name, keys) in [("none", UpdateKeys()), ("one", UpdateKeys(one)), ("rubbish", UpdateKeys("x\n"))] {
        let n = NoWeb(keys)
        n.updater.look(n, quiet: true)
        n.updater.look(n, quiet: false)
        n.updater.install(n, .here)
        check(n.said == nil && n.updater.doing == UpdateDoing(), "no keys (\(name)): no question to anybody")
        n.updater.install(n, laptop)
        check(n.said == .refused, "and a viewer is refused (\(name))")
    }

    f = FakeRelease(running: "1.1.0")
    f.served = Data("the bad app".utf8)
    f.updater.install(f, laptop)
    check(f.last == .badDownload && f.prepared == nil, "another file is not installed")
    f.served = nil
    f.updater.install(f, laptop)
    check(f.last == .badDownload && f.prepared == nil, "a viewer gets the same answer for a while")
    f.updater.install(f, .here)
    check(f.last == .restarting, "somebody here may try at once")

    f = FakeRelease(running: "1.1.0")
    f.full = true
    f.updater.install(f, .here)
    check(f.last == .noRoom && f.restarted == nil && !f.updater.doing.why.isEmpty, "a full disk")
    f = FakeRelease(running: "1.1.0")
    f.list[f.list.count - 3] ^= 1
    f.updater.look(f, quiet: false)
    check(f.last == .unchecked && f.updater.newer(offer: true) == nil, "a changed list")
    f = FakeRelease(running: "1.1.0")
    f.offline = true
    f.updater.look(f, quiet: true)
    check(f.last == nil, "the daily look says nothing without a network")
    f.updater.look(f, quiet: false)
    check(f.last == .unchecked, "somebody who asks is told")
}

private func proofTests() {
    var b = UpdateStanding()
    (b.version, b.allow, b.port, b.key, b.paired, b.login, b.screenRecording, b.accessibility) = ("1.0.0", true, 47801, "ab", 2, true, true, true)
    var n = b
    n.version = "1.0.1"
    check(n.wrong(before: b, version: "1.0.1") == nil && UpdateStanding(reply: n.reply) == n, "the new version stands as the old one did")
    check(UpdateStanding(reply: "health {\"version\":\"9\",\"more\":[1]}")?.version == "9" && UpdateStanding(reply: "error unknown") == nil, "an answer of another version")
    let changes: [(String, (inout UpdateStanding) -> Void)] = [
        ("another version", { $0.version = "1.0.0" }), ("control switched off", { $0.allow = false }), ("not at login", { $0.login = false }),
        ("a pairing is gone", { $0.paired = 1 }), ("no Screen Recording", { $0.screenRecording = false }), ("no Accessibility", { $0.accessibility = false }),
        ("doesn’t listen", { $0.port = 0 }), ("another key", { $0.key = "cd" }),
    ]
    for (what, change) in changes {
        var m = n
        change(&m)
        check(m.wrong(before: b, version: "1.0.1") != nil, "goes back: \(what)")
    }
    var off = b
    (off.allow, off.port) = (false, 0)
    check(n.wrong(before: off, version: "1.0.1") != nil, "an update never allows control by itself")

    var j = UpdateJob(from: "1.0.0", to: "1.0.1", app: "/Applications/Glide.app", before: b, by: "Laptop")
    check(j.outcome(running: "1.0.0") == nil, "stopped before the exchange: nothing to tell")
    j.phase = .proving
    check(j.outcome(running: "1.0.1")?.why == nil && j.outcome(running: "1.0.0")?.why != nil, "stopped after the exchange: the version tells")
    j.phase = .back
    check(j.outcome(running: "1.0.1")?.old == .gone && j.outcome(running: "1.0.0")?.old == nil && j.outcome(running: "1.0.0")?.why != nil, "stopped on the way back")
    for p in [UpdateJob.Phase.ready, .proving, .back, .dropped] { j.phase = p; check(j.outcome(running: "1.0.2") == nil, "somebody installed another one: \(p)") }
    (j.phase, j.why) = (.done, "it didn’t start")
    check(j.outcome(running: "1.0.0")?.why == "it didn’t start", "went back")
}

/// A Mac with one Glide, whose apps are folders with a version in them.
private final class FakeMac: UpdateHands {
    enum Kind { case good, silent, dies, deaf, forgets, damaged, lostViewerKey }
    let root: URL, kind: Kind
    private(set) var folder: UpdateFolder
    var before = UpdateStanding()
    /// The version that runs.
    var running: String?
    var stubborn = false, forged = false
    /// The signed list, and a real last check of it.
    var list = Data("list".utf8), lastCheck: (UpdateFolder, UpdateJob) throws -> Void = { _, _ in }
    /// Something that happens while Glide ends.
    var onQuit: () -> Void = {}
    var clock = 0.0
    var hook: (String) throws -> Void = { _ in }
    /// So often the old app can't be put back.
    var locked = 0
    /// The old app is damaged after the exchange.
    var damage = false
    /// What somebody installs meanwhile (nil: removes Glide), and at which second of the helper's work.
    var byHand: (version: String?, at: Double)?
    /// It was told to start what isn't there.
    var triedToStart = false

    init(_ kind: Kind) {
        self.kind = kind
        root = FileManager.default.temporaryDirectory.appendingPathComponent("glide-exchange-\(UUID().uuidString)", isDirectory: true)
        let app = root.appendingPathComponent("Glide.app", isDirectory: true)
        folder = UpdateFolder(app: app)
        folder.waitsForDisk = false
        Self.put("1.0.0", app)
        (before.version, before.allow, before.port, before.key, before.paired, before.login) = ("1.0.0", true, 47801, "ab", 2, true)
        running = "1.0.0"
    }

    static func put(_ version: String, _ app: URL) {
        try? FileManager.default.createDirectory(at: app, withIntermediateDirectories: true)
        for f in ["one", "two"] { try? Data(version.utf8).write(to: app.appendingPathComponent(f)) }
    }

    static func version(_ app: URL) -> String? {
        let v = ["one", "two"].map { (try? Data(contentsOf: app.appendingPathComponent($0))).map { String(decoding: $0, as: UTF8.self) } }
        return v[0] == v[1] ? v[0] : nil
    }
    var installed: String? { Self.version(folder.app) }

    /// What the app does up to the restart.
    func prepare(to version: String = "1.1.0") throws {
        var f = folder
        f.step = hook
        try f.make()
        try f.write(Data("zip".utf8), to: f.zip)
        try hook("unpacking")
        Self.put("1.1.0", f.other)
        try f.keep(list: list)
        try f.note(UpdateJob(from: "1.0.0", to: version, app: f.app.path, before: before, by: "Laptop"))
    }

    func help() throws {
        guard let l = folder.lock() else { return }
        defer { close(l) }
        var f = folder
        f.step = { [self] what in
            try hook(what)
            if what == "the exchange", installed == "1.1.0", locked > 0 { locked -= 1; throw UpdateFolder.Problem("something holds it") }
        }
        try UpdateFinish(f, self) { self.installed }.run()
    }

    /// As install.sh or the Finder does it: another folder in the same place.
    func install(_ version: String?) {
        let old = root.appendingPathComponent("trash-\(UUID().uuidString)")
        try? FileManager.default.moveItem(at: folder.app, to: old)
        if let version { Self.put(version, folder.app) }
    }

    /// Glide is opened, or the login item starts it (glide-host/Updates.swift, `settle`). nil: nothing
    /// runs afterwards, or the helper is at work.
    func boot() throws -> (news: Bool, why: String?, old: OldGlide?)? {
        start()
        for _ in 0..<2 {
            guard let v = running else { return nil }
            switch folder.found(running: v) {
            case .nothing: return (false, nil, nil)
            case .helper: return nil
            case let .unproved(job):
                if job.phase == .back, let t = job.tried, now - t < 300 { return (true, job.why, .later) }
                try help()
            case let .over(end):
                try folder.clear()
                return (end != nil, end?.why, end?.old)
            }
        }
        return nil
    }

    // The new version is as `kind` says; the old one is always fine.
    private var isNew: Bool { running == "1.1.0" }
    func check(_ app: URL, _ folder: UpdateFolder, _ job: UpdateJob) throws {
        if forged || Self.version(app) != "1.1.0" { throw UpdateFolder.Problem("not from the Glide project") }
        try lastCheck(folder, job)
    }
    func isWhole(_ app: URL) -> Bool { Self.version(app) == "1.0.0" }
    var now: UInt64 { 1_800_000_000 + UInt64(clock) }
    func quit() -> Bool { if stubborn { return false }; running = nil; onQuit(); return true }
    func end() { running = nil }
    func start() {
        triedToStart = triedToStart || installed == nil
        // Something changes it in its place before it runs.
        if kind == .damaged, installed == "1.1.0" { try? Data("x".utf8).write(to: folder.app.appendingPathComponent("one")) }
        running = installed == "1.1.0" && kind == .dies ? nil : installed
    }
    var runs: Bool { running != nil }
    func standing() -> UpdateStanding? {
        guard let v = running, !(isNew && kind == .silent) else { return nil }
        var s = before
        s.version = v
        if v != "1.0.0", v != "1.1.0" { s.port = 0 }
        if isNew, kind == .forgets { s.paired = 0 }
        if isNew, kind == .lostViewerKey { s.checksSigningKeys = true; s.viewerMLDSA65 = nil }
        return s
    }
    func locked(out s: UpdateStanding) -> String? {
        if damage { try? Data("x".utf8).write(to: folder.other.appendingPathComponent("one")) }
        return isNew && kind == .deaf ? "nobody answers there" : nil
    }
    func wait(_ seconds: Double) {
        clock += seconds
        if let b = byHand, clock >= b.at { byHand = nil; install(b.version); running = installed }
    }
    func log(_ line: String) {}
    deinit { try? FileManager.default.removeItem(at: root) }
}

private func ownerTests() {
    func by(_ change: (inout MacCopy) -> Void) -> UpdatedBy { var c = MacCopy(); change(&c); return c.updatedBy }
    check(by { _ in } == .itself, "Glide updates itself")
    check(by { $0.managed = true; $0.homebrew = true } == .organization && by { $0.writable = false } == .organization, "an organization does")
    check(by { $0.homebrew = true } == .homebrew, "Homebrew does")
    check(by { $0.installed = false } == .byHand && by { $0.signed = false } == .byHand && by { $0.updatable = false; $0.writable = false } == .byHand, "nobody does")
}

private func exchangeTests() {
    func run(_ m: FakeMac) { try? m.prepare(); try? m.help() }
    let good = FakeMac(.good)
    run(good)
    check(good.installed == "1.1.0" && good.running == "1.1.0" && good.folder.job?.phase == .done && good.folder.job?.why == nil, "the new version is in its place")
    let news = try? good.boot()
    check(news?.news == true && news?.why == nil && !good.folder.exists, "it says so, and the folder is gone")
    for k in [FakeMac.Kind.silent, .dies, .deaf, .forgets, .damaged] {
        let m = FakeMac(k)
        run(m)
        check(m.installed == "1.0.0" && m.running == "1.0.0" && m.folder.job?.why != nil && m.clock < 90, "a version that is \(k): the old one is back")
    }
    let viewer = FakeMac(.lostViewerKey)
    (viewer.before.allow, viewer.before.port, viewer.before.key, viewer.before.paired) = (false, 0, "", 0)
    viewer.before.viewerMLDSA65 = Data(SHA256.hash(data: Data(UUID().uuidString.utf8))).hex
    run(viewer)
    check(viewer.installed == "1.0.0" && viewer.running == "1.0.0" && viewer.folder.job?.why?.contains("viewer") == true,
          "a viewer-only Mac rolls back when the new version cannot use its signing key")
    let busy = FakeMac(.good)
    busy.stubborn = true
    run(busy)
    check(busy.installed == "1.0.0" && busy.running == "1.0.0" && busy.folder.job?.why != nil, "a Glide that doesn’t end stays")
    let forged = FakeMac(.good)
    forged.forged = true
    run(forged)
    check(forged.installed == "1.0.0" && forged.running == "1.0.0", "an app that isn’t the signed one is not installed")

    // The old app can't be put back at once: it stays, and the next start of Glide goes on.
    let slow = FakeMac(.deaf)
    slow.locked = 25
    run(slow)
    var j = slow.folder.job
    check(slow.installed == "1.1.0" && slow.running == "1.1.0" && j?.phase == .back && j?.old == .later && FakeMac.version(slow.folder.other) == "1.0.0", "the way back stays while it is needed")
    check((try? slow.folder.clear()) == nil && (try? slow.folder.make()) == nil && slow.folder.exists, "and no other update takes its place")
    var end = try? slow.boot()
    check(end?.old == .later && end?.why != nil && slow.folder.exists && slow.locked == 5, "Glide says so")
    slow.clock += 600
    end = try? slow.boot()
    check(slow.installed == "1.0.0" && slow.running == "1.0.0" && end?.news == true && end?.why != nil && end?.old == nil && !slow.folder.exists, "the next start puts it back")

    let lost = FakeMac(.deaf)
    try? lost.prepare()
    lost.damage = true
    try? lost.help()
    j = lost.folder.job
    check(lost.installed == "1.1.0" && lost.running == "1.1.0" && j?.phase == .done && j?.old == .gone && j?.why != nil, "a damaged old app is not put back")
    end = try? lost.boot()
    check(end?.old == .gone && !lost.folder.exists, "and Glide says so")

    // Somebody installs a Glide by hand while an update isn't over: another version, the same one again
    // or an older one. It is never replaced, and nothing is said about the update.
    for (version, what) in [("1.2.0", "another version"), ("1.1.0", "the same version"), ("1.0.0", "the old version"), ("0.9.0", "an older version")] {
        var tried = 0, wrongs: [String] = []
        for kind in [FakeMac.Kind.good, .silent, .deaf, .dies] {
            for at in [0.0, 0.5, 5, 30] {
                let m = FakeMac(kind == .dies && version == "1.1.0" ? .silent : kind)
                try? m.prepare()
                m.byHand = (version, at)
                try? m.help()
                guard m.byHand == nil else { continue }
                tried += 1
                let id = UpdateFolder.id(m.folder.app)
                let news = try? m.boot()
                if m.installed != version || UpdateFolder.id(m.folder.app) != id || m.running != version || news?.news != false || m.folder.exists {
                    wrongs.append("\(kind) at \(at): \(m.installed ?? "a mix"), \(m.running ?? "nothing runs"), \(String(describing: news))")
                }
            }
            // After a power cut at every step.
            for first in 1...20 {
                let m = FakeMac(kind)
                try? m.prepare()
                var left = first, cut = false
                m.hook = { _ in left -= 1; if left == 0 { cut = true; throw UpdateFinish.PowerCut() } }
                try? m.help()
                guard cut else { break }
                m.hook = { _ in }
                m.install(version)
                let id = UpdateFolder.id(m.folder.app)
                // The same version is only known from the app itself, by the helper.
                if kind == .dies, version == "1.1.0" { continue }
                tried += 1
                for _ in 0..<2 { m.running = nil; _ = try? m.boot(); m.clock += 600 }
                if m.installed != version || UpdateFolder.id(m.folder.app) != id || m.running != version || m.folder.exists { wrongs.append("\(kind) after \(first)") }
            }
        }
        check(tried >= 20 && wrongs.isEmpty, "\(what) installed by hand during an update, \(tried) times: it stays \(wrongs.prefix(5))")
    }
    // Before the helper starts, another version ends the update. The one that was there is only the same one again.
    for (version, then) in [("1.2.0", "1.2.0"), ("1.0.0", "1.1.0")] {
        let m = FakeMac(.good)
        try? m.prepare()
        m.install(version)
        m.running = version
        try? m.help()
        check(m.installed == then && m.running == then && m.folder.job?.phase == (version == then ? .dropped : .done), "\(version) installed by hand over a prepared update: \(then) runs")
    }

    // Glide is removed while the helper works.
    let removed = FakeMac(.silent)
    try? removed.prepare()
    removed.byHand = (nil, 5)
    try? removed.help()
    check(removed.installed == nil && removed.running == nil && !removed.triedToStart, "a Glide that was removed stays removed")

    // The plug is pulled before every step in turn, twice over: also while the rest is being done.
    var stops = 0, wrong: [String] = []
    for kind in [FakeMac.Kind.good, .deaf, .dies] {
        for first in 1...40 {
            for second in [0, 1, 2, 3, 4] {
                let m = FakeMac(kind)
                var left = first, cut: String?
                m.hook = { what in
                    left -= 1
                    if left == 0 { cut = what; throw UpdateFinish.PowerCut() }
                }
                do { try m.prepare(); try m.help() } catch {}
                guard cut != nil else { continue }
                stops += 1
                left = second
                var news: (news: Bool, why: String?, old: OldGlide?)?
                for _ in 0..<4 {
                    m.running = nil
                    m.clock += 600
                    if let n = try? m.boot() { if n.news { news = n }; if !m.folder.exists { break } }
                }
                let v = m.installed
                // Only a version that doesn’t even start, and only cut off right after the exchange, stays.
                let stuck = kind == .dies && v == "1.1.0" && m.folder.job?.isOpen == true
                let right = v == "1.0.0" || (kind == .good && v == "1.1.0" && news?.why == nil)
                if !(stuck || (right && m.running == v && !m.folder.exists)) { wrong.append("\(kind), \(first)+\(second), before \(cut ?? "?"): \(v ?? "a mix"), \(m.running ?? "nothing runs")") }
            }
        }
    }
    check(stops > 100 && wrong.isEmpty, "stopped \(stops) times at every step: the old or the new one, and it runs \(wrong.prefix(5))")

    // Somebody else's folder, or a link, is not used.
    let m = FakeMac(.good)
    let elsewhere = m.root.appendingPathComponent("elsewhere", isDirectory: true)
    try? FileManager.default.createDirectory(at: elsewhere, withIntermediateDirectories: true)
    try? FileManager.default.createSymbolicLink(at: m.folder.url, withDestinationURL: elsewhere)
    check((try? m.prepare()) == nil && m.folder.found(running: "1.0.0") == .nothing && FileManager.default.fileExists(atPath: elsewhere.path), "a link in place of the folder")
    unlink(m.folder.url.path)
    mkdir(m.folder.url.path, 0o755)
    chmod(m.folder.url.path, 0o755)
    check((try? m.prepare()) == nil && !m.folder.isMine, "a folder that is open to others")
    rmdir(m.folder.url.path)
    try? m.prepare()
    let held = m.folder.lock()
    check(held != nil && m.folder.lock() == nil && m.folder.isLocked, "one helper at a time")
    if case .helper = m.folder.found(running: "1.0.0") { check(true, "a start sees the helper") } else { check(false, "a start sees the helper") }
    if let held { close(held) }
}

/// The knock stops once the host has authenticated msg2, in either handshake revision.
private func knockTests() {
    let id = Curve25519.KeyAgreement.PrivateKey(), key = GlideHandshake.fingerprint(id.publicKey.rawRepresentation)
    func host(_ suite: GlideHandshake.Suite = .session, answer: ((Data) -> Data)? = nil) -> UInt16 {
        #if canImport(Darwin)
        let kind = SOCK_STREAM
        #else
        let kind = Int32(SOCK_STREAM.rawValue)
        #endif
        let s = socket(AF_INET, kind, 0)
        var a = sockaddr_in()
        a.sin_family = sa_family_t(AF_INET)
        a.sin_addr.s_addr = inet_addr("127.0.0.1")
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        withUnsafeMutablePointer(to: &a) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { _ = bind(s, $0, len); listen(s, 1); getsockname(s, $0, &len) }
        }
        Thread.detachNewThread {
            let c = accept(s, nil, nil)
            defer { close(c); close(s) }
            func read(_ n: Int) -> Data {
                var buf = [UInt8](repeating: 0, count: 200), got = Data()
                while got.count < n {
                    let count = recv(c, &buf, min(n - got.count, buf.count), 0)
                    if count <= 0 { break }
                    got.append(contentsOf: buf[..<count])
                }
                return got
            }
            func write(_ out: Data) {
                _ = out.withUnsafeBytes { send(c, $0.baseAddress, out.count, 0) }
            }
            let got = read(58)
            if let answer { write(answer(got)); return }
            guard let h = try? GlideHandshake.Host(suite, identity: id, preamble: got.prefix(24), msg1: Data(got.dropFirst(26))) else { return }
            if let selection = h.selection {
                write(selection)
                let first = read(1218)
                guard first.prefix(2) == Data([0xc0, 0x04]), (try? h.readHybridMsg1(Data(first.dropFirst(2)))) != nil else { return }
            }
            if let second = try? h.writeMsg2(flags: 0) { write(second) }
        }
        return UInt16(bigEndian: a.sin_port)
    }
    func standing(_ port: UInt16, _ key: String) -> UpdateStanding { var s = UpdateStanding(); (s.port, s.key) = (port, key); return s }
    check(UpdateKnock.locked(out: standing(host(), key)) == nil, "the updater verifies a v3 host")
    check(UpdateKnock.locked(out: standing(host(.legacySession), key)) == nil, "the updater verifies a v2 host")
    check(UpdateKnock.locked(out: standing(host(), "0000")) != nil, "another host answers")
    check(UpdateKnock.locked(out: standing(host { _ in GlideHandshake.hostPreamble(status: GlideHandshake.statusRateLimited) }, key)) == nil, "a host that is careful is a host")
    check(UpdateKnock.locked(out: standing(host { _ in GlideHandshake.hostPreamble(status: GlideHandshake.statusPaused) }, key)) != nil, "a paused host refused the proof")
    check(UpdateKnock.locked(out: standing(host { _ in GlideHandshake.hostPreamble(status: 0) }, key)) != nil, "a selection alone does not prove the host key")
    check(UpdateKnock.locked(out: standing(host { _ in Data("HTTP/1.1 200 OK".utf8) }, key)) != nil, "something else answers")
    check(UpdateKnock.locked(out: standing(host { _ in Data() }, key)) != nil && UpdateKnock.locked(out: standing(1, key)) != nil, "nobody answers")
}

private func textTests() {
    let list = UpdateList(version: "1.0.1", date: "", number: 1, files: [], notes: [.init(kind: "new", text: "Several screens.")])
    func known(_ by: UpdatedBy = .itself, _ change: (inout UpdateKnown) -> Void = { _ in }) -> UpdateKnown {
        var k = UpdateKnown(by: by, running: "1.0.0") { _ in "14:05" }
        change(&k)
        return k
    }
    let ask = known().banner
    check(ask?.buttons.first?.choice == .daily(true) && ask?.text.contains("IP address") == true && known().card.daily == false, "asks before the first look, and says what GitHub sees")
    check([true, false].allSatisfy { l in known(.itself) { $0.memory.look = l }.banner == nil }, "asks once")
    for by in [UpdatedBy.itself, .notFromViewers] {
        let k = known(by) { $0.memory.look = false }
        check(k.menu == .init(.look, "Check for Updates…") && k.card.daily == false, "check once without opting in")
    }
    for by in [UpdatedBy.store, .organization, .homebrew, .packages, .byHand] {
        let k = known(by) { $0.newer = list }
        check(k.banner == nil && k.card.state.buttons.map(\.choice) == (by == .byHand ? [.site] : []) && k.card.daily == nil && !k.card.state.text.isEmpty, "stays out of it: \(by)")
        check(k.menu.choice == .showUpdates && !k.menu.label.contains(list.version), "only opens instructions: \(by)")
        if by == .homebrew {
            check(k.menu.label.contains("Homebrew") && k.card.brewCommand(hosting: false) == "brew upgrade --cask glide-host", "upgrading a viewer never enables hosting")
            check(k.card.brewCommand(hosting: true) == "brew upgrade --cask glide-host && glide-setup", "restart hosting after a successful upgrade")
        } else {
            check(k.card.brewCommand(hosting: true) == nil, "no Homebrew command: \(by)")
        }
    }
    let new = known(.notFromViewers) { $0.memory.look = true; $0.newer = list }
    check(new.banner?.title == "Glide 1.0.1 is here" && new.banner?.buttons.first?.choice == .install && new.card.notes == ["Several screens."], "a new version")
    check(new.menu == .init(.showUpdates, "Update to Glide 1.0.1…") && new.card.state.buttons.map(\.choice) == [.install, .look], "review or check again before installing")
    var k = new
    k.later = true
    check(k.banner == nil, "not now")
    k = new
    k.doing = UpdateDoing(.downloading, percent: 40, version: "1.0.1")
    check(k.banner?.busy == .share(0.4), "how far it is")
    check(k.menu == .init(.showUpdates, "Show Update Progress…"), "the menu opens progress without starting another check")
    k.doing.waiting = true
    check(k.banner?.buttons.map(\.choice) == [.cancel], "waits for a session here")
    k.windows = true
    check(k.banner?.buttons.first?.choice == .now, "waits for windows")
    k.doing = UpdateDoing(.noRoom, why: "disk")
    check(k.banner?.problem == true && k.card.state.problem && k.banner?.buttons.first?.choice == .install, "retry an installation")
    k.newer = nil
    check(k.banner?.buttons.first?.choice == .look && k.card.state.buttons.first?.choice == .look, "no version to install: retry the check")
    k = new
    (k.failed, k.memory.failed) = (true, .init(version: "1.0.1", at: 5))
    check(k.banner == nil && k.menu.choice == .look && k.card.state.text == UpdateWords.failedBefore && k.card.state.buttons.first == .init(.install, "Try again"), "a version that failed: only Settings has it")
    for (old, says) in [(nil, "is back"), (.later, "isn’t back yet"), (.gone, "can’t be put back")] as [(OldGlide?, String)] {
        let (title, text) = UpdateWords.news(.init(version: "1.0.1", by: nil, at: 5, why: "it doesn’t listen", old: old), clock: "14:05")
        check(title.contains("didn’t run") && text.contains(says) && text.contains("it doesn’t listen"), "where the old one is: \(says)")
    }
    for by in [UpdatedBy.itself, .organization] {
        let b = known(by) { $0.memory.look = true; $0.memory.news = .init(version: "1.0.0", by: "Laptop", at: 5, why: nil) }.banner
        check(b?.title.contains("“Laptop”") == true && b?.text.contains("14:05") == true && b?.close == .dismiss, "says who updated it")
    }
}

private func offerTests() {
    let t = Date(timeIntervalSince1970: 1_800_000_000)
    var h = HostGlide()
    h.connected(now: t)
    check(h.item == nil && !h.ask(now: t), "an older host without the message: no offer")
    check(h.isAt("0.9.9", by: .itself, newest: "1.0.0", host: "Studio", now: t) == nil && h.item == .offer("0.9.9"), "an older Glide there")
    check(h.due(host: "Studio", now: t) == nil && h.due(host: "Studio", now: t + 5) != nil && h.due(host: "Studio", now: t + 9) == nil, "offered once")
    check(h.ask(now: t) && !h.ask(now: t), "asked once")
    _ = h.state(.downloading, percent: 40, version: "1.0.0", host: "Studio")
    check(h.item == .busy("Updating Glide There: 40 %"), "how far it is there")
    _ = h.state(.restarting, percent: 100, version: "1.0.0", host: "Studio")
    check(h.isRestarting(now: t) && !h.isRestarting(now: t + 3600), "the connection ends for the restart")
    h.connected(now: t + 20)
    check(h.isAt("1.0.0", by: .itself, newest: "1.0.0", host: "Studio", now: t + 20) == "Glide on Studio is now 1.0.0" && h.item == nil, "back with the new one")
    var still = HostGlide()
    _ = still.isAt("0.9.9", by: .itself, newest: "1.0.0", host: "Studio", now: t)
    _ = still.ask(now: t)
    still.connected(now: t + 20)
    check(still.isAt("0.9.9", by: .itself, newest: "1.0.0", host: "Studio", now: t + 20) == "Glide on Studio is still 0.9.9", "back with the old one")
    var busy = HostGlide()
    _ = busy.isAt("0.9.9", by: .itself, newest: "1.0.0", host: "Studio", now: t)
    _ = busy.ask(now: t)
    check(busy.state(.inUse, percent: 0, version: "1.0.0", host: "Studio")?.contains("Somebody") == true && busy.item == .offer("0.9.9"), "refused: can be asked again")
    var loud = HostGlide()
    _ = loud.isAt("0.9.9", by: .itself, newest: "1.0.0", host: "Studio", now: t)
    let steps: [UpdateStep] = [.looking, .downloading, .restarting, .current, .unchecked, .badDownload, .inUse, .refused, .noRoom]
    check(steps.allSatisfy { loud.state($0, percent: 1, version: "1.0.0", host: "Studio") == nil }, "a host can’t talk without being asked")
    check(loud.state(.wentBack, percent: 0, version: "1.0.0", host: "Studio") != nil && loud.state(.wentBack, percent: 0, version: "1.0.0", host: "Studio") == nil, "but says once that it went back")
    loud.connected(now: t)
    check(loud.state(.wentBack, percent: 0, version: "1.0.0", host: "Studio") != nil, "once per connection")
    for by in UpdatedBy.allCases where by != .itself {
        var o = HostGlide()
        _ = o.isAt("0.9.9", by: by, newest: "1.0.0", host: "Studio", now: t)
        if case .info = o.item, !o.ask(now: t), o.due(host: "Studio", now: t + 60) == nil { check(true, "only told: \(by)") } else { check(false, "only told: \(by)") }
    }
    var menu = SessionMenuState(computer: "Studio", streaming: true)
    check(SessionMenu.submenu(.updateGlide, menu) == nil, "nothing to update: not in the menu")
    menu.hostGlide = .offer("0.9.9")
    check(SessionMenu.submenu(.updateGlide, menu)?.last == .command(.updateHost, "Update Now"), "the menu offers it")
    check(SessionMenu.build(menu).contains { if case .submenu(.updateGlide, _) = $0 { return true } else { return false } }, "the offer is in the Controls menu")
    menu.hostGlide = .info("It has an older Glide")
    check(SessionMenu.submenu(.updateGlide, menu) == nil && SessionMenu.build(menu).contains(.info("It has an older Glide")), "only told in the menu")
    menu.streaming = false
    check(!SessionMenu.build(menu).contains(.info("It has an older Glide")), "not while disconnected")
    var m = UpdateMemory()
    m.seen = ["a": .init(number: 1, version: "1.1.0"), "b": .init(number: 2, version: "1.0.9")]
    check(HostGlide.newest(own: "1.0.0", memory: m) == "1.1.0" && HostGlide.newest(own: "1.2.0", memory: m) == "1.2.0", "the newest version known here")
}
