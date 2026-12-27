import Foundation
import GlideCore

/// What a session says about its transfers.
enum FileWords {
    static let interrupted = "File transfer interrupted: connection lost"
    static let notConnected = "The files weren't sent: there is no connection."

    /// nil: the screen shows it in another way (`LinkState.files`, `SessionLink.onReceived`).
    static func text(_ n: ViewerFiles.Notice, _ name: String) -> String? {
        switch n {
        case .started, .goesOn, .received: return nil
        case let .sent(files, _): return "Sent \(FileOffers.fileText(files)) to \(name)"
        case let .failed(why), let .info(why): return why
        case .paused: return "File transfer paused: connection lost. It goes on when the connection is back"
        }
    }
}

/// The folder for files that came from other computers. Only on this device: it isn't in a backup, and can't be read
/// after a restart until the device was unlocked once. (A transfer goes on while the device locks itself.) They stay until
/// the person deletes them. Any thread.
public struct ReceivedFiles: Sendable {
    public struct Item: Identifiable, Equatable, Sendable {
        public var url: URL
        public var isFolder: Bool
        /// Of everything in it.
        public var bytes: UInt64
        public var date: Date
        public var id: URL { url }
        public var name: String { url.lastPathComponent }
    }

    public let folder: URL
    public init(directory: URL) { folder = directory.appendingPathComponent("Received", isDirectory: true) }

    /// Before the first file is in it.
    public func prepare() throws {
        var dir = folder
        #if os(iOS)
        let protection: [FileAttributeKey: Any] = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: protection)
        try FileManager.default.setAttributes(protection, ofItemAtPath: dir.path)
        #else
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        #endif
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try dir.setResourceValues(values)
    }

    /// The newest first. What is still arriving is in a hidden folder, or, in a folder that comes as a whole, already there.
    public func all() -> [Item] {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey]
        let found = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: Array(keys), options: .skipsHiddenFiles)) ?? []
        return found.map { u in
            let v = try? u.resourceValues(forKeys: keys), isFolder = v?.isDirectory == true
            return Item(url: u, isFolder: isFolder, bytes: isFolder ? Self.size(of: u) : UInt64(v?.fileSize ?? 0), date: Self.arrival(u) ?? v?.contentModificationDate ?? .distantPast)
        }.sorted { $0.date == $1.date ? $0.name.localizedStandardCompare($1.name) == .orderedAscending : $0.date > $1.date }
    }

    public var isEmpty: Bool {
        ((try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil, options: .skipsHiddenFiles)) ?? []).isEmpty
    }

    /// Only what is in this folder.
    public func delete(_ item: Item) throws {
        guard item.url.deletingLastPathComponent().standardizedFileURL.path == folder.standardizedFileURL.path else { return }
        try FileManager.default.removeItem(at: item.url)
    }

    /// A file keeps the date it had on the other computer, so that one says nothing about when it came.
    private static func arrival(_ u: URL) -> Date? {
        #if os(Linux)
        return nil
        #else
        return (try? u.resourceValues(forKeys: [.addedToDirectoryDateKey]))?.addedToDirectoryDate
        #endif
    }

    private static func size(of folder: URL) -> UInt64 {
        guard let all = FileManager.default.enumerator(at: folder, includingPropertiesForKeys: [.fileSizeKey]) else { return 0 }
        return all.reduce(0) { $0 + UInt64((($1 as? URL).flatMap { try? $0.resourceValues(forKeys: [.fileSizeKey]) })?.fileSize ?? 0) }
    }
}

/// Files that the person picked, held for as long as a transfer needs them. An app may read what was picked only for a
/// moment, and a transfer can take long, and go on after a lost connection. So they are copied into a folder of Glide's
/// own, which goes away with the transfer (`DropFolder`). Within the device's own storage a copy takes no space.
public enum OutgoingFiles {
    public struct Held {
        public var urls: [URL] = []
        public let folder: DropFolder
    }

    /// Takes a while for what is in a cloud or on another disk. nil: `cancelled` said so. Throws a text for the person.
    public static func hold(_ picked: [URL], cancelled: () -> Bool = { false }) throws -> Held? {
        var held = Held(folder: try DropFolder())
        for (i, u) in picked.enumerated() {
            if cancelled() { return nil }
            do { held.urls.append(try copy(u, into: held.folder.part(i))) } catch { throw Unreadable(name: u.lastPathComponent, error) }
        }
        return cancelled() ? nil : held
    }

    public struct Unreadable: Error, CustomStringConvertible {
        public let description: String
        init(name: String, _ e: Error) {
            let full = (e as NSError).domain == NSCocoaErrorDomain && (e as NSError).code == CocoaError.fileWriteOutOfSpace.rawValue
            description = full ? "There isn't enough free space here to send “\(name)”." : "“\(name)” can't be read, so nothing was sent."
        }
    }

    /// A photo that the library doesn't give.
    public struct Missing: Error, CustomStringConvertible {
        public let description = "Something you picked can't be read, so nothing was sent."
        public init() {}
    }

    private static func copy(_ u: URL, into dir: URL) throws -> URL {
        let to = dir.appendingPathComponent(u.lastPathComponent)
        #if os(Linux)
        try FileManager.default.copyItem(at: u, to: to)
        #else
        let scoped = u.startAccessingSecurityScopedResource()
        defer { if scoped { u.stopAccessingSecurityScopedResource() } }
        // Fetches what is only in the cloud, and waits for a program that is writing to it.
        var refused: NSError?, failed: Error?
        NSFileCoordinator().coordinate(readingItemAt: u, options: .withoutChanges, error: &refused) { from in
            do { try FileManager.default.copyItem(at: from, to: to) } catch { failed = error }
        }
        if let e = refused ?? failed { throw e }
        #endif
        return to
    }
}
