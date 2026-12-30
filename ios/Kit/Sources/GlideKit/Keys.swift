import Foundation
import GlideCore

/// Ctrl, Alt, Shift and Cmd in the key row: a tap holds one for the next key or click, two taps lock it.
public struct ModifierLatch: Equatable, Sendable {
    /// HID usages, left side.
    public enum Modifier: UInt16, CaseIterable, Sendable { case control = 0xE0, shift = 0xE1, option = 0xE2, command = 0xE3 }
    public enum Hold: Equatable, Sendable { case off, once, locked }

    private var holds: [Modifier: Hold] = [:]
    public init() {}

    public subscript(_ m: Modifier) -> Hold { holds[m] ?? .off }
    public var isActive: Bool { !holds.isEmpty }

    /// off → once → locked → off. What to send at once: the key goes down with the first tap.
    public mutating func tap(_ m: Modifier) -> [KeyStroke] {
        switch self[m] {
        case .off:
            holds[m] = .once
            return [KeyStroke(m.rawValue, true)]
        case .once:
            holds[m] = .locked
            return []
        case .locked:
            holds[m] = nil
            return [KeyStroke(m.rawValue, false)]
        }
    }

    /// A key or click was sent: the ones that were held for it go up.
    public mutating func used() -> [KeyStroke] {
        let once = Modifier.allCases.filter { holds[$0] == .once }
        for m in once { holds[m] = nil }
        return once.map { KeyStroke($0.rawValue, false) }
    }

    public mutating func releaseAll() -> [KeyStroke] {
        let down = Modifier.allCases.filter { holds[$0] != nil }
        holds = [:]
        return down.map { KeyStroke($0.rawValue, false) }
    }
}

public struct KeyStroke: Equatable, Sendable {
    /// HID keyboard usage.
    public var usage: UInt16
    public var down: Bool
    public init(_ usage: UInt16, _ down: Bool) { self.usage = usage; self.down = down }

    /// Modifiers down, key down, key up, modifiers up.
    public static func chord(_ modifiers: [UInt16], _ key: UInt16) -> [KeyStroke] {
        modifiers.map { KeyStroke($0, true) } + [KeyStroke(key, true), KeyStroke(key, false)] + modifiers.reversed().map { KeyStroke($0, false) }
    }
}

/// HID usages of the keys on the row.
public enum Key {
    public static let a: UInt16 = 0x04, c: UInt16 = 0x06, v: UInt16 = 0x19
    public static let enter: UInt16 = 0x28, escape: UInt16 = 0x29, backspace: UInt16 = 0x2A, tab: UInt16 = 0x2B, space: UInt16 = 0x2C
    public static let capsLock: UInt16 = 0x39, insert: UInt16 = 0x49, home: UInt16 = 0x4A, pageUp: UInt16 = 0x4B
    public static let delete: UInt16 = 0x4C, end: UInt16 = 0x4D, pageDown: UInt16 = 0x4E
    public static let right: UInt16 = 0x4F, left: UInt16 = 0x50, down: UInt16 = 0x51, up: UInt16 = 0x52
    public static let printScreen: UInt16 = 0x46, scrollLock: UInt16 = 0x47, numLock: UInt16 = 0x53
    public static func f(_ n: Int) -> UInt16 { UInt16(0x39 + n) }  // F1 = 0x3A
}

/// US keys for shortcuts and for hosts without text input.
public enum TypedText {
    /// nil: a US keyboard has no key for it.
    public static func strokes(for c: Character) -> [KeyStroke]? {
        // iOS's smart punctuation, which nobody asked for in a terminal.
        let c = plain[c] ?? c
        if c == "\n" || c == "\r\n" || c == "\r" { return KeyStroke.chord([], Key.enter) }
        if c == "\t" { return KeyStroke.chord([], Key.tab) }
        if let k = base[c] { return KeyStroke.chord([], k) }
        if let k = shifted[c] { return KeyStroke.chord([ModifierLatch.Modifier.shift.rawValue], k) }
        return nil
    }

    private static let plain: [Character: Character] = ["\u{2018}": "'", "\u{2019}": "'", "\u{201C}": "\"", "\u{201D}": "\"", "\u{2013}": "-", "\u{2014}": "-", "\u{00A0}": " "]

    private static let base: [Character: UInt16] = {
        var m: [Character: UInt16] = [" ": 0x2C]
        for (i, c) in "abcdefghijklmnopqrstuvwxyz".enumerated() { m[c] = 0x04 + UInt16(i) }
        for (i, c) in "1234567890".enumerated() { m[c] = 0x1E + UInt16(i) }
        for (c, k) in zip("-=[]\\;'`,./", punctuation) { m[c] = k }
        return m
    }()

    private static let shifted: [Character: UInt16] = {
        var m: [Character: UInt16] = [:]
        for (i, c) in "ABCDEFGHIJKLMNOPQRSTUVWXYZ".enumerated() { m[c] = 0x04 + UInt16(i) }
        for (i, c) in "!@#$%^&*()".enumerated() { m[c] = 0x1E + UInt16(i) }
        for (c, k) in zip("_+{}|:\"~<>?", punctuation) { m[c] = k }
        return m
    }()

    private static let punctuation: [UInt16] = [0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38]
}

/// A key of the row or the shortcut list, with the name it has on the other computer.
public struct NamedKeys: Equatable, Sendable, Identifiable {
    public var id: String { title + spoken }
    public var title: String
    /// For VoiceOver.
    public var spoken: String
    public var strokes: [KeyStroke]
    public init(_ title: String, _ spoken: String, _ strokes: [KeyStroke]) { self.title = title; self.spoken = spoken; self.strokes = strokes }

    /// The row already sent the held modifiers. Never release a locked one, or turn a
    /// named shortcut into a different one by adding a modifier it doesn't use.
    func remaining(with latch: ModifierLatch) -> [KeyStroke]? {
        guard latch.isActive else { return strokes }
        let down = strokes.filter(\.down).map(\.usage)
        let held = ModifierLatch.Modifier.allCases.filter { latch[$0] != .off }.map(\.rawValue)
        guard let key = down.last, key < 0xE0, held.allSatisfy(down.contains) else { return nil }
        return strokes.filter { !held.contains($0.usage) }
    }
}

public enum KeyNames {
    /// In the order in which the keyboard of that computer has them.
    public static func modifiers(_ host: HostType) -> [ModifierLatch.Modifier] {
        host == .mac ? [.control, .option, .shift, .command] : [.control, .command, .option, .shift]
    }

    public static func title(_ m: ModifierLatch.Modifier, _ host: HostType) -> String {
        if host == .mac {
            switch m { case .control: return "⌃"; case .option: return "⌥"; case .shift: return "⇧"; case .command: return "⌘" }
        }
        switch m { case .control: return "Ctrl"; case .option: return "Alt"; case .shift: return "Shift"; case .command: return host == .linux ? "Super" : "Win" }
    }

    public static func spoken(_ m: ModifierLatch.Modifier, _ host: HostType) -> String {
        switch m {
        case .control: return "Control"
        case .option: return host == .mac ? "Option" : "Alt"
        case .shift: return "Shift"
        case .command: return host == .mac ? "Command" : host == .linux ? "Super" : "Windows key"
        }
    }

    /// Combinations worth a button, also the ones that iPadOS keeps for itself.
    public static func shortcuts(_ host: HostType) -> [NamedKeys] {
        let ctrl: UInt16 = 0xE0, shift: UInt16 = 0xE1, alt: UInt16 = 0xE2, cmd: UInt16 = 0xE3
        func k(_ t: String, _ s: String, _ m: [UInt16], _ key: UInt16) -> NamedKeys { NamedKeys(t, s, KeyStroke.chord(m, key)) }
        func letter(_ c: Character) -> UInt16 { TypedText.strokes(for: c)![0].usage }
        switch host {
        case .mac:
            return [
                k("⌘Tab", "Switch apps", [cmd], Key.tab), k("⌘Space", "Spotlight", [cmd], Key.space),
                k("⌃↑", "Mission Control", [ctrl], Key.up), k("⌘W", "Close window", [cmd], letter("w")),
                k("⌘Q", "Quit app", [cmd], letter("q")), k("⌘Z", "Undo", [cmd], letter("z")),
                k("⌘A", "Select all", [cmd], Key.a), k("⇧⌘4", "Screenshot", [shift, cmd], letter("4")),
                k("⌥⌘Esc", "Force quit", [alt, cmd], Key.escape), k("⌃⌘Q", "Lock screen", [ctrl, cmd], letter("q")),
            ]
        case .windows, .linux, .unknown:
            let win = host == .linux ? "Super" : "Win"
            return [
                k(win, host == .linux ? "Super" : "Start menu", [], cmd), k("Alt+Tab", "Switch windows", [alt], Key.tab),
                k("Alt+F4", "Close window", [alt], Key.f(4)), k("Ctrl+Z", "Undo", [ctrl], letter("z")),
                k("Ctrl+A", "Select all", [ctrl], Key.a), k("\(win)+D", "Show desktop", [cmd], letter("d")),
                k("\(win)+E", "Files", [cmd], letter("e")), k("\(win)+Shift+S", "Screenshot", [cmd, shift], letter("s")),
                k("Ctrl+Shift+Esc", "Task Manager", [ctrl, shift], Key.escape), k("\(win)+L", "Lock screen", [cmd], letter("l")),
            ]
        }
    }
}

extension KeyNames {
    /// What goes with the modifiers that are held in the key row: the key to press now, and what it does.
    public static func hints(_ host: HostType, _ latch: ModifierLatch) -> [NamedKeys] {
        guard latch.isActive else { return [] }
        let main: ModifierLatch.Modifier = host == .mac ? .command : .control
        let more = [("C", "Copy"), ("X", "Cut"), ("V", "Paste"), ("S", "Save"), ("F", "Find"), ("N", "New"), ("T", "New tab")].map { c, name in
            NamedKeys(title(main, host) + (host == .mac ? "" : "+") + c, name, KeyStroke.chord([main.rawValue], TypedText.strokes(for: Character(c.lowercased()))![0].usage))
        }
        // Moving by a word takes Option on a Mac and Ctrl on a PC. Offer it without changing rows.
        let word: ModifierLatch.Modifier = host == .mac ? .option : .control
        let byWord = [("←", "Previous word", Key.left), ("→", "Next word", Key.right), ("⌫", "Delete previous word", Key.backspace)].map { symbol, name, key in
            NamedKeys(title(word, host) + (host == .mac ? "" : "+") + symbol, name, KeyStroke.chord([word.rawValue], key))
        }
        return (byWord + shortcuts(host) + more).compactMap { k in
            guard let left = k.remaining(with: latch) else { return nil }
            // The names of the modifiers that are held already are cut off.
            var name = k.title
            for m in ModifierLatch.Modifier.allCases where latch[m] != .off { name = name.replacingOccurrences(of: title(m, host) + (host == .mac ? "" : "+"), with: "") }
            return NamedKeys(name, k.spoken, left)
        }
    }
}

/// The keys of a keyboard on the iPad. `UIKey.keyCode` is the HID usage already.
public enum HardwareKeys {
    /// UIKit delivers a set. A chord needs its modifiers first on the way down and last on the way up.
    public static func ordered(_ usages: [UInt16], down: Bool) -> [UInt16] {
        usages.sorted { a, b in
            let am = (0xE0...0xE7).contains(a), bm = (0xE0...0xE7).contains(b)
            return am != bm && am == down
        }
    }

    /// ⌘ and ⌃ change places for a PC, as in the Mac app; a Mac gets them as they are.
    public static func usage(_ usage: UInt16, host: HostType, remap: Bool) -> UInt16 {
        MacKeymap.remaps(wanted: remap, host: host) ? MacKeymap.remap(usage) : usage
    }
}

/// The buttons of a mouse on the iPad: what changed between two states of `UIEvent.buttonMask`.
public enum MouseButtons {
    /// Bit 0 = left, 1 = right, 2 = middle, 3 = back, 4 = forward, in the protocol's order.
    public static func changes(from old: Int, to new: Int) -> [(button: UInt8, down: Bool)] {
        (0..<5).compactMap { i in
            let was = old & (1 << i) != 0, now = new & (1 << i) != 0
            return was == now ? nil : (UInt8(i), now)
        }
    }
}
