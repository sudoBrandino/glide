import CryptoKit
import Foundation
import GlideCore

/// The last picture of each computer, for the list: one JPEG for each pinned key. Only on this device: it can't be read
/// while the device is locked, and isn't in a backup. There is none without the switch ("Keep the last picture"), or of a
/// computer that isn't in the list with its key. Any thread.
public final class KeptPictures: @unchecked Sendable {
    public let folder: URL
    private let lock = NSLock()

    public init(directory: URL) { folder = directory.appendingPathComponent("Pictures", isDirectory: true) }

    /// Saves a picture if there may be one. `key`: the host key that the computer proved in the session that it is from.
    /// `wanted`: the switch, as it is now and not when the session began. Returns whether it was saved.
    public func save(_ jpeg: Data, of key: Data, wanted: Bool, _ c: ViewerConfig) throws -> Bool {
        guard wanted, c.listedKeys.contains(key) else { return false }
        return try lock.withLock {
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
            return true
        }
    }

    public func picture(of key: Data) -> Data? { lock.withLock { try? Data(contentsOf: file(key)) } }

    /// Deletes every picture that may not be there any more. After each change of the list or of the switch.
    public func tidy(wanted: Bool, _ c: ViewerConfig) throws {
        let keys = wanted ? c.listedKeys : []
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

extension ViewerConfig {
    /// The keys of the computers in the list. A pinned key without an entry isn't one of them.
    public var listedKeys: Set<Data> { Set(connections.compactMap { $0.target.flatMap(pinnedKey) }) }
}
