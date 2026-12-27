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

// Files (FileTransfer.swift).

/// Linux has no mark for downloads: none is set, and none is found.
public let XATTR_NOFOLLOW: Int32 = 1
@discardableResult
public func setxattr(_ path: UnsafePointer<CChar>, _ name: UnsafePointer<CChar>, _ value: UnsafeRawPointer?, _ size: Int, _ position: UInt32, _ options: Int32) -> Int32 { errno = ENOTSUP; return -1 }
@discardableResult
public func fsetxattr(_ fd: Int32, _ name: UnsafePointer<CChar>, _ value: UnsafeRawPointer?, _ size: Int, _ position: UInt32, _ options: Int32) -> Int32 { errno = ENOTSUP; return -1 }
public func getxattr(_ path: UnsafePointer<CChar>, _ name: UnsafePointer<CChar>, _ value: UnsafeMutableRawPointer?, _ size: Int, _ position: UInt32, _ options: Int32) -> Int { errno = ENOTSUP; return -1 }

public let SYNC_VOLUME_WAIT: Int32 = 2
@discardableResult
public func fsync_volume_np(_ fd: Int32, _ flags: Int32) -> Int32 { fsync(fd) }

/// `RENAME_NOREPLACE` of Linux's `renameat2`, looked up by name: not every version of Swift shows it.
public let RENAME_EXCL: Int32 = 1
private typealias RenameAt2 = @convention(c) (Int32, UnsafePointer<CChar>, Int32, UnsafePointer<CChar>, UInt32) -> Int32
private let renameAt2 = dlsym(nil, "renameat2").map { unsafeBitCast($0, to: RenameAt2.self) }
@discardableResult
public func renameatx_np(_ from: Int32, _ old: UnsafePointer<CChar>, _ to: Int32, _ new: UnsafePointer<CChar>, _ flags: UInt32) -> Int32 {
    guard let renameAt2 else { errno = ENOSYS; return -1 }
    return renameAt2(from, old, to, new, flags)
}
@discardableResult
public func renamex_np(_ old: UnsafePointer<CChar>, _ new: UnsafePointer<CChar>, _ flags: UInt32) -> Int32 { renameatx_np(AT_FDCWD, old, AT_FDCWD, new, flags) }

extension stat {
    public var st_mtimespec: timespec { st_mtim }
}
extension dirent {
    public var d_namlen: UInt16 { withUnsafeBytes(of: d_name) { UInt16($0.prefix { $0 != 0 }.count) } }
}
/// `tv_usec` is an `Int32` on Darwin.
extension timeval {
    public init(tv_sec: Int, tv_usec: Int32) { self.init(tv_sec: tv_sec, tv_usec: Int(tv_usec)) }
}
