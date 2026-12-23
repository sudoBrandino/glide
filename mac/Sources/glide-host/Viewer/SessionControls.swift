import AppKit
import GlideCore

// The visible controls of a session window, drawn from GlideCore's `SessionMenu`: the Controls menu,
// the title bar's Controls button, the full-screen connection bar and the stats overlay.

/// An `NSMenu` from the model's items. Every item runs `perform` with its command.
enum SessionMenuBuilder {
    static func menu(_ items: [SessionMenuItem], title: String = "Glide", perform: @escaping (SessionCommand) -> Void) -> NSMenu {
        let m = NSMenu(title: title)
        fill(m, items, perform: perform)
        return m
    }

    static func fill(_ m: NSMenu, _ items: [SessionMenuItem], perform: @escaping (SessionCommand) -> Void) {
        m.removeAllItems()
        m.autoenablesItems = false
        for item in items {
            switch item {
            case .separator:
                m.addItem(.separator())
            case let .info(text):
                let i = NSMenuItem(title: text, action: nil, keyEquivalent: "")
                i.isEnabled = false
                m.addItem(i)
            case let .submenu(which, sub):
                let i = NSMenuItem(title: which.title, action: nil, keyEquivalent: "")
                i.submenu = menu(sub, title: which.title, perform: perform)
                m.addItem(i)
            case let .command(command, title, checked, enabled):
                let i = SessionCommandItem(title: title, command: command, perform: perform)
                i.state = checked ? .on : .off
                i.isEnabled = enabled
                m.addItem(i)
            }
        }
    }
}

/// A menu item that runs a session command, with its shortcut's key equivalent. In a menu the
/// equivalent works while keys aren't being sent to the PC; while they are, KeyCapture takes the
/// same chord first.
private final class SessionCommandItem: NSMenuItem {
    private let command: SessionCommand
    private let perform: (SessionCommand) -> Void

    init(title: String, command: SessionCommand, perform: @escaping (SessionCommand) -> Void) {
        self.command = command
        self.perform = perform
        super.init(title: title, action: #selector(run), keyEquivalent: command.shortcut?.character ?? "")
        if command.shortcut != nil { keyEquivalentModifierMask = [.control, .option, .shift] }
        target = self
    }

    required init(coder: NSCoder) { fatalError("not used") }

    @objc private func run() { perform(command) }
}

/// "Controls" at the right end of a session window's title bar.
final class SessionTitlebarButton: NSTitlebarAccessoryViewController {
    /// Clicked: show the menu under this view.
    var onClick: ((NSView) -> Void)?
    private let button = NSButton(title: "Controls", target: nil, action: nil)

    init() {
        super.init(nibName: nil, bundle: nil)
        layoutAttribute = .trailing
        button.bezelStyle = .accessoryBarAction
        button.image = NSImage(systemSymbolName: "slider.horizontal.3", accessibilityDescription: nil)
        button.imagePosition = .imageLeading
        button.controlSize = .regular
        button.target = self
        button.action = #selector(clicked)
        button.toolTip = "Resolution, frame rate, shortcuts for the PC and more (\(ShortcutBindings.label(.openMenu)))"
        button.setAccessibilityLabel("Session controls")
        button.sizeToFit()
        let size = button.frame.size
        let box = NSView(frame: NSRect(x: 0, y: 0, width: size.width + 10, height: 28))
        button.frame.origin = NSPoint(x: 0, y: ((28 - size.height) / 2).rounded())
        button.autoresizingMask = [.minYMargin, .maxYMargin]
        box.addSubview(button)
        view = box
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    @objc private func clicked() { onClick?(button) }
}

/// The connection bar at the top of a full-screen session (GlideCore `ConnectionBar` decides when
/// it shows): the computer's name and delay, Controls, and the everyday buttons.
final class ConnectionBarView: NSVisualEffectView {
    var perform: ((SessionCommand) -> Void)?
    /// Controls was clicked: show the menu under this view.
    var onMenu: ((NSView) -> Void)?

    private let name = NSTextField(labelWithString: "")
    private let delay = NSTextField(labelWithString: "")
    private let row = NSStackView()
    private var menuButton: NSButton!
    private var keyboardButton: NSButton!
    private var statsButton: NSButton!
    private var commands: [NSButton: SessionCommand] = [:]
    private var wanted = false

    init() {
        super.init(frame: .zero)
        material = .hudWindow
        blendingMode = .withinWindow
        state = .active
        appearance = NSAppearance(named: .vibrantDark)
        wantsLayer = true
        layer?.cornerRadius = 12
        layer?.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner]  // the bottom ones (y up)
        layer?.masksToBounds = true
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor
        alphaValue = 0
        isHidden = true

        name.font = .systemFont(ofSize: 13, weight: .semibold)
        name.textColor = .white
        name.lineBreakMode = .byTruncatingTail
        name.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        delay.font = .monospacedDigitSystemFont(ofSize: 12, weight: .regular)
        delay.textColor = NSColor.white.withAlphaComponent(0.65)

        menuButton = button("Controls", symbol: "slider.horizontal.3", help: "All session controls (\(ShortcutBindings.label(.openMenu)))")
        menuButton.title = "Controls"
        menuButton.imagePosition = .imageLeading
        menuButton.action = #selector(menuClicked)
        keyboardButton = button("Release Keyboard", symbol: "keyboard", command: .toggleKeyboard)
        statsButton = button("Stats Overlay", symbol: "chart.bar", command: .toggleStats)
        let exit = button("Exit Full Screen", symbol: "arrow.down.right.and.arrow.up.left", command: .toggleFullScreen)
        let end = button("Disconnect", symbol: "xmark.circle.fill", command: .disconnect)
        end.contentTintColor = .systemRed

        row.orientation = .horizontal
        row.spacing = 12
        row.edgeInsets = NSEdgeInsets(top: 0, left: 16, bottom: 0, right: 14)
        for v in [name, delay, menuButton, keyboardButton, statsButton, exit, end] as [NSView] { row.addArrangedSubview(v) }
        row.setCustomSpacing(18, after: delay)
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor),
            row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
            name.widthAnchor.constraint(lessThanOrEqualToConstant: 260),
            // A steady width, so the bar doesn't twitch as the delay changes.
            delay.widthAnchor.constraint(greaterThanOrEqualToConstant: 52),
            heightAnchor.constraint(equalToConstant: ConnectionBarView.height),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.toolbar)
        setAccessibilityLabel("Session controls")
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    static let height: CGFloat = 40

    private func button(_ title: String, symbol: String, help: String? = nil, command: SessionCommand? = nil) -> NSButton {
        let b = NSButton(image: NSImage(systemSymbolName: symbol, accessibilityDescription: title) ?? NSImage(), target: self, action: #selector(clicked(_:)))
        b.isBordered = false
        b.contentTintColor = .white
        b.symbolConfiguration = .init(pointSize: 14, weight: .medium)
        b.font = .systemFont(ofSize: 13, weight: .medium)
        b.refusesFirstResponder = true
        b.toolTip = help ?? title + (command?.shortcut.map { " (\(ShortcutBindings.label($0)))" } ?? "")
        b.setAccessibilityLabel(title)
        commands[b] = command
        return b
    }

    @objc private func clicked(_ b: NSButton) { if let c = commands[b] { perform?(c) } }
    @objc private func menuClicked() { onMenu?(menuButton) }

    func render(_ s: SessionMenuState, delay text: String) {
        name.stringValue = s.computer
        delay.stringValue = text
        keyboardButton.isHidden = !s.control
        keyboardButton.isEnabled = s.streaming
        keyboardButton.contentTintColor = s.keyboardReleased ? .controlAccentColor : .white
        let title = s.keyboardReleased ? "Capture Keyboard" : "Release Keyboard"
        keyboardButton.toolTip = "\(title) (\(ShortcutBindings.label(.releaseKeyboard)))"
        keyboardButton.setAccessibilityLabel(title)
        statsButton.contentTintColor = s.statsShown ? .controlAccentColor : .white
    }

    func setVisible(_ on: Bool) {
        guard on != wanted else { return }
        wanted = on
        if on { isHidden = false }
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = on ? 0.12 : 0.2
            animator().alphaValue = on ? 1 : 0
        }, completionHandler: { [weak self] in
            guard let self, !self.wanted else { return }
            self.isHidden = true
        })
        window?.invalidateCursorRects(for: self)
    }

    /// While it fades out, clicks already go to the PC again.
    override func hitTest(_ point: NSPoint) -> NSView? { wanted ? super.hitTest(point) : nil }

    // Clicks between the buttons stay on the bar.
    override func mouseDown(with event: NSEvent) {}
    override func mouseUp(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}

    // The arrow here, whatever cursor the PC set for the video around it.
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for t in trackingAreas { removeTrackingArea(t) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.cursorUpdate, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil))
    }
    override func resetCursorRects() { if wanted { addCursorRect(bounds, cursor: .arrow) } }
    override func cursorUpdate(with event: NSEvent) { if wanted { NSCursor.arrow.set() } else { super.cursorUpdate(with: event) } }
}

/// The stats overlay (⌃⌥⇧H), top left. Clicks go through it.
final class SessionStatsView: NSVisualEffectView {
    private let label = NSTextField(labelWithString: "")

    init() {
        super.init(frame: .zero)
        material = .hudWindow
        blendingMode = .withinWindow
        state = .active
        appearance = NSAppearance(named: .vibrantDark)
        wantsLayer = true
        layer?.cornerRadius = 8
        layer?.masksToBounds = true
        isHidden = true
        label.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        label.textColor = .white
        label.maximumNumberOfLines = 0
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 7),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -7),
        ])
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func render(_ s: SessionStats?) {
        isHidden = s == nil
        if let s { label.stringValue = s.lines.joined(separator: "\n") }
    }
}
