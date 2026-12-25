import CryptoKit
import Foundation

/// The last picture of each computer, for the list: one JPEG for each pinned key. Only on this device: it can't be read
/// while the device is locked, and isn't in a backup. Any thread.
public final class KeptPictures: @unchecked Sendable {
    public let folder: URL
    private let lock = NSLock()

    public init(directory: URL) { folder = directory.appendingPathComponent("Pictures", isDirectory: true) }

    /// `key`: the host key that the computer proved in the session that the picture is from.
    public func save(_ jpeg: Data, of key: Data) throws {
        try lock.withLock {
            var dir = folder
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            // Before the first picture is in it.
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try dir.setResourceValues(values)
            #if os(iOS)
            try jpeg.write(to: file(key), options: [.atomic, .completeFileProtection])
            #else
            try jpeg.write(to: file(key), options: .atomic)
            #endif
        }
    }

    public func picture(of key: Data) -> Data? { lock.withLock { try? Data(contentsOf: file(key)) } }

    /// Deletes everything but the pictures of these computers. `[]`: everything.
    public func keepOnly(_ keys: Set<Data>) throws {
        try lock.withLock {
            guard FileManager.default.fileExists(atPath: folder.path) else { return }
            let names = Set(keys.map(name))
            for f in try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil) where !names.contains(f.lastPathComponent) {
                try FileManager.default.removeItem(at: f)
            }
        }
    }

    private func name(_ key: Data) -> String { SHA256.hash(data: key).map { String(format: "%02x", $0) }.joined() + ".jpg" }
    private func file(_ key: Data) -> URL { folder.appendingPathComponent(name(key)) }
}
