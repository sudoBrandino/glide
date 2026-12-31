import Foundation
import GlideCore

/// A read-only snapshot of the shortcuts offered when Controls opened.
struct SessionShortcutReference {
    struct Row {
        let shortcut: ViewerShortcut
        let title: String
        var keys: String { ShortcutBindings.label(shortcut) }
        /// The same in words, for VoiceOver.
        var spokenKeys: String {
            let key: String
            switch shortcut {
            case .openMenu: key = "Space"
            case .nextDisplay: key = "Right Arrow"
            case .previousDisplay: key = "Left Arrow"
            default: key = shortcut.character.uppercased()
            }
            return "Control Option Shift " + key
        }

        fileprivate func matches(_ word: Substring) -> Bool {
            // A single letter denotes the key, even if other actions contain that letter.
            if word.count == 1 { return keys.dropFirst(ShortcutChord.symbol.count).lowercased() == word }
            if title.lowercased().contains(word) || shortcut.title.lowercased().contains(word) { return true }
            switch shortcut {
            case .openMenu: return "spacebar".contains(word)
            case .nextDisplay: return "right arrow".contains(word)
            case .previousDisplay: return "left arrow".contains(word)
            default: return false
            }
        }
    }

    private let rows: [Row]

    init(_ items: [SessionMenuItem]) {
        func commands(_ items: [SessionMenuItem]) -> [Row] {
            items.flatMap { item -> [Row] in
                switch item {
                case let .submenu(_, children): return commands(children)
                case let .command(command, title, _, true):
                    guard let shortcut = command.shortcut else { return [] }
                    return [Row(shortcut: shortcut, title: title)]
                default: return []
                }
            }
        }
        // Opening Controls itself is the one shortcut without a command inside it.
        rows = [Row(shortcut: .openMenu, title: "Session Controls")] + commands(items)
    }

    func results(for query: String) -> [Row] {
        // Every shortcut shares these modifiers. Accept both ⌃⌥⇧K and Ctrl+Option+Shift+K.
        let words = query.lowercased().split { $0.isWhitespace || $0 == "+" || $0 == "-" || ShortcutChord.symbol.contains($0) }
            .filter { !["control", "ctrl", "option", "opt", "alt", "shift"].contains($0) }
        return rows.filter { row in words.allSatisfy(row.matches) }
    }
}
