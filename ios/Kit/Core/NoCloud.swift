import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

// Glide Cloud isn't part of the app. These names are all that the shared files need of it.

/// CloudTypes.swift and CloudWebSocket.swift throw it.
public enum CloudError: Error { case invalid(String), decoding(String), transport(String) }

/// Cloud/CloudClient.swift. Here it is only for the connection to a meeting point (`AwayLine`): it keeps nothing, sends no
/// cookies and follows no redirects.
public final class URLSessionTransport: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    public static let shared = URLSessionTransport()
    public private(set) var session: URLSession!

    override private init() {
        super.init()
        let c = URLSessionConfiguration.ephemeral
        #if !os(Linux)
        c.tlsMinimumSupportedProtocolVersion = .TLSv12
        c.waitsForConnectivity = false
        #endif
        c.httpCookieAcceptPolicy = .never
        c.httpShouldSetCookies = false
        c.urlCache = nil
        c.requestCachePolicy = .reloadIgnoringLocalCacheData
        session = URLSession(configuration: c, delegate: self, delegateQueue: nil)
    }

    public func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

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
