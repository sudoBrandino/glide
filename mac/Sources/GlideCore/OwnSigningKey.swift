import CGlideMLDSA
import CryptoKit
import Foundation
#if canImport(Security)
import Security
#endif

/// Load after HostIdentity or ViewerIdentity on Mac, or Identity.load on iOS.
/// A failure leaves the X25519 identity alone.
package struct OwnSigningKey {
    package enum Role: String { case host, viewer }
    package enum Loaded {
        case existing
        /// Log creation for an existing X key. After a partial restore, peers see a new identity.
        case created
        case anotherWriter
    }
    package enum Failure: Error { case invalidPublicKey, unreadable, damaged, random, write, readBack }
    package let key: GlideMLDSA65
    package let how: Loaded
    package var publicKey: Data { key.publicKey }

    static let prefix = "glide-mldsa65-"
    static func name(_ role: Role, _ xPublic: Data) throws -> String {
        guard xPublic.count == 32 else { throw Failure.invalidPublicKey }
        return "\(prefix)\(role.rawValue)-\(Data(SHA256.hash(data: xPublic)).hex).key"
    }

    // The record is the 32-byte seed and a checksum over the name and seed.
    // Detect accidental damage and restore under a different name.
    private static func checksum(_ name: String, _ bytes: UnsafeRawBufferPointer) -> SHA256.Digest {
        var hash = SHA256()
        hash.update(data: Data(name.utf8))
        hash.update(bufferPointer: UnsafeRawBufferPointer(rebasing: bytes.prefix(32)))
        return hash.finalize()
    }

    private static func buffer<T>(_ body: (UnsafeMutableRawBufferPointer) throws -> T) rethrows -> T {
        try withUnsafeTemporaryAllocation(byteCount: 64, alignment: 1) { bytes in
            defer { glide_mldsa65_wipe(bytes.baseAddress, bytes.count) }
            return try body(bytes)
        }
    }

    static func random(_ bytes: UnsafeMutableRawBufferPointer) throws {
        guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, bytes.baseAddress!) == errSecSuccess else { throw Failure.random }
    }

    /// Only absence returns false from read. Only a competing writer returns false from add.
    static func load(_ name: String, read: (UnsafeMutableRawBufferPointer) throws -> Bool,
                     add: (UnsafeRawBufferPointer) throws -> Bool,
                     fill: (UnsafeMutableRawBufferPointer) throws -> Void = random,
                     step: (String) -> Void = { _ in }, beforeUse: () throws -> Void = {}) throws -> Self {
        try buffer { stored in
            var how = Loaded.existing
            if try !read(stored) {
                how = try buffer { candidate in
                    try fill(UnsafeMutableRawBufferPointer(rebasing: candidate.prefix(32)))
                    step("drawn")
                    let digest = checksum(name, UnsafeRawBufferPointer(candidate))
                    digest.withUnsafeBytes { candidate.suffix(32).copyBytes(from: $0) }
                    let won = try add(UnsafeRawBufferPointer(candidate))
                    step("published")
                    guard try read(stored), !won || stored.elementsEqual(candidate) else { throw Failure.readBack }
                    return won ? .created : .anotherWriter
                }
            }
            guard stored.suffix(32).elementsEqual(checksum(name, UnsafeRawBufferPointer(stored))) else { throw Failure.damaged }
            step("verified")
            try beforeUse()
            let key = try GlideMLDSA65(consuming: UnsafeMutableRawBufferPointer(rebasing: stored.prefix(32)))
            return Self(key: key, how: how)
        }
    }
}

#if canImport(Security)
extension OwnSigningKey {
    /// A separate generic password under the viewer's existing service. Never update
    /// an item, even if it is locked, malformed or unavailable on this device.
    package static func keychain(xPublic: Data) throws -> Self {
        try keychain(xPublic: xPublic, copy: SecItemCopyMatching, insert: SecItemAdd)
    }

    static func keychain(xPublic: Data,
                         copy: (CFDictionary, UnsafeMutablePointer<CFTypeRef?>?) -> OSStatus,
                         insert: (CFDictionary, UnsafeMutablePointer<CFTypeRef?>?) -> OSStatus) throws -> Self {
        let account = try name(.viewer, xPublic)
        let query: [CFString: Any] = [kSecClass: kSecClassGenericPassword,
                                     kSecAttrService: "dev.getglide.ios.identity", kSecAttrAccount: account]
        return try load(account, read: { bytes in
            var q = query, result: CFTypeRef?
            q[kSecReturnData] = true
            let status = copy(q as CFDictionary, &result)
            if status == errSecItemNotFound { return false }
            guard status == errSecSuccess else { throw Failure.unreadable }
            // The returned CFData belongs to Security. Copy once into wiped storage.
            guard let data = result as? NSData, data.length == bytes.count else { throw Failure.damaged }
            data.getBytes(bytes.baseAddress!, length: bytes.count)
            return true
        }, add: { bytes in
            var q = query
            q[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            q[kSecValueData] = NSData(bytesNoCopy: UnsafeMutableRawPointer(mutating: bytes.baseAddress!),
                                      length: bytes.count, freeWhenDone: false)
            switch insert(q as CFDictionary, nil) {
            case errSecSuccess: return true
            case errSecDuplicateItem: return false
            default: throw Failure.write
            }
        })
    }
}
#endif

#if !os(iOS)
extension OwnSigningKey {
    private static func flush(_ fd: Int32) -> Bool {
        fcntl(fd, F_FULLFSYNC) == 0 || fsync(fd) == 0
    }

    /// Both desktop roles store their X key as hex. Reopen the corresponding
    /// signing key from disk. GlideMLDSA65 signs and verifies on construction.
    package static func signingDigest(beside xFile: URL, role: Role) -> String? {
        guard let text = try? String(contentsOf: xFile, encoding: .utf8),
              let x = ViewerIdentity.parse(text)?.publicKey.rawRepresentation,
              let own = try? file(beside: xFile, role: role, xPublic: x, step: { _ in },
                                  existingOnly: true, syncDirectory: flush) else { return nil }
        return Data(SHA256.hash(data: own.publicKey)).hex
    }

    // Leave a day for other publishers, including older versions. Check
    // and unlink relative to the same private directory without following links.
    private static func removeStale(in dir: Int32, beside xFile: URL, role: Role) {
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: xFile.deletingLastPathComponent().path) else { return }
        let start = "\(prefix)\(role.rawValue)-"
        let cutoff = time(nil) - 86_400
        func hex(_ s: Substring, _ count: Int) -> Bool {
            s.utf8.count == count && s.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
        }
        for name in names where name.hasPrefix(start) {
            let parts = name.dropFirst(start.count).split(separator: ".", omittingEmptySubsequences: false)
            guard parts.count == 4, hex(parts[0], 64), parts[1] == "key", hex(parts[2], 32), parts[3] == "tmp" else { continue }
            var info = stat()
            guard fstatat(dir, name, &info, AT_SYMLINK_NOFOLLOW) == 0,
                  info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid(),
                  info.st_mtimespec.tv_sec < cutoff else { continue }
            unlinkat(dir, name, 0)
        }
    }

    /// Pass HostIdentity.url or ViewerPaths.key, next to the X key already loaded.
    package static func file(beside xFile: URL, role: Role, xPublic: Data, step: (String) -> Void = { _ in }) throws -> Self {
        try file(beside: xFile, role: role, xPublic: xPublic, step: step, syncDirectory: flush)
    }

    static func file(beside xFile: URL, role: Role, xPublic: Data, step: (String) -> Void,
                     existingOnly: Bool = false, syncDirectory: (Int32) -> Bool) throws -> Self {
        let name = try name(role, xPublic)
        // Follow the settings link once. Use this descriptor for every operation below it.
        let dir = open(xFile.deletingLastPathComponent().path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        guard dir >= 0 else { throw Failure.unreadable }
        defer { close(dir) }
        var st = stat()
        guard fstat(dir, &st) == 0, st.st_uid == geteuid(), st.st_mode & 0o7777 == 0o700 else { throw Failure.unreadable }
        if !existingOnly { removeStale(in: dir, beside: xFile, role: role) }
        return try load(name, read: { bytes in
            let fd = openat(dir, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK)
            if fd < 0 && errno == ENOENT && !existingOnly { return false }
            guard fd >= 0 else { throw Failure.unreadable }
            defer { close(fd) }
            var info = stat()
            guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_uid == geteuid() else { throw Failure.unreadable }
            if info.st_mode & 0o7777 != 0o600 {
                guard !existingOnly, fchmod(fd, 0o600) == 0, fstat(fd, &info) == 0, info.st_mode & 0o7777 == 0o600 else { throw Failure.unreadable }
            }
            guard info.st_size == bytes.count else { throw Failure.damaged }
            guard Darwin.read(fd, bytes.baseAddress!, bytes.count) == bytes.count else { throw Failure.unreadable }
            return true
        }, add: { bytes in
            var nonce = Data(count: 16)
            try nonce.withUnsafeMutableBytes { try random($0) }
            let tmp = "\(name).\(nonce.hex).tmp"
            let fd = openat(dir, tmp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
            guard fd >= 0 else { throw Failure.write }
            defer { unlinkat(dir, tmp, 0) }
            do {
                defer { close(fd) }
                step("opened")
                guard fchmod(fd, 0o600) == 0, Darwin.write(fd, bytes.baseAddress!, 32) == 32 else { throw Failure.write }
                step("partial")
                guard Darwin.write(fd, bytes.baseAddress! + 32, 32) == 32 else { throw Failure.write }
                step("written")
                guard flush(fd) else { throw Failure.write }
            }
            step("flushed")
            if linkat(dir, tmp, dir, name, 0) != 0 {
                if errno == EEXIST { return false }
                throw Failure.write
            }
            step("linked")
            return true
        }, step: step, beforeUse: {
            // We can see a name before its writer finishes syncing it, even on a reload.
            guard syncDirectory(dir) else { throw Failure.write }
            step("synced")
        })
    }
}
#endif
