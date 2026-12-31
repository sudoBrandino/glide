import GlideCore
import GlideKit
import PhotosUI
import QuickLook
import SwiftUI

// MARK: Over the picture

/// What is on its way, with Cancel.
struct TransferPill: View {
    var text: String
    var cancel: () -> Void

    var body: some View {
        FilesPill(symbol: "arrow.up.arrow.down", text: text) {
            Button(action: cancel) { Image(systemName: "xmark").touchTarget() }
                .buttonStyle(.plain)
                .accessibilityLabel("Cancel the transfer")
                .accessibilityIdentifier("cancel-transfer")
        }
    }
}

/// What has arrived. It is in the list of received files, too.
struct ReceivedPill: View {
    var urls: [URL]
    var share: () -> Void
    var close: () -> Void

    var body: some View {
        FilesPill(symbol: "tray.and.arrow.down", text: urls.count == 1 ? "Received “\(urls[0].lastPathComponent)”" : "Received \(urls.count) items") {
            HStack(spacing: 4) {
                Button(action: share) { Image(systemName: "square.and.arrow.up").touchTarget().background(Theme.accent, in: Circle()) }
                    .accessibilityLabel(urls.count == 1 ? "Open or save \(urls[0].lastPathComponent)" : "Open or save \(urls.count) items")
                    .accessibilityIdentifier("share-received")
                Button(action: close) { Image(systemName: "xmark").touchTarget() }
                    .accessibilityLabel("Dismiss received files notice")
            }
            .buttonStyle(.plain)
        }
    }
}

private struct FilesPill<Buttons: View>: View {
    var symbol: String
    var text: String
    @ViewBuilder var buttons: Buttons
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        (typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4)) : AnyLayout(HStackLayout(spacing: 10))) {
            if !typeSize.isAccessibilitySize { Image(systemName: symbol).accessibilityHidden(true) }
            Text(text).monospacedDigit().lineLimit(3).truncationMode(.middle).multilineTextAlignment(.leading).accessibilityAddTraits(.updatesFrequently)
            buttons
        }
        .font(.subheadline.weight(.medium))
        .foregroundStyle(.white)
        .padding(.leading, 16).padding([.trailing, .vertical], 4)
        .background(BarBack(shape: RoundedRectangle(cornerRadius: 26, style: .continuous)))
        .frame(maxWidth: 480)
        .transition(.opacity)
        .environment(\.colorScheme, .dark)
    }
}

/// The whole name can wrap in the list, even when an action sits beside it.
private struct FileLabel: View {
    var name: String
    var folder: Bool
    var details: String?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: folder ? "folder.fill" : "doc").foregroundStyle(folder ? Theme.accent : Theme.faint)
                .frame(minWidth: 28).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(name).foregroundStyle(Theme.ink).lineLimit(typeSize.isAccessibilitySize ? nil : 2).truncationMode(.middle)
                if let details { Text(details).font(.footnote).foregroundStyle(Theme.faint) }
            }
            .multilineTextAlignment(.leading)
            Spacer(minLength: 0)
        }
        .touchTarget()
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(folder ? "\(name), folder" : name)
        .accessibilityValue(details ?? "")
    }
}

/// The system's own sheet: other apps, "Save to Files", AirDrop.
struct ShareSheet: UIViewControllerRepresentable {
    var urls: [URL]
    var done: () -> Void
    func makeUIViewController(context: Context) -> UIActivityViewController {
        let c = UIActivityViewController(activityItems: urls, applicationActivities: nil)
        c.completionWithItemsHandler = { _, _, _, _ in done() }
        return c
    }
    func updateUIViewController(_ c: UIActivityViewController, context: Context) {}
}

/// The pages about files, over a session.
struct FilesPages: ViewModifier {
    @ObservedObject var model: SessionModel

    func body(content: Content) -> some View {
        content
            .sheet(item: $model.filesPage) { p in
                switch p {
                case .folders: FoldersSheet(model: model, folders: model.folders)
                case .received: ReceivedSheet(received: AppModel.shared.received)
                case let .share(urls): ShareSheet(urls: urls) { model.filesPage = nil }.presentationDetents([.medium, .large]).ignoresSafeArea()
                }
            }
            .modifier(FilePickers(pick: $model.filesPick, files: { model.send($0) }, photos: { model.send($0) }))
    }
}

// MARK: The other computer's folders

private struct FoldersSheet: View {
    @ObservedObject var model: SessionModel
    @ObservedObject var folders: FolderModel
    @Environment(\.dismiss) private var dismiss
    @State private var pick: FilesPick?
    /// The folder that is open when the person starts to pick, for as long as they do.
    @State private var into: ((UInt32) -> Void)?
    @State private var searching = false
    @State private var selects = false
    @State private var namesFolder = false
    @State private var name = ""

    private var browser: FileBrowser { folders.browser }
    private var listing: FolderListing { folders.listing }
    private var downloads: Bool { model.state.files?.downloads == true && browser.problem == nil && !browser.loading }
    private var canSelect: Bool { downloads && listing.canSelect && !selects }
    private var sends: Bool { model.state.files?.sends == true && browser.folder != nil }

    var body: some View {
        NavigationStack {
            list
                .searchable(text: $folders.listing.query, isPresented: $searching, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search this folder")
                .autocorrectionDisabled().textInputAutocapitalization(.never)
                .navigationTitle(browser.path.last?.name ?? model.state.name).navigationBarTitleDisplayMode(.inline)
                .toolbarTitleMenu { way }
                .toolbar { bar }
                .safeAreaInset(edge: .bottom) { bottom }
        }
        .tint(Theme.accent)
        .modifier(FilePickers(pick: $pick, files: { model.send($0, into: into) }, photos: { model.send($0, into: into) }))
        .alert("New folder", isPresented: $namesFolder) {
            TextField("Name", text: $name)
            Button("Make") { browser.makeFolder(name) }
            Button("Cancel", role: .cancel) {}
        }
        .alert(folders.note ?? "", isPresented: Binding(get: { folders.note != nil }, set: { if !$0 { folders.note = nil } })) { Button("OK") {} }
        .onAppear { model.link.browse(browser) }
        .onDisappear { endSelecting(); model.link.stopBrowsing() }
        .onChange(of: browser.path) { _, _ in endSelecting() }
        .onChange(of: downloads) { _, allowed in if !allowed { endSelecting() } }
    }

    @ViewBuilder private var list: some View {
        if let p = browser.problem, !p.isEmpty {
            ContentUnavailableView {
                Label("This folder can’t be shown", systemImage: "folder.badge.questionmark")
            } description: { Text(p) } actions: {
                if model.state.phase == .streaming { Button("Try again") { browser.reload() } }
            }
        } else if browser.entries.isEmpty {
            if browser.loading { ProgressView().accessibilityLabel("Loading folder").frame(maxWidth: .infinity, maxHeight: .infinity) } else { ContentUnavailableView("Nothing in this folder", systemImage: "folder") }
        } else {
            List {
                Section {
                    if listing.matches.isEmpty, !listing.query.isEmpty {
                        if browser.loading { ProgressView() } else { ContentUnavailableView.search }
                    }
                    ForEach(listing.matches, id: \.id) { row($0) }
                } header: {
                    // The search field can take the place of the toolbar on iPhone.
                    if searching || !listing.query.isEmpty {
                        HStack {
                            Menu { sortOptions } label: { Label("Sort", systemImage: "arrow.up.arrow.down").touchTarget() }
                                .accessibilityIdentifier("folder-sort")
                            Spacer()
                            if canSelect {
                                Button { selects = true } label: { Text("Select").touchTarget() }
                            }
                        }
                        .buttonStyle(.borderless)
                        .textCase(nil)
                    }
                } footer: {
                    if listing.omittedDuplicates { Text("Some items are hidden because the computer gave them the same number.") }
                    if browser.cutShort { Text("There is more in this folder than can be listed.") }
                }
            }
            .listStyle(.plain)
            .scrollDismissesKeyboard(.immediately)
            .refreshable { browser.reload() }
        }
    }

    private func row(_ e: FolderEntry) -> some View {
        let opens = FileBrowser.canOpen(e), gets = FileBrowser.canGet(e) && downloads
        let path = browser.path, connection = model.connections
        let isSelected = selects && listing.selected.contains(e.id)
        let hint: String
        if !selects { hint = opens ? "Opens the folder" : gets ? "Downloads the file" : "" }
        else if !gets { hint = "" }
        else if opens { hint = "Toggles the folder and its contents" }
        else { hint = isSelected ? "Deselects for download" : "Selects for download" }
        return HStack(spacing: 12) {
            Button { [selects] in tap(e, in: path, connection: connection, selecting: selects) } label: {
                HStack(spacing: 12) {
                    if selects {
                        Image(systemName: isSelected ? "checkmark.circle.fill" : "circle")
                            .foregroundStyle(isSelected ? Theme.accent : Theme.faint).accessibilityHidden(true)
                    }
                    FileLabel(name: e.name, folder: opens, details: details(e, opens))
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(browser.loading || (selects ? !gets : !opens && !gets))
            .accessibilityHint(hint)
            .accessibilityAddTraits(isSelected ? .isSelected : [])
            if gets, !selects {
                Button { tap(e, in: path, connection: connection, selecting: false, download: true) } label: {
                    Image(systemName: "arrow.down.circle").font(.title3).touchTarget()
                }
                    .buttonStyle(.plain).foregroundStyle(Theme.accent)
                    .accessibilityLabel("Download \(e.name)")
            }
        }
    }

    private func details(_ e: FolderEntry, _ opens: Bool) -> String? {
        var all: [String] = []
        if !opens { all.append(FileOffers.byteText(e.size)) }
        if e.mtimeMs > 0, e.mtimeMs <= FileTimes.maxMs { all.append(Date(timeIntervalSince1970: Double(e.mtimeMs) / 1000).formatted(date: .abbreviated, time: .shortened)) }
        return all.isEmpty ? nil : all.joined(separator: " · ")
    }

    private func tap(_ e: FolderEntry, in path: [FileBrowser.Step], connection: Int, selecting: Bool, download: Bool = false) {
        // A tap on a checkmark must never become a download as the listing changes.
        guard model.connections == connection, selecting == selects, browser.path == path, !browser.loading, browser.problem == nil,
              listing.matches.contains(e) else { return }
        if selecting {
            if downloads { folders.listing.toggle(e.id) }
        } else if !download, FileBrowser.canOpen(e) { browser.open(e) } else { get([e.id]) }
    }

    private func get(_ ids: [UInt32]) {
        guard downloads, !ids.isEmpty, ids.count <= FolderListing.downloadLimit else { return }
        browser.get(ids, into: AppModel.shared.received.folder)
        endSelecting()
    }

    private func endSelecting() {
        selects = false
        folders.listing.clear()
    }

    /// The folders that this one is in, then the places to start from.
    @ViewBuilder private var way: some View {
        Section {
            ForEach(Array(browser.path.enumerated().dropLast().reversed()), id: \.offset) { i, s in Button(s.name, systemImage: "folder") { browser.open(step: i) } }
        }
        Section { ForEach(browser.places, id: \.id) { p in Button(p.name, systemImage: "externaldrive") { browser.open(p) } } }
    }

    @ToolbarContentBuilder private var bar: some ToolbarContent {
        ToolbarItem(placement: .topBarLeading) {
            if browser.canGoUp {
                Button { browser.goUp() } label: { Image(systemName: "chevron.up").touchTarget() }.accessibilityLabel("Go to parent folder").accessibilityIdentifier("folder-up")
            }
        }
        ToolbarItemGroup(placement: .topBarTrailing) {
            Menu {
                if sends {
                    Section {
                        Button("Send files here…", systemImage: "doc.badge.plus") { choose(.files) }
                        Button("Send photos here…", systemImage: "photo") { choose(.photos) }
                        Button("New folder…", systemImage: "folder.badge.plus") { name = ""; namesFolder = true }
                    }
                }
                if canSelect { Button("Select", systemImage: "checkmark.circle") { selects = true } }
                Section("Sort by") { sortOptions }
                Toggle("Hidden files", isOn: Binding(get: { browser.showsHidden }, set: { browser.showsHidden = $0 }))
            } label: { Image(systemName: "ellipsis.circle").touchTarget() }
                .accessibilityLabel("Folder actions").accessibilityIdentifier("folder-more")
            CloseButton { dismiss() }.keyboardShortcut(.cancelAction)
        }
    }

    @ViewBuilder private var sortOptions: some View {
        order("Name", .name, up: true)
        order("Date", .date, up: false)
        order("Size", .size, up: false)
    }

    private func order(_ title: String, _ o: FileBrowser.Order, up: Bool) -> some View {
        // The same one again: the other way round.
        Button { browser.sort(by: o, ascending: browser.order == o ? !browser.ascending : up) } label: {
            if browser.order == o { Label(title, systemImage: browser.ascending ? "chevron.up" : "chevron.down") } else { Text(title) }
        }
    }

    private func choose(_ p: FilesPick) {
        into = browser.putting()
        if into != nil { pick = p }
    }

    @ViewBuilder private var bottom: some View {
        VStack(spacing: 8) {
            if let t = model.transfer {
                TransferPill(text: t) { model.cancelTransfer() }
            } else if !model.received.isEmpty {
                HStack {
                    Text(model.received.count == 1 ? "Received “\(model.received[0].lastPathComponent)”" : "Received \(model.received.count) items").lineLimit(2).truncationMode(.middle)
                    Spacer(minLength: 12)
                    ShareLink(items: model.received) { Label("Open or save", systemImage: "square.and.arrow.up").touchTarget() }.labelStyle(.iconOnly)
                }
                .font(.subheadline.weight(.medium)).padding(.horizontal, 16)
                .background(Theme.quiet, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            } else if let n = model.notice {
                Text(n).font(.subheadline).foregroundStyle(Theme.faint).multilineTextAlignment(.center)
            }
            if selects, downloads {
                if listing.tooMany {
                    Text("Select at most \(FolderListing.downloadLimit) items at a time.").font(.footnote)
                } else if !listing.query.isEmpty, listing.matches.first.map(FileBrowser.canOpen) == true {
                    Text("Selected folders include their contents.").font(.footnote)
                }
                ViewThatFits(in: .horizontal) {
                    HStack { selectionButtons }
                    VStack { selectionButtons }
                }
            }
        }
        .padding(.horizontal, 16).padding(.vertical, model.transfer == nil && model.received.isEmpty && model.notice == nil && !selects ? 0 : 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    @ViewBuilder private var selectionButtons: some View {
        let connection = model.connections, path = browser.path, query = listing.query, selected = listing.selected
        let stillCurrent = {
            selects && downloads && connection == model.connections && path == browser.path &&
                query == listing.query && selected == listing.selected
        }
        Button { endSelecting() } label: { Text("Cancel").frame(maxWidth: .infinity, minHeight: 44) }
            .accessibilityLabel("Cancel selection")
        Button {
            guard stillCurrent() else { return }
            folders.listing.toggleAll()
        } label: {
            Text(listing.allSelected ? "Deselect All" : "Select All").frame(maxWidth: .infinity, minHeight: 44)
        }
        .disabled(!listing.canSelect)
        .accessibilityHint("Only matching files and folders that can be downloaded")
        Button {
            guard stillCurrent() else { return }
            get(Array(selected))
        } label: { Text("Download \(selected.count)").touchTarget() }
            .buttonStyle(.borderedProminent)
            .disabled(listing.selected.isEmpty || listing.tooMany)
    }
}

// MARK: What came from other computers

/// Also without a session: from the settings.
struct ReceivedSheet: View {
    var received: ReceivedFiles
    @Environment(\.dismiss) private var dismiss
    @State private var listing = ReceivedListing()
    @State private var query = ""
    @State private var shown: URL?
    @State private var asks = false
    @State private var problem: String?

    var body: some View {
        NavigationStack {
            Group {
                if let items = listing.items, !items.isEmpty {
                    let matches = FileSearch.matching(items, by: \.name, query: query)
                    List {
                        Section {
                            if matches.isEmpty { ContentUnavailableView.search }
                            ForEach(matches) { row($0) }.onDelete { at in delete(at.map { matches[$0] }) }
                        } header: {
                            // Keep sorting available when search replaces the toolbar on iPhone.
                            Picker("Sort received files", selection: $listing.order) {
                                Text("Newest first").tag(ReceivedListing.Order.newest)
                                Text("Oldest first").tag(ReceivedListing.Order.oldest)
                                Text("Name (A–Z)").tag(ReceivedListing.Order.name)
                                Text("Name (Z–A)").tag(ReceivedListing.Order.reverseName)
                                Text("Largest first").tag(ReceivedListing.Order.largest)
                                Text("Smallest first").tag(ReceivedListing.Order.smallest)
                            }
                            .pickerStyle(.menu).textCase(nil).accessibilityIdentifier("received-sort")
                        } footer: { Text("Only on this \(AppModel.shared.words.device), and not in a backup. They stay until you delete them.") }
                    }
                } else if listing.items != nil {
                    ContentUnavailableView("No files yet", systemImage: "tray", description: Text("What you download from your computers, or what they send, shows up here."))
                } else { ProgressView().accessibilityLabel("Loading received files") }
            }
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search received files")
            .autocorrectionDisabled().textInputAutocapitalization(.never)
            .navigationTitle("Received files").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if query.isEmpty, listing.items?.isEmpty == false { Button("Delete all", role: .destructive) { asks = true } }
                }
                ToolbarItem(placement: .topBarTrailing) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) }
            }
        }
        .tint(Theme.accent)
        .quickLookPreview($shown)
        .confirmationDialog("Delete all received files from this \(AppModel.shared.words.device)?", isPresented: $asks, titleVisibility: .visible) {
            Button("Delete all", role: .destructive) { if query.isEmpty { delete(listing.items ?? []) } }
        }
        .alert(problem ?? "", isPresented: Binding(get: { problem != nil }, set: { if !$0 { problem = nil } })) { Button("OK") {} }
        .task { await look() }
    }

    private func row(_ i: ReceivedFiles.Item) -> some View {
        HStack(spacing: 12) {
            let label = FileLabel(name: i.name, folder: i.isFolder, details: "\(FileOffers.byteText(i.bytes)) · \(i.date.formatted(date: .abbreviated, time: .shortened))")
            if i.isFolder { label } else {
                Button { shown = i.url } label: { label }
                    .buttonStyle(.plain)
                    .accessibilityHint("Previews the file")
            }
            ShareLink(item: i.url) { Image(systemName: "square.and.arrow.up").touchTarget() }
                .buttonStyle(.plain).foregroundStyle(Theme.accent)
                .accessibilityLabel("Open or save \(i.name)")
        }
    }

    private func look() async {
        let received = received
        let items = await Task.detached { received.all() }.value
        listing.update(newestFirst: items)
    }

    private func delete(_ gone: [ReceivedFiles.Item]) {
        for i in gone {
            do { try received.delete(i) } catch { problem = "“\(i.name)” couldn’t be deleted." }
        }
        Task { await look() }
    }
}
