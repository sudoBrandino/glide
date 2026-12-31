import AppKit
import GlideCore
import UniformTypeIdentifiers

/// The files of another computer, like a Finder window: look around, drag files out and in (PROTOCOL.md §15).
/// `FileBrowser` knows what is shown, `FilesLink` has the connection. Main thread only, but for what macOS asks on
/// `promises`.
final class FilesWindow: NSObject, @unchecked Sendable {
    let window: NSWindow
    var onEnd: (() -> Void)?

    private let link: FilesLink
    private let label: String
    private let browser: FileBrowser
    private let places = NSTableView(), table = NSTableView()
    private let way = NSPathControl(), status = NSTextField(labelWithString: ""), cancel = NSButton(title: "Cancel", target: nil, action: nil)
    private let notice = NSTextField(wrappingLabelWithString: ""), again = NSButton(title: "Try Again", target: nil, action: nil)
    private let spinner = NSProgressIndicator(), cover = NSStackView()
    private let promises = OperationQueue()
    private var ticker: Timer?
    /// What the status line says for a moment instead of the counts.
    private var note: (text: String, until: Date)?
    private let search = NSSearchField(), countLabel = NSTextField(labelWithString: "")
    private let listing = FilesListing()
    private var shown: [FolderEntry] { listing.matches }
    private var shownPlaces: [FolderEntry] = []
    private var dropTarget: (revision: Int, id: UInt32)?
    /// While the lists are filled, a changed selection is not the person's.
    private var filling = false

    private enum Column: String, CaseIterable {
        case name, date, size
        var title: String { self == .name ? "Name" : self == .date ? "Date Modified" : "Size" }
        var order: FileBrowser.Order { self == .name ? .name : self == .date ? .date : .size }
    }

    init(link: FilesLink, label: String) {
        self.link = link; self.label = label
        browser = FileBrowser(peer: label)
        window = FilesPanel(contentRect: NSRect(x: 0, y: 0, width: 880, height: 540), styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                          backing: .buffered, defer: false)
        super.init()
        promises.qualityOfService = .userInitiated
        window.isReleasedWhenClosed = false
        window.title = label
        window.subtitle = "Files"
        window.minSize = NSSize(width: 560, height: 320)
        window.delegate = self
        buildToolbar()
        buildContent()
        wire()
        window.center()
        window.setFrameAutosaveName("GlideFiles")
    }

    func show() {
        window.makeKeyAndOrderFront(nil)
        link.start()
        update()
    }

    /// The viewer settings changed.
    func recheck() { link.recheck() }

    /// Files are on their way in this window. Any thread (`Instance.live`).
    var moves: Bool { link.moves }

    /// The window closes, or Glide quits: no half file stays. `done` once that is so.
    func end(_ done: (() -> Void)? = nil) { link.onState = { _ in }; link.end(done) }

    // MARK: Building

    private func buildToolbar() {
        let t = NSToolbar(identifier: "GlideFiles")
        t.delegate = self
        t.displayMode = .iconOnly
        window.toolbar = t
        window.toolbarStyle = .unified
    }

    private func buildContent() {
        let side = NSScrollView()
        places.addTableColumn(NSTableColumn(identifier: .init("place")))
        places.headerView = nil
        places.style = .sourceList
        places.rowSizeStyle = .default
        side.documentView = places
        side.drawsBackground = false

        for c in Column.allCases {
            let k = NSTableColumn(identifier: .init(c.rawValue))
            k.title = c.title
            k.width = c == .name ? 380 : c == .date ? 170 : 90
            k.minWidth = 60
            k.sortDescriptorPrototype = NSSortDescriptor(key: c.rawValue, ascending: c == .name)
            table.addTableColumn(k)
        }
        table.style = .fullWidth
        table.usesAlternatingRowBackgroundColors = true
        table.allowsMultipleSelection = true
        table.columnAutoresizingStyle = .firstColumnOnlyAutoresizingStyle
        table.sortDescriptors = [NSSortDescriptor(key: Column.name.rawValue, ascending: true)]
        table.target = self
        table.doubleAction = #selector(openRow(_:))
        table.setDraggingSourceOperationMask(.copy, forLocal: false)
        table.registerForDraggedTypes([.fileURL] + NSFilePromiseReceiver.readableDraggedTypes.map { .init($0) })
        table.menu = NSMenu()
        table.menu?.delegate = self
        table.setAccessibilityLabel("Files on \(label)")
        for t in [places, table] { t.dataSource = self; t.delegate = self }
        let list = NSScrollView()
        list.documentView = table
        list.hasVerticalScroller = true
        list.hasHorizontalScroller = true

        search.placeholderString = "Search this folder"
        search.setAccessibilityLabel("Search this folder")
        search.toolTip = "Find words in any order in a name (⌘F). Use quotes for a phrase. Press Escape to clear."
        search.sendsSearchStringImmediately = true
        search.target = self
        search.action = #selector(searchChanged(_:))
        search.setContentHuggingPriority(.defaultLow, for: .horizontal)
        search.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        search.widthAnchor.constraint(greaterThanOrEqualToConstant: 100).isActive = true
        countLabel.textColor = .secondaryLabelColor
        countLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        countLabel.lineBreakMode = .byTruncatingTail
        // Truncates before it makes the window or this side of it wider.
        countLabel.setContentCompressionResistancePriority(.init(400), for: .horizontal)
        let find = NSStackView(views: [search, countLabel])
        find.edgeInsets = NSEdgeInsets(top: 6, left: 8, bottom: 6, right: 10)
        (window as? FilesPanel)?.onFind = { [weak self] clear in
            guard let self, self.search.isEnabled else { return false }
            if clear {
                guard !self.search.stringValue.isEmpty else { return false }
                self.search.stringValue = ""
                self.searchChanged(nil)
                self.window.makeFirstResponder(self.table)
            } else {
                self.window.makeFirstResponder(self.search)
                self.search.selectText(nil)
            }
            return true
        }

        way.pathStyle = .standard
        way.isEditable = false
        way.target = self
        way.action = #selector(openStep(_:))
        way.setContentHuggingPriority(.defaultLow, for: .horizontal)
        way.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        status.textColor = .secondaryLabelColor
        status.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        status.lineBreakMode = .byTruncatingMiddle
        status.setContentCompressionResistancePriority(.init(400), for: .horizontal)
        cancel.controlSize = .small
        cancel.bezelStyle = .rounded
        cancel.target = self
        cancel.action = #selector(cancelTransfers(_:))
        let foot = NSStackView(views: [way, status, cancel])
        foot.edgeInsets = NSEdgeInsets(top: 4, left: 8, bottom: 4, right: 10)
        foot.spacing = 10

        notice.alignment = .center
        notice.textColor = .secondaryLabelColor
        notice.isSelectable = false
        again.target = self
        again.action = #selector(tryAgain(_:))
        spinner.style = .spinning
        spinner.controlSize = .small
        cover.orientation = .vertical
        cover.spacing = 12
        for v in [spinner, notice, again] as [NSView] { cover.addArrangedSubview(v) }

        let main = NSView()
        for v in [find, list, foot, cover] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            main.addSubview(v)
        }
        NSLayoutConstraint.activate([
            find.topAnchor.constraint(equalTo: main.safeAreaLayoutGuide.topAnchor),
            find.leadingAnchor.constraint(equalTo: main.leadingAnchor),
            find.trailingAnchor.constraint(equalTo: main.trailingAnchor),
            list.topAnchor.constraint(equalTo: find.bottomAnchor),
            list.leadingAnchor.constraint(equalTo: main.leadingAnchor),
            list.trailingAnchor.constraint(equalTo: main.trailingAnchor),
            list.bottomAnchor.constraint(equalTo: foot.topAnchor),
            foot.leadingAnchor.constraint(equalTo: main.leadingAnchor),
            foot.trailingAnchor.constraint(equalTo: main.trailingAnchor),
            foot.bottomAnchor.constraint(equalTo: main.bottomAnchor),
            foot.heightAnchor.constraint(equalToConstant: 30),
            cover.centerXAnchor.constraint(equalTo: list.centerXAnchor),
            cover.centerYAnchor.constraint(equalTo: list.centerYAnchor),
            cover.widthAnchor.constraint(lessThanOrEqualTo: list.widthAnchor, constant: -60),
            notice.widthAnchor.constraint(lessThanOrEqualToConstant: 380),
        ])
        let a = NSViewController(), b = NSViewController(), split = NSSplitViewController()
        a.view = side; b.view = main
        let s = NSSplitViewItem(sidebarWithViewController: a)
        s.minimumThickness = 150; s.maximumThickness = 260
        split.addSplitViewItem(s)
        split.addSplitViewItem(NSSplitViewItem(viewController: b))
        let size = window.frame.size
        window.contentViewController = split
        window.setContentSize(size)
        window.initialFirstResponder = table
    }

    private func wire() {
        browser.onChange = { [weak self] in self?.update() }
        browser.onNote = { [weak self] in self?.say($0) }
        browser.onGetting = { [weak self] request, d in
            guard let f = self?.link.files else { d.done?(nil); return }
            f.want(request, into: d.dir, only: d.only, done: d.done)
        }
        browser.onMade = { [weak self] id in
            guard let self else { return }
            self.listing.made(id, in: self.browser)
        }
        listing.onChange = { [weak self] in self?.showRows($0) }
        link.onState = { [weak self] in self?.changed($0) }
        link.onFolder = { [weak self] in self?.browser.handle($0) }
        link.onNotice = { [weak self] in self?.notice($0) }
        ticker = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in self?.updateStatus() }
    }

    // MARK: Showing

    private func changed(_ s: FilesLink.State) {
        switch s {
        case .open: browser.connected(link.sender)
        case .connecting: update()
        case let .waiting(why), let .stopped(why): browser.disconnected(why)
        }
    }

    private func update() {
        filling = true
        if shownPlaces != browser.places {
            // While the connection is gone they stay, but can't be used.
            if !browser.places.isEmpty { shownPlaces = browser.places; places.reloadData() }
        }
        let here = browser.path.first.flatMap { p in shownPlaces.firstIndex { $0.name == p.name } }
        if places.selectedRow != here ?? -1 { places.selectRowIndexes(here.map { [$0] } ?? [], byExtendingSelection: false) }
        places.isEnabled = link.state == .open && !browser.places.isEmpty
        filling = false
        search.isEnabled = link.state == .open && browser.folder != nil
        window.title = browser.path.last?.name ?? label
        window.subtitle = browser.path.isEmpty ? "Files" : label
        way.pathItems = browser.path.enumerated().map { i, s in
            let item = NSPathControlItem()
            item.title = s.name
            item.image = Self.icon(folder: true, name: s.name, place: i == 0)
            return item
        }
        updateRows()
    }

    @objc private func searchChanged(_ sender: Any?) {
        if search.stringValue != listing.query { updateRows() }
    }

    private func updateRows() {
        listing.update(browser, query: search.stringValue, selection: table.selectedRowIndexes)
        if search.stringValue != listing.query { search.stringValue = listing.query }
    }

    private func showRows(_ selected: IndexSet) {
        filling = true
        table.deselectAll(nil)
        table.isEnabled = listing.ready
        table.reloadData()
        table.selectRowIndexes(selected, byExtendingSelection: false)
        if let row = selected.first { table.scrollRowToVisible(row) }
        filling = false
        updateCounts()
        updateCover()
        updateStatus()
        window.toolbar?.validateVisibleItems()
    }

    private func updateCounts() {
        let text = listing.countText(table.selectedRowIndexes, total: browser.entries.count, downloads: link.files?.state?.downloads == true)
        countLabel.stringValue = text
        countLabel.toolTip = text
        countLabel.isHidden = text.isEmpty
    }

    private func updateCover() {
        var text = "", busy = false, retry = false
        switch link.state {
        case .connecting: text = "Connecting to \(label)…"; busy = true
        case let .waiting(why): text = why + "\nGlide tries again by itself."; retry = true
        case let .stopped(why): text = why; retry = true
        case .open:
            if let p = browser.problem {
                text = "\(label) can't show this folder: \(p)"; retry = true
            } else if browser.loading || listing.filtering, shown.isEmpty {
                busy = true
            } else if shown.isEmpty {
                text = listing.hasQuery ? "No matching names in the list" : "This folder is empty"
            }
        }
        notice.stringValue = text
        notice.isHidden = text.isEmpty
        again.isHidden = !retry
        spinner.isHidden = !busy
        busy ? spinner.startAnimation(nil) : spinner.stopAnimation(nil)
        cover.isHidden = text.isEmpty && !busy
    }

    private func updateStatus() {
        let running = link.files?.state?.progress
        cancel.isHidden = running == nil && !(link.files?.state?.busy ?? false) && !PromisedDrop.isBusy(self)
        if let n = note, n.until < Date() { note = nil }
        let count = shown.count, chosen = table.selectedRowIndexes.count
        let counts = browser.path.isEmpty || count == 0 ? "" : (chosen > 0 ? "\(chosen) of " : "") + (count == 1 ? "1 item" : "\(count) items")
            + (browser.cutShort ? ", and more that isn't shown" : browser.loading ? "…" : "")
        let text = running ?? note?.text ?? counts
        if status.stringValue != text { status.stringValue = text; status.toolTip = text }
    }

    private func say(_ text: String) {
        note = (text, Date().addingTimeInterval(8))
        updateStatus()
    }

    private func notice(_ n: ViewerFiles.Notice) {
        viewerLog("files: \(n.logText)")
        switch n {
        case let .received(files, _, items):
            let dir = items.first?.deletingLastPathComponent().path ?? ""
            say("Downloaded \(FileOffers.fileText(files)) to \((dir as NSString).abbreviatingWithTildeInPath)")
        case let .sent(files, _):
            say("Copied \(FileOffers.fileText(files)) to \(label)")
            browser.reload()
        case let .failed(why): say(why)
        case let .info(m): say(m)
        case .paused: say("Paused: connection lost. It goes on when the connection is back")
        case .started, .goesOn: updateStatus()
        }
    }

    // MARK: What the person does

    private var chosen: [FolderEntry] { listing.chosen(table.selectedRowIndexes) }
    private var usable: Bool { link.state == .open && browser.problem == nil }
    private var canGet: Bool { usable && link.files?.state?.downloads == true && chosen.contains(where: FileBrowser.canGet) }
    private var canPut: Bool { usable && link.files?.state?.sends == true && browser.folder != nil }

    @objc private func tryAgain(_ sender: Any?) { link.state == .open ? browser.reload() : link.start() }
    @objc private func cancelTransfers(_ sender: Any?) { PromisedDrop.cancel(self); link.files?.cancelAll() }
    @objc private func openStep(_ sender: Any?) {
        guard usable || browser.problem != nil, link.state == .open, let c = way.clickedPathItem, let i = way.pathItems.firstIndex(where: { $0 === c }) else { return }
        browser.open(step: i)
    }

    /// Double-click: into a folder, or downloads the file.
    @objc private func openRow(_ sender: Any?) {
        guard usable, let e = listing.entry(at: table.clickedRow) else { return }
        FileBrowser.canOpen(e) ? browser.open(e) : download([e], into: nil)
    }

    @objc func goBack(_ sender: Any?) { if link.state == .open { browser.goBack() } }
    @objc func goForward(_ sender: Any?) { if link.state == .open { browser.goForward() } }
    @objc func goUp(_ sender: Any?) { if link.state == .open { browser.goUp() } }
    @objc func refresh(_ sender: Any?) { if link.state == .open { browser.reload() } }
    @objc private func toggleHidden(_ sender: Any?) { browser.showsHidden.toggle() }
    @objc private func openChosen(_ sender: Any?) { if usable, let e = chosen.first(where: FileBrowser.canOpen) { browser.open(e) } }
    @objc private func downloadChosen(_ sender: Any?) { download(chosen, into: nil) }

    @objc private func downloadTo(_ sender: Any?) {
        let e = chosen.filter(FileBrowser.canGet), revision = listing.revision
        guard canGet, window.attachedSheet == nil else { return }
        let p = NSOpenPanel()
        p.canChooseFiles = false
        p.canChooseDirectories = true
        p.canCreateDirectories = true
        p.prompt = "Download"
        let scope = listing.hasQuery && e.contains(where: FileBrowser.canOpen)
            ? " Selected folders include files that don’t match the search." : ""
        p.message = "Choose where to put \(e.count == 1 ? "“\(e[0].name)”" : "\(e.count) items")." + scope
        p.beginSheetModal(for: window) { [weak self] r in
            guard let self, r == .OK, let u = p.url, self.listing.revision == revision,
                  self.chosen.filter(FileBrowser.canGet) == e else { return }
            self.download(e, into: u)
        }
    }

    private func download(_ e: [FolderEntry], into dir: URL?) {
        guard usable, let f = link.files else { return }
        guard f.state?.downloads == true else { return say("\(label) doesn't send files to this Mac") }
        let ids = listing.downloadIDs(e, revision: listing.revision, in: browser)
        if !ids.isEmpty { browser.get(ids, into: dir ?? f.downloadDir) }
    }

    @objc private func upload(_ sender: Any?) {
        guard canPut, window.attachedSheet == nil else { return }
        let p = NSOpenPanel()
        p.canChooseDirectories = true
        p.allowsMultipleSelection = true
        p.prompt = "Copy"
        p.message = "Choose files or folders to copy into “\(browser.path.last?.name ?? "")” on \(label)."
        let path = browser.path, files = link.files
        p.beginSheetModal(for: window) { [weak self] r in
            guard let self, r == .OK, self.link.files === files, self.browser.path == path else { return }
            self.put(p.urls, nil)
        }
    }

    private func put(_ urls: [URL], _ into: FolderEntry?, held: DropFolder? = nil) {
        guard canPut, !urls.isEmpty, let f = link.files, let put = browser.putting(into: into) else { return say("Not connected. Files not copied") }
        f.send(urls, held: held, into: put)
    }

    @objc private func newFolder(_ sender: Any?) {
        guard canPut, window.attachedSheet == nil else { return }
        let a = NSAlert(), field = NSTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        a.messageText = "New folder in “\(browser.path.last?.name ?? "")”"
        field.placeholderString = "Name"
        a.accessoryView = field
        a.addButton(withTitle: "Create")
        a.addButton(withTitle: "Cancel")
        a.window.initialFirstResponder = field
        let path = browser.path, files = link.files
        a.beginSheetModal(for: window) { [weak self] r in
            guard let self, r == .alertFirstButtonReturn, self.canPut, self.link.files === files, self.browser.path == path else { return }
            self.browser.makeFolder(field.stringValue)
        }
    }

    // MARK: Looks

    private static func icon(folder: Bool, name: String, place: Bool = false) -> NSImage {
        if place, let s = symbol(name), let i = NSImage(systemSymbolName: s, accessibilityDescription: nil) { return i }
        if folder { return NSWorkspace.shared.icon(for: place ? .folder : kind(folder: true, name: name)) }
        return NSWorkspace.shared.icon(for: kind(folder: false, name: name))
    }

    /// A folder that is an app or another package once it is on this Mac says so here too.
    private static func kind(folder: Bool, name: String) -> UTType {
        let ext = (name as NSString).pathExtension
        guard folder else { return UTType(filenameExtension: ext) ?? .data }
        return UTType(filenameExtension: ext, conformingTo: .package).flatMap { $0.isDeclared ? $0 : nil } ?? .folder
    }

    private static func symbol(_ place: String) -> String? {
        ["Home": "house", "Desktop": "menubar.dock.rectangle", "Documents": "doc", "Downloads": "arrow.down.circle"][place] ?? "internaldrive"
    }

    private static let dates: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .medium; f.timeStyle = .short; f.doesRelativeDateFormatting = true
        return f
    }()
}

// MARK: Lists

extension FilesWindow: NSTableViewDataSource, NSTableViewDelegate {
    func numberOfRows(in t: NSTableView) -> Int { t === places ? shownPlaces.count : shown.count }

    func tableView(_ t: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        let list = t === places ? shownPlaces : shown
        guard list.indices.contains(row), let column else { return nil }
        let e = list[row], c = Column(rawValue: column.identifier.rawValue), icon = t === places || c == .name
        let cell = t.makeView(withIdentifier: column.identifier, owner: self) as? NSTableCellView ?? Self.cell(column.identifier, icon: icon)
        switch c {
        case .date: cell.textField?.stringValue = e.mtimeMs > 0 ? Self.dates.string(from: Date(timeIntervalSince1970: Double(e.mtimeMs) / 1000)) : "—"
        case .size: cell.textField?.stringValue = e.kind == .file || e.kind == .linkToFile ? FileOffers.byteText(e.size) : "—"
        case .name, nil:
            cell.textField?.stringValue = e.name
            cell.imageView?.image = Self.icon(folder: FileBrowser.canOpen(e), name: e.name, place: t === places)
        }
        let can = FileBrowser.canOpen(e) || FileBrowser.canGet(e)
        cell.textField?.textColor = !can ? .tertiaryLabelColor : icon ? .labelColor : .secondaryLabelColor
        return cell
    }

    private static func cell(_ id: NSUserInterfaceItemIdentifier, icon: Bool) -> NSTableCellView {
        let c = NSTableCellView(), text = NSTextField(labelWithString: "")
        c.identifier = id
        text.lineBreakMode = .byTruncatingMiddle
        text.translatesAutoresizingMaskIntoConstraints = false
        c.addSubview(text)
        c.textField = text
        var before = c.leadingAnchor
        if icon {
            let i = NSImageView()
            i.translatesAutoresizingMaskIntoConstraints = false
            c.addSubview(i)
            c.imageView = i
            NSLayoutConstraint.activate([
                i.leadingAnchor.constraint(equalTo: c.leadingAnchor, constant: 2), i.centerYAnchor.constraint(equalTo: c.centerYAnchor),
                i.widthAnchor.constraint(equalToConstant: 17), i.heightAnchor.constraint(equalToConstant: 17),
            ])
            before = i.trailingAnchor
        }
        NSLayoutConstraint.activate([
            text.leadingAnchor.constraint(equalTo: before, constant: icon ? 6 : 2),
            text.trailingAnchor.constraint(equalTo: c.trailingAnchor, constant: -2),
            text.centerYAnchor.constraint(equalTo: c.centerYAnchor),
        ])
        return c
    }

    func tableViewSelectionDidChange(_ n: Notification) {
        guard !filling else { return }
        if n.object as? NSTableView === places, link.state == .open, browser.places.indices.contains(places.selectedRow) {
            browser.open(browser.places[places.selectedRow])
        }
        if n.object as? NSTableView === table { updateCounts() }
        updateStatus()
        window.toolbar?.validateVisibleItems()
    }

    func tableView(_ t: NSTableView, sortDescriptorsDidChange old: [NSSortDescriptor]) {
        guard t === table, let d = t.sortDescriptors.first, let c = d.key.flatMap(Column.init) else { return }
        browser.sort(by: c.order, ascending: d.ascending)
    }

    // MARK: Dragging in

    func tableView(_ t: NSTableView, validateDrop info: NSDraggingInfo, proposedRow row: Int, proposedDropOperation op: NSTableView.DropOperation) -> NSDragOperation {
        dropTarget = nil
        guard t === table, canPut, listing.ready, let folder = browser.folder, info.draggingSource as? NSTableView !== table else { return [] }
        // Onto a folder goes into it, anywhere else into the open one.
        if op == .on, let entry = listing.entry(at: row), FileBrowser.canOpen(entry) {
            dropTarget = (listing.revision, entry.id)
            return .copy
        }
        dropTarget = (listing.revision, folder)
        t.setDropRow(-1, dropOperation: .on)
        return .copy
    }

    func tableView(_ t: NSTableView, acceptDrop info: NSDraggingInfo, row: Int, dropOperation: NSTableView.DropOperation) -> Bool {
        defer { dropTarget = nil }
        let into = listing.entry(at: row)
        guard t === table, canPut, listing.ready, let target = dropTarget, target.revision == listing.revision,
              row == -1 || (dropOperation == .on && into != nil), target.id == (into?.id ?? browser.folder) else { return false }
        let board = info.draggingPasteboard
        if let urls = board.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL], !urls.isEmpty {
            put(urls, into)
            return true
        }
        guard let from = board.readObjects(forClasses: [NSFilePromiseReceiver.self]) as? [NSFilePromiseReceiver], !from.isEmpty,
              let put = browser.putting(into: into), let files = link.files else { return false }
        say("Getting the files from that program…")
        PromisedDrop.receive(from, for: self) { [weak self] got in
            guard let self else { return }
            switch got {
            case let .failure(f): self.say("Files not copied: \(f.detail)")
            // The folder was chosen on that connection.
            case let .success(g):
                guard self.link.files === files, self.link.state == .open else { return self.say("Not connected. Files not copied") }
                files.send(g.urls, held: g.folder, into: put)
            }
        }
        return true
    }

    // MARK: Dragging out

    func tableView(_ t: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        guard t === table, usable, link.files?.state?.downloads == true, let e = listing.entry(at: row), FileBrowser.canGet(e) else { return nil }
        let type = Self.kind(folder: FileBrowser.canOpen(e), name: e.name)
        let p = NSFilePromiseProvider(fileType: type.identifier, delegate: self)
        p.userInfo = Promised(entry: e, revision: listing.revision)
        return p
    }
}

/// A thing that was dragged out, until the other program wants it.
private final class Promised: NSObject {
    let entry: FolderEntry, revision: Int
    init(entry: FolderEntry, revision: Int) { self.entry = entry; self.revision = revision }
}

extension FilesWindow: NSFilePromiseProviderDelegate {
    nonisolated func operationQueue(for p: NSFilePromiseProvider) -> OperationQueue { promises }

    nonisolated func filePromiseProvider(_ p: NSFilePromiseProvider, fileNameForType type: String) -> String {
        // Safe already (`FolderEntry.named`): only ever a name, never a way.
        FileNames.sanitizeComponent((p.userInfo as? Promised)?.entry.name ?? "File")
    }

    /// On `promises`. The download goes to a folder of its own on the same volume, and then to the place that the
    /// other program chose, complete or not at all.
    nonisolated func filePromiseProvider(_ p: NSFilePromiseProvider, writePromiseTo url: URL, completionHandler done: @escaping (Error?) -> Void) {
        let failed = CocoaError(.fileWriteUnknown)
        guard let what = p.userInfo as? Promised,
              let dir = try? FileManager.default.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: url, create: true) else { return done(failed) }
        let end: FileBrowser.Got = { saved in
            defer { try? FileManager.default.removeItem(at: dir) }
            guard let first = saved?.first else { return done(failed) }
            do { try FileManager.default.moveItem(at: first, to: url); done(nil) } catch { done(error) }
        }
        let revision = what.revision, entry = what.entry
        DispatchQueue.main.async { [weak self] in
            guard let self, self.usable, self.link.files?.state?.downloads == true else { return end(nil) }
            let ids = self.listing.downloadIDs([entry], revision: revision, in: self.browser)
            guard !ids.isEmpty else { return end(nil) }
            self.browser.get(ids, into: dir, done: end)
        }
    }
}

// MARK: Toolbar and menu

private extension NSToolbarItem.Identifier {
    static let goAround = Self("goAround"), download = Self("download"), upload = Self("upload"), newFolder = Self("newFolder"), refresh = Self("refresh")
}

extension FilesWindow: NSToolbarDelegate, NSToolbarItemValidation, NSMenuDelegate, NSMenuItemValidation {
    func toolbarDefaultItemIdentifiers(_ t: NSToolbar) -> [NSToolbarItem.Identifier] {
        [.toggleSidebar, .sidebarTrackingSeparator, .goAround, .flexibleSpace, .refresh, .newFolder, .upload, .download]
    }

    func toolbarAllowedItemIdentifiers(_ t: NSToolbar) -> [NSToolbarItem.Identifier] { toolbarDefaultItemIdentifiers(t) }

    func toolbar(_ t: NSToolbar, itemForItemIdentifier id: NSToolbarItem.Identifier, willBeInsertedIntoToolbar: Bool) -> NSToolbarItem? {
        func item(_ id: NSToolbarItem.Identifier, _ label: String, _ symbol: String, _ tip: String, _ action: Selector) -> NSToolbarItem {
            let i = NSToolbarItem(itemIdentifier: id)
            i.label = label; i.toolTip = tip
            i.image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)
            i.isBordered = true
            i.target = self; i.action = action
            return i
        }
        switch id {
        case .goAround:
            let g = NSToolbarItemGroup(itemIdentifier: id)
            g.label = "Back/Forward"
            g.isNavigational = true
            g.subitems = [item(.init("back"), "Back", "chevron.left", "Back", #selector(goBack(_:))),
                          item(.init("forward"), "Forward", "chevron.right", "Forward", #selector(goForward(_:)))]
            return g
        case .refresh: return item(id, "Refresh", "arrow.clockwise", "Look again", #selector(refresh(_:)))
        case .newFolder: return item(id, "New Folder", "folder.badge.plus", "New folder on \(label)", #selector(newFolder(_:)))
        case .upload: return item(id, "Copy to \(label)", "square.and.arrow.up", "Copy files from this Mac into this folder", #selector(upload(_:)))
        case .download: return item(id, "Download", "square.and.arrow.down",
                                    "Download selected items to this Mac. Selected folders include all their contents.", #selector(downloadChosen(_:)))
        default: return nil
        }
    }

    func validateToolbarItem(_ i: NSToolbarItem) -> Bool { i.action.map(may) ?? true }
    func validateMenuItem(_ i: NSMenuItem) -> Bool { i.action.map(may) ?? true }

    private func may(_ a: Selector) -> Bool {
        let open = link.state == .open
        switch a {
        case #selector(goBack(_:)): return open && browser.canGoBack
        case #selector(goForward(_:)): return open && browser.canGoForward
        case #selector(goUp(_:)): return open && browser.canGoUp
        case #selector(refresh(_:)), #selector(toggleHidden(_:)): return open
        case #selector(newFolder(_:)), #selector(upload(_:)): return canPut
        case #selector(downloadChosen(_:)), #selector(downloadTo(_:)): return canGet
        case #selector(openChosen(_:)): return usable && chosen.count == 1 && chosen.contains(where: FileBrowser.canOpen)
        default: return true
        }
    }

    func menuNeedsUpdate(_ m: NSMenu) {
        let r = listing.entry(at: table.clickedRow) == nil ? -1 : table.clickedRow
        if r >= 0, !table.selectedRowIndexes.contains(r) { table.selectRowIndexes([r], byExtendingSelection: false) }
        m.removeAllItems()
        func add(_ title: String, _ a: Selector, on: Bool = false) {
            let i = m.addItem(withTitle: title, action: a, keyEquivalent: "")
            i.target = self
            i.state = on ? .on : .off
        }
        if r >= 0 {
            add("Open", #selector(openChosen(_:)))
            add("Download", #selector(downloadChosen(_:)))
            add("Download To…", #selector(downloadTo(_:)))
            m.addItem(.separator())
        }
        add("New Folder…", #selector(newFolder(_:)))
        add("Copy Files Here…", #selector(upload(_:)))
        m.addItem(.separator())
        add("Show Hidden Files", #selector(toggleHidden(_:)), on: browser.showsHidden)
        add("Refresh", #selector(refresh(_:)))
    }
}

extension FilesWindow: NSWindowDelegate {
    func windowWillClose(_ n: Notification) {
        ticker?.invalidate()
        ticker = nil
        PromisedDrop.cancel(self)
        end()
        let f = onEnd
        onEnd = nil
        DispatchQueue.main.async { f?() }
    }
}

/// Keep shortcuts in this window, including when the table or the sidebar has focus.
private final class FilesPanel: NSWindow {
    var onFind: ((_ clear: Bool) -> Bool)?

    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown, attachedSheet == nil {
            let flags = event.modifierFlags.intersection([.command, .option, .control, .shift])
            if flags == .command, event.charactersIgnoringModifiers == "f", onFind?(false) == true { return }
            if flags.isEmpty, event.keyCode == 53, (firstResponder as? NSTextView)?.hasMarkedText() != true,
               onFind?(true) == true { return }
        }
        super.sendEvent(event)
    }
}
