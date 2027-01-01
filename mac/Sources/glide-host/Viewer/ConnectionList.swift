import AppKit
import GlideCore
import Network
import SwiftUI

/// A discovered computer may already have a saved name and pairing. Combine only identical
/// pin keys, keeping the saved row's actions and any matching discovery search terms.
struct PickerContents {
    let saved: [ConnectionRow]
    let discovered: [TailscaleNode]
    let presence: [String: Bool]

    /// Filter after matching peers so a hidden saved computer can't reappear under Tailscale.
    func savedRows(favoritesOnly: Bool) -> [ConnectionRow] {
        favoritesOnly ? saved.filter(\.favorite) : saved
    }

    init(config: ViewerConfig, status: TailscaleStatus?, filter: String) {
        guard let status, status.isRunning else {
            saved = config.connectionRows(filter: filter)
            discovered = []
            presence = [:]
            return
        }
        var idsByKey: [String: [String]] = [:]
        for c in config.connections where c.isSupported {
            if let key = c.target?.pinKey { idsByKey[key, default: []].append(c.id) }
        }
        let words = filter.split(whereSeparator: \.isWhitespace).map(String.init)
        var peersByPinKey: [String: [TailscaleNode]] = [:]
        var online: [String: Bool] = [:]
        var peers: [TailscaleNode] = []
        for peer in status.computers() {
            let key = peer.hostTarget(magicDNSEnabled: status.magicDNSEnabled)?.pinKey
            if let key, let savedIDs = idsByKey[key] {
                for id in savedIDs { online[id] = (online[id] == true) || peer.online }
                peersByPinKey[key, default: []].append(peer)
            } else if words.allSatisfy(peer.matchesFilter) {
                peers.append(peer)
            }
        }
        saved = config.connectionRows(filter: filter, peersByPinKey: peersByPinKey)
        discovered = peers
        presence = online
    }
}

/// Glide's main window, "Computers" (docs/design/ONE_APP.md): the saved connections in viewer.json
/// (favorites first), the computers Tailscale finds and the organization's computers when managed,
/// one row per computer (icon, name over address, pairing and last use or online state). The
/// header has search, Favorites only and Add Computer; the action bar has Connect (double-click or
/// Return) and a More menu with Edit, Duplicate, Favorite, Copy Address, Test Connection, Unpair
/// and Remove (the same actions as the row's context menu); the footer says what this computer is
/// doing (Settings → This Computer). It mirrors the Windows viewer's Connections window. Nothing is
/// dialed until the user chooses Connect, Add and Connect or Test Connection. All rules (validation, row order,
/// what Remove forgets) live in GlideCore (`ViewerConnections.swift`); this is a view of them.
final class ConnectionListController: NSObject, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate, NSMenuDelegate,
    NSWindowDelegate
{
    /// A line of the table: a group header or a connection.
    private enum Item {
        case header(String)
        case row(ConnectionRow)
        /// Tailscale peer discovered on the local tailnet (it may not run Glide).
        case tailscale(TailscaleNode)
        /// Glide Cloud (ENTERPRISE.md): a host the signed-in user may reach.
        case cloud(CloudHost)
        /// Glide Cloud: a line of explanation (not signed in, no hosts, an error).
        case cloudInfo(String)

        var computerID: String? {
            switch self {
            case let .row(r): return r.id
            case let .tailscale(p): return "ts:" + p.id
            case let .cloud(h): return "cloud:" + h.id
            case .header, .cloudInfo: return nil
            }
        }
    }

    let window: NSWindow
    private let table = ConnectionTableView()
    private let subtitle = NSTextField(labelWithString: "Double-click to connect.")
    private let search = NSSearchField()
    private let favoritesOnly = NSButton(checkboxWithTitle: "Favorites only", target: nil, action: nil)
    /// Shown over the list when there is nothing to list: no computers yet, no match, or a
    /// viewer.json that can't be read.
    private let emptyView = NSStackView()
    private let emptyIcon = NSImageView()
    private let emptyTitle = NSTextField(labelWithString: "")
    private let empty = NSTextField(wrappingLabelWithString: "")
    private let emptyAdd = NSButton(title: "Add Computer…", target: nil, action: nil)
    private let emptyHost = NSButton(title: "Set Up This Mac…", target: nil, action: nil)
    private let emptyActions = NSStackView()
    /// What the selected computer needs (or the Test Connection result), beside Connect.
    private let setupHint = NSTextField(wrappingLabelWithString: "")
    private var testConnection: NWConnection?
    private var testFinder: PortFinder?
    var preferTailscale: (ViewerConfig) -> Bool = { $0.preferTailscale }
    private let connectButton = NSButton(title: "Connect", target: nil, action: nil)
    private let addButton = NSButton(title: "Add Computer…", target: nil, action: nil)
    /// Opens the selected computer's secondary actions (Edit, Duplicate, Unpair, Remove…).
    private let moreButton = NSButton(title: "More", target: nil, action: nil)
    private let moreMenu = NSMenu()
    /// "Sign In…" / "Sign Out" for the organization (hidden when not managed).
    private let orgButton = NSButton(title: "Sign In…", target: nil, action: nil)
    private var hostRefresh: Timer?
    private var items: [Item] = []
    /// Only a choice made among these results can survive a refresh of an ambiguous search.
    private var ambiguousFilter: String?
    private let load: () throws -> ViewerConfig
    private var config = ViewerConfig()
    private var editor: ConnectionEditor?
    /// While `editor` adds a computer.
    private var nearby: NearbyBrowser?
    /// The snapshot the list was drawn from (TailscaleCache; nil when not installed/running).
    private var tailscaleStatus: TailscaleStatus?
    private var presence: [String: Bool] = [:]

    /// The user picked a connection (only supported ones are passed).
    var onConnect: ((SavedConnection) -> Void)?
    /// "Show Files": the computer's files, without its screen.
    var onShowFiles: ((SavedConnection) -> Void)?
    /// The user picked a discovered Tailscale peer (one-click connect).
    var onConnectTailscale: ((TailscaleNode, TailscaleStatus) -> Void)?
    /// The user picked one of the organization's hosts (`viewOnly`: Connect View Only).
    var onConnectCloud: ((CloudHost, Bool) -> Void)?
    /// "Sign In…" (the app shows the sign-in window).
    var onSignIn: (() -> Void)?
    /// The footer's text and button title, for "This Computer" (the app knows the switch).
    var thisComputer: () -> (text: String, button: String) = { ("", "") }
    /// The footer's button (Settings → This Computer).
    var onThisComputer: (() -> Void)?
    private let footerText = NSTextField(labelWithString: "")
    private let footerButton = NSButton(title: "Turn On…", target: nil, action: nil)

    private static let column = NSUserInterfaceItemIdentifier("computer")

    init(updates: UpdatesModel = UpdatesModel(), load: @escaping () throws -> ViewerConfig = ViewerStore.load) {
        self.load = load
        let w = ConnectionListWindow(contentRect: NSRect(x: 0, y: 0, width: 660, height: 480),
                                     styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: false)
        w.title = "Glide"
        w.isReleasedWhenClosed = false
        w.minSize = NSSize(width: 540, height: 340)
        w.setFrameAutosaveName("GlideViewerConnections")
        window = w
        super.init()
        w.delegate = self

        let col = NSTableColumn(identifier: Self.column)
        col.title = "Computer"
        col.resizingMask = .autoresizingMask
        table.addTableColumn(col)
        table.headerView = nil
        table.style = .inset
        table.dataSource = self
        table.delegate = self
        table.rowHeight = 50
        table.intercellSpacing = NSSize(width: 0, height: 2)
        table.allowsMultipleSelection = false
        table.allowsEmptySelection = true
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.target = self
        table.doubleAction = #selector(connectClicked(_:))
        table.onDelete = { [weak self] in self?.removeClicked(nil) }
        table.setAccessibilityLabel("Computers")
        let menu = NSMenu()
        menu.delegate = self
        table.menu = menu

        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.borderType = .noBorder
        scroll.translatesAutoresizingMaskIntoConstraints = false

        // Header: "Computers", a line of help, filters and Add Computer.
        let title = NSTextField(labelWithString: "Computers")
        title.font = .systemFont(ofSize: 20, weight: .semibold)
        title.setAccessibilityRole(.staticText)
        subtitle.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        subtitle.textColor = .secondaryLabelColor
        let titles = NSStackView(views: [title, subtitle])
        titles.orientation = .vertical
        titles.alignment = .leading
        titles.spacing = 1
        titles.setContentHuggingPriority(.defaultLow, for: .horizontal)

        search.placeholderString = "Search computers"
        search.toolTip = "Combine words from the name, address or group in any order (⌘F). Press Escape to clear."
        search.delegate = self
        search.sendsSearchStringImmediately = true
        search.setAccessibilityLabel("Search computers")
        search.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let searchWidth = search.widthAnchor.constraint(equalToConstant: 240)
        searchWidth.priority = NSLayoutConstraint.Priority(450)
        searchWidth.isActive = true
        search.widthAnchor.constraint(greaterThanOrEqualToConstant: 120).isActive = true

        favoritesOnly.controlSize = .small
        favoritesOnly.target = self
        favoritesOnly.action = #selector(favoritesChanged(_:))
        favoritesOnly.keyEquivalent = "f"
        favoritesOnly.keyEquivalentModifierMask = [.command, .shift]
        favoritesOnly.toolTip = "Show only favorites among saved computers (⇧⌘F)"
        favoritesOnly.setAccessibilityLabel("Show only favorite saved computers")

        for (b, symbol, sel) in [(addButton, "plus", #selector(addClicked(_:))), (emptyAdd, "plus", #selector(addClicked(_:))),
                                 (emptyHost, "desktopcomputer", #selector(thisComputerClicked(_:))),
                                 (moreButton, "ellipsis.circle", #selector(moreClicked(_:)))] {
            b.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
            b.imagePosition = .imageLeading
            b.target = self
            b.action = sel
        }
        addButton.toolTip = "Save a computer by its name or address"
        moreButton.toolTip = "More actions for the selected computer"
        moreButton.setAccessibilityLabel("More actions")
        let header = NSStackView(views: [titles, search, favoritesOnly, addButton])
        header.orientation = .horizontal
        header.alignment = .centerY
        header.spacing = 6
        header.translatesAutoresizingMaskIntoConstraints = false

        // Empty state, centered over the list.
        emptyIcon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 40, weight: .light)
        emptyIcon.contentTintColor = .tertiaryLabelColor
        emptyTitle.font = .systemFont(ofSize: 15, weight: .semibold)
        emptyTitle.alignment = .center
        empty.alignment = .center
        empty.textColor = .secondaryLabelColor
        empty.preferredMaxLayoutWidth = 360
        emptyHost.toolTip = "Open This Computer settings to allow control from another computer"
        emptyActions.orientation = .horizontal
        emptyActions.addArrangedSubview(emptyAdd)
        emptyActions.addArrangedSubview(emptyHost)
        for v in [emptyIcon, emptyTitle, empty, emptyActions] as [NSView] { emptyView.addArrangedSubview(v) }
        emptyView.orientation = .vertical
        emptyView.alignment = .centerX
        emptyView.spacing = 8
        emptyView.setCustomSpacing(14, after: empty)
        emptyView.translatesAutoresizingMaskIntoConstraints = false

        // Action bar: More, what the selection needs, Sign In, Connect.
        for (b, sel) in [(connectButton, #selector(connectClicked(_:))), (orgButton, #selector(orgClicked(_:)))] {
            b.target = self
            b.action = sel
        }
        connectButton.keyEquivalent = "\r"
        connectButton.controlSize = .large
        connectButton.widthAnchor.constraint(greaterThanOrEqualToConstant: 96).isActive = true
        setupHint.textColor = .secondaryLabelColor
        setupHint.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        setupHint.maximumNumberOfLines = 2
        setupHint.cell?.truncatesLastVisibleLine = true
        setupHint.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        // Takes the room that is left, also without a word in it: Connect stays at the right.
        setupHint.setContentHuggingPriority(.init(1), for: .horizontal)
        let actions = NSStackView(views: [moreButton, setupHint, orgButton, connectButton])
        actions.orientation = .horizontal
        actions.distribution = .fill
        actions.alignment = .centerY
        actions.spacing = 10
        actions.setCustomSpacing(14, after: setupHint)
        actions.translatesAutoresizingMaskIntoConstraints = false

        // Footer: This Computer.
        let footerIcon = NSImageView(image: NSImage(systemSymbolName: "desktopcomputer", accessibilityDescription: nil) ?? NSImage())
        footerIcon.contentTintColor = .secondaryLabelColor
        footerIcon.setAccessibilityElement(false)
        let footerTitle = NSTextField(labelWithString: "This Computer")
        footerTitle.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .semibold)
        footerText.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        footerText.textColor = .secondaryLabelColor
        footerText.lineBreakMode = .byTruncatingTail
        footerText.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        footerButton.target = self
        footerButton.action = #selector(thisComputerClicked(_:))
        footerButton.controlSize = .small
        let footer = NSStackView(views: [footerIcon, footerTitle, footerText, NSView(), footerButton])
        footer.orientation = .horizontal
        footer.alignment = .centerY
        footer.spacing = 6
        footer.setCustomSpacing(8, after: footerTitle)
        footer.translatesAutoresizingMaskIntoConstraints = false

        func rule() -> NSBox {
            let r = NSBox()
            r.boxType = .separator
            r.translatesAutoresizingMaskIntoConstraints = false
            return r
        }
        let (topRule, actionRule, footerRule) = (rule(), rule(), rule())
        let content = ConnectionListContentView()
        content.onFind = { [weak self] in
            guard let self else { return }
            self.window.makeFirstResponder(self.search)
        }
        w.onEscape = { [weak self] in
            guard let self, let focus = self.window.firstResponder else { return false }
            let searching = focus === self.search || focus === self.search.currentEditor()
            guard searching || (focus === self.table && !self.search.stringValue.isEmpty) else { return false }
            guard self.window.makeFirstResponder(self.table) else { return false }
            if !self.search.stringValue.isEmpty {
                self.search.stringValue = ""
                self.reload()
            }
            return true
        }
        // Takes no room while there is nothing to say about updates.
        let banner = NSHostingView(rootView: UpdateBanner(model: updates))
        banner.translatesAutoresizingMaskIntoConstraints = false
        banner.setContentHuggingPriority(.required, for: .vertical)
        banner.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let noBanner = banner.heightAnchor.constraint(equalToConstant: 0)
        noBanner.priority = .fittingSizeCompression
        for v in [header, topRule, banner, scroll, emptyView, actionRule, actions, footerRule, footer] as [NSView] { content.addSubview(v) }
        NSLayoutConstraint.activate([
            header.topAnchor.constraint(equalTo: content.topAnchor, constant: 14),
            header.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
            header.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
            topRule.topAnchor.constraint(equalTo: header.bottomAnchor, constant: 12),
            topRule.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            topRule.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            noBanner,
            banner.topAnchor.constraint(equalTo: topRule.bottomAnchor),
            banner.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            banner.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: banner.bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            emptyView.centerXAnchor.constraint(equalTo: scroll.centerXAnchor),
            emptyView.centerYAnchor.constraint(equalTo: scroll.centerYAnchor),
            emptyView.widthAnchor.constraint(lessThanOrEqualTo: scroll.widthAnchor, constant: -40),
            actionRule.topAnchor.constraint(equalTo: scroll.bottomAnchor),
            actionRule.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            actionRule.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            actions.topAnchor.constraint(equalTo: actionRule.bottomAnchor, constant: 10),
            actions.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
            actions.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
            actions.heightAnchor.constraint(greaterThanOrEqualToConstant: 34),
            footerRule.topAnchor.constraint(equalTo: actions.bottomAnchor, constant: 10),
            footerRule.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            footerRule.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            footer.topAnchor.constraint(equalTo: footerRule.bottomAnchor, constant: 8),
            footer.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
            footer.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
            footer.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -10),
        ])
        w.contentView = content
        w.initialFirstResponder = table
        search.nextKeyView = favoritesOnly
        favoritesOnly.nextKeyView = addButton
        addButton.nextKeyView = emptyAdd
        emptyAdd.nextKeyView = emptyHost
        emptyHost.nextKeyView = table
        table.nextKeyView = moreButton
        moreButton.nextKeyView = orgButton
        orgButton.nextKeyView = connectButton
        connectButton.nextKeyView = footerButton
        footerButton.nextKeyView = search
        NotificationCenter.default.addObserver(forName: ManagedViewer.changed, object: nil, queue: .main) { [weak self] _ in
            guard let self, self.editor == nil else { return }
            self.reload()
        }
        NotificationCenter.default.addObserver(forName: HostStatus.changed, object: nil, queue: .main) { [weak self] _ in self?.refreshFooter() }
        // Before there is room for it, the first computer is scrolled to, and lies under its group's name.
        content.layoutSubtreeIfNeeded()
        reload()
    }

    /// Redraws the "This Computer" footer (the app calls it when the switch or the host changes).
    func refreshFooter() {
        let f = thisComputer()
        if footerText.stringValue != f.text {
            footerText.stringValue = f.text
            footerText.toolTip = f.text
        }
        footerButton.title = f.button
        footerButton.isHidden = f.button.isEmpty
    }

    @objc private func thisComputerClicked(_ sender: Any?) { onThisComputer?() }

    func show() {
        refreshFooter()
        ManagedViewer.shared.refreshHosts()
        refreshTailscalePeers()
        hostRefresh?.invalidate()
        hostRefresh = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            guard let self, self.window.isVisible else { return }
            self.refreshFooter()
            ManagedViewer.shared.refreshHosts()
            self.refreshTailscalePeers()
        }
        reload()
        if !window.isVisible && !window.setFrameUsingName("GlideViewerConnections") { window.center() }
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(table)
        NSApp.activate(ignoringOtherApps: true)
    }

    private func refreshTailscalePeers(force: Bool = false) {
        TailscaleCache.shared.refresh(maxAge: force ? 0 : 25) { [weak self] st in
            guard let self, st != self.tailscaleStatus else { return }
            self.tailscaleStatus = st
            if self.editor == nil { self.reload() }
        }
    }

    /// A session saved something about its computer (paired, connected, what it is): the list behind it shows that now. Not
    /// in the middle of something here; the window reads the file again anyway when it gets the keyboard.
    func refresh() {
        guard editor == nil, window.attachedSheet == nil, testConnection == nil, testFinder == nil else { return }
        reload()
    }

    /// Re-reads viewer.json and redraws, keeping the selection (or selecting `select`).
    func reload(select: String? = nil, revealAdded: Bool = false) {
        let keep = items.indices.contains(table.selectedRow) ? items[table.selectedRow].computerID : nil
        // A file that can't be read is reported in the list itself, not with an alert: this runs
        // whenever the window becomes key, which closing an alert would trigger again.
        do {
            config = try load()
        } catch {
            // An error should never leave a hidden, actionable discovery result under the warning.
            config = ViewerConfig()
            subtitle.stringValue = ""
            items = []
            presence = [:]
            table.reloadData()
            table.deselectAll(nil)
            addButton.isEnabled = false
            addButton.isHidden = false
            subtitle.isHidden = true
            orgButton.isHidden = true
            emptyAdd.keyEquivalent = ""
            connectButton.keyEquivalent = ""
            updateButtons()
            showEmpty("exclamationmark.triangle", "Can’t read your computers",
                      "Glide couldn’t read viewer.json. Check the file before continuing. It may contain paired device keys.\n\(error)", add: false)
            return
        }
        addButton.isEnabled = true
        // Add and Connect must reveal the saved row without discarding a useful Favorites filter.
        if revealAdded, let select, let added = config.connections.first(where: { $0.id == select }) {
            search.stringValue = ""
            if !added.favorite { favoritesOnly.state = .off }
        }
        let filter = search.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        let status = ManagedViewer.shared.lanBlockedReason == nil ? tailscaleStatus : nil
        let contents = PickerContents(config: config, status: status, filter: filter)
        let onlyFavorites = favoritesOnly.state == .on
        let rows = contents.savedRows(favoritesOnly: onlyFavorites)
        subtitle.stringValue = onlyFavorites
            ? (rows.count == 1 ? "1 saved favorite" : "\(rows.count) saved favorites")
            : "Double-click to connect."
        presence = contents.presence
        let grouped = rows.contains { !$0.group.isEmpty }
        items = []
        var lastGroup: String?
        for r in rows {
            if grouped, !r.group.isEmpty, r.group.lowercased() != lastGroup?.lowercased() {
                items.append(.header(r.group))
            }
            lastGroup = r.group
            items.append(.row(r))
        }
        let tsCount = contents.discovered.count
        if tsCount > 0 {
            items.append(.header(status?.tailnetName.map { "Tailscale — \($0)" } ?? "Tailscale"))
            for peer in contents.discovered { items.append(.tailscale(peer)) }
        }
        let beforeCloud = items.count
        appendCloudItems()
        // Name the saved computers when other sections follow (ungrouped ones sort first).
        if let first = rows.first, first.group.isEmpty, grouped || tsCount > 0 || items.count > beforeCloud {
            items.insert(.header("Saved"), at: 0)
        }
        table.reloadData()
        let computers = items.indices.filter { items[$0].computerID != nil }
        // Don't let Return accept an automatic selection when a search has several answers,
        // including when discovery adds a second answer after the user finished typing.
        let ambiguous = !filter.isEmpty && computers.count > 1
        let preferred = select ?? (ambiguous && filter != ambiguousFilter ? nil : keep)
        ambiguousFilter = ambiguous ? filter : nil
        let target = computers.first { items[$0].computerID == preferred } ?? (ambiguous ? nil : computers.first)
        if let target {
            table.selectRowIndexes(IndexSet(integer: target), byExtendingSelection: false)
            table.scrollRowToVisible(target)
        } else {
            table.deselectAll(nil)
        }
        let noComputers = filter.isEmpty && config.connections.isEmpty && !ManagedViewer.shared.isManaged && tsCount == 0
        addButton.isHidden = noComputers
        subtitle.isHidden = !onlyFavorites && computers.isEmpty
        if noComputers {
            showEmpty("display.2", "Connect two computers",
                      "Open Glide on both computers. Set up the one you want to control, then add it on the other computer.", add: true)
        } else if onlyFavorites, items.isEmpty {
            if filter.isEmpty {
                showEmpty("star", "No favorites yet", "Turn off Favorites only, select a computer, then choose More → Add to Favorites.", add: false)
            } else {
                showEmpty("star", "No matching favorites", "Try a different search or turn off Favorites only (⇧⌘F).", add: false)
            }
        } else if !filter.isEmpty, items.isEmpty {
            showEmpty("magnifyingglass", "No matches", "No computer matches “\(search.stringValue)”.", add: false)
        } else {
            emptyView.isHidden = true
        }
        // With nothing to connect to, Return adds a computer instead.
        connectButton.keyEquivalent = noComputers ? "" : "\r"
        emptyAdd.keyEquivalent = noComputers ? "\r" : ""
        updateButtons()
    }

    private func showEmpty(_ symbol: String, _ title: String, _ text: String, add: Bool) {
        emptyIcon.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
        emptyTitle.stringValue = title
        empty.stringValue = text
        emptyActions.isHidden = !add
        emptyView.isHidden = false
    }

    private var selectedRow: ConnectionRow? { row(at: table.selectedRow) }

    private var selectedTailscale: TailscaleNode? { tailscalePeer(at: table.selectedRow) }

    private func tailscalePeer(at i: Int) -> TailscaleNode? {
        guard i >= 0, i < items.count, case let .tailscale(p) = items[i] else { return nil }
        return p
    }

    private var selectedCloud: CloudHost? { cloudHost(at: table.selectedRow) }

    private func cloudHost(at i: Int) -> CloudHost? {
        guard i >= 0, i < items.count, case let .cloud(h) = items[i] else { return nil }
        return h
    }

    /// The organization's section: its hosts once signed in, else what to do.
    private func appendCloudItems() {
        let mv = ManagedViewer.shared
        orgButton.isHidden = !mv.isManaged
        orgButton.title = mv.isSignedIn ? "Sign Out" : "Sign In…"
        orgButton.isEnabled = mv.isEnrolled
        guard mv.isManaged else { return }
        let query = search.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
        let matching = mv.hosts.filter { host in
            query.isEmpty || ([host.name, host.platform, mv.orgName] + host.tags).contains { $0.localizedCaseInsensitiveContains(query) }
        }
        if !query.isEmpty, mv.isSignedIn, !mv.hosts.isEmpty, matching.isEmpty { return }
        var header = "\(mv.orgName) — Glide Cloud"
        if let u = mv.user { header += " — \(u.label)" }
        items.append(.header(header))
        if !mv.isEnrolled {
            items.append(.cloudInfo(mv.status?.summary ?? "Connecting to Glide Cloud…"))
        } else if !mv.isSignedIn {
            items.append(.cloudInfo("Sign in to \(mv.orgName) to see the computers you can reach."))
        } else if mv.hosts.isEmpty {
            items.append(.cloudInfo(mv.hostsError.map { "Can't load the list: \($0)" } ?? (mv.refreshing ? "Loading…" : "No computers are available to you.")))
        } else {
            if mv.policy.updateRequired {
                items.append(.cloudInfo("Update Glide Viewer: \(mv.orgName) requires version \(mv.policy.minAppVersion ?? "?") or later."))
            }
            for h in matching { items.append(.cloud(h)) }
        }
    }

    private func row(at i: Int) -> ConnectionRow? {
        guard i >= 0, i < items.count, case let .row(r) = items[i] else { return nil }
        return r
    }

    private func saved(_ r: ConnectionRow) -> SavedConnection? { config.connections.first { $0.id == r.id } }

    private func updateButtons() {
        let r = selectedRow
        let ts = selectedTailscale
        let lanBlocked = ManagedViewer.shared.lanBlockedReason != nil
        let tsTarget = ts.flatMap { p in tailscaleStatus.flatMap { p.hostTarget(magicDNSEnabled: $0.magicDNSEnabled) } }
        connectButton.isEnabled = (r?.supported == true && !lanBlocked)
            || (tsTarget != nil && !lanBlocked)
            || (selectedCloud.map { $0.online && !ManagedViewer.shared.policy.updateRequired } ?? false)
        moreButton.isEnabled = r != nil || ts != nil || selectedCloud != nil
        cancelTest()
        if selectedCloud != nil, ManagedViewer.shared.policy.updateRequired {
            setupHint.stringValue = "Update Glide before connecting through your organization."
        } else if let h = selectedCloud {
            setupHint.stringValue = h.online ? "Connects through Glide Cloud." : "“\(h.name)” is offline."
        } else if !lanBlocked, let r, !r.supported {
            setupHint.stringValue = saved(r)?.target == nil
                ? "Choose More → Edit to fix this computer’s address."
                : "This version of Glide can’t open this type of connection."
        } else if !lanBlocked, ts != nil, tsTarget == nil {
            setupHint.stringValue = "Tailscale didn’t report an address for this computer."
        } else if let target = testTarget {
            setupHint.stringValue = ViewerStatusText.setupHint(target: target, status: tailscaleStatus,
                paired: config.pinnedKey(for: target) != nil,
                mayPair: ViewerLANGate.mayPair(managedSession: false, policy: ManagedViewer.shared.policy), type: selectedKind)
        } else {
            setupHint.stringValue = lanBlocked ? "Your organization has turned off direct connections."
                : items.isEmpty ? "" : "Select a computer to connect to."
        }
        setupHint.toolTip = setupHint.stringValue
    }

    private var testTarget: ViewerTarget? {
        guard ManagedViewer.shared.lanBlockedReason == nil else { return nil }
        if let r = selectedRow, r.supported { return saved(r)?.target }
        guard let ts = tailscaleStatus else { return nil }
        return selectedTailscale?.hostTarget(magicDNSEnabled: ts.magicDNSEnabled)
    }

    /// The address of the selected computer, paired or not.
    private var selectedTarget: ViewerTarget? {
        if let r = selectedRow { return saved(r)?.target }
        guard let ts = tailscaleStatus else { return nil }
        return selectedTailscale?.hostTarget(magicDNSEnabled: ts.magicDNSEnabled)
    }

    /// What the selected computer is, as far as it's known.
    private var selectedKind: HostType {
        if let p = selectedTailscale { return p.os.hostType }
        let c = selectedRow.flatMap(saved)
        return ViewerStatusText.kind(of: c, target: c?.target, status: tailscaleStatus)
    }

    private func cancelTest() {
        testConnection?.cancel()
        testConnection = nil
        testFinder?.cancel()
        testFinder = nil
    }

    func windowWillClose(_ notification: Notification) {
        cancelTest()
        hostRefresh?.invalidate()
    }

    @objc private func testClicked(_ sender: Any?) {
        guard let target = testTarget, testConnection == nil, testFinder == nil else { return }
        let candidates = Tailscale.resolveDial(target: target, status: tailscaleStatus,
            preferTailscale: selectedTailscale != nil || preferTailscale(config)).candidates
        let pin = config.pinnedHosts[target.pinKey]
        test(candidates.map { pin == nil ? $0 : $0.dialed(pin?.port) }[...])
    }

    /// Only contact the selected computer on request. No handshake, pin changes or input.
    private func test(_ candidates: ArraySlice<ViewerTarget>) {
        guard let target = candidates.first, let port = NWEndpoint.Port(rawValue: target.port),
              testTarget != nil, window.isVisible else { return }
        guard target.portGiven else { return findPort(target, then: candidates.dropFirst()) }
        let connection = NWConnection(host: NWEndpoint.Host(target.host), port: port, using: .tcp)
        testConnection = connection
        setupHint.stringValue = "Testing \(target.display)…"
        setupHint.toolTip = setupHint.stringValue
        let failure = DialFailure()
        let finish: (Bool) -> Void = { [weak self, weak connection] reachable in
            guard let self, let connection, self.testConnection === connection else { return }
            self.cancelTest()
            guard self.testTarget != nil, self.window.isVisible else { return }
            if !reachable && candidates.count > 1 {
                self.test(candidates.dropFirst())
                return
            }
            self.setupHint.stringValue = reachable
                ? "TCP port \(target.port) answered on \(target.host). Choose Connect to verify that it is the right computer."
                : failure.hint(for: target.host) ?? "No response on port \(target.port). " + ViewerStatusText.portHint(target.port, type: self.selectedKind)
            self.setupHint.toolTip = self.setupHint.stringValue
        }
        connection.stateUpdateHandler = { [weak connection] state in
            switch state {
            case .ready: finish(true)
            case .waiting(let e): failure.record(e, reason: connection?.currentPath?.unsatisfiedReason)
            case .failed(let e):
                failure.record(e, reason: connection?.currentPath?.unsatisfiedReason)
                finish(false)
            default: break
            }
        }
        connection.start(queue: .main)
        DispatchQueue.main.asyncAfter(deadline: .now() + 4) { finish(false) }
    }

    /// The same for an address without a port.
    private func findPort(_ target: ViewerTarget, then rest: ArraySlice<ViewerTarget>) {
        setupHint.stringValue = "Testing \(target.typed)…"
        setupHint.toolTip = setupHint.stringValue
        let give = DispatchWorkItem { [weak self] in self?.portTested(target, nil, then: rest) }
        testFinder = PortFinder(host: target.host, queue: .main) { [weak self] found in
            give.cancel()
            found?.0.cancel()
            self?.portTested(target, found?.1, then: rest)
        }
        let finder = testFinder
        DispatchQueue.main.asyncAfter(deadline: .now() + 4) { [weak self] in if finder === self?.testFinder { give.perform() } }
    }

    private func portTested(_ target: ViewerTarget, _ port: UInt16?, then rest: ArraySlice<ViewerTarget>) {
        let hint = testFinder?.failure.hint(for: target.host)
        cancelTest()
        guard testTarget != nil, window.isVisible else { return }
        if port == nil, !rest.isEmpty { return test(rest) }
        setupHint.stringValue = port.map { "TCP port \($0) answered on \(target.host). Choose Connect to verify that it is the right computer." }
            ?? hint ?? "No response. " + ViewerStatusText.portHint(ViewerTarget.standardPort(selectedKind), type: selectedKind)
        setupHint.toolTip = setupHint.stringValue
    }

    // MARK: Table

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableView(_ tableView: NSTableView, isGroupRow row: Int) -> Bool {
        if case .header = items[row] { return true }
        return false
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        switch items[row] {
        case .header: return 26
        case .cloudInfo: return 36
        default: return tableView.rowHeight
        }
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
        if self.row(at: row) != nil || tailscalePeer(at: row) != nil || cloudHost(at: row) != nil { return true }
        if row >= 0, row < items.count, case .cloudInfo = items[row] { return true }
        return false
    }

    /// How row `i` looks (nil for headers and lines of explanation).
    private func look(at i: Int) -> ComputerRowLook? {
        let lanBlocked = ManagedViewer.shared.lanBlockedReason
        switch items[i] {
        case let .row(r):
            let c = saved(r)
            // Before the first connection Tailscale may know what it is.
            var look = ComputerRowLook.saved(r, kind: ViewerStatusText.kind(of: c, target: c?.target, status: tailscaleStatus), lanBlocked: lanBlocked)
            if let twin = sameComputer(r), lanBlocked == nil {
                look.subtitle += " · Same computer as “\(twin.name)”"
                look.toolTip = look.subtitle
            }
            if let online = presence[r.id], lanBlocked == nil {
                look.subtitle += online ? " · Online on Tailscale" : " · Offline on Tailscale"
                look.toolTip = look.subtitle
            }
            return look
        case let .tailscale(p):
            let magicDNS = tailscaleStatus?.magicDNSEnabled ?? true
            let paired = p.hostTarget(magicDNSEnabled: magicDNS).flatMap { config.pinnedHosts[$0.pinKey] }.flatMap { $0.keyData != nil ? $0 : nil }
            return .tailscale(p, magicDNSEnabled: magicDNS, pairedName: paired.map { $0.name }, lanBlocked: lanBlocked)
        case let .cloud(h):
            return .cloud(h)
        case .header, .cloudInfo:
            return nil
        }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row >= 0, row < items.count else { return nil }
        switch items[row] {
        case let .header(g):
            let id = NSUserInterfaceItemIdentifier("header")
            let c = (tableView.makeView(withIdentifier: id, owner: self) as? NSTableCellView) ?? Self.textCell(id: id)
            c.textField?.stringValue = g
            c.textField?.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .semibold)
            c.textField?.textColor = .secondaryLabelColor
            c.setAccessibilityRole(.staticText)
            return c
        case let .cloudInfo(text):
            let id = NSUserInterfaceItemIdentifier("info")
            let c = (tableView.makeView(withIdentifier: id, owner: self) as? NSTableCellView) ?? Self.textCell(id: id)
            c.textField?.stringValue = text
            c.textField?.textColor = .secondaryLabelColor
            c.textField?.font = .systemFont(ofSize: 13)
            c.toolTip = text
            return c
        case .row, .tailscale, .cloud:
            guard let look = look(at: row) else { return nil }
            let cell = (tableView.makeView(withIdentifier: ComputerCellView.reuseID, owner: self) as? ComputerCellView) ?? ComputerCellView(frame: .zero)
            cell.configure(look)
            return cell
        }
    }

    private static func textCell(id: NSUserInterfaceItemIdentifier) -> NSTableCellView {
        let c = NSTableCellView()
        c.identifier = id
        let tf = NSTextField(labelWithString: "")
        tf.lineBreakMode = .byTruncatingTail
        tf.translatesAutoresizingMaskIntoConstraints = false
        c.addSubview(tf)
        c.textField = tf
        NSLayoutConstraint.activate([
            tf.leadingAnchor.constraint(equalTo: c.leadingAnchor, constant: 6),
            tf.trailingAnchor.constraint(lessThanOrEqualTo: c.trailingAnchor, constant: -6),
            tf.centerYAnchor.constraint(equalTo: c.centerYAnchor),
        ])
        return c
    }

    func tableViewSelectionDidChange(_ notification: Notification) { updateButtons() }

    // MARK: Menus (context menu and More)

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let clicked = table.clickedRow
        // Select the clicked row (saved computer, Tailscale peer or organization host): the
        // actions act on the selection.
        if clicked >= 0, row(at: clicked) != nil || tailscalePeer(at: clicked) != nil || cloudHost(at: clicked) != nil, clicked != table.selectedRow {
            table.selectRowIndexes(IndexSet(integer: clicked), byExtendingSelection: false)
        }
        fillActions(menu, row: clicked >= 0 ? clicked : table.selectedRow, includeConnect: true)
    }

    @objc private func moreClicked(_ sender: Any?) {
        moreMenu.removeAllItems()
        fillActions(moreMenu, row: table.selectedRow, includeConnect: false)
        moreMenu.popUp(positioning: nil, at: NSPoint(x: 0, y: moreButton.bounds.height + 4), in: moreButton)
    }

    /// The actions for row `i`: the context menu shows them all, More all but Connect (the button
    /// beside it). Disabled items stay visible so the menu reads the same for every computer.
    private func fillActions(_ menu: NSMenu, row i: Int, includeConnect: Bool) {
        func add(_ title: String, _ action: Selector?, enabled: Bool = true, symbol: String? = nil) {
            let item = menu.addItem(withTitle: title, action: enabled ? action : nil, keyEquivalent: "")
            item.target = self
            if let symbol { item.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil) }
        }
        let lanBlocked = ManagedViewer.shared.lanBlockedReason != nil
        let canTest = testTarget != nil && testConnection == nil && testFinder == nil
        // Only where there is something to forget. It must work without a connection: after the PC's side is gone.
        func addForget() {
            guard let t = selectedTarget, SecureStore.isSetUp(pcKey: config.pinnedKey(for: t), address: t.pinKey) else { return }
            add(SecureScreensText.forget, #selector(forgetSecureScreens(_:)), symbol: "lock.slash")
        }
        if let p = tailscalePeer(at: i), let ts = tailscaleStatus {
            let target = p.hostTarget(magicDNSEnabled: ts.magicDNSEnabled)
            let paired = target.map { config.pinnedKey(for: $0) != nil } ?? false
            if includeConnect {
                add("Connect", #selector(connectClicked(_:)), enabled: !lanBlocked && target != nil)
                menu.addItem(.separator())
            }
            add("Save to Computers…", #selector(saveTailscalePeer(_:)), enabled: target != nil, symbol: "plus.circle")
            add("Copy Address", #selector(copyAddress(_:)), symbol: "doc.on.doc")
            add("Test Connection", #selector(testClicked(_:)), enabled: canTest, symbol: "stethoscope")
            if let target, !config.wakeCards(for: target).isEmpty { add("Wake", #selector(wakeClicked(_:)), enabled: !lanBlocked, symbol: "power") }
            menu.addItem(.separator())
            add("Unpair…", #selector(unpairClicked(_:)), enabled: paired, symbol: "lock.open")
            addForget()
            add("Refresh Tailscale", #selector(refreshTailscaleClicked(_:)), symbol: "arrow.clockwise")
            return
        }
        if let h = cloudHost(at: i) {
            let ok = h.online && !ManagedViewer.shared.policy.updateRequired
            if includeConnect { add("Connect", #selector(connectClicked(_:)), enabled: ok) }
            if h.permissions.control { add("Connect View Only", #selector(connectViewOnly(_:)), enabled: ok, symbol: "eye") }
            if menu.numberOfItems > 0 { menu.addItem(.separator()) }
            add("Refresh List", #selector(refreshCloud(_:)), symbol: "arrow.clockwise")
            return
        }
        guard let r = row(at: i) else {
            add("Add Computer…", #selector(addClicked(_:)), symbol: "plus")
            if tailscaleStatus?.isRunning == true { add("Refresh Tailscale", #selector(refreshTailscaleClicked(_:)), symbol: "arrow.clockwise") }
            return
        }
        if includeConnect {
            add("Connect", #selector(connectClicked(_:)), enabled: r.supported && !lanBlocked)
        }
        add("Show Files", #selector(showFilesClicked(_:)), enabled: r.supported && !lanBlocked && r.paired, symbol: "folder")
        menu.addItem(.separator())
        add("Edit…", #selector(editClicked(_:)), symbol: "pencil")
        add("Duplicate", #selector(duplicateClicked(_:)), symbol: "plus.square.on.square")
        if let twin = sameComputer(r) { add("Combine with “\(twin.name)”…", #selector(combineClicked(_:)), symbol: "arrow.triangle.merge") }
        add(r.favorite ? "Remove from Favorites" : "Add to Favorites", #selector(toggleFavorite(_:)), symbol: r.favorite ? "star.slash" : "star")
        add("Copy Address", #selector(copyAddress(_:)), symbol: "doc.on.doc")
        add("Test Connection", #selector(testClicked(_:)), enabled: canTest, symbol: "stethoscope")
        if let t = saved(r)?.target, !config.wakeCards(for: t).isEmpty { add("Wake", #selector(wakeClicked(_:)), enabled: !lanBlocked, symbol: "power") }
        menu.addItem(.separator())
        add("Unpair…", #selector(unpairClicked(_:)), enabled: r.paired, symbol: "lock.open")
        addForget()
        add("Remove…", #selector(removeClicked(_:)), symbol: "trash")
    }

    // MARK: Search

    @objc private func favoritesChanged(_ sender: NSButton) { reload() }

    func controlTextDidChange(_ obj: Notification) { reload() }

    /// From the search field: Down moves into the list, Return connects to the selection.
    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        guard control === search else { return false }
        switch commandSelector {
        case #selector(NSResponder.moveDown(_:)):
            window.makeFirstResponder(table)
            if table.selectedRow < 0, let first = (0 ..< items.count).first(where: { tableView(table, shouldSelectRow: $0) }) {
                table.selectRowIndexes(IndexSet(integer: first), byExtendingSelection: false)
            }
            return true
        case #selector(NSResponder.insertNewline(_:)):
            if connectButton.isEnabled { connectClicked(nil) }
            else if emptyAdd.keyEquivalent == "\r" { addClicked(nil) }
            return true
        default:
            return false
        }
    }

    // MARK: Actions

    @objc func connectClicked(_ sender: Any?) {
        if sender is NSTableView, table.clickedRow < 0 || table.clickedRow != table.selectedRow { return }
        cancelTest()
        if let p = selectedTailscale, let ts = tailscaleStatus {
            if let why = ManagedViewer.shared.lanBlockedReason {
                showError("Can't connect to “\(p.displayName)”", "LAN connections are \(why). Use your organization's list below.")
                return
            }
            guard p.hostTarget(magicDNSEnabled: ts.magicDNSEnabled) != nil else {
                showError("Can't connect to “\(p.displayName)”", "Tailscale didn't report an address for this computer.")
                return
            }
            onConnectTailscale?(p, ts)
            return
        }
        if let h = selectedCloud {
            guard !ManagedViewer.shared.policy.updateRequired else { return }
            guard h.online else { showError("“\(h.name)” is offline", "It isn't connected to Glide Cloud right now."); return }
            onConnectCloud?(h, false)
            return
        }
        if table.selectedRow >= 0, table.selectedRow < items.count, case .cloudInfo = items[table.selectedRow] {
            if ManagedViewer.shared.isEnrolled && !ManagedViewer.shared.isSignedIn { onSignIn?() }
            return
        }
        guard let r = selectedRow, let c = saved(r) else { return }
        if let why = ManagedViewer.shared.lanBlockedReason {
            showError("Can't connect to “\(r.name)”", "LAN connections are \(why). Use your organization's list below.")
            return
        }
        guard r.supported else {
            showError("Can't connect to “\(r.name)”", r.status == "Invalid address"
                ? "“\(c.address)” is not a valid address. Edit the connection to fix it."
                : "It is a \(c.platform) connection, which this viewer can't open.")
            return
        }
        onConnect?(c)
    }

    @objc private func showFilesClicked(_ sender: Any?) { if let r = selectedRow, let c = saved(r) { onShowFiles?(c) } }

    @objc private func connectViewOnly(_ sender: Any?) {
        if let h = selectedCloud, h.online, !ManagedViewer.shared.policy.updateRequired { onConnectCloud?(h, true) }
    }

    @objc private func refreshCloud(_ sender: Any?) { ManagedViewer.shared.refreshHosts() }

    @objc private func refreshTailscaleClicked(_ sender: Any?) { refreshTailscalePeers(force: true) }

    @objc private func saveTailscalePeer(_ sender: Any?) {
        guard let p = selectedTailscale, let ts = tailscaleStatus,
              let addr = p.preferredAddress(magicDNSEnabled: ts.magicDNSEnabled) else { return }
        let draft = ConnectionDraft(name: p.displayName, address: addr, port: "", group: "Tailscale", favorite: false)
        openEditor(title: "Save “\(p.displayName)”", saveTitle: "Add", draft: draft, editing: nil)
    }

    @objc private func orgClicked(_ sender: Any?) {
        let mv = ManagedViewer.shared
        if mv.isSignedIn {
            let a = NSAlert()
            a.messageText = "Sign out of \(mv.orgName)?"
            a.informativeText = "This Mac stops showing your organization's computers until you sign in again."
            a.addButton(withTitle: "Sign Out")
            a.addButton(withTitle: "Cancel")
            a.beginSheetModal(for: window) { r in if r == .alertFirstButtonReturn { mv.signOut() } }
        } else {
            onSignIn?()
        }
    }

    @objc func addClicked(_ sender: Any?) {
        guard addButton.isEnabled else { return }
        openEditor(title: "Add Computer", saveTitle: "Add", draft: ConnectionDraft(), editing: nil)
    }

    @objc private func editClicked(_ sender: Any?) {
        guard let r = selectedRow, let c = saved(r) else { return }
        openEditor(title: "Edit “\(c.name)”", saveTitle: "Save", draft: ConnectionDraft(saved: c), editing: c)
    }

    private func openEditor(title: String, saveTitle: String, draft: ConnectionDraft, editing: SavedConnection?) {
        guard editor == nil, window.attachedSheet == nil else { return }
        if !window.isVisible { show() }
        // A new computer that isn't known yet: those that wait to be paired are one click away.
        let looks = editing == nil && draft.address.isEmpty && ManagedViewer.shared.lanBlockedReason == nil
        let e = ConnectionEditor(title: title, saveTitle: saveTitle, draft: draft, groups: config.connectionGroups,
                                 looksNearby: looks, offerConnect: looks && !ManagedViewer.shared.isManaged, target: editing?.target)
        if looks {
            let b = NearbyBrowser()
            b.onChange = { [weak self, weak e, weak b] in
                guard let self, let e, let b else { return }
                e.nearby?.show(b.list.found.map { ($0, $0.saved(in: self.config)) }, isBlocked: b.isBlocked)
            }
            nearby = b
            b.start()
        }
        var connectID: String?
        e.onSave = { [weak self] d, connect in
            guard let self else { return nil }
            var failure: ConnectionDraftError?
            var newID: String?
            let err = ViewerStore.update { c in
                if let id = editing?.id {
                    if case let .failure(f) = c.updateConnection(id: id, d) { failure = f }
                } else {
                    switch c.addConnection(d) {
                    case let .success(s): newID = s.id
                    case let .failure(f): failure = f
                    }
                }
            }
            if let err { return ConnectionDraftError(.name, "Can't save viewer.json: \(err)") }
            if let failure { return failure }
            connectID = connect ? newID : nil
            self.reload(select: newID ?? editing?.id, revealAdded: connectID != nil)
            return nil
        }
        e.onClose = { [weak self] in
            guard let self else { return }
            self.editor = nil
            self.nearby?.stop()
            self.nearby = nil
            // Let the sheet close before opening a session. A reload can select a fallback row.
            if let connectID { self.connectAdded(connectID) }
        }
        editor = e
        e.begin(on: window)
    }

    func connectAdded(_ connectID: String) {
        guard selectedRow?.id == connectID else { return }
        connectClicked(nil)
    }

    @objc private func duplicateClicked(_ sender: Any?) {
        guard let r = selectedRow else { return }
        var newID: String?
        if let err = ViewerStore.update({ newID = $0.duplicateConnection(id: r.id) }) {
            showError("Can't save viewer.json", "\(err)")
        }
        reload(select: newID)
    }

    @objc private func toggleFavorite(_ sender: Any?) {
        guard let r = selectedRow else { return }
        if let err = ViewerStore.update({ c in
            if let i = c.connections.firstIndex(where: { $0.id == r.id }) { c.connections[i].favorite.toggle() }
        }) {
            showError("Can't save viewer.json", "\(err)")
        }
        reload()
    }

    @objc private func copyAddress(_ sender: Any?) {
        if let r = selectedRow {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(r.address, forType: .string)
        } else if let p = selectedTailscale, let ts = tailscaleStatus,
                  let addr = p.preferredAddress(magicDNSEnabled: ts.magicDNSEnabled) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(addr, forType: .string)
        }
    }

    /// Another entry in the list for the same computer (`Pins`).
    private func sameComputer(_ r: ConnectionRow) -> SavedConnection? { saved(r).flatMap { config.twin(of: $0) } }

    /// One entry is enough: the other one's address stays known as a way to the computer.
    @objc private func combineClicked(_ sender: Any?) {
        guard let r = selectedRow, let twin = sameComputer(r), window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Combine “\(r.name)” with “\(twin.name)”?"
        alert.informativeText = "They are the same computer. “\(twin.name)” stays in the list, and Glide still finds the computer at \(r.address) too."
        alert.addButton(withTitle: "Combine")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) { [weak self] resp in
            guard let self, resp == .alertFirstButtonReturn else { return }
            if let err = ViewerStore.update({ $0.combine(id: r.id) }) {
                self.showError("Can't save viewer.json", "\(err)")
            }
            self.reload()
        }
    }

    @objc func removeClicked(_ sender: Any?) {
        guard let r = selectedRow, window.attachedSheet == nil else { return }
        let shared = sameComputer(r) != nil
        let alert = NSAlert()
        alert.messageText = "Remove “\(r.name)”?"
        alert.informativeText = r.paired && !shared
            ? "The connection and its pairing are deleted from this Mac. Connecting to this computer again means pairing again with a 6-digit code."
            : "The saved connection is deleted from this Mac."
        alert.addButton(withTitle: "Remove")
        alert.addButton(withTitle: "Cancel")
        alert.buttons[0].hasDestructiveAction = true
        alert.beginSheetModal(for: window) { [weak self] resp in
            guard let self, resp == .alertFirstButtonReturn else { return }
            if let err = ViewerStore.update({ _ = $0.removeConnection(id: r.id) }) {
                self.showError("Can't save viewer.json", "\(err)")
            }
            self.reload()
        }
    }

    /// Asks the computer to wake up for a while, in the background (PROTOCOL.md §12.3).
    @objc private func wakeClicked(_ sender: Any?) {
        let peer = selectedTailscale
        let target = peer.flatMap { p in tailscaleStatus.flatMap { p.hostTarget(magicDNSEnabled: $0.magicDNSEnabled) } } ?? selectedRow.flatMap(saved)?.target
        guard let target, let name = peer?.displayName ?? selectedRow?.name else { return }
        let cards = config.wakeCards(for: target), plan = Wake.plan(Wake.networks(), cards)
        guard !plan.isEmpty else {
            let t = WakeText.notFromHere(name)
            showError(t.title, t.text)
            return
        }
        DispatchQueue.global().async {
            for round in 0..<6 {
                if round > 0 { Thread.sleep(forTimeInterval: Wake.every) }
                if let problem = Wake.send(plan) { viewerLog("wake: nothing could be sent: \(problem)") }
            }
        }
        let t = WakeText.sent(name, cards)
        showError(t.title, t.text)
    }

    @objc private func unpairClicked(_ sender: Any?) {
        if let p = selectedTailscale, let ts = tailscaleStatus, let target = p.hostTarget(magicDNSEnabled: ts.magicDNSEnabled),
           config.pinnedKey(for: target) != nil, window.attachedSheet == nil {
            let alert = NSAlert()
            alert.messageText = "Unpair “\(p.displayName)”?"
            alert.informativeText = ViewerStatusText.unpairing(target.display, type: selectedKind)
            alert.addButton(withTitle: "Unpair")
            alert.addButton(withTitle: "Cancel")
            alert.buttons[0].hasDestructiveAction = true
            alert.beginSheetModal(for: window) { [weak self] resp in
                guard let self, resp == .alertFirstButtonReturn else { return }
                if let err = ViewerStore.update({ $0.forget(target) }) {
                    self.showError("Can't save viewer.json", "\(err)")
                }
                self.reload()
            }
            return
        }
        guard let r = selectedRow, r.paired, window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Unpair “\(r.name)”?"
        alert.informativeText = ViewerStatusText.unpairing(r.address, type: selectedKind)
        alert.addButton(withTitle: "Unpair")
        alert.addButton(withTitle: "Cancel")
        alert.buttons[0].hasDestructiveAction = true
        alert.beginSheetModal(for: window) { [weak self] resp in
            guard let self, resp == .alertFirstButtonReturn else { return }
            if let err = ViewerStore.update({ $0.unpair(id: r.id) }) {
                self.showError("Can't save viewer.json", "\(err)")
            }
            self.reload()
        }
    }

    /// This Mac's half of the set-up for a PC's administrator prompts and lock screen (PROTOCOL.md §10.5).
    @objc private func forgetSecureScreens(_ sender: Any?) {
        guard let t = selectedTarget, let name = selectedRow?.name ?? selectedTailscale?.displayName, window.attachedSheet == nil else { return }
        let text = SecureScreensText.forgetting(pc: name)
        let alert = NSAlert()
        alert.messageText = text.title
        alert.informativeText = text.detail
        alert.addButton(withTitle: "Forget")
        alert.addButton(withTitle: "Cancel")
        alert.buttons[0].hasDestructiveAction = true
        alert.beginSheetModal(for: window) { [weak self] resp in
            guard let self, resp == .alertFirstButtonReturn else { return }
            if let err = SecureStore.forget(pcKey: self.config.pinnedKey(for: t), address: t.pinKey) {
                self.showError("Can't save \(ViewerPaths.secureScreens.lastPathComponent)", "\(err)")
            }
        }
    }

    func windowDidBecomeKey(_ notification: Notification) {
        // Pick up changes made elsewhere (a session that just paired or connected, another viewer).
        if editor == nil, window.attachedSheet == nil { reload() }
        refreshFooter()
    }

    private func showError(_ title: String, _ text: String) {
        let a = NSAlert()
        a.messageText = title
        a.informativeText = text
        a.alertStyle = .warning
        if window.isVisible, window.attachedSheet == nil { a.beginSheetModal(for: window, completionHandler: nil) } else { a.runModal() }
    }
}

/// The table, with Delete / Backspace removing the selected connection.
final class ConnectionTableView: NSTableView {
    var onDelete: (() -> Void)?

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 0x33 || event.keyCode == 0x75 {  // Delete, Forward Delete
            onDelete?()
            return
        }
        super.keyDown(with: event)
    }
}

/// The Add / Edit sheet: name, address, port, group, favorite. Validation is GlideCore's; a failed
/// save shows the message and points at the field, keeping the sheet open.
final class ConnectionEditor: NSObject {
    let panel: NSWindow
    private let name = NSTextField()
    private let address = NSTextField()
    private let port = NSTextField()
    private let group = NSComboBox()
    private let favorite = NSButton(checkboxWithTitle: "Favorite (listed first)", target: nil, action: nil)
    private let error = NSTextField(wrappingLabelWithString: "")
    /// Computers that wait to be paired, when a new one is added.
    let nearby: NearbyView?
    private weak var parent: NSWindow?
    /// Returns nil when saved (the sheet closes), else the problem to show.
    var onSave: ((ConnectionDraft, Bool) -> ConnectionDraftError?)?
    var onClose: (() -> Void)?

    private var identityTimer: Timer?
    deinit { identityTimer?.invalidate() }

    init(title: String, saveTitle: String, draft: ConnectionDraft, groups: [String], looksNearby: Bool = false,
         offerConnect: Bool = false, target: ViewerTarget? = nil) {
        nearby = looksNearby ? NearbyView(frame: .zero) : nil
        panel = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 420, height: 250), styleMask: [.titled], backing: .buffered, defer: false)
        panel.title = title
        super.init()

        name.stringValue = draft.name
        name.placeholderString = "e.g. Gaming PC (optional)"
        address.stringValue = draft.address
        address.placeholderString = "e.g. 192.168.1.20 or gaming-pc.local"
        port.stringValue = draft.port
        port.placeholderString = "Auto"
        group.stringValue = draft.group
        group.placeholderString = "e.g. Home (optional)"
        group.addItems(withObjectValues: groups)
        group.completes = true
        group.numberOfVisibleItems = 8
        favorite.state = draft.favorite ? .on : .off
        for f in [name, address, port, group] as [NSTextField] { f.lineBreakMode = .byTruncatingTail; f.usesSingleLineMode = true }
        error.textColor = .systemRed
        error.font = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
        error.isHidden = true

        func label(_ s: String) -> NSTextField {
            let l = NSTextField(labelWithString: s)
            l.alignment = .right
            return l
        }
        let portHint = NSTextField(labelWithString: "Blank = found when connecting")
        portHint.textColor = .secondaryLabelColor
        portHint.font = NSFont.systemFont(ofSize: NSFont.smallSystemFontSize)
        let portRow = NSStackView(views: [port, portHint])
        portRow.spacing = 8
        port.widthAnchor.constraint(equalToConstant: 80).isActive = true

        let grid = NSGridView(views: [
            [label("Name:"), name],
            [label("Address:"), address],
            [label("Port:"), portRow],
            [label("Group:"), group],
            [NSGridCell.emptyContentView, favorite],
            [NSGridCell.emptyContentView, error],
        ])
        if SessionProofs.identityVisible, let target {
            let identity = NSTextField(wrappingLabelWithString: "")
            identity.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            identity.textColor = .secondaryLabelColor
            identity.preferredMaxLayoutWidth = 300
            identity.setAccessibilityLabel("Identity")
            let row = grid.addRow(with: [label("Identity:"), identity])
            row.cell(at: 1).xPlacement = .fill
            let nameField = name
            func update() {
                let text = SessionProofs.viewerDetails(target, at: ViewerPaths.config, name: nameField.stringValue)
                row.isHidden = text == nil
                if identity.stringValue != (text ?? "") { identity.stringValue = text ?? "" }
            }
            update()
            identityTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { _ in update() }
        }
        grid.rowSpacing = 8
        grid.columnSpacing = 8
        grid.column(at: 0).xPlacement = .trailing
        grid.rowAlignment = .firstBaseline
        if let nearby {
            let row = grid.insertRow(at: 0, with: [label("Nearby:"), nearby])
            row.rowAlignment = .none
            row.yPlacement = .top
            row.cell(at: 1).xPlacement = .fill  // as wide as the fields below it
            row.bottomPadding = 8
            nearby.onTake = { [weak self] f in self?.take(f) }
        }
        grid.translatesAutoresizingMaskIntoConstraints = false
        name.widthAnchor.constraint(greaterThanOrEqualToConstant: 260).isActive = true

        let cancel = NSButton(title: "Cancel", target: self, action: #selector(cancelClicked(_:)))
        cancel.keyEquivalent = "\u{1b}"
        let save = NSButton(title: offerConnect ? "Add and Connect" : saveTitle, target: self,
                            action: offerConnect ? #selector(addAndConnect(_:)) : #selector(saveClicked(_:)))
        save.keyEquivalent = "\r"
        let buttons = NSStackView(views: [NSView(), cancel])
        if offerConnect {
            buttons.addArrangedSubview(NSButton(title: "Add Only", target: self, action: #selector(saveClicked(_:))))
        }
        buttons.addArrangedSubview(save)
        buttons.translatesAutoresizingMaskIntoConstraints = false

        let content = NSView()
        content.addSubview(grid)
        content.addSubview(buttons)
        NSLayoutConstraint.activate([
            grid.topAnchor.constraint(equalTo: content.topAnchor, constant: 20),
            grid.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
            grid.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
            buttons.topAnchor.constraint(equalTo: grid.bottomAnchor, constant: 16),
            buttons.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 20),
            buttons.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -20),
            buttons.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -20),
        ])
        panel.contentView = content
        panel.initialFirstResponder = draft.address.isEmpty ? address : name
        name.nextKeyView = address
        address.nextKeyView = port
        port.nextKeyView = group
        group.nextKeyView = favorite
        favorite.nextKeyView = name
    }

    func begin(on window: NSWindow) {
        parent = window
        window.beginSheet(panel) { [weak self] _ in self?.onClose?() }
    }

    /// Only fills in the form: the user still adds it, and pairs with the six digits.
    private func take(_ f: NearbyList.Found) {
        name.stringValue = f.name
        address.stringValue = f.host
        port.stringValue = String(f.port)
        error.stringValue = ""
        error.isHidden = true
    }

    var draft: ConnectionDraft {
        ConnectionDraft(name: name.stringValue, address: address.stringValue, port: port.stringValue, group: group.stringValue,
                        favorite: favorite.state == .on)
    }

    @objc private func saveClicked(_ sender: Any?) { save(connect: false) }
    @objc private func addAndConnect(_ sender: Any?) { save(connect: true) }

    private func save(connect: Bool) {
        guard let problem = onSave?(draft, connect) else {
            parent?.endSheet(panel, returnCode: .OK)
            return
        }
        error.stringValue = problem.message
        error.isHidden = false
        let field: NSView
        switch problem.field {
        case .name: field = name
        case .address: field = address
        case .port: field = port
        case .group: field = group
        }
        panel.makeFirstResponder(field)
        NSSound.beep()
    }

    @objc private func cancelClicked(_ sender: Any?) { parent?.endSheet(panel, returnCode: .cancel) }
}

/// Handle Escape before the search field consumes it, including after Down moves focus to the list.
private final class ConnectionListWindow: NSWindow {
    var onEscape: (() -> Bool)?

    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown, event.keyCode == 53, attachedSheet == nil,
           event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty,
           (firstResponder as? NSTextView)?.hasMarkedText() != true, onEscape?() == true { return }
        super.sendEvent(event)
    }
}

/// The window's content view: ⌘F moves to the search field.
final class ConnectionListContentView: NSView {
    var onFind: (() -> Void)?

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command, event.charactersIgnoringModifiers == "f" {
            onFind?()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

/// What a computer's row shows, worked out apart from the view (tested in ComputerListTests).
struct ComputerRowLook: Equatable {
    enum Tone: Equatable { case normal, good, muted, bad }

    /// SF Symbol for the computer.
    var symbol: String
    /// What the symbol stands for, for VoiceOver ("Windows PC").
    var kind: String
    var title: String
    var subtitle: String
    var favorite = false
    /// Pairing (saved and Tailscale) or what the organization allows (Glide Cloud).
    var badge: String
    var badgeSymbol: String?
    var badgeTone: Tone
    /// Last use (saved) or online state (Tailscale, Glide Cloud).
    var detail: String
    var detailTone: Tone
    /// Can't be connected to as it is (offline, unsupported, blocked): drawn quieter.
    var dimmed = false
    var toolTip: String?

    /// One symbol for all of them: macOS draws "pc" as an old monitor with a sad face on it.
    static func icon(_ kind: HostType) -> (symbol: String, kind: String) {
        switch kind {
        case .mac: return ("display", "Mac")
        case .windows: return ("display", "Windows PC")
        case .linux: return ("display", "Linux computer")
        case .unknown: return ("display", "Computer")
        }
    }

    /// "Never connected", "Last used 3 hours ago", "Last used yesterday", "Last used 2026-01-02".
    static func lastUsedText(_ s: String) -> String {
        switch s {
        case "Never": return "Never connected"
        case "Unknown", "": return "Last use unknown"
        default: return "Last used " + s.prefix(1).lowercased() + String(s.dropFirst())
        }
    }

    static func saved(_ r: ConnectionRow, kind: HostType, lanBlocked: String?) -> ComputerRowLook {
        let (symbol, kind) = Self.icon(kind)
        var look = ComputerRowLook(symbol: symbol, kind: kind, title: r.name, subtitle: r.address, favorite: r.favorite,
                                   badge: r.status, badgeSymbol: nil, badgeTone: .muted,
                                   detail: lastUsedText(r.lastUsed), detailTone: .muted)
        if let why = lanBlocked {
            look.badge = "LAN \(why)"
            look.badgeSymbol = "nosign"
            look.badgeTone = .bad
            look.dimmed = true
        } else if !r.supported {
            look.badgeSymbol = "exclamationmark.triangle.fill"
            look.badgeTone = .bad
            look.dimmed = true
        } else if r.paired {
            look.badgeSymbol = "checkmark.seal.fill"
            look.badgeTone = .good
        } else {
            look.badgeSymbol = "lock.open"
        }
        look.toolTip = r.group.isEmpty ? "\(r.name)\n\(r.address)" : "\(r.name) (\(r.group))\n\(r.address)"
        return look
    }

    static func tailscale(_ p: TailscaleNode, magicDNSEnabled: Bool, pairedName: String?, lanBlocked: String?) -> ComputerRowLook {
        let addr = p.preferredAddress(magicDNSEnabled: magicDNSEnabled) ?? ""
        var subtitle = addr.isEmpty ? "No address" : addr
        if let ip = p.ipv4, !addr.isEmpty, ip != addr { subtitle += " (\(ip))" }
        subtitle += " · Tailscale"
        let (symbol, kind) = Self.icon(p.os.hostType)
        var look = ComputerRowLook(symbol: symbol, kind: "\(kind) on Tailscale", title: p.displayName, subtitle: subtitle,
                                   badge: "Not paired yet", badgeSymbol: "lock.open", badgeTone: .muted,
                                   detail: "Offline", detailTone: .muted, dimmed: !p.online)
        if let why = lanBlocked {
            look.badge = "LAN \(why)"
            look.badgeSymbol = "nosign"
            look.badgeTone = .bad
            look.dimmed = true
        } else if let name = pairedName {
            let n = name.trimmingCharacters(in: .whitespaces)
            look.badge = n.isEmpty ? "Paired" : "Paired with \(n)"
            look.badgeSymbol = "checkmark.seal.fill"
            look.badgeTone = .good
        }
        if p.online {
            let path = p.connectionKind.shortLabel
            look.detail = path.isEmpty ? "Online" : "Online · \(path)"
            look.detailTone = .good
        }
        look.toolTip = "\(p.displayName)\nTailscale · \(p.os.displayName)\(addr.isEmpty ? "" : "\n\(addr)")\(p.ipv4.map { "\nIP: \($0)" } ?? "")"
        return look
    }

    static func cloud(_ h: CloudHost) -> ComputerRowLook {
        let type = HostType(name: h.platform)
        let (symbol, kind) = Self.icon(type)
        let platform = type == .linux ? "Linux" : type == .unknown ? h.platform : type.noun
        return ComputerRowLook(symbol: symbol, kind: kind, title: h.name, subtitle: "Glide Cloud · \(platform)",
                               badge: h.permissions.summary + (h.approval == .required ? " · asks first" : ""),
                               badgeSymbol: "building.2", badgeTone: .muted,
                               detail: h.online ? "Online" : "Offline", detailTone: h.online ? .good : .muted, dimmed: !h.online,
                               toolTip: "\(h.name)\n\(h.permissions.summary)\(h.tags.isEmpty ? "" : "\nTags: " + h.tags.joined(separator: ", "))")
    }
}

/// One computer in the list: its symbol, name (and a favorite star) over its address, and on the
/// right its pairing over its last use or online state.
final class ComputerCellView: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("computer-cell")

    private let icon = NSImageView()
    private let title = NSTextField(labelWithString: "")
    private let star = NSImageView()
    private let subtitle = NSTextField(labelWithString: "")
    private let badgeIcon = NSImageView()
    private let badge = NSTextField(labelWithString: "")
    private let detail = NSTextField(labelWithString: "")
    private var look: ComputerRowLook?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        identifier = Self.reuseID
        icon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 22, weight: .regular)
        icon.imageScaling = .scaleProportionallyUpOrDown
        star.image = NSImage(systemSymbolName: "star.fill", accessibilityDescription: "Favorite")
        star.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 10, weight: .semibold)
        star.contentTintColor = .systemYellow
        badgeIcon.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 10, weight: .semibold)
        badgeIcon.setAccessibilityElement(false)
        title.font = .systemFont(ofSize: 13, weight: .semibold)
        subtitle.font = .systemFont(ofSize: 11)
        badge.font = .systemFont(ofSize: 11, weight: .medium)
        detail.font = .systemFont(ofSize: 11)
        detail.alignment = .right
        for t in [title, subtitle, badge, detail] {
            t.lineBreakMode = .byTruncatingTail
            t.maximumNumberOfLines = 1
        }
        textField = title
        imageView = icon

        let titleRow = NSStackView(views: [title, star])
        titleRow.spacing = 4
        titleRow.alignment = .centerY
        let left = NSStackView(views: [titleRow, subtitle])
        left.orientation = .vertical
        left.alignment = .leading
        left.spacing = 2
        let badgeRow = NSStackView(views: [badgeIcon, badge])
        badgeRow.spacing = 4
        badgeRow.alignment = .centerY
        let right = NSStackView(views: [badgeRow, detail])
        right.orientation = .vertical
        right.alignment = .trailing
        right.spacing = 2
        for v in [icon, left, right] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            addSubview(v)
        }
        // The name and address give way first; the pairing keeps up to ~45% of the row.
        for t in [title, subtitle] { t.setContentCompressionResistancePriority(.defaultLow, for: .horizontal) }
        for t in [badge, detail] { t.setContentCompressionResistancePriority(NSLayoutConstraint.Priority(500), for: .horizontal) }
        left.setContentHuggingPriority(.defaultLow, for: .horizontal)
        NSLayoutConstraint.activate([
            icon.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            icon.centerYAnchor.constraint(equalTo: centerYAnchor),
            icon.widthAnchor.constraint(equalToConstant: 30),
            icon.heightAnchor.constraint(equalToConstant: 30),
            left.leadingAnchor.constraint(equalTo: icon.trailingAnchor, constant: 10),
            left.centerYAnchor.constraint(equalTo: centerYAnchor),
            left.trailingAnchor.constraint(lessThanOrEqualTo: right.leadingAnchor, constant: -12),
            right.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            right.centerYAnchor.constraint(equalTo: centerYAnchor),
            right.widthAnchor.constraint(lessThanOrEqualTo: widthAnchor, multiplier: 0.45),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    func configure(_ look: ComputerRowLook) {
        self.look = look
        icon.image = NSImage(systemSymbolName: look.symbol, accessibilityDescription: look.kind)
            ?? NSImage(systemSymbolName: "desktopcomputer", accessibilityDescription: look.kind)
        title.stringValue = look.title
        star.isHidden = !look.favorite
        subtitle.stringValue = look.subtitle
        badge.stringValue = look.badge
        badgeIcon.image = look.badgeSymbol.flatMap { NSImage(systemSymbolName: $0, accessibilityDescription: nil) }
        badgeIcon.isHidden = look.badgeSymbol == nil
        detail.stringValue = look.detail
        toolTip = look.toolTip
        setAccessibilityLabel([look.title, look.favorite ? "Favorite" : nil, look.kind, look.subtitle, look.badge, look.detail]
            .compactMap { $0 }.joined(separator: ", "))
        applyColors()
    }

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet { applyColors() }
    }

    /// Status colors, or the selection's text color while the row is selected (accent fill).
    private func applyColors() {
        guard let look else { return }
        let selected = backgroundStyle == .emphasized
        func color(_ tone: ComputerRowLook.Tone) -> NSColor {
            if selected { return .alternateSelectedControlTextColor }
            switch tone {
            case .normal: return .labelColor
            case .good: return .systemGreen
            case .muted: return .secondaryLabelColor
            case .bad: return .systemRed
            }
        }
        title.textColor = selected ? .alternateSelectedControlTextColor : look.dimmed ? .secondaryLabelColor : .labelColor
        subtitle.textColor = color(.muted)
        icon.contentTintColor = selected ? .alternateSelectedControlTextColor : look.dimmed ? .tertiaryLabelColor : Brand.accentNSColor
        star.contentTintColor = selected ? .alternateSelectedControlTextColor : .systemYellow
        badge.textColor = color(look.badgeTone)
        badgeIcon.contentTintColor = color(look.badgeTone)
        detail.textColor = color(look.detailTone)
    }
}
