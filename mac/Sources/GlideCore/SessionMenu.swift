import Foundation

// What the session controls offer: the "Controls" menu of a session window (title bar, connection
// bar, ⌃⌥⇧Space) and the submenus of the Connection menu. The order and names follow the Windows
// viewer's menu (windows/src/menu_model.rs), so both ways of using Glide feel the same. Only what
// works with the connected computer is listed. Pure model; Sources/glide-host/Viewer/
// SessionControls.swift draws it.

/// Key combinations this Mac can't type to a PC directly, or keeps for itself.
public enum PCShortcut: String, CaseIterable, Sendable {
    case start, taskView, switchWindows, taskManager, screenshot, fileExplorer

    public var title: String {
        switch self {
        case .start: return "Start Menu (Windows Key)"
        case .taskView: return "Task View (Windows+Tab)"
        case .switchWindows: return "Switch Windows (Ctrl+Alt+Tab)"
        case .taskManager: return "Task Manager (Ctrl+Shift+Esc)"
        case .screenshot: return "Screenshot (Windows+Shift+S)"
        case .fileExplorer: return "File Explorer (Windows+E)"
        }
    }

    /// USB HID usages, modifiers first. Sent as they are, whatever the modifier mapping.
    public var usages: [UInt16] {
        let ctrl: UInt16 = 0xE0, shift: UInt16 = 0xE1, alt: UInt16 = 0xE2, win: UInt16 = 0xE3
        switch self {
        case .start: return [win]
        case .taskView: return [win, 0x2B]
        case .switchWindows: return [ctrl, alt, 0x2B]
        case .taskManager: return [ctrl, shift, 0x29]
        case .screenshot: return [win, shift, 0x16]
        case .fileExplorer: return [win, 0x08]
        }
    }

    /// The key events: every key down in order, then up in reverse.
    public var events: [(usage: UInt16, down: Bool)] {
        usages.map { ($0, true) } + usages.reversed().map { ($0, false) }
    }
}

public enum SessionCommand: Hashable, Sendable {
    /// Stream this display of the PC (its id in the session's list; 0 = the main one, whichever that is).
    case display(UInt32)
    case nextDisplay, previousDisplay
    /// How the other computer sets its display for this session.
    case displayMode(DisplayModePreference)
    /// Every display at once, each in a window of its own (PROTOCOL.md §13).
    case toggleAllDisplays
    case resolution(StreamResolution)
    case frameRate(FrameRateLimit)
    case bitrate(BitratePreset)
    case sendShortcut(PCShortcut)
    case toggleStats, toggleMute, toggleMicrophone, toggleClipboard, typeClipboard, toggleFullScreen, toggleKeyboard, toggleRelativeMouse, toggleModifierMapping, togglePinBar
    case showFiles, sendFiles, getFiles, cancelFiles, showReceivedFiles
    case power(PowerAction)
    /// The other computer's own screens go black, or show the desktop again (PROTOCOL.md §12.4).
    case togglePrivacyScreen
    /// Sets this Mac up for the PC's administrator prompts and lock screen.
    case secureScreens
    case refreshPicture, reconnect, disconnect
    /// A newer Glide on the other computer (PROTOCOL.md §3.11).
    case updateHost
    case showComputers, showSettings

    /// For the log.
    public var logText: String {
        if case let .sendShortcut(s) = self { return "send \(s.title)" }
        return "\(self)"
    }

    /// The session shortcut that does the same, shown in the menu.
    public var shortcut: ViewerShortcut? {
        switch self {
        case .toggleStats: return .stats
        case .toggleMute: return .mute
        case .toggleFullScreen: return .toggleFullScreen
        case .toggleKeyboard: return .releaseKeyboard
        case .refreshPicture: return .refreshPicture
        case .reconnect: return .reconnect
        case .disconnect: return .disconnect
        case .nextDisplay: return .nextDisplay
        case .previousDisplay: return .previousDisplay
        case .toggleRelativeMouse: return .relativeMouse
        case .getFiles: return .getFiles
        case .cancelFiles: return .cancelFiles
        default: return nil
        }
    }
}

public indirect enum SessionMenuItem: Equatable, Sendable {
    case info(String)
    case command(SessionCommand, String, checked: Bool = false, enabled: Bool = true)
    case submenu(SessionSubmenu, [SessionMenuItem])
    case separator
}

/// The submenus, which the Connection menu in the menu bar shows too.
public enum SessionSubmenu: String, CaseIterable, Sendable {
    case updateGlide, display, displayMode, resolution, frameRate, bitrate, sendToPC, files, power, input

    public var title: String {
        switch self {
        case .updateGlide: return "Update Glide There"
        case .display: return "Display"
        case .displayMode: return "Display Mode"
        case .resolution: return "Stream Resolution"
        case .frameRate: return "Frame Rate"
        case .bitrate: return "Video Bitrate"
        case .sendToPC: return "Send to PC"
        case .files: return "Files"
        case .power: return "Power"
        case .input: return "Input"
        }
    }
}

/// The other computer's display, from its DisplayInfo (PROTOCOL.md §3.3).
public struct HostDisplay: Equatable, Sendable {
    public var preference: DisplayModePreference?
    public var width: UInt16, height: UInt16
    public var hidpi: Bool

    public init(preference: UInt8, width: UInt16, height: UInt16, hidpi: Bool) {
        self.preference = DisplayModePreference(wire: preference)
        self.width = width; self.height = height; self.hidpi = hidpi
    }

    /// "1920 × 1080"; nil when the other computer doesn't know.
    var size: String? { width == 0 ? nil : "\(width) × \(height)\(hidpi ? " Retina" : "")" }

    /// What the choices are called on a computer of this kind.
    public static func title(_ p: DisplayModePreference, on host: HostType) -> String {
        if host == .mac {
            switch p {
            case .automatic: return "Automatic"
            case .crisp: return "Crisp (1:1 Pixels)"
            case .smooth: return "Smooth (More Space)"
            case .retina: return "Retina (HiDPI 1:1)"
            case .manual: return "Don’t Change It"
            }
        }
        switch p {
        case .automatic: return "Automatic (Fits This Mac)"
        case .crisp: return "Fits, Text at 100%"
        case .smooth: return "Fits, Text at 150%"
        case .retina: return "Fits, Text at 200%"
        case .manual: return "Don’t Change It"
        }
    }
}

/// Everything the menu depends on.
public struct SessionMenuState: Equatable, Sendable {
    public var computer: String
    public var streaming: Bool
    /// False in a view-only managed session: nothing about input is offered.
    public var control = true
    /// False while the PC shows a screen input can't reach (an administrator prompt, the lock
    /// screen): nothing that would be typed there can be chosen. Everything else keeps working.
    public var inputReachesScreen = true
    public var hostType = HostType.windows
    /// nil until the other computer said which it has (older versions never do).
    public var displays: ViewerDisplays?
    /// nil until the other computer said how its display is set. One that can't change it never does.
    public var hostDisplay: HostDisplay?
    /// Every display at once (§13); nil when that isn't possible: an older Glide, or only one display.
    public var allDisplays: Bool?
    /// The displays that have a window then, and the one this window shows (0 = not known).
    public var openDisplays: [UInt32] = []
    public var windowDisplay: UInt32 = 0
    public var fullScreen = false
    public var keyboardReleased = false
    public var statsShown = false
    /// Whether the sound is muted; nil when the other computer sends none (an older Glide).
    public var muted: Bool?
    /// Whether programs on the other computer can use this Mac's microphone, in this session; nil when it takes
    /// none (PROTOCOL.md §14).
    public var microphone: Bool?
    /// While it can be used, for the sign: whether one is listening.
    public var microphoneSign: Bool?
    /// Whether clipboard sync is on; nil when this session has none (an older Glide, or not allowed).
    public var clipboard: Bool?
    /// Typing the clipboard there: nil = not with this computer or in this session; else whether it is possible now.
    public var typesClipboard: Bool?
    /// What file transfer can do; nil when this session has none (an older Glide, turned off or not allowed).
    public var files: ViewerFiles.State?
    /// Power commands and the privacy screen; nil when this session has neither.
    public var power: PowerMenu?
    public var barPinned = false
    public var mapsModifiers = true
    /// Whether it is on; nil when the other computer doesn't take relative motion (an older Glide).
    public var relativeMouse: Bool?
    /// Whether this Mac is set up for the PC's administrator prompts and lock screen; nil when setup isn't available in this session.
    public var secureScreens: Bool?
    public var resolution = StreamResolution.display
    public var frameRate = FrameRateLimit.display
    public var bitrate = BitratePreset.automatic
    /// The Glide on the other computer is older, or is being updated.
    public var hostGlide: HostGlide.Item?

    public init(computer: String, streaming: Bool) { self.computer = computer; self.streaming = streaming }

    /// "GAMING-PC · DELL U2723QE (2/3) · Sending 3 files, 45%" in the connection bar.
    public var barTitle: String { [computer, displays?.barLabel(of: windowDisplay), files?.progress].compactMap { $0 }.joined(separator: " · ") }

    /// What the other computer probably is, until it says so (hosts before 0.9.6 never do): its saved
    /// platform, else (typed on the command line) a PC on anything but a Mac host's own port.
    public static func guessedType(platform: String?, port: UInt16, known: HostType = .unknown) -> HostType {
        if known != .unknown { return known }
        switch platform?.lowercased() ?? "" {
        case "windows": return .windows
        case "mac", "macos": return .mac
        case "": return port == ViewerTarget.macDefaultPort ? .mac : .windows
        default: return .unknown
        }
    }
}

public enum SessionMenu {
    public static func build(_ s: SessionMenuState) -> [SessionMenuItem] {
        var out: [SessionMenuItem] = [
            .info(s.streaming ? "Connected to \(s.computer)" : "Not connected to \(s.computer)"),
            .separator,
        ]
        if s.streaming {
            switch s.hostGlide {
            case .offer?: if let items = submenu(.updateGlide, s) { out += [.submenu(.updateGlide, items), .separator] }
            case let .busy(text)?, let .info(text)?: out += [.info(text), .separator]
            case nil: break
            }
        }
        for m in [SessionSubmenu.display, .displayMode, .resolution, .frameRate, .bitrate, .sendToPC, .files, .power] { if let items = submenu(m, s) { out.append(.submenu(m, items)) } }
        out.append(.separator)
        if let m = s.muted { out.append(.command(.toggleMute, "Mute Sound", checked: m, enabled: s.streaming)) }
        if let m = s.microphone { out.append(.command(.toggleMicrophone, "Use Your Microphone on \(s.hostType.theOther.titled)", checked: m, enabled: s.streaming)) }
        if let c = s.clipboard { out.append(.command(.toggleClipboard, "Clipboard Sync", checked: c)) }
        if s.control, let now = s.typesClipboard { out.append(.command(.typeClipboard, "Type the Clipboard", enabled: s.streaming && now)) }
        if s.control, let hidden = s.power?.hidden {
            let pc = s.hostType == .mac || s.hostType == .windows ? "the \(s.hostType.noun)" : "the Other Computer"
            out.append(.command(.togglePrivacyScreen, "Hide \(pc)’s Screen", checked: hidden, enabled: s.streaming))
        }
        out.append(.command(.toggleStats, "Stats Overlay", checked: s.statsShown))
        out.append(.command(.toggleFullScreen, s.fullScreen ? "Exit Full Screen" : "Enter Full Screen"))
        if s.control {
            out.append(.command(.toggleKeyboard, s.keyboardReleased ? "Capture Keyboard" : "Release Keyboard", enabled: s.streaming))
            if let items = submenu(.input, s) { out.append(.submenu(.input, items)) }
            if s.hostType == .windows, let on = s.secureScreens { out.append(.command(.secureScreens, SecureScreensText.menu, checked: on, enabled: s.streaming)) }
        }
        // The bar belongs to full screen; a window has the title bar's button.
        if s.fullScreen { out.append(.command(.togglePinBar, "Pin Connection Bar", checked: s.barPinned)) }
        out += [
            .separator,
            .command(.refreshPicture, "Refresh Picture", enabled: s.streaming),
            .command(.reconnect, "Reconnect"),
            .command(.disconnect, "Disconnect"),
            .separator,
            .command(.showComputers, "Computers…"),
            .command(.showSettings, "Settings…"),
        ]
        return out
    }

    /// One submenu's items, or nil when it doesn't apply to this session.
    public static func submenu(_ m: SessionSubmenu, _ s: SessionMenuState) -> [SessionMenuItem]? {
        switch m {
        case .updateGlide:
            // Opening the submenu and choosing there is the question and the answer.
            guard s.streaming, case let .offer(version)? = s.hostGlide else { return nil }
            return [.info("It has \(version). A newer one is out."), .info("The connection closes for a moment and comes back by itself."),
                    .separator, .command(.updateHost, "Update Now")]
        case .display:
            guard let d = s.displays, d.offersChoice else { return nil }
            // With all of them: which have a window. Choosing one brings it to the front, or back.
            let all = s.allDisplays == true
            var out: [SessionMenuItem] = all ? [] : [.command(.display(0), "Automatic (Main Display)", checked: d.selected == 0, enabled: s.streaming)]
            out += d.list.map { .command(.display($0.id), d.distinctLabel($0), checked: all ? s.openDisplays.contains($0.id) : d.selected == $0.id, enabled: s.streaming) }
            if let on = s.allDisplays { out += [.separator, .command(.toggleAllDisplays, "Show All Displays", checked: on, enabled: s.streaming)] }
            return out + [.separator, .command(.nextDisplay, "Next Display", enabled: s.streaming), .command(.previousDisplay, "Previous Display", enabled: s.streaming)]
        case .displayMode:
            guard s.control, let d = s.hostDisplay else { return nil }
            // §13: a PC fits its screen to this one, or shows every display as it is.
            let ownSize = s.hostType != .mac && s.allDisplays == true
            var top = d.size.map { [SessionMenuItem.info("Now: \($0)")] } ?? []
            if ownSize { top.append(.info("With all displays shown, each keeps its own")) }
            if !top.isEmpty { top.append(.separator) }
            return top + DisplayModePreference.allCases.map {
                .command(.displayMode($0), HostDisplay.title($0, on: s.hostType), checked: $0 == d.preference, enabled: s.streaming && !ownSize)
            }
        case .resolution:
            return StreamResolution.allCases.map { .command(.resolution($0), $0.title, checked: $0 == s.resolution) }
        case .frameRate:
            return FrameRateLimit.allCases.map { .command(.frameRate($0), $0.title, checked: $0 == s.frameRate) }
        case .bitrate:
            return BitratePreset.allCases.map { .command(.bitrate($0), $0.title, checked: $0 == s.bitrate) }
        case .sendToPC:
            guard s.control, s.hostType == .windows else { return nil }
            return PCShortcut.allCases.map { .command(.sendShortcut($0), $0.title, enabled: s.streaming && s.inputReachesScreen) }
        case .files:
            guard let f = s.files else { return nil }
            let pc = s.hostType == .windows ? "the PC" : "the Other Computer"
            var out: [SessionMenuItem] = f.progress.map { [.info($0), .separator] } ?? []
            if f.shows { out += [.command(.showFiles, "Show Files on \(pc)"), .separator] }
            if f.sends { out.append(.command(.sendFiles, "Send Files to \(pc)…", enabled: s.streaming)) }
            if f.gets { out.append(.command(.getFiles, "Get Files Copied on \(pc)", enabled: s.streaming)) }
            out.append(.command(.cancelFiles, "Cancel File Transfer", enabled: f.busy))
            if f.gets || f.downloads { out += [.separator, .command(.showReceivedFiles, "Show Received Files")] }
            return out
        case .power:
            guard s.control, let a = s.power?.actions, !a.isEmpty else { return nil }
            return a.map { .command(.power($0.action), $0.action.title + ($0.asks ? "…" : ""), enabled: s.streaming) }
        case .input:
            guard s.control else { return nil }
            let relative = s.relativeMouse.map {
                SessionMenuItem.command(.toggleRelativeMouse, "Relative Mouse (Games, 3D)", checked: $0, enabled: s.streaming && s.inputReachesScreen)
            }
            // Another Mac's modifier keys are the same.
            let mapping = s.hostType == .mac ? nil
                : SessionMenuItem.command(.toggleModifierMapping, "Map Mac Modifier Keys to PC Keys", checked: s.mapsModifiers)
            let items = [relative, mapping].compactMap { $0 }
            return items.isEmpty ? nil : items
        }
    }
}

private extension String {
    /// "the Other Computer", for a menu.
    var titled: String { self == "the other computer" ? "the Other Computer" : self }
}
