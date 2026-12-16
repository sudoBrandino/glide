import Darwin
import Foundation
import GlideCore

final class HostLog: @unchecked Sendable {
    static let shared = HostLog()

    private let lock = NSLock()
    private let timestamp = ISO8601DateFormatter()
    private var file: URL?
    private var nextRotationAttempt = DispatchTime.now()
    private static let maxBytes = 10 * 1024 * 1024
    private static let rotationRetryDelay: TimeInterval = 60

    private init() {
        timestamp.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        timestamp.timeZone = .current
    }

    /// The standard log file: ~/Library/Logs/glide-host.log, or glide-host.log in
    /// $GLIDE_HOST_CONFIG_DIR when that is set, so a test or second instance with its own config
    /// folder never appends to (or rotates) the installed host's log.
    static var standardURL: URL {
        if let d = ProcessInfo.processInfo.environment["GLIDE_HOST_CONFIG_DIR"], !d.isEmpty {
            return URL(fileURLWithPath: d, isDirectory: true).appendingPathComponent("glide-host.log")
        }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/glide-host.log")
    }

    /// Only the primary host manages the standard log. Terminal output and custom redirects stay
    /// in the hands of the caller.
    func manageStandardLog() {
        lock.withLock {
            let url = Self.standardURL
            var path = stat(), stream = stat()
            guard lstat(url.path, &path) == 0, fstat(STDERR_FILENO, &stream) == 0,
                  Self.sameFile(path, stream), (path.st_mode & S_IFMT) == S_IFREG else { return }
            file = url
            rotateStandardLog()
        }
    }

    /// One line: control characters become spaces and the text is capped (LogText), since many
    /// messages carry text from a viewer, a server or a device.
    func write(_ message: String) {
        let text = LogText.oneLine(message)
        lock.withLock {
            rotateStandardLog()
            let line = "[\(timestamp.string(from: Date()))] \(text)\n"
            try? FileHandle.standardError.write(contentsOf: Data(line.utf8))
        }
    }

    /// Called with lock held. A full disk or permission error gets one retry per minute.
    private func rotateStandardLog() {
        guard let file, DispatchTime.now() >= nextRotationAttempt else { return }
        var stream = stat()
        guard fstat(STDERR_FILENO, &stream) == 0, stream.st_size >= Self.maxBytes else { return }
        if !Self.rotateIfNeeded(file, maxBytes: Self.maxBytes, stderr: STDERR_FILENO, stdout: STDOUT_FILENO) {
            nextRotationAttempt = .now() + Self.rotationRetryDelay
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
        let fm = FileManager.default
        let stage = file.deletingLastPathComponent().appendingPathComponent(".glide-log-\(UUID().uuidString)", isDirectory: true)
        do {
            try fm.createDirectory(at: stage, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        } catch {
            return false
        }
        let previous = stage.appendingPathComponent("previous").path
        let replacement = stage.appendingPathComponent("replacement").path
        var hasPrevious = false
        defer { if !hasPrevious { try? fm.removeItem(at: stage) } }

        // Make sure a new log can be created before touching either existing log.
        let prepared = open(replacement, O_WRONLY | O_CREAT | O_EXCL | O_APPEND, 0o600)
        guard prepared >= 0 else { return false }
        defer { close(prepared) }
        guard lstat(file.path, &path) == 0, sameFile(stream, path), rename(file.path, previous) == 0 else { return false }
        hasPrevious = true

        let active: Int32
        if renamex_np(replacement, file.path, UInt32(RENAME_EXCL)) == 0 {
            active = prepared
        } else if errno == EEXIST {
            // Another opener created the new path. Append there without following a symlink.
            active = open(file.path, O_WRONLY | O_APPEND | O_NOFOLLOW | O_NONBLOCK)
        } else {
            active = -1
        }
        defer { if active >= 0, active != prepared { close(active) } }
        var newStream = stat()
        guard active >= 0, fstat(active, &newStream) == 0, (newStream.st_mode & S_IFMT) == S_IFREG,
              !sameFile(stream, newStream), dup2(active, stderr) >= 0 else {
            // If a competing file occupies the path, preserve the old log in staging.
            if renamex_np(previous, file.path, UInt32(RENAME_EXCL)) == 0 { hasPrevious = false }
            return false
        }
        if redirectOut { _ = dup2(active, stdout) }
        guard rename(previous, archive) == 0 else { return false }
        hasPrevious = false
        return true
    }
}

func log(_ message: String) {
    HostLog.shared.write(message)
}

/// The viewer side of Glide.app (computer list, viewer sessions, the viewer's Glide Cloud
/// connection): the same timestamped, written-per-line log as the host, tagged "viewer:". Never
/// `print`: launchd can point stdout at glide-host.log too, and stdout to a file is block-buffered,
/// so those lines would land there untimestamped, all at once, when the app exits.
/// Control characters (newlines included) become spaces, so text from a server or a peer can't
/// fake an extra log line.
func viewerLog(_ message: String) {
    HostLog.shared.write("viewer: \(message)")  // made one line by HostLog.write
}
