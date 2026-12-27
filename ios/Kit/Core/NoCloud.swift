import Foundation

// Glide Cloud isn't part of the app. These names are all that the shared files need of it.

/// CloudTypes.swift throws it.
public enum CloudError: Error { case invalid(String), decoding(String) }

/// Cloud/CloudPolicy.swift; no managed sessions here, so nothing asks these about files.
enum ManagedPermissions {
    static func effective(_ p: CloudPermissions) -> CloudPermissions { p }
    static func hostAcceptsFiles(_ p: CloudPermissions) -> Bool { false }
    static func hostSendsFiles(_ p: CloudPermissions) -> Bool { false }
    static func viewerSendsCopiedFiles(_ p: CloudPermissions) -> Bool { false }
    static func hostSendsCopiedFiles(_ p: CloudPermissions) -> Bool { false }
    static func viewerMaySend(_ m: ClientMessage, _ p: CloudPermissions) -> Bool { false }
}

/// HostDisks.swift, which shows a Mac's folders to a viewer.
enum HostDisks {
    /// Free space for something that a person wants to have there. nil: the system doesn't say.
    static func room(_ dir: URL) -> UInt64? {
        #if os(Linux)
        return nil
        #else
        let v = try? dir.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey, .volumeAvailableCapacityKey])
        let most = max(v?.volumeAvailableCapacityForImportantUsage ?? 0, Int64(v?.volumeAvailableCapacity ?? 0))
        return most > 0 ? UInt64(most) : nil
        #endif
    }
}
