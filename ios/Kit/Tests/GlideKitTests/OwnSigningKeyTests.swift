import Foundation
import XCTest
@testable import GlideCore
#if canImport(Security)
import Security
#endif

final class OwnSigningKeyTests: XCTestCase {
    private typealias Store = OwnSigningKey
    private let x = Data(repeating: 7, count: 32)

    func testBinding() throws {
        var other = x
        other[31] += 1
        let name = try Store.name(.viewer, x)
        XCTAssertNotEqual(name, try Store.name(.viewer, other))
        XCTAssertNotEqual(name, try Store.name(.host, x))
        XCTAssertThrowsError(try Store.name(.host, x.dropLast()))
    }

    func testReadBackAndRace() throws {
        let name = try Store.name(.viewer, x)
        // Fixed test bytes only. A competing add wins between lookup and insert.
        var record: Data?
        func read(_ bytes: UnsafeMutableRawBufferPointer) -> Bool {
            guard let record else { return false }
            record.copyBytes(to: bytes)
            return true
        }
        let first = try Store.load(name, read: read, add: { record = Data($0); return true },
                                   fill: { $0.initializeMemory(as: UInt8.self, repeating: 1) })
        XCTAssertEqual(first.how, .created)
        let winner = record
        record = nil
        let second = try Store.load(name, read: read, add: { _ in record = winner; return false },
                                    fill: { $0.initializeMemory(as: UInt8.self, repeating: 2) })
        XCTAssertEqual(second.how, .anotherWriter)
        XCTAssertEqual(first.publicKey, second.publicKey)
        record = nil
        XCTAssertThrowsError(try Store.load(name, read: read, add: { _ in record = winner; return true },
                                            fill: { $0.initializeMemory(as: UInt8.self, repeating: 3) })) {
            XCTAssertEqual($0 as? Store.Failure, .readBack)
        }
        record?[3] ^= 1
        XCTAssertThrowsError(try Store.load(name, read: read, add: { _ in XCTFail(); return false })) {
            XCTAssertEqual($0 as? Store.Failure, .damaged)
        }
        record = nil
        XCTAssertThrowsError(try Store.load(name, read: read, add: { _ in XCTFail(); return false },
                                            fill: { _ in throw Store.Failure.random })) {
            XCTAssertEqual($0 as? Store.Failure, .random)
        }
    }

    #if !os(iOS)
    func testOnlyOldTemporaryFilesForThisRoleAreRemoved() throws {
        let fm = FileManager.default
        let dir = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: dir) }
        try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let host = try Store.name(.host, x), viewer = try Store.name(.viewer, x)
        func tmp(_ name: String, _ digit: String) -> URL {
            dir.appendingPathComponent(name + "." + String(repeating: digit, count: 32) + ".tmp")
        }
        let old = tmp(host, "a"), fresh = tmp(host, "b"), other = tmp(viewer, "c")
        let folder = tmp(host, "d"), link = tmp(host, "e"), malformed = tmp(host, "z")
        let extra = old.appendingPathExtension("bak")
        try fm.createDirectory(at: folder, withIntermediateDirectories: false)
        for path in [old, other, malformed, extra] {
            try Data().write(to: path)
            try fm.setAttributes([.modificationDate: Date(timeIntervalSinceNow: -172800)], ofItemAtPath: path.path)
        }
        try Data().write(to: fresh)
        try fm.createSymbolicLink(at: link, withDestinationURL: other)
        _ = try Store.file(beside: dir.appendingPathComponent("host-key"), role: .host, xPublic: x)
        XCTAssertFalse(fm.fileExists(atPath: old.path))
        for path in [fresh, other, folder, link, malformed, extra] {
            XCTAssertTrue(fm.fileExists(atPath: path.path))
        }
    }

    func testDirectorySyncBeforeUse() throws {
        let fm = FileManager.default
        let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? fm.removeItem(at: root) }
        for race in [false, true] {
            let dir = root.appendingPathComponent(race ? "race" : "first")
            try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let path = dir.appendingPathComponent("host-key")
            var events = [String](), winner: Data?
            func run(fail: Bool) throws -> Store {
                events.removeAll()
                return try Store.file(beside: path, role: .host, xPublic: x, step: { event in
                    events.append(event)
                    if race && event == "flushed" {
                        winner = try? Store.file(beside: path, role: .host, xPublic: x).publicKey
                    }
                }, syncDirectory: { fd in
                    events.append("sync")
                    var st = stat()
                    XCTAssertTrue(fstat(fd, &st) == 0 && st.st_mode & S_IFMT == S_IFDIR)
                    return !fail && fsync(fd) == 0
                })
            }
            XCTAssertThrowsError(try run(fail: true)) { XCTAssertEqual($0 as? Store.Failure, .write) }
            let prefix = ["drawn", "opened", "partial", "written", "flushed"] + (race ? [] : ["linked"])
            XCTAssertEqual(events, prefix + ["published", "verified", "sync"])
            XCTAssertThrowsError(try run(fail: true)) { XCTAssertEqual($0 as? Store.Failure, .write) }
            XCTAssertEqual(events, ["verified", "sync"])
            let retry = try run(fail: false)
            XCTAssertEqual(retry.how, .existing)
            XCTAssertEqual(events, ["verified", "sync", "synced"])
            if race { XCTAssertEqual(retry.publicKey, winner) }
            XCTAssertEqual(retry.publicKey, try Store.file(beside: path, role: .host, xPublic: x).publicKey)
        }
    }
    #endif

    #if canImport(Security)
    func testKeychain() throws {
        let name = try Store.name(.viewer, x)
        var saved: NSData?
        var status = errSecItemNotFound
        var adds = 0
        func load() throws -> Store {
            try Store.keychain(xPublic: x, copy: { query, result in
                let q = query as NSDictionary
                XCTAssertEqual(q[kSecAttrService] as? String, "dev.getglide.ios.identity")
                XCTAssertEqual(q[kSecAttrAccount] as? String, name)
                XCTAssertEqual(q[kSecClass] as? String, kSecClassGenericPassword as String)
                XCTAssertEqual(q[kSecReturnData] as? Bool, true)
                if status == errSecSuccess { result?.pointee = saved }
                return status
            }, insert: { query, _ in
                let q = query as NSDictionary
                XCTAssertEqual(q[kSecAttrAccessible] as? String, kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
                XCTAssertEqual(q[kSecAttrAccount] as? String, name)
                adds += 1
                status = errSecSuccess
                if saved != nil { return errSecDuplicateItem }
                guard let value = q[kSecValueData] as? NSData else { return errSecParam }
                saved = NSData(bytes: value.bytes, length: value.length)
                return errSecSuccess
            })
        }
        let first = try load()
        XCTAssertEqual(first.how, .created)
        XCTAssertEqual(try load().how, .existing)
        status = errSecItemNotFound
        let other = try load()
        XCTAssertEqual(other.how, .anotherWriter)
        XCTAssertEqual(other.publicKey, first.publicKey)
        status = errSecInteractionNotAllowed
        XCTAssertThrowsError(try load()) { XCTAssertEqual($0 as? Store.Failure, .unreadable) }
        status = errSecSuccess
        saved = NSData()
        XCTAssertThrowsError(try load()) { XCTAssertEqual($0 as? Store.Failure, .damaged) }
        XCTAssertEqual(adds, 2)
    }
    #endif
}
