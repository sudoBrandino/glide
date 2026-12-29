import Foundation

/// What a viewer says about secure screens (docs/PROTOCOL.md §10.3 and §10.5). No AppKit, so that the
/// self-test can check that no state is without words and that the warnings are where they belong.
public struct SecureScreensText: Equatable, Sendable {
    public var title: String
    public var detail: String
    /// Offer *Continue without it*. It is never the default button.
    public var canContinue = false

    public static let continueWithout = "Continue Without It"
    /// In the session's menu.
    public static let menu = "Administrator Prompts and Lock Screen…"
    /// In the menu of a PC in the list of computers.
    public static let forget = "Forget Administrator Prompts and Lock Screen…"
    static let howToForget = "choose Forget Administrator Prompts and Lock Screen in this PC's menu in Glide's list of computers"
    /// Always next to that button.
    public static let warning = "If you continue without it, don't type a password on this PC. A program there could show a false lock screen or prompt."

    /// The card over the video; nil if there is nothing to say.
    public static func card(_ s: SecureScreens.Shows, pc: String) -> SecureScreensText? {
        switch s {
        case .normal, .desktop, .shortGap: return nil
        case let .screen(s) where s.access != .none: return nil
        case let .screen(s): return SecureScreensText(title: title(s.kind, pc), detail: why(s))
        case let .waiting(s): return SecureScreensText(title: title(s.kind, pc), detail: "\(pc) doesn't show it here yet: someone may be typing there, or its field isn't empty. The picture comes as soon as that is over.")
        case let .missing(m, button):
            let d = detail(m, pc)
            return SecureScreensText(title: "The protected connection to \(pc) is missing", detail: button ? "\(d)\n\n\(warning)" : d, canContinue: button)
        }
    }

    /// `words` have names in them that the PC chose. A lock among those would look like Glide's own.
    public static func windowTitle(_ words: String, protected: Bool) -> String {
        let locks: ClosedRange<UInt32> = 0x1F50F ... 0x1F513
        let clean = words.unicodeScalars.contains { locks.contains($0.value) }
            ? String(String.UnicodeScalarView(words.unicodeScalars.filter { !locks.contains($0.value) })) : words
        return protected ? "🔒 " + clean : clean
    }

    /// A computer's name for a place where Glide itself speaks: it can be long, and have in it what changes the text around it.
    public static func short(_ name: String) -> String {
        let clean = name.unicodeScalars.filter {
            switch $0.properties.generalCategory {
            case .control, .format, .lineSeparator, .paragraphSeparator, .privateUse, .surrogate, .unassigned: return false
            default: return true
            }
        }
        let s = windowTitle(String(String.UnicodeScalarView(clean)), protected: false).trimmingCharacters(in: .whitespaces)
        return s.count > 30 ? s.prefix(29).trimmingCharacters(in: .whitespaces) + "…" : s
    }

    /// One line in the window that the person looks at, while the question itself has to wait (`KeyboardTurns`).
    public static func notLocked(pc: String) -> String { "“\(short(pc))” is NOT locked. Glide asks what to do as soon as you have finished here." }

    /// In the session's other windows, while one of them shows the protected picture.
    public static func elsewhere(pc: String) -> SecureScreensText {
        SecureScreensText(title: "\(pc) is showing a protected screen", detail: "It is in the window with the green frame. The other displays come back when it closes.")
    }

    static func title(_ k: SecureScreen.Kind, _ pc: String) -> String {
        switch k {
        case .desktop: return ""
        case .prompt: return "\(pc) is asking for an administrator's approval"
        case .lock: return "\(pc) is showing its lock or sign-in screen"
        case .other: return "\(pc) is showing a protected screen"
        case .otherSession: return "\(pc) switched to another user"
        }
    }

    static func why(_ s: SecureScreen) -> String {
        if s.kind == .otherSession {
            return "Your account is still signed in, but it isn't the one on the PC's screen. Glide never shows another account."
        }
        switch s.why {
        case .none: return "It can only be used at the PC. The picture comes back when it closes."
        case .notAllowed: return "This Mac isn't allowed to use it. Someone at the PC has to answer it."
        case .policy: return "The settings of your organization don't allow this. Someone at the PC has to answer it."
        case .otherWindow: return "Another program has a window on that screen, so Glide doesn't send it. Someone at the PC has to answer it."
        case .accessibilityMenu: return "The accessibility menu is open there. Someone has to close it at the PC."
        case .clock: return "Press any key to go on. If the PC then asks for a password, type it only while Glide shows the lock frame with your two words above the picture."
        case .clockNeedsPC: return "It wants Ctrl+Alt+Del first, and its settings don't let Glide send that. Someone has to press it at the PC. The Windows policy for it is “Disable or enable software Secure Attention Sequence”."
        }
    }

    static func detail(_ m: SecureScreens.Missing, _ pc: String) -> String {
        switch m {
        case .reconnecting: return "Glide is connecting again. Until then this Mac sends nothing that you type."
        case .notOffered: return "Glide on \(pc) doesn't offer it any more. If someone turned it off on purpose, \(howToForget)."
        case .versions: return versions(pc)
        case .otherKey: return "The protected part of Glide on \(pc) isn't the one that you set up. This happens after Glide was installed again there. If you don't know of that, be careful. To set it up again, \(howToForget)."
        case .unknownHere: return "\(pc) doesn't know this Mac any more. Set it up again."
        case .refused: return "\(pc) refused it."
        }
    }

    /// Before the set-up starts. `again`: this Mac was set up with that PC already.
    public static func start(pc: String, again: Bool, words: String? = nil) -> SecureScreensText {
        SecureScreensText(title: again ? "Set up \(pc) again?" : "Use \(pc)'s administrator prompts and lock screen here?",
                          detail: (again ? "This Mac is already set up for them\(words.map { ", and your two words are “\($0)”" } ?? ""). " : "Then you can answer administrator prompts and unlock \(pc) from this Mac. ")
                              + "For the set-up someone has to be at \(pc) and know an administrator's password. There, open Glide, This Computer, then the button for administrator prompts. When its window is open, choose Start here.")
    }

    /// What *Forget* does, before it is done.
    public static func forgetting(pc: String) -> SecureScreensText {
        SecureScreensText(title: "Forget the administrator prompts and the lock screen of “\(pc)”?",
                          detail: "This Mac then shows them only as an ordinary picture, or not at all, and can no longer tell a false one from a real one. The computer stays in the list. Do this only if you know why the protected part of Glide changed or is gone there.")
    }

    /// Above the picture of a secure screen, in the lock frame. The PC's name isn't in it, and has a place of its own.
    public static func frame(_ s: SecureScreen) -> String {
        switch s.kind {
        case .prompt: return "Administrator prompt, protected by Glide"
        case .lock: return "Lock screen, protected by Glide"
        default: return "Screen of the PC, protected by Glide"
        }
    }

    /// The set-up on the Mac.
    public static func pairing(_ p: SecureScreens.Pairing, pc: String, words: String? = nil) -> SecureScreensText {
        switch p {
        case .connecting: return SecureScreensText(title: "Connecting to \(pc)…", detail: "")
        case let .typing(c): return SecureScreensText(title: GlideHandshake.sasText(c), detail: "Type this code in Glide's window on \(pc).")
        case let .comparing(c):
            return SecureScreensText(title: GlideHandshake.sasText(c), detail: "Now press Ctrl+Alt+Del on \(pc)'s own keyboard. The code has to appear there by itself, next to “Glide”, right after you press them. Is it the same one? If it's another one or none, if Windows' menu stays without a code, if a clock comes first, or if you have to press Esc before it appears, choose Doesn't Match.")
        case .saving: return SecureScreensText(title: "Finishing…", detail: "")
        case .done:
            return SecureScreensText(title: "This Mac can now use \(pc)'s prompts and lock screen", detail: words.map { "Your two words: “\($0)”. Glide shows them in the lock frame above the picture. A program on \(pc) can copy the frame, but it doesn't know the words. Type a password for them only while you see both." }
                                         ?? "Type a password for them only while Glide shows the lock frame around the picture.")
        case let .failed(end): return SecureScreensText(title: "The set-up didn't work", detail: failed(end, pc))
        case let .refused(left):
            let min = max(1, Int((left / 60).rounded(.up)))
            return SecureScreensText(title: "Too many attempts", detail: "You can try again in \(min) \(min == 1 ? "minute" : "minutes").")
        }
    }

    /// Only the installer replaces the protected part. An update from within Glide doesn't.
    private static func versions(_ pc: String) -> String {
        "Glide on this Mac and on \(pc) don't fit together. Update this Mac, and install the newest .msi from getglide.dev on \(pc)."
    }

    static func failed(_ end: SecureLink.End, _ pc: String) -> String {
        switch end {
        case .dropped: return "The connection was lost or it took too long. Start again."
        case .broken: return "\(pc) sent something that doesn't belong there. Start again."
        case .versions: return versions(pc)
        case .otherKey: return "The protected part of Glide on \(pc) isn't the one that you set up before. If you know why, \(howToForget). Then set it up again."
        case .windowClosed, .refused(2): return "On \(pc), open Glide's window for this first: This Computer, then the button for administrator prompts."
        case .refused(3): return "The code was wrong, or it was turned down at \(pc). Start again."
        case .refused(4): return "The code wasn't typed on \(pc) in time. Start again."
        case .refused(5): return "Another computer is being set up on \(pc) at the same time."
        case .refused: return "\(pc) refused it."
        case .notConfirmed: return "Nothing was saved. If the codes really were different, something may be reading along on \(pc). Don't type a password there."
        case .notSaved: return "This Mac couldn't save \(pc)'s key."
        }
    }

    /// One line over the picture of a secure screen; the most important one.
    public static func notice(_ s: SecureScreens, pc: String) -> String? {
        if s.isTooSlow { return "The connection is too slow for this screen. Answer it at \(pc)." }
        if let left = s.waitLeft {
            let time = left > 90 ? "\((left + 59) / 60) minutes" : left == 1 ? "1 second" : "\(left) seconds"
            return "Too many tries. You can use this screen again in \(time), and at \(pc) right away."
        }
        if s.inputLost { return "Something you sent didn't arrive. If you were typing, clear the field and try again." }
        if s.gate.heldBack { return "Wait a second, then type." }
        if s.couldNotLock { return "\(pc) couldn't be locked again." }
        return nil
    }
}
