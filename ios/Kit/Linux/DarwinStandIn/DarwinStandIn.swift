import Glibc
@_exported import Glibc

// What GlideCore's files take from Darwin and Linux calls something else. Tests on Linux only.

public let F_FULLFSYNC: Int32 = -1
public let CLOCK_UPTIME_RAW: clockid_t = CLOCK_MONOTONIC
public func clock_gettime_nsec_np(_ clock: clockid_t) -> UInt64 {
    var t = timespec()
    clock_gettime(clock, &t)
    return UInt64(t.tv_sec) * 1_000_000_000 + UInt64(t.tv_nsec)
}
/// Linux has it as another type, and has no `sin_len`.
public let SOCK_DGRAM = Int32(Glibc.SOCK_DGRAM.rawValue)
extension sockaddr_in {
    public var sin_len: UInt8 { get { 0 } set {} }
}
public func mkostemp(_ template: UnsafeMutablePointer<CChar>, _ flags: Int32) -> Int32 {
    let fd = mkstemp(template)
    if fd >= 0 { _ = fcntl(fd, F_SETFD, FD_CLOEXEC) }
    return fd
}

public let errSecSuccess: Int32 = 0
public let kSecRandomDefault: Int32 = 0
public func SecRandomCopyBytes(_ source: Int32, _ count: Int, _ bytes: UnsafeMutableRawPointer) -> Int32 {
    var system = SystemRandomNumberGenerator()
    for i in 0..<count { bytes.storeBytes(of: UInt8.random(in: 0...255, using: &system), toByteOffset: i, as: UInt8.self) }
    return 0
}
