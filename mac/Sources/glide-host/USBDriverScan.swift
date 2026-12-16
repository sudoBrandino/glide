import Foundation
import GlideCore

/// The installed kexts' and dexts' USB personalities that match by vendor and product whatever
/// the class (USBDriverIndex): read from their Info.plists, once at first use and again in the
/// background when a session starts offering USB and the last read is over 5 minutes old (a
/// driver installed since is seen by the next session after that).
enum USBDriverScan {
    static let roots = ["/System/Library/Extensions", "/Library/Extensions", "/System/Library/DriverExtensions",
                        "/Library/DriverExtensions", "/Library/SystemExtensions"]
    private static let lock = NSLock()
    private static var cached: (index: USBDriverIndex, at: TimeInterval)?
    private static var refreshing = false
    private static let refreshAfter: TimeInterval = 300

    /// The index, read now if it never was (blocks the caller once, for a few hundred ms).
    static var index: USBDriverIndex {
        lock.lock()
        if let c = cached { lock.unlock(); return c.index }
        lock.unlock()
        return refreshNow()
    }

    /// The refusal text for these IDs, if a driver matches them (HostUSBDevices.driverMatch).
    static func match(vendor: UInt16, product: UInt16) -> String? { index.match(vendor: vendor, product: product)?.name }

    /// Read again in the background if the last read is old (or never happened).
    static func refreshIfStale() {
        lock.lock()
        let stale = !refreshing && (cached.map { ProcessInfo.processInfo.systemUptime - $0.at > refreshAfter } ?? true)
        if stale { refreshing = true }
        lock.unlock()
        guard stale else { return }
        DispatchQueue.global(qos: .utility).async {
            _ = refreshNow()
            lock.withLock { refreshing = false }
        }
    }

    @discardableResult
    private static func refreshNow() -> USBDriverIndex {
        let start = ProcessInfo.processInfo.systemUptime
        let i = USBDriverIndex.scan(roots: roots)
        let now = ProcessInfo.processInfo.systemUptime
        lock.withLock { cached = (i, now) }
        log(String(format: "usb: %d driver personalities match by vendor and product, whatever the class (read in %.0f ms)", i.count, (now - start) * 1000))
        return i
    }
}
