import Foundation

/// The Unix socket `ssh` talks to when a Glide session forwards the PC's SSH agent (PROTOCOL.md
/// §7, kind 1; docs/SECURITY_KEYS.md "Using it"). It exists only while forwarding is on in a
/// session (SECURITY_KEYS.md §7.2, requirement 6): Glide binds it when the viewer switches the
/// SSH agent on and removes it when that ends, so `ssh` falls back to its other identities, or
/// (with the `Match exec` lines from `SSHAgentSetup`) to the user's usual agent.
///
/// Same-user only, like the control socket: the kernel-checked peer credentials (`getpeereid`)
/// are the access control, and every accepted connection from another uid is closed unread. The
/// socket's 0600 mode and its 0700 folder are a second layer. Each accepted connection is handed
/// to `onConnection` (non-blocking, close-on-exec, SO_NOSIGPIPE), which owns the fd from then on.
public final class AgentSocket: @unchecked Sendable {
    /// `~/Library/Application Support/Glide/agent/agent.sock` (the host's config folder, so
    /// $GLIDE_HOST_CONFIG_DIR moves it too).
    public static func defaultPath(configDir: URL) -> String {
        configDir.appendingPathComponent("agent", isDirectory: true).appendingPathComponent("agent.sock").path
    }

    /// `agent.pid` next to the socket: the pid of the Glide serving it, written once the socket
    /// listens and removed with it. The setup lines' `Match exec` test checks that process is
    /// alive (`kill -0`) without connecting, so a socket a crashed Glide left behind isn't used.
    public static func pidPath(socketPath: String) -> String {
        ((socketPath as NSString).deletingLastPathComponent as NSString).appendingPathComponent("agent.pid")
    }

    /// Writes `agent.pid` (0600, in our 0700 folder) atomically: a temp file renamed over it.
    static func writePid(socketPath: String) {
        let final = pidPath(socketPath: socketPath)
        let tmp = final + ".tmp"
        unlink(tmp)
        let fd = open(tmp, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { return }
        let bytes = Array("\(getpid())\n".utf8)
        let n = bytes.withUnsafeBufferPointer { Darwin.write(fd, $0.baseAddress, $0.count) }
        Darwin.close(fd)
        if n == bytes.count, Darwin.rename(tmp, final) == 0 { return }
        unlink(tmp)
    }

    /// A connection: its fd (owned by the callee) and the client's pid, when the kernel says.
    public typealias Handler = (_ fd: Int32, _ pid: pid_t?) -> Void

    public let path: String
    private let handler: Handler
    private let state = State()

    private final class State: @unchecked Sendable {
        let lock = NSLock()
        var listenFd: Int32 = -1
        var wakeRead: Int32 = -1
        var wakeWrite: Int32 = -1
        var boundDev: dev_t = 0
        var boundIno: ino_t = 0
        var started = false
        var stopped = false
        let loopDone = DispatchSemaphore(value: 0)
    }

    public init(path: String, handler: @escaping Handler) {
        self.path = path
        self.handler = handler
    }

    deinit { stop() }

    /// Creates the folder (0700, ours) and binds the socket (0600), replacing a stale one. Throws
    /// without touching the path when something still serves it.
    public func start() throws {
        state.lock.lock(); defer { state.lock.unlock() }
        guard !state.started else { throw ControlError.inUse(path) }
        var addr = try ControlServer.address(path)
        try Self.privateDirectory((path as NSString).deletingLastPathComponent)
        switch ControlServer.probe(path) {
        case .live: throw ControlError.inUse(path)
        case .failed(let e): throw ControlError.sys("probe \(path)", e)
        case .stale: unlink(path)
        }
        let s = socket(AF_UNIX, SOCK_STREAM, 0)
        guard s >= 0 else { throw ControlError.sys("socket", errno) }
        var ok = false
        defer { if !ok { Darwin.close(s) } }
        ControlServer.setCloexec(s)
        // Inherited by accepted sockets: a write to a client that hung up can't SIGPIPE us.
        guard ControlServer.setNoSigpipe(s) else { throw ControlError.sys("setsockopt SO_NOSIGPIPE", errno) }
        let rc = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(s, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
        guard rc == 0 else { throw ControlError.sys("bind \(path)", errno) }
        guard chmod(path, 0o600) == 0 else { let e = errno; unlink(path); throw ControlError.sys("chmod", e) }
        var node = stat()
        guard lstat(path, &node) == 0 else { let e = errno; unlink(path); throw ControlError.sys("lstat", e) }
        guard listen(s, 16) == 0 else { let e = errno; unlink(path); throw ControlError.sys("listen", e) }
        var p: [Int32] = [-1, -1]
        guard pipe(&p) == 0 else { let e = errno; unlink(path); throw ControlError.sys("pipe", e) }
        for f in p { ControlServer.setCloexec(f) }
        _ = fcntl(p[1], F_SETFL, fcntl(p[1], F_GETFL) | O_NONBLOCK)
        state.listenFd = s
        state.wakeRead = p[0]
        state.wakeWrite = p[1]
        state.boundDev = node.st_dev
        state.boundIno = node.st_ino
        state.started = true
        ok = true
        Self.writePid(socketPath: path)
        let st = state, h = handler
        Thread.detachNewThread { Self.acceptLoop(st, h) }
    }

    /// Removes a socket left at `path` by a Glide that didn't get to remove it (a crash, a
    /// `kill -9`), so `ssh` with the setup lines doesn't pick a dead agent over the user's own:
    /// only a socket of this user that nothing serves (connect refused). A live one, anything
    /// that isn't a socket, or one of another user is left alone. Returns whether it removed one.
    @discardableResult
    public static func removeStale(path: String) -> Bool {
        var st = stat()
        guard lstat(path, &st) == 0, st.st_mode & S_IFMT == S_IFSOCK, st.st_uid == geteuid() else { return false }
        guard ControlServer.probe(path) == .stale else { return false }
        unlink(pidPath(socketPath: path))
        return unlink(path) == 0
    }

    /// Stops accepting and removes the socket (only the node this one bound), idempotent.
    /// Connections already handed out stay with their owner.
    public func stop() {
        state.lock.lock()
        guard state.started, !state.stopped else { state.lock.unlock(); return }
        state.stopped = true
        var b = stat()
        if lstat(path, &b) == 0, b.st_dev == state.boundDev, b.st_ino == state.boundIno {
            unlink(path)
            unlink(Self.pidPath(socketPath: path))
        }
        var one: UInt8 = 1
        _ = write(state.wakeWrite, &one, 1)
        state.lock.unlock()
        _ = state.loopDone.wait(timeout: .now() + 2)
    }

    private static func acceptLoop(_ st: State, _ handler: Handler) {
        st.lock.lock(); let s = st.listenFd, w = st.wakeRead; st.lock.unlock()
        defer {
            st.lock.lock()
            Darwin.close(s); Darwin.close(st.wakeRead); Darwin.close(st.wakeWrite)
            st.listenFd = -1; st.wakeRead = -1; st.wakeWrite = -1
            st.lock.unlock()
            st.loopDone.signal()
        }
        while true {
            var fds = [pollfd(fd: s, events: Int16(POLLIN), revents: 0), pollfd(fd: w, events: Int16(POLLIN), revents: 0)]
            let r = poll(&fds, 2, -1)
            if r < 0 { if errno == EINTR { continue }; return }
            st.lock.lock(); let stopped = st.stopped; st.lock.unlock()
            if stopped || fds[1].revents != 0 { return }
            guard fds[0].revents & Int16(POLLIN) != 0 else {
                if fds[0].revents & Int16(POLLERR | POLLHUP | POLLNVAL) != 0 { return }
                continue
            }
            let c = accept(s, nil, nil)
            if c < 0 {
                switch errno {
                case EINTR, ECONNABORTED, EAGAIN: continue
                case EMFILE, ENFILE, ENOBUFS, ENOMEM: usleep(50_000); continue  // pressure: don't spin
                default: return
                }
            }
            ControlServer.setCloexec(c)
            guard ControlServer.peerIsSameUser(c), ControlServer.hasNoSigpipe(c),
                  fcntl(c, F_SETFL, fcntl(c, F_GETFL) | O_NONBLOCK) == 0 else { Darwin.close(c); continue }
            handler(c, peerPID(c))
        }
    }

    /// Creates `dir` 0700 if missing; an existing one must be a folder of ours (not a link), and
    /// is made 0700.
    static func privateDirectory(_ dir: String) throws {
        if mkdir(dir, 0o700) != 0 {
            let e = errno
            if e == ENOENT {
                try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            } else if e != EEXIST {
                throw ControlError.sys("mkdir \(dir)", e)
            }
        }
        var st = stat()
        guard lstat(dir, &st) == 0 else { throw ControlError.sys("lstat \(dir)", errno) }
        guard st.st_mode & S_IFMT == S_IFDIR, st.st_uid == geteuid() else {
            throw ControlError.sys("\(dir) (not a folder of this user)", EPERM)
        }
        if st.st_mode & 0o777 != 0o700, chmod(dir, 0o700) != 0 { throw ControlError.sys("chmod \(dir)", errno) }
    }

    /// The pid of the process on the other end (`LOCAL_PEERPID`), informational only: it may have
    /// exited, or passed the connection on.
    public static func peerPID(_ fd: Int32) -> pid_t? {
        var pid: pid_t = 0
        var len = socklen_t(MemoryLayout<pid_t>.size)
        // SOL_LOCAL (0), LOCAL_PEERPID (0x002), <sys/un.h>.
        guard getsockopt(fd, 0, 0x002, &pid, &len) == 0, pid > 0 else { return nil }
        return pid
    }

    /// A process's short name (`p_comm`, at most 16 bytes), or nil.
    public static func processName(_ pid: pid_t) -> String? {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
        guard sysctl(&mib, UInt32(mib.count), &info, &size, nil, 0) == 0, size > 0 else { return nil }
        let name = withUnsafeBytes(of: info.kp_proc.p_comm) { raw in String(decoding: raw.prefix { $0 != 0 }, as: UTF8.self) }
        return name.isEmpty ? nil : name
    }

    /// The SkOpen label for a client: "ssh (pid 4242)" (informational, PROTOCOL.md §7.3).
    public static func label(pid: pid_t?) -> String {
        guard let pid else { return "unknown client" }
        return "\(processName(pid) ?? "process") (pid \(pid))"
    }
}

/// The lines that point `ssh` at Glide's agent socket (Settings → Sharing → Copy Setup Lines,
/// `glide-host --ssh-agent-setup`). Glide never sets `SSH_AUTH_SOCK` or launchd's environment on
/// its own: the user's own agent (1Password, ssh-agent) stays the default.
public enum SSHAgentSetup {
    /// `path` under `home` as `$HOME/…`, quoted for a POSIX shell.
    public static func exportLine(path: String, home: String) -> String {
        func esc(_ s: String) -> String {
            var o = ""
            for ch in s {
                if "\\\"$`".contains(ch) { o.append("\\") }
                o.append(ch)
            }
            return o
        }
        let h = home.hasSuffix("/") ? String(home.dropLast()) : home
        if !h.isEmpty, path.hasPrefix(h + "/") { return "export SSH_AUTH_SOCK=\"$HOME\(esc(String(path.dropFirst(h.count))))\"" }
        return "export SSH_AUTH_SOCK=\"\(esc(path))\""
    }

    /// The command `Match exec` runs (`sock` and `pid` already %-escaped): true only while the
    /// socket exists and the Glide that wrote `agent.pid` next to it is running, so a socket a
    /// crashed Glide left behind is never used. It doesn't connect (macOS's `nc -zU` can't be
    /// relied on, and a connection would open a channel to the PC for every `ssh`).
    static func liveCheck(sock: String, pid: String) -> String {
        "test -S '\(sock)' && kill -0 $(cat '\(pid)' 2>/dev/null) 2>/dev/null"
    }

    /// An ssh_config block that uses Glide's agent only while its socket is live (a session
    /// forwards the PC's agent), else whatever comes next in the file (the user's usual agent).
    /// nil for a path ssh_config and the shell can't quote safely (a quote, a backslash or a line
    /// break in it): then only the export line works.
    public static func sshConfig(path: String, home: String) -> String? {
        if path.contains(where: { "'\"\\\n\r".contains($0) }) { return nil }
        let h = home.hasSuffix("/") ? String(home.dropLast()) : home
        let rel = !h.isEmpty && path.hasPrefix(h + "/") ? String(path.dropFirst(h.count)) : nil
        // ssh expands %-tokens in both lines (%d is the home folder): a literal % is %%.
        func pct(_ s: String) -> String { s.replacingOccurrences(of: "%", with: "%%") }
        let agent = rel.map { "~" + pct($0) } ?? pct(path)
        let target = rel.map { "%d" + pct($0) } ?? pct(path)
        let pidFile = AgentSocket.pidPath(socketPath: path)
        let pidTarget = !h.isEmpty && pidFile.hasPrefix(h + "/") ? "%d" + pct(String(pidFile.dropFirst(h.count))) : pct(pidFile)
        return "Match exec \"\(liveCheck(sock: target, pid: pidTarget))\"\n    IdentityAgent \"\(agent)\""
    }

    /// Both, with a line on where each goes (only the export line for a path `sshConfig` can't
    /// quote).
    public static func text(path: String, home: String) -> String {
        let export = """
        # This terminal only (every key the PC's agent holds, while a Glide session forwards it):
        \(exportLine(path: path, home: home))
        """
        guard let config = sshConfig(path: path, home: home) else {
            return export + "\n\n# No ~/.ssh/config block for this socket: its path has a quote, a backslash or a line\n"
                + "# break, which ssh_config can't quote. Use the export line above."
        }
        return export + """


        # Or in ~/.ssh/config, at the top (ssh takes the first IdentityAgent it finds): the PC's
        # agent while a Glide session forwards it, your usual agent otherwise.
        \(config)
        """
    }
}
