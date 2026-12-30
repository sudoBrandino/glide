import Foundation

/// Platform-independent clipboard-sync logic (PROTOCOL.md §5), shared by the host and the selftest.

public enum ClipboardText {
    /// Wire form: CRLF (and lone CR) -> LF.
    public static func toWire(_ s: String) -> String {
        guard s.utf8.contains(13) else { return s }
        return s.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
    }
}

/// 64-bit FNV-1a.
public func fnv1a64(_ d: Data, seed: UInt64 = 0xcbf2_9ce4_8422_2325) -> UInt64 {
    var h = seed
    d.withUnsafeBytes { (p: UnsafeRawBufferPointer) in
        for b in p { h = (h ^ UInt64(b)) &* 0x0000_0100_0000_01b3 }
    }
    return h
}

/// A locked Mac sends nothing of what is copied on it (PROTOCOL.md §5), whichever end of the session it is.
/// Asked at every poll.
public struct ClipboardLockGate {
    public enum Step: Equatable {
        /// What is there may be looked at and sent.
        case look
        /// It stays here for good.
        case keep
        /// macOS didn't say whether the Mac is locked: ask at the next poll, and leave the change until then.
        case ask
    }

    /// Polls without an answer (about 2 s) after which a Mac counts as locked for the change that waits.
    public static let tries = 8

    private var wasLocked = false
    private var unanswered = 0

    public init() {}

    /// `locked`: nil = macOS doesn't say. `changed`: there is something new on the pasteboard. What was
    /// copied since the last poll stays here too if the Mac was locked then.
    public mutating func poll(locked: Bool?, changed: Bool) -> Step {
        guard let locked else {
            guard changed else { return .look }
            unanswered += 1
            guard unanswered > Self.tries else { return .ask }
            unanswered = 0
            return .keep
        }
        unanswered = 0
        defer { wasLocked = locked }
        return changed && (locked || wasLocked) ? .keep : .look
    }
}

/// Asks while the pasteboard is being read, which macOS can hold up for as long as it asks the user for
/// permission. The next look comes only afterwards, and the Mac may have been locked and unlocked by then.
public final class ClipboardLockWatch: @unchecked Sendable {
    private let every: TimeInterval
    private let ask: () -> Bool?
    private let state = NSLock()
    private var over = false, locked = false

    /// `ask` is called on another thread. nil = macOS doesn't say.
    public init(every: TimeInterval = 0.25, ask: @escaping () -> Bool?) {
        (self.every, self.ask) = (every, ask)
        next()
    }

    private func next() {
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + every) { [self] in
            guard !state.withLock({ over }) else { return }
            if ask() == true { return state.withLock { locked = true } }
            next()
        }
    }

    /// The reading is over. true = the Mac was locked meanwhile.
    public func end() -> Bool {
        state.withLock {
            over = true
            return locked
        }
    }
}

/// Echo suppression (PROTOCOL.md §5): a change marker for our own writes plus a hash of the last
/// content sent or applied. Not thread-safe; use it from one queue (the host uses the main thread).
public struct ClipboardEchoGuard {
    private var lastMarker: Int?
    private var ownMarker: Int?
    public private(set) var lastHash: UInt64?
    /// Marker at which the clipboard held `lastHash` content.
    private var hashMarker: Int?
    /// How that content was formatted (PROTOCOL.md §5.1).
    private var look = Look.plain

    private enum Look: Equatable {
        case plain
        /// It was copied here, and this is the hash of its formatting.
        case sent(UInt64)
        /// It came from the other computer. A clipboard history may write the same in another way.
        case applied
    }

    public init() {}

    /// Hash of the content that would be sent: the text if any, else the image bytes.
    /// `format` distinguishes text from image bytes that happen to be equal.
    public static func hash(format: UInt8, _ bytes: Data) -> UInt64 {
        fnv1a64(bytes, seed: fnv1a64(Data([format])))
    }

    public static func hash(_ c: ClipboardData) -> UInt64? {
        if c.privacy == .clear { return hash(format: 3, Data()) }
        let value: UInt64
        if let t = c.text { value = hash(format: ClipboardData.formatText, Data(t.utf8)) }
        else if let p = c.png { value = hash(format: ClipboardData.formatPNG, p) }
        else { return nil }
        return c.privacy == .concealed ? ~value : value
    }

    /// Record the marker as of session start (the current clipboard is not sent).
    public mutating func baseline(marker: Int) { lastMarker = marker }

    /// What `changed` would say, without taking note of it.
    public func isNews(marker: Int) -> Bool { marker != lastMarker && marker != ownMarker }

    /// Called on every poll with the OS change marker. True when the clipboard changed since the
    /// last call and the change is not our own `didApply` write.
    public mutating func changed(marker: Int) -> Bool {
        if marker == lastMarker { return false }
        lastMarker = marker
        return marker != ownMarker
    }

    /// Check before conversion, which may fail or be overtaken by another copy. The same text
    /// is news once more when it has a new look: `look` is the hash of its formatting, if any.
    public func wouldSend(hash: UInt64, look new: UInt64? = nil) -> Bool {
        let newLook = new.map { look != .applied && look != .sent($0) } ?? false
        return hash != lastHash || newLook
    }

    /// Check and remember a copy ready to send, with the marker at which it was read.
    public mutating func shouldSend(hash: UInt64, look new: UInt64? = nil, marker: Int) -> Bool {
        guard wouldSend(hash: hash, look: new) else { return false }
        lastHash = hash
        look = new.map(Look.sent) ?? .plain
        hashMarker = marker
        return true
    }

    /// Called before applying received content. False when it equals what we last sent or applied
    /// and the clipboard hasn't changed since: rewriting it would only drop richer formats (RTF,
    /// HTML, ...) the source app put there. Unless it is `formatted` and what is there isn't.
    public func shouldApply(hash: UInt64?, formatted: Bool = false, marker: Int) -> Bool {
        !(hash != nil && hash == lastHash && marker == hashMarker) || formatted && look == .plain
    }

    public func owns(marker: Int) -> Bool { ownMarker == marker }

    /// The clipboard went to something that isn't sent as content (copied files): whatever comes
    /// next is new, even if it equals what was sent before.
    public mutating func forget() { lastHash = nil; hashMarker = nil; look = .plain }

    /// Look at the current marker again on the next `changed` call (the last read was not final).
    public mutating func recheck() { lastMarker = nil }

    /// Called after writing received content to the local clipboard; `marker` is the OS change
    /// marker right after the write.
    public mutating func didApply(hash: UInt64?, formatted: Bool = false, marker: Int) {
        if let hash { lastHash = hash; look = formatted ? .applied : .plain }
        hashMarker = marker
        ownMarker = marker
        lastMarker = marker
    }
}
