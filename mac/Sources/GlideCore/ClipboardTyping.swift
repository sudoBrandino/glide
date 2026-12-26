import Foundation

/// "Type the Clipboard" (PROTOCOL.md §3.6): this device's text, typed on the other computer as if by hand, for fields that
/// take no paste. What is typed, what the person is asked first, how fast it goes, and what ends it. The other
/// viewers' counterpart: windows/src/viewer/typing.rs.
public struct ClipboardTyping {
    /// More is a job for pasting or for a file.
    public static let maxCharacters = 5000
    /// So many characters go at once, and then nothing for `pace`: about 400 a second. Programs keep up, and what
    /// is still on its way when somebody stops it is little.
    static let piece = 20
    public static let pace: TimeInterval = 0.05
    /// A PC types one UTF-16 unit after another (windows/src/host/typist.rs) and needs a little less than this for each.
    static let pcUnit: TimeInterval = 0.022
    /// After the menu or the question the session's window has the keyboard again within this time, or nothing is typed.
    static let start: TimeInterval = 1
    /// After so long without an event, what is held was let go of somewhere else.
    static let heldFor: TimeInterval = 5

    public static let started = "Typing the clipboard. Any key or click stops it."
    public static let stopped = "Stopped typing. The rest of the clipboard wasn’t typed."

    /// The other computer didn't see all of it arrive.
    public static let missing = "Some of the typed text may be missing. Compare it with the original."

    enum Step: Equatable {
        case text(InputText), key(UInt16)

        /// How long the other computer has for it.
        func time(_ host: HostType) -> TimeInterval {
            if host == .mac || host == .linux { return pace }
            if case let .text(t) = self { return max(pace, pcUnit * Double(t.string.utf16.count)) }
            return pace
        }
    }

    /// Before keys are pressed that do more than type.
    public struct Question: Equatable, Sendable {
        public var title, text, yes: String
    }

    /// Why nothing is typed.
    public struct Refused: Error, Equatable { public var why: String }

    /// What will be typed, settled when it was chosen. Never logged, like everything that is typed.
    public struct Text: Equatable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
        var steps: [Step] = []
        private(set) var breaks = 0, tabs = 0

        /// A line break at the end is left out: whoever wants Return there can press it.
        public init(_ clipboard: String) throws {
            var s = String.UnicodeScalarView()
            var last: Unicode.Scalar?
            for c in clipboard.unicodeScalars {
                switch c.value {
                case 0x0A where last == "\r": break
                case 0x0A, 0x0B, 0x0D, 0x85, 0x2028, 0x2029: s.append("\n")
                case 0x09: s.append(c)
                default: if InputText.allows(c) { s.append(c) }
                }
                last = c
            }
            while s.last == "\n" { s.removeLast() }
            guard !s.isEmpty else { throw Refused(why: "There is no text on the clipboard.") }
            guard s.count <= maxCharacters else { throw Refused(why: "The clipboard has \(s.count) characters. That is too much to type: \(maxCharacters) is the most.") }
            for (i, line) in s.split(separator: "\n", omittingEmptySubsequences: false).enumerated() {
                if i > 0 { steps.append(.key(0x28)); breaks += 1 }
                for (i, part) in line.split(separator: "\t", omittingEmptySubsequences: false).enumerated() {
                    if i > 0 { steps.append(.key(0x2B)); tabs += 1 }
                    steps += Self.pieces(String(part)).map(Step.text)
                }
            }
        }

        private static func pieces(_ s: String) -> [InputText] {
            var out: [InputText] = [], rest = Substring(s)
            while !rest.isEmpty {
                out += InputText.pieces(String(rest.prefix(piece)))
                rest = rest.dropFirst(piece)
            }
            return out
        }

        /// How long it is, for a managed session's audit.
        public var bytes: Int { steps.reduce(0) { n, s in if case let .text(t) = s { return n + t.string.utf8.count } else { return n + 1 } } }

        /// nil: it is only text.
        public func question(on computer: String) -> Question? {
            func count(_ n: Int, _ one: String) -> String? { n == 0 ? nil : n == 1 ? "1 \(one)" : "\(n) \(one)s" }
            let keys: String
            switch (breaks, tabs) {
            case (0, 0): return nil
            case (_, 0): keys = "Return for each. That can send a message or run a command."
            case (0, _): keys = "Tab for each. That can go on to another field."
            default: keys = "Return and Tab for them. That can send a message, run a command or go on to another field."
            }
            let has = [count(breaks, "line break"), count(tabs, "tab")].compactMap { $0 }.joined(separator: " and ")
            return Question(title: "Type the clipboard on “\(computer)”?", text: "It has \(has). Glide presses \(keys)\n\nAny key or click stops it.", yes: "Type It")
        }

        public var description: String { "text" }
        public var debugDescription: String { "text" }
        public var customMirror: Mirror { Mirror(self, children: []) }
    }

    /// How things are now.
    public struct Now: Equatable {
        /// The session's window that has the keyboard, with nothing of Glide's own open in it.
        public var window: Int?
        /// The other computer takes typed text, shows its desktop, and this session may control it.
        public var takes: Bool
        /// Which connection there is.
        public var connection: Int?
        public var host: HostType
        public init(window: Int?, takes: Bool, connection: Int?, host: HostType) {
            self.window = window; self.takes = takes; self.connection = connection; self.host = host
        }
    }

    public enum Next {
        /// Nothing is due.
        case wait
        case send([ClientMessage])
        /// It ended before the end of the text. The person is told, and the other computer gets `releaseAll`: it stops
        /// what it has of it.
        case stopped
    }

    /// What a key or a button does while something is typed.
    public enum Press: Equatable {
        /// What it always does.
        case passes
        /// Nothing: it only stopped the typing, or is held since then.
        case swallowed
        /// The same, and it is as with `Next.stopped`.
        case stops
    }

    private struct Run {
        var steps: ArraySlice<Step>
        var window: Int, connection: Int
        var due: TimeInterval
        /// Until then the window may still be about to get the keyboard. nil: typing has begun.
        var starts: TimeInterval?
    }

    private var run: Run?
    /// What stopped it, and what was pressed since then, until all of it is let go of: so Ctrl+C types no "c".
    private var held: Set<Int> = []
    private var heldAt = -Double.infinity
    /// Some of it may be missing: said when it is over, so that nobody has to watch for it.
    private var hasGaps = false

    public init() {}

    public var isOn: Bool { run != nil }

    /// `connection`: the one it was chosen for.
    public mutating func start(_ t: Text, window: Int, connection: Int, at now: TimeInterval) {
        hasGaps = false
        run = Run(steps: t.steps[...], window: window, connection: connection, due: now, starts: now + Self.start)
    }

    /// True: there was something left to type.
    public mutating func stop() -> Bool {
        defer { (run, hasGaps) = (nil, false) }  // that the rest is missing is said anyway
        return run != nil
    }

    /// The other computer didn't see all of a typed text arrive. True: say so now (`missing`).
    public mutating func missed() -> Bool {
        hasGaps = true
        return isOverWithGaps()
    }

    /// Asked after `step`. True once: it is over, and `missing` has to be said.
    public mutating func isOverWithGaps() -> Bool {
        guard !isOn, hasGaps else { return false }
        hasGaps = false
        return true
    }

    public mutating func step(_ here: Now, at now: TimeInterval) -> Next {
        guard var r = run else { return .wait }
        guard here.connection == r.connection else {
            _ = stop()
            return .wait  // the window says already that the connection is lost
        }
        guard here.window == r.window, here.takes else {
            if let t = r.starts, now < t { return .wait }
            _ = stop()
            return .stopped
        }
        guard now >= r.due else { return .wait }
        // Nothing may be held there: with Ctrl, text would be a shortcut.
        var out: [ClientMessage] = r.starts == nil ? [] : [.releaseAll]
        r.starts = nil
        let next = r.steps.popFirst()
        // From now on, not from when it was due: a pause isn't caught up on.
        r.due = now + (next?.time(here.host) ?? 0) - Self.pace * 0.1  // a timer that comes a little early isn't skipped
        switch next {
        case let .text(t)?: out.append(.keyExtra(.text(t)))
        case let .key(u)?: out += [.key(usage: u, down: true), .key(usage: u, down: false)]
        case nil: break
        }
        run = r.steps.isEmpty ? nil : r
        return .send(out)
    }

    /// A key or a button of this device (`what`: any number for it), before it does anything else.
    public mutating func press(_ what: Int, down: Bool, at now: TimeInterval) -> Press {
        if now - heldAt > Self.heldFor { held = [] }
        heldAt = now
        guard down else { return held.remove(what) == nil ? .passes : .swallowed }
        let stops = stop()
        guard stops || !held.isEmpty else { return .passes }
        held.insert(what)
        return stops ? .stops : .swallowed
    }

    /// The keyboard went elsewhere: so do the releases of what is held.
    public mutating func forgetHeld() { held = [] }
}
