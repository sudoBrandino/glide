import AppKit

/// A short message over the video (top center) that fades out: the shortcut hint when a session
/// starts or enters full screen, "keyboard released", and so on. Clicks go through it.
final class ToastView: NSVisualEffectView {
    private let label = NSTextField(wrappingLabelWithString: "")
    private var hideWork: DispatchWorkItem?
    /// It stays until `release`, and then for this long.
    private(set) var held: TimeInterval?
    private(set) var text = ""

    init() {
        super.init(frame: .zero)
        material = .hudWindow
        blendingMode = .withinWindow
        state = .active
        appearance = NSAppearance(named: .vibrantDark)
        wantsLayer = true
        layer?.cornerRadius = 10
        layer?.masksToBounds = true
        alphaValue = 0
        isHidden = true
        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .white
        label.alignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 14),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -14),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 8),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -8),
            label.widthAnchor.constraint(lessThanOrEqualToConstant: 640),
        ])
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    /// `hold`: the seconds only begin with `release`.
    func show(_ text: String, seconds: TimeInterval, hold: Bool = false) {
        label.stringValue = text
        hideWork?.cancel()
        hideWork = nil
        held = hold ? seconds : nil
        self.text = text
        isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.15
            animator().alphaValue = 1
        }
        if !hold { hide(after: seconds) }
    }

    /// Somebody can see it now: one that was held goes after its time.
    func release() {
        guard let seconds = held else { return }
        held = nil
        hide(after: seconds)
    }

    private func hide(after seconds: TimeInterval) {
        let work = DispatchWorkItem { [weak self] in self?.fadeOut() }
        hideWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    private func fadeOut() {
        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.4
            self.animator().alphaValue = 0
        }, completionHandler: { [weak self] in
            guard let self, self.hideWork == nil, self.held == nil else { return }
            self.isHidden = true
        })
        hideWork = nil
    }

    /// Ends `text` early, if it is what shows.
    func hide(_ text: String) {
        guard self.text == text, hideWork != nil || held != nil else { return }
        hideWork?.cancel()
        held = nil
        fadeOut()
    }
}
