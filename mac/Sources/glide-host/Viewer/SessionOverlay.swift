import AppKit
import GlideCore

/// The status card over a session's video (GlideCore `SessionCard`): frosted glass, a spinner
/// while busy, a title, the reason, the retry countdown, and the card's buttons. Like `ToastView`
/// it is always vibrant dark, so it doesn't go grey when the window isn't key.
final class SessionCardView: NSVisualEffectView {
    /// A card button was pressed (main thread).
    var onAction: ((SessionCardAction) -> Void)?
    /// A click on the card itself.
    var onClick: (() -> Void)?

    private let spinner = NSProgressIndicator()
    private let titleLabel = NSTextField(wrappingLabelWithString: "")
    private let detailLabel = NSTextField(wrappingLabelWithString: "")
    private let countdownLabel = NSTextField(labelWithString: "")
    private let buttonRow = NSStackView()
    private let stack = NSStackView()
    private var shown: SessionCard = .hidden
    private var late = false

    init() {
        super.init(frame: .zero)
        material = .hudWindow
        blendingMode = .withinWindow
        state = .active
        appearance = NSAppearance(named: .vibrantDark)
        wantsLayer = true
        layer?.cornerRadius = 14
        layer?.masksToBounds = true
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor
        isHidden = true

        spinner.style = .spinning
        spinner.controlSize = .regular
        spinner.isDisplayedWhenStopped = false

        titleLabel.font = NSFont.systemFont(ofSize: 17, weight: .semibold)
        titleLabel.textColor = .white
        titleLabel.alignment = .center
        detailLabel.font = NSFont.systemFont(ofSize: 13)
        detailLabel.textColor = NSColor.white.withAlphaComponent(0.75)
        detailLabel.alignment = .center
        countdownLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 13, weight: .medium)
        countdownLabel.textColor = NSColor.white.withAlphaComponent(0.9)
        countdownLabel.alignment = .center

        buttonRow.orientation = .horizontal
        buttonRow.spacing = 10

        stack.orientation = .vertical
        stack.alignment = .centerX
        stack.spacing = 10
        stack.edgeInsets = NSEdgeInsets(top: 22, left: 24, bottom: 20, right: 24)
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.setHuggingPriority(.defaultLow, for: .horizontal)  // the card's width decides
        for v in [spinner, titleLabel, detailLabel, countdownLabel, buttonRow] as [NSView] { stack.addArrangedSubview(v) }
        stack.setCustomSpacing(14, after: countdownLabel)
        stack.setCustomSpacing(14, after: detailLabel)
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stack.topAnchor.constraint(equalTo: topAnchor),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            titleLabel.widthAnchor.constraint(lessThanOrEqualTo: stack.widthAnchor, constant: -48),
            detailLabel.widthAnchor.constraint(lessThanOrEqualTo: stack.widthAnchor, constant: -48),
        ])
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func layout() {
        super.layout()
        // Wrapping labels need a width to wrap at.
        let w = max(bounds.width - 48, 100)
        for l in [titleLabel, detailLabel] where l.preferredMaxLayoutWidth != w {
            l.preferredMaxLayoutWidth = w
            l.invalidateIntrinsicContentSize()
        }
    }

    /// Clicks on the card stay on the card (the video under it is idle anyway), and the pointer
    /// is the arrow here even if the video view last set the host's cursor.
    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }
    override func mouseDown(with event: NSEvent) { onClick?() }

    /// `late`: only clicks press its buttons (`SessionCardAction.key`).
    func render(_ card: SessionCard, late: Bool = false) {
        guard card != shown || late != self.late else { return }
        let actionsChanged = card.actions != shown.actions || late != self.late
        (shown, self.late) = (card, late)
        isHidden = !card.isVisible
        guard card.isVisible else {
            spinner.stopAnimation(nil)
            setButtons([])  // no stray Return/Escape key equivalents while streaming
            return
        }
        if card.showsSpinner { spinner.startAnimation(nil) } else { spinner.stopAnimation(nil) }
        spinner.isHidden = !card.showsSpinner
        titleLabel.stringValue = card.title
        detailLabel.stringValue = card.detail
        detailLabel.isHidden = card.detail.isEmpty
        countdownLabel.stringValue = card.countdownText ?? ""
        countdownLabel.isHidden = card.countdownText == nil
        if actionsChanged { setButtons(card.actions) }
        window?.invalidateCursorRects(for: self)
    }

    private func setButtons(_ actions: [SessionCardAction]) {
        for b in buttonRow.arrangedSubviews {
            buttonRow.removeArrangedSubview(b)
            b.removeFromSuperview()
        }
        buttonRow.isHidden = actions.isEmpty
        // Secondary on the left, the default button on the right (macOS order).
        for a in actions.reversed() {
            let b = NSButton(title: a.title, target: self, action: #selector(buttonPressed(_:)))
            b.controlSize = .large
            b.keyEquivalent = a.key(late: late)
            b.tag = SessionCardAction.allCases.firstIndex(of: a) ?? 0
            buttonRow.addView(b, in: .center)  // the row is as wide as the card
        }
    }

    @objc private func buttonPressed(_ sender: NSButton) {
        let all = SessionCardAction.allCases
        guard all.indices.contains(sender.tag), shown.actions.contains(all[sender.tag]) else { return }
        onAction?(all[sender.tag])
    }
}

/// "Keyboard released — Click to resume": a small frosted pill under the top of the safe area
/// (clear of the notch in full screen) while ⌃⌥⇧K has keys staying on this Mac. The whole pill is
/// one button: a click gives the keyboard back to the PC and isn't sent to it.
final class KeyboardReleasedPill: NSVisualEffectView {
    var onClick: (() -> Void)?
    private let icon = NSImageView()
    private let label = NSTextField(labelWithString: ViewerSessionOverlay.keyboardPillText)

    init() {
        super.init(frame: .zero)
        material = .hudWindow
        blendingMode = .withinWindow
        state = .active
        appearance = NSAppearance(named: .vibrantDark)
        wantsLayer = true
        layer?.cornerRadius = 15
        layer?.masksToBounds = true
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.white.withAlphaComponent(0.14).cgColor
        isHidden = true

        icon.image = NSImage(systemSymbolName: "keyboard", accessibilityDescription: nil)
        icon.contentTintColor = .white
        icon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 12, weight: .medium)
        label.font = NSFont.systemFont(ofSize: 12, weight: .medium)
        label.textColor = .white
        let row = NSStackView(views: [icon, label])
        row.orientation = .horizontal
        row.spacing = 6
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
            heightAnchor.constraint(equalToConstant: 30),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(ViewerSessionOverlay.keyboardPillText)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    /// Every click inside the pill lands on the pill itself (not on the label, nor the video).
    override func hitTest(_ point: NSPoint) -> NSView? {
        guard !isHidden, frame.contains(point) else { return nil }
        return self
    }

    override func mouseDown(with event: NSEvent) {}

    override func mouseUp(with event: NSEvent) {
        if bounds.contains(convert(event.locationInWindow, from: nil)) { onClick?() }
    }

    override func accessibilityPerformPress() -> Bool {
        onClick?()
        return true
    }

    // A pointing hand here, whatever cursor the PC set for the video around it.
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for t in trackingAreas { removeTrackingArea(t) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.cursorUpdate, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil))
    }

    override func resetCursorRects() { addCursorRect(bounds, cursor: .pointingHand) }
    override func cursorUpdate(with event: NSEvent) { NSCursor.pointingHand.set() }

    func setVisible(_ visible: Bool) {
        guard visible == isHidden else { return }
        isHidden = !visible
        window?.invalidateCursorRects(for: self)
    }
}
