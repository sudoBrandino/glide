import AppKit
import GlideCore
import SystemConfiguration

/// Looks for computers in this network that wait to be paired (`_glide._tcp`, what `PairingAnnouncement` says),
/// only while "Add Computer" is open. macOS asks the network, so Glide opens no port for it. Main thread only.
final class NearbyBrowser: NSObject {
    private(set) var list = NearbyList()
    /// macOS doesn't let Glide look.
    private(set) var isBlocked = false
    var onChange: (() -> Void)?
    private var browser: NetServiceBrowser?
    private var services: [NetService] = []

    func start() {
        guard browser == nil else { return }
        list = NearbyList(own: SCDynamicStoreCopyLocalHostName(nil).map { "\($0 as String).local" })
        isBlocked = false
        let b = NetServiceBrowser()
        b.delegate = self
        b.searchForServices(ofType: "_glide._tcp.", inDomain: "local.")
        browser = b
        // Back from System Settings, perhaps.
        NotificationCenter.default.addObserver(self, selector: #selector(tryAgain), name: NSApplication.didBecomeActiveNotification, object: nil)
    }

    func stop() {
        NotificationCenter.default.removeObserver(self)
        browser?.delegate = nil
        browser?.stop()
        browser = nil
        for s in services { s.delegate = nil; s.stop() }
        services = []
    }

    @objc private func tryAgain() {
        guard isBlocked else { return }
        stop()
        start()
        onChange?()
    }
}

extension NearbyBrowser: NetServiceBrowserDelegate, NetServiceDelegate {
    func netServiceBrowser(_ browser: NetServiceBrowser, didNotSearch errorDict: [String: NSNumber]) {
        let code = errorDict[NetService.errorCode]?.intValue ?? 0
        log("nearby computers: can't look (error \(code))")
        isBlocked = code == -65570  // kDNSServiceErr_PolicyDenied
        onChange?()
    }

    func netServiceBrowser(_ browser: NetServiceBrowser, didFind service: NetService, moreComing: Bool) {
        guard services.count < NearbyList.most else { return }
        services.append(service)
        service.delegate = self
        service.resolve(withTimeout: 5)
    }

    func netServiceBrowser(_ browser: NetServiceBrowser, didRemove service: NetService, moreComing: Bool) {
        services.removeAll { $0 == service }
        list.remove(name: service.name)
        onChange?()
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        list.add(name: sender.name, host: sender.hostName, port: sender.port)
        onChange?()
    }
}

/// The computers found, as rows to click, in "Add Computer".
final class NearbyView: NSScrollView {
    static let looking = "On the other computer, open This Computer in Glide and allow control. Choose Pair a computer (Pair New Viewer on a Mac). Select it here or enter its address below."
    static let blocked = "macOS doesn’t let Glide look for computers in your network. Allow it in System Settings → Privacy & Security → Local Network, or type the address."
    private static let row: CGFloat = 42, gap: CGFloat = 4, width: CGFloat = 300

    var onTake: ((NearbyList.Found) -> Void)?
    private(set) var rows: [NSButton] = []
    private var found: [NearbyList.Found] = []
    private let stack = TopStack()
    private let note = NSTextField(wrappingLabelWithString: "")
    private var height: NSLayoutConstraint!

    /// The first row is at the top.
    private final class TopStack: NSStackView {
        override var isFlipped: Bool { true }
    }

    override init(frame: NSRect) {
        super.init(frame: frame)
        drawsBackground = false
        hasVerticalScroller = true
        autohidesScrollers = true
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = Self.gap
        stack.translatesAutoresizingMaskIntoConstraints = false
        documentView = stack
        note.font = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
        note.textColor = .secondaryLabelColor
        note.preferredMaxLayoutWidth = Self.width
        height = heightAnchor.constraint(equalToConstant: Self.row)
        NSLayoutConstraint.activate([
            height,
            widthAnchor.constraint(greaterThanOrEqualToConstant: Self.width),
            stack.topAnchor.constraint(equalTo: contentView.topAnchor),
            stack.leadingAnchor.constraint(equalTo: contentView.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: contentView.trailingAnchor),
        ])
        show([], isBlocked: false)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    /// `saved`: the name under which a computer is in the list already.
    func show(_ all: [(found: NearbyList.Found, saved: String?)], isBlocked: Bool) {
        for v in stack.arrangedSubviews { v.removeFromSuperview() }
        found = all.map(\.found)
        rows = all.enumerated().map { i, n in Self.button(n.found, saved: n.saved, tag: i, target: self) }
        if rows.isEmpty {
            note.stringValue = isBlocked ? Self.blocked : Self.looking
            stack.addArrangedSubview(note)
            height.constant = max(Self.row, note.fittingSize.height)
        } else {
            for b in rows {
                stack.addArrangedSubview(b)
                b.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
                b.heightAnchor.constraint(equalToConstant: Self.row).isActive = true
            }
            // More than four scroll.
            let shown = CGFloat(min(rows.count, 4))
            height.constant = shown * Self.row + (shown - 1) * Self.gap
        }
    }

    private static func button(_ f: NearbyList.Found, saved: String?, tag: Int, target: NearbyView) -> NSButton {
        let b = NSButton(title: "", target: target, action: #selector(takeClicked(_:)))
        let look = ComputerRowLook.icon(f.system ?? .unknown)
        let below = saved.map { "Already in your list as “\($0)”" } ?? f.host
        let left = NSMutableParagraphStyle()
        left.lineBreakMode = .byTruncatingMiddle
        let text = NSMutableAttributedString(string: f.name + "\n", attributes: [.font: NSFont.systemFont(ofSize: NSFont.systemFontSize), .paragraphStyle: left])
        text.append(NSAttributedString(string: below, attributes: [.font: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize), .foregroundColor: NSColor.secondaryLabelColor, .paragraphStyle: left]))
        b.attributedTitle = text
        b.image = NSImage(systemSymbolName: look.symbol, accessibilityDescription: look.kind)
        b.imagePosition = .imageLeading
        b.alignment = .left
        b.bezelStyle = .regularSquare
        b.isEnabled = saved == nil
        b.tag = tag
        b.setAccessibilityLabel("\(f.name), \(look.kind), \(below)")
        return b
    }

    @objc private func takeClicked(_ sender: NSButton) {
        guard found.indices.contains(sender.tag) else { return }
        onTake?(found[sender.tag])
    }
}
