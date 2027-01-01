import Foundation
import GlideCore

/// Workers exit without unwinding. A stale temporary name must never be read as a key.
func ownKeyWorker(_ dir: URL, _ job: String) throws {
    let result = try OwnSigningKey.file(beside: dir.appendingPathComponent("host-key"), role: .host,
                                        xPublic: Data(repeating: 7, count: 32)) { step in
        if step == job { _exit(77) }
        if step == "flushed", job == "a" || job == "b" {
            guard FileManager.default.createFile(atPath: dir.appendingPathComponent(job).path, contents: nil) else { _exit(2) }
            let peer = dir.appendingPathComponent(job == "a" ? "b" : "a")
            let start = Date()
            while !FileManager.default.fileExists(atPath: peer.path) {
                if Date().timeIntervalSince(start) > 15 { _exit(3) }
                usleep(10_000)
            }
        }
    }
    try result.publicKey.write(to: dir.appendingPathComponent(String(describing: result.how)))
}

func ownKeyTests() throws {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appendingPathComponent("glide-own-key-\(UUID().uuidString)")
    defer { try? fm.removeItem(at: root) }
    func folder(_ name: String) throws -> URL {
        let dir = root.appendingPathComponent(name)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        return dir
    }
    func start(_ dir: URL, _ job: String) throws -> Process {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: CommandLine.arguments[0])
        process.arguments = ["--own-key-worker", dir.path, job]
        try process.run()
        return process
    }
    let x = Data(repeating: 7, count: 32)
    func load(_ dir: URL) throws -> OwnSigningKey {
        try OwnSigningKey.file(beside: dir.appendingPathComponent("host-key"), role: .host, xPublic: x)
    }
    for job in ["drawn", "opened", "partial", "written", "flushed", "linked", "published", "verified", "synced"] {
        let dir = try folder(job), worker = try start(dir, job)
        worker.waitUntilExit()
        let found = try load(dir), again = try load(dir)
        let present = ["linked", "published", "verified", "synced"].contains(job)
        check(worker.terminationStatus == 77 && found.how == (present ? .existing : .created) &&
              again.how == .existing && found.publicKey == again.publicKey, "signing key after exit at \(job)")
    }
    let dir = try folder("race"), a = try start(dir, "a"), b = try start(dir, "b")
    a.waitUntilExit()
    b.waitUntilExit()
    let first = try Data(contentsOf: dir.appendingPathComponent("created"))
    let second = try Data(contentsOf: dir.appendingPathComponent("anotherWriter"))
    let stored = try load(dir)
    check(a.terminationStatus == 0 && b.terminationStatus == 0 && first == second && first == stored.publicKey,
          "two writers use the published signing key")
    let files = try fm.contentsOfDirectory(atPath: dir.path)
    check(files.count == 5, "no temporary files after concurrent publication")
    guard let name = files.first(where: { $0.hasSuffix(".key") }) else { throw CocoaError(.fileNoSuchFile) }
    let path = dir.appendingPathComponent(name)
    var info = stat()
    check(lstat(path.path, &info) == 0 && info.st_mode & 0o777 == 0o600, "private signing key file")
    try fm.setAttributes([.posixPermissions: 0o644], ofItemAtPath: path.path)
    let restored = try load(dir)
    check(restored.publicKey == first && lstat(path.path, &info) == 0 && info.st_mode & 0o777 == 0o600,
          "tightened a restored signing key without replacing it")
    let link = root.appendingPathComponent("settings-link"), target = try folder("target"), other = try folder("other")
    try fm.createSymbolicLink(at: link, withDestinationURL: target)
    let linked = try OwnSigningKey.file(beside: link.appendingPathComponent("host-key"), role: .host, xPublic: x) { step in
        if step == "drawn" {
            try? fm.removeItem(at: link)
            try? fm.createSymbolicLink(at: link, withDestinationURL: other)
        }
    }
    let original = try load(target), current = try fm.destinationOfSymbolicLink(atPath: link.path)
    let untouched = try fm.contentsOfDirectory(atPath: other.path)
    check(original.publicKey == linked.publicKey && current == other.path && untouched.isEmpty,
          "repointing the settings link cannot redirect a signing key write")
    let viewer = try OwnSigningKey.file(beside: dir.appendingPathComponent("viewer-key"), role: .viewer, xPublic: x)
    check(viewer.publicKey != first, "host and viewer have independent keys")
    try Data(count: 64).write(to: path)
    do { _ = try load(dir); check(false, "accepted a damaged key") }
    catch OwnSigningKey.Failure.damaged { check(true, "damaged key rejected") }
    try fm.removeItem(at: path)
    try fm.createSymbolicLink(atPath: path.path, withDestinationPath: "missing")
    do { _ = try load(dir); check(false, "accepted a dangling link") }
    catch OwnSigningKey.Failure.unreadable { check(true, "unreadable key rejected") }
}
