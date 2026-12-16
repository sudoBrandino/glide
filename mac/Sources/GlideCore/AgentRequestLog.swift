import CryptoKit
import Foundation

/// What happened to each request on one agent-socket connection, for the host's log
/// (SECURITY_KEYS.md §3.3, "Using SSH agent forwarding"): one line per request when its reply
/// reaches the Mac, its channel closes first, or it has waited `timeout`. Sans-IO: the driver feeds
/// it the client's bytes (`clientBytes`), the viewer's (`viewerBytes`), the close (`close`) and the
/// clock (`expire`), and logs the `line` of every `Completion` it gets back.
///
/// The agent protocol (draft-miller-ssh-agent) is a uint32 length and a type byte per message; a
/// connection's replies come in the order of its requests, so they are matched first in, first out.
///
/// **Redaction.** A `Request` keeps only what the line shows: the message type, an extension's
/// name, and for `SIGN_REQUEST` the key's type, its SHA256 fingerprint and the signature flags.
/// Key blobs are hashed and dropped, and the data to be signed, signatures, the session-bind
/// payload and every other message body are skipped unread past the fields above. Names come from
/// the client, so only `[A-Za-z0-9@._+-]` (64 at most) is kept of them.
///
/// Bounded: a request body is buffered only up to `frameMax` (OpenSSH's own limit) and only for
/// `SIGN_REQUEST` and `EXTENSION`; replies only up to their type byte. Past `maxPending` requests
/// waiting for a reply the tracker gives up on the connection (says so once) and tracks nothing more.
public final class AgentRequestTracker {
    /// A request still waiting after this long is logged as a timeout (the PC's dialog gives up
    /// after 60 s, and a key waits about 30 s for a touch). The channel stays open: a reply that
    /// comes later gets a line of its own, marked late.
    public static let timeout: TimeInterval = 120
    /// Requests waiting for a reply on one connection before the tracker gives up on it.
    public static let maxPending = 64
    /// OpenSSH's limit for one agent message (`AGENT_MAX_LEN`, 256 KiB).
    public static let frameMax = 256 * 1024

    // draft-miller-ssh-agent §5.1 (and the SSH1 numbers OpenSSH still recognises, to name them).
    public static let requestIdentities: UInt8 = 11
    public static let signRequest: UInt8 = 13
    public static let extensionRequest: UInt8 = 27
    public static let failure: UInt8 = 5
    public static let success: UInt8 = 6
    public static let extensionFailure: UInt8 = 28

    /// One request, as far as the log shows it.
    public struct Request: Equatable, Sendable {
        public let type: UInt8?
        /// EXTENSION: its name (filtered), e.g. `session-bind@openssh.com`.
        public let extensionName: String?
        /// SIGN_REQUEST: the key's type (filtered), its `SHA256:` fingerprint and the flags. Nil
        /// when the request was too large or too short to read them.
        public let keyType: String?
        public let fingerprint: String?
        public let flags: UInt32?
        public let start: TimeInterval
    }

    public enum Outcome: Equatable, Sendable {
        /// The viewer's reply reached the Mac: its type (nil for an empty message).
        case reply(UInt8?)
        /// The channel closed before a reply (`why`: by whom and the §7.6 reason).
        case closed(String)
        /// No reply after `timeout`.
        case timeout
    }

    public struct Completion: Equatable, Sendable {
        public let request: Request
        public let outcome: Outcome
        public let elapsed: TimeInterval
        /// A reply to a request already logged as a timeout.
        public let late: Bool
    }

    private struct Pending {
        let request: Request
        var timedOut = false
    }

    /// Only SIGN_REQUEST and EXTENSION bodies are kept (their first fields are read, then the
    /// body dropped); of every other message, only its type.
    private var fromClient = FrameReader {
        $0 == AgentRequestTracker.signRequest || $0 == AgentRequestTracker.extensionRequest ? AgentRequestTracker.frameMax : 1
    }
    private var fromViewer = FrameReader { _ in 1 }
    private var pending: [Pending] = []
    /// Too many requests in flight: nothing is tracked any more on this connection.
    public private(set) var gaveUp = false

    public init() {}

    /// Bytes the client wrote (on their way to the viewer). Returns the requests they completed
    /// (for the driver to arm `expire`), and whether the tracker gave up just now.
    public func clientBytes(_ d: Data, now: TimeInterval) -> (started: [Request], gaveUp: Bool) {
        guard !gaveUp else { return ([], false) }
        var started: [Request] = []
        for f in fromClient.feed(d) {
            guard pending.count < Self.maxPending else {
                gaveUp = true
                pending.removeAll()
                return (started, true)
            }
            let r = Self.request(f, start: now)
            pending.append(Pending(request: r))
            started.append(r)
        }
        return (started, false)
    }

    /// Bytes from the viewer that reached the Mac (on their way to the client): a completion per
    /// reply finished in them.
    public func viewerBytes(_ d: Data, now: TimeInterval) -> [Completion] {
        guard !gaveUp else { return [] }
        var done: [Completion] = []
        for f in fromViewer.feed(d) {
            guard !pending.isEmpty else { continue }  // no request waiting: nothing to log
            let p = pending.removeFirst()
            done.append(Completion(request: p.request, outcome: .reply(f.body.first), elapsed: now - p.request.start, late: p.timedOut))
        }
        return done
    }

    /// Requests waiting longer than `timeout`, logged once each (they stay queued for their reply).
    public func expire(now: TimeInterval) -> [Completion] {
        var done: [Completion] = []
        for i in pending.indices where !pending[i].timedOut && now - pending[i].request.start >= Self.timeout {
            pending[i].timedOut = true
            done.append(Completion(request: pending[i].request, outcome: .timeout, elapsed: now - pending[i].request.start, late: false))
        }
        return done
    }

    /// The channel closed: every request still waiting (and not logged as a timeout) ends with it.
    public func close(_ why: String, now: TimeInterval) -> [Completion] {
        let left = pending
        pending.removeAll()
        return left.filter { !$0.timedOut }.map {
            Completion(request: $0.request, outcome: .closed(why), elapsed: now - $0.request.start, late: false)
        }
    }

    /// Requests waiting for a reply.
    public var waiting: Int { pending.count }

    // MARK: Formatting

    /// The log line for `c`, without the session and channel prefix, e.g.
    /// `SIGN_REQUEST sk-ecdsa-sha2-nistp256@openssh.com SHA256:… flags 0: success (SIGN_RESPONSE), 4.21 s`.
    public static func line(_ c: Completion) -> String {
        "\(describe(c.request)): \(describe(c.outcome)), \(elapsed(c.elapsed))\(c.late ? " (late: after its timeout line)" : "")"
    }

    public static func describe(_ r: Request) -> String {
        guard let t = r.type else { return "empty message" }
        var s = requestName(t)
        if t == extensionRequest { s += " " + (r.extensionName ?? "(name unreadable)") }
        if t == signRequest {
            if let fp = r.fingerprint, let flags = r.flags {
                s += " \(r.keyType ?? "unknown-key-type") \(fp) \(flagsText(flags))"
            } else {
                s += " (too large or malformed to read)"
            }
        }
        return s
    }

    public static func describe(_ o: Outcome) -> String {
        switch o {
        case let .reply(t):
            guard let t else { return "empty reply" }
            if t == failure { return "agent failure (declined, busy or rate limited on the PC, or its agent refused)" }
            if t == extensionFailure { return "agent failure (EXTENSION_FAILURE)" }
            return "success (\(replyName(t)))"
        case let .closed(why):
            return "channel closed (\(why))"
        case .timeout:
            return "timeout (no reply after \(Int(timeout)) s)"
        }
    }

    /// "38 ms" under a second, "4.21 s" above.
    public static func elapsed(_ t: TimeInterval) -> String {
        let t = max(0, t)
        if t < 1 { return "\(Int((t * 1000).rounded())) ms" }
        return String(format: "%.2f s", t)
    }

    public static func requestName(_ t: UInt8) -> String {
        switch t {
        case 1: return "REQUEST_RSA_IDENTITIES"
        case 3: return "RSA_CHALLENGE"
        case 7: return "ADD_RSA_IDENTITY"
        case 8: return "REMOVE_RSA_IDENTITY"
        case 9: return "REMOVE_ALL_RSA_IDENTITIES"
        case 11: return "REQUEST_IDENTITIES"
        case 13: return "SIGN_REQUEST"
        case 17: return "ADD_IDENTITY"
        case 18: return "REMOVE_IDENTITY"
        case 19: return "REMOVE_ALL_IDENTITIES"
        case 20: return "ADD_SMARTCARD_KEY"
        case 21: return "REMOVE_SMARTCARD_KEY"
        case 22: return "LOCK"
        case 23: return "UNLOCK"
        case 24: return "ADD_RSA_ID_CONSTRAINED"
        case 25: return "ADD_ID_CONSTRAINED"
        case 26: return "ADD_SMARTCARD_KEY_CONSTRAINED"
        case 27: return "EXTENSION"
        default: return "type \(t)"
        }
    }

    public static func replyName(_ t: UInt8) -> String {
        switch t {
        case 5: return "FAILURE"
        case 6: return "SUCCESS"
        case 12: return "IDENTITIES_ANSWER"
        case 14: return "SIGN_RESPONSE"
        case 28: return "EXTENSION_FAILURE"
        case 29: return "EXTENSION_RESPONSE"
        default: return "type \(t)"
        }
    }

    /// `flags 0`, or the hex value and the bits it names: `flags 0x2 (rsa-sha2-256)`.
    public static func flagsText(_ f: UInt32) -> String {
        guard f != 0 else { return "flags 0" }
        var n: [String] = []
        if f & 0x2 != 0 { n.append("rsa-sha2-256") }
        if f & 0x4 != 0 { n.append("rsa-sha2-512") }
        if f & ~UInt32(0x6) != 0 { n.append("other bits") }
        return "flags 0x\(String(f, radix: 16)) (\(n.joined(separator: ", ")))"
    }

    /// `SHA256:` and the unpadded base64 of the blob's SHA-256, as `ssh-keygen -l` prints it.
    public static func fingerprint(keyBlob: Data) -> String {
        var b = Data(SHA256.hash(data: keyBlob)).base64EncodedString()
        while b.hasSuffix("=") { b.removeLast() }
        return "SHA256:" + b
    }

    /// Only `[A-Za-z0-9@._+-]`, at most 64 characters (`…` when anything was left out); nil if
    /// nothing is left.
    static func safeName(_ bytes: ArraySlice<UInt8>) -> String? {
        let ok = bytes.filter {
            ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x41 && $0 <= 0x5A) || ($0 >= 0x61 && $0 <= 0x7A) || "@._+-".utf8.contains($0)
        }.prefix(64)
        guard !ok.isEmpty else { return nil }
        return String(decoding: ok, as: UTF8.self) + (ok.count == bytes.count ? "" : "…")
    }

    // MARK: Parsing

    /// The fields the log shows of one request frame; the rest of it is dropped here.
    static func request(_ f: FrameReader.Frame, start: TimeInterval) -> Request {
        let b = [UInt8](f.body)
        guard let t = b.first else {
            return Request(type: nil, extensionName: nil, keyType: nil, fingerprint: nil, flags: nil, start: start)
        }
        let complete = f.length == b.count
        var r = Reader(b[1...])
        var ext: String?, keyType: String?, fp: String?, flags: UInt32?
        if complete, t == extensionRequest, let name = r.string() {
            ext = safeName(name)
        }
        if complete, t == signRequest, let blob = r.string(), r.skipString(), let fl = r.uint32() {
            var k = Reader(blob)
            keyType = k.string().flatMap { safeName($0) }
            fp = fingerprint(keyBlob: Data(blob))
            flags = fl
        }
        return Request(type: t, extensionName: ext, keyType: keyType, fingerprint: fp, flags: flags, start: start)
    }

    /// Big-endian fields of an agent message.
    struct Reader {
        private var s: ArraySlice<UInt8>
        init(_ s: ArraySlice<UInt8>) { self.s = s }
        init(_ a: [UInt8]) { self.s = a[...] }

        mutating func uint32() -> UInt32? {
            guard s.count >= 4 else { return nil }
            let v = s.prefix(4).reduce(UInt32(0)) { $0 << 8 | UInt32($1) }
            s = s.dropFirst(4)
            return v
        }

        mutating func string() -> ArraySlice<UInt8>? {
            guard let n = uint32(), UInt64(n) <= UInt64(s.count) else { return nil }
            let v = s.prefix(Int(n))
            s = s.dropFirst(Int(n))
            return v
        }

        mutating func skipString() -> Bool { string() != nil }
    }
}

/// Splits one direction of an agent stream into messages: a uint32 length, then that many bytes,
/// of which only the first `capture(type)` are kept (the type byte always).
struct FrameReader {
    struct Frame: Equatable {
        /// The message's length on the wire.
        let length: Int
        /// Its first `min(length, capture(type))` bytes.
        let body: Data
    }

    let capture: (UInt8) -> Int
    private var head: [UInt8] = []
    private var length = 0
    private var left = 0
    private var body = Data()
    private var inBody = false

    init(capture: @escaping (UInt8) -> Int) { self.capture = capture }

    mutating func feed(_ d: Data) -> [Frame] {
        var out: [Frame] = []
        var i = d.startIndex
        while i < d.endIndex {
            if !inBody {
                head.append(d[i])
                i += 1
                guard head.count == 4 else { continue }
                length = Int(head.reduce(UInt32(0)) { $0 << 8 | UInt32($1) })
                head.removeAll()
                left = length
                body = Data()
                inBody = true
            } else if body.isEmpty {
                body.append(d[i])  // the type, which says how much more to keep
                i += 1
                left -= 1
            } else {
                let n = min(left, d.endIndex - i)
                let keep = min(n, max(0, capture(body[body.startIndex]) - body.count))
                if keep > 0 { body.append(d[i..<(i + keep)]) }
                i += n
                left -= n
            }
            if inBody && left == 0 {
                out.append(Frame(length: length, body: body))
                body = Data()
                inBody = false
            }
        }
        return out
    }
}
