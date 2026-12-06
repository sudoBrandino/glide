import Darwin
import Foundation

final class HostLog: @unchecked Sendable {
    static let shared = HostLog()

    private let lock = NSLock()
    private let timestamp = ISO8601DateFormatter()
    private var file: URL?
    private static let maxBytes = 10 * 1024 * 1024

    private init() {
        timestamp.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        timestamp.timeZone = .current
    }

    /// Only the primary host manages the standard log. Terminal output and custom redirects stay
    /// in the hands of the caller.
    func manageStandardLog() {
        lock.withLock {
            let url = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/glide-host.log")
            var path = stat(), stream = stat()
            guard lstat(url.path, &path) == 0, fstat(STDERR_FILENO, &stream) == 0,
                  Self.sameFile(path, stream), (path.st_mode & S_IFMT) == S_IFREG else { return }
            file = url
            _ = Self.rotateIfNeeded(url, maxBytes: Self.maxBytes, stderr: STDERR_FILENO, stdout: STDOUT_FILENO)
        }
    }

    func write(_ message: String) {
        lock.withLock {
            if let file {
                _ = Self.rotateIfNeeded(file, maxBytes: Self.maxBytes, stderr: STDERR_FILENO, stdout: STDOUT_FILENO)
            }
            let line = "[\(timestamp.string(from: Date()))] \(message)\n"
            try? FileHandle.standardError.write(contentsOf: Data(line.utf8))
        }
    }

    private static func sameFile(_ lhs: stat, _ rhs: stat) -> Bool {
        lhs.st_dev == rhs.st_dev && lhs.st_ino == rhs.st_ino
    }

    /// Retains one archive. Rebind inherited descriptors because renaming the file alone leaves
    /// this process writing into the archive. A console or a separately redirected stdout is left alone.
    @discardableResult
    static func rotateIfNeeded(_ file: URL, maxBytes: Int, stderr: Int32, stdout: Int32) -> Bool {
        var stream = stat(), path = stat(), out = stat()
        guard fstat(stderr, &stream) == 0, (stream.st_mode & S_IFMT) == S_IFREG,
              stream.st_size >= maxBytes, lstat(file.path, &path) == 0, sameFile(stream, path) else { return false }
        let redirectOut = fstat(stdout, &out) == 0 && sameFile(stream, out)
        let archive = file.path + ".1"
        guard rename(file.path, archive) == 0 else { return false }
        let fd = open(file.path, O_WRONLY | O_CREAT | O_EXCL | O_APPEND, 0o600)
        guard fd >= 0 else {
            // Do not overwrite a new path if another process opened the log after the rename.
            if errno != EEXIST { _ = rename(archive, file.path) }
            return false
        }
        defer { close(fd) }
        guard dup2(fd, stderr) >= 0 else {
            _ = rename(archive, file.path)
            return false
        }
        if redirectOut { _ = dup2(fd, stdout) }
        return true
    }
}

func log(_ message: String) {
    HostLog.shared.write(message)
}
