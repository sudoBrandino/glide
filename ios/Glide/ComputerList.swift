import GlideCore
import GlideKit
import SwiftUI

/// The first screen: every computer as its own screen, the one used last on top.
struct ComputerList: View {
    @ObservedObject private var app = AppModel.shared
    @StateObject private var nearby = Nearby()
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.scenePhase) private var phase
    @State private var window: UIWindow?
    @State private var sheet: Sheet?
    @State private var question: ComputerQuestion?
    @State private var searching = false
    @State private var search = ComputerSearch()
    @FocusState private var typing: Bool

    private enum Sheet: Identifiable {
        case add, settings, details(SavedConnection)
        var id: String {
            switch self {
            case .add: return "add"
            case .settings: return "settings"
            case let .details(c): return c.id
            }
        }
    }

    var body: some View {
        Group {
            if app.computers.isEmpty {
                StartPage(nearby: nearby, pair: pair, settings: { open(.settings) }, add: { open(.add) })
                    .ignoresSafeArea(.keyboard)
            } else if searching {
                quickConnect
            } else { list.ignoresSafeArea(.keyboard) }
        }
        .background(Theme.page.ignoresSafeArea())
        .background(WindowReader { window = $0 })
        .sheet(item: $sheet) { s in
            switch s {
            case .add: AddSheet(nearby: nearby, pair: pair) { d in if let c = d.saved() { add(c, announced: false) } }
            case .settings: SettingsView()
            case let .details(c): DetailsSheet(computer: c)
            }
        }
        .asks($question)
        .alert("Glide", isPresented: Binding(get: { app.problem != nil }, set: { if !$0 { app.problem = nil } })) { Button("OK") {} } message: { Text(app.problem ?? "") }
        .onAppear(perform: look)
        .onChange(of: app.computers.isEmpty) { _, empty in if empty { endSearch() } }
        .onChange(of: looks) { _, _ in look() }
        .onChange(of: phase) { _, p in
            guard p == .active else { return }
            // Pictures can't be read while the device is locked, and iOS has stopped the search.
            app.reload()
            nearby.stop()
            look()
        }
    }

    private var list: some View {
        GeometryReader { g in
            // Rows and their contents must come from the same revision of the list.
            let computers = app.computers
            let byName = Dictionary(grouping: computers) { $0.name.lowercased() }
            let shapes = computers.map { ScreenRows.shape(app.picture($0)?.size ?? .zero) }
            let rows = ScreenRows.rows(shapes, in: g.size, single: typeSize.isAccessibilitySize)
            ScrollView {
                VStack(spacing: 30) {
                    ForEach(rows, id: \.items) { r in
                        HStack(alignment: .top, spacing: ScreenRows.gap) {
                            ForEach(r.items, id: \.self) { i in
                                let c = computers[i]
                                tile(c, duplicate: (byName[c.name.lowercased()]?.count ?? 0) > 1,
                                     width: r.height * shapes[i], height: r.height, first: i == r.items.lowerBound, alone: r.items.count == 1)
                                    .id(c.id)
                            }
                        }
                    }
                }
                // One alone is where its session will be.
                .padding(.top, computers.count == 1 ? max(g.size.height * 0.42 - (rows.first?.height ?? 0) / 2, 0) : 0)
                .padding(.bottom, 16)
                .frame(maxWidth: .infinity)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .safeAreaInset(edge: .top, spacing: 0) { Color.clear.frame(height: 0).background(Theme.page.opacity(0.9)) }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            HStack {
                RoundButton(title: "Settings", symbol: "gearshape") { open(.settings) }.keyboardShortcut(",")
                Spacer()
                RoundButton(title: "Find a Computer", symbol: "magnifyingglass") {
                    if listIsActive { searching = true }
                }.keyboardShortcut("f")
                Spacer()
                RoundButton(title: "Add a Computer", symbol: "plus") { open(.add) }.keyboardShortcut("n")
            }
            .padding(.horizontal, 20).padding(.vertical, 12)
            .background(Theme.page)
        }
    }

    // MARK: Quick connect

    private var quickConnect: some View {
        let (results, submission) = search.results(in: app.computers)
        return VStack(spacing: 0) {
            searchBar(submission: submission)
            ScrollView {
                LazyVStack(spacing: 0) {
                    if results.isEmpty {
                        Text(search.favoritesOnly ? "No matching favorites" : "No matching computers")
                            .font(.headline).padding(.top, 24)
                        if search.favoritesOnly, !app.computers.contains(where: \.favorite) {
                            Text("Touch and hold a computer’s screen in the list and choose Favorite.")
                                .foregroundStyle(Theme.faint).multilineTextAlignment(.center).padding(.top, 4)
                        }
                        Button("Show all computers") { search = ComputerSearch() }
                            .buttonStyle(PillButton(isBlue: false)).padding(.top, 12)
                    }
                    ForEach(results, id: \.id) { c in
                        result(c, canSubmit: submission != nil)
                        Divider()
                    }
                }
            }
            .id(search)
            .scrollDismissesKeyboard(.interactively)
        }
        .padding(.horizontal, 16).frame(maxWidth: 620)
        .onAppear { typing = true }
    }

    private func searchBar(submission: SavedConnection?) -> some View {
        HStack(spacing: 4) {
            HStack(spacing: 0) {
                Button { if listIsActive { typing = true } } label: {
                    Image(systemName: "magnifyingglass").frame(width: 44, height: 44)
                }
                .accessibilityLabel("Find a Computer").keyboardShortcut("f")
                TextField("Name or address", text: $search.query)
                    .font(.body)
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                    .focused($typing).submitLabel(submission != nil ? .go : .search)
                    .onSubmit {
                        guard searching, listIsActive, let c = submission, search.results(in: app.computers).submission == c else { return }
                        endSearch()
                        connect(c)
                    }
                    .accessibilityIdentifier("computer-search")
                if !search.query.isEmpty {
                    Button { search.query = ""; typing = true } label: {
                        Image(systemName: "xmark.circle.fill").frame(width: 44, height: 44)
                    }.accessibilityLabel("Clear search")
                }
            }
            .foregroundStyle(Theme.ink).background(Theme.quiet, in: RoundedRectangle(cornerRadius: 14))
            Button { if listIsActive { search.favoritesOnly.toggle() } } label: {
                Image(systemName: search.favoritesOnly ? "star.fill" : "star").frame(width: 44, height: 44)
            }
            .accessibilityLabel("Favorites only").accessibilityAddTraits(search.favoritesOnly ? .isSelected : [])
            .keyboardShortcut("f", modifiers: [.command, .shift])
            Button { if listIsActive { endSearch() } } label: {
                Image(systemName: "xmark").frame(width: 44, height: 44)
            }.accessibilityLabel("Close search").keyboardShortcut(.cancelAction)
        }
        .font(.system(size: 19, weight: .medium))
        .padding(.vertical, 12)
    }

    private func result(_ c: SavedConnection, canSubmit: Bool) -> some View {
        Button {
            guard searching, listIsActive, search.results(in: app.computers).matches.contains(c) else { return }
            endSearch()
            connect(c)
        } label: {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text(c.name).font(.headline)
                    Text(c.address).font(.subheadline).foregroundStyle(Theme.faint)
                    if app.silent.contains(c.id) { Text("Didn’t answer").font(.subheadline) }
                }
                .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                if c.favorite { Image(systemName: "star.fill").accessibilityLabel("Favorite") }
                if canSubmit { Image(systemName: "return").foregroundStyle(Theme.accent).accessibilityHidden(true) }
            }
            .padding(.vertical, 12).contentShape(Rectangle())
        }
        .buttonStyle(.plain).accessibilityHint("Connects").accessibilityIdentifier("computer-result")
    }

    private func endSearch() {
        typing = false
        searching = false
        search = ComputerSearch()
    }

    private func tile(_ c: SavedConnection, duplicate: Bool, width: CGFloat, height: CGFloat, first: Bool, alone: Bool) -> some View {
        ComputerTile(computer: c, duplicate: duplicate, picture: app.picture(c), isSilent: app.silent.contains(c.id), when: when(c), alone: alone, margin: first ? 20 : 12,
                     size: CGSize(width: width, height: height), connect: { connect(c) }, details: { open(.details(c)) }) {
            Button { connect(c) } label: { Label("Connect", systemImage: "play") }
            Button { open(.details(c)) } label: { Label("Details", systemImage: "info.circle") }
            Button { app.setFavorite(c, !c.favorite) } label: { Label(c.favorite ? "Remove from Favorites" : "Favorite", systemImage: c.favorite ? "star.slash" : "star") }
            if let twin = app.twins[c.id] { Button { app.combine(c) } label: { Label("Combine with “\(twin)”", systemImage: "arrow.triangle.merge") } }
            Divider()
            if app.isPaired(c) { Button { question = .unpair(c) } label: { Label("Unpair…", systemImage: "lock.open") } }
            Button(role: .destructive) { question = .remove(c) } label: { Label("Remove…", systemImage: "trash") }
        }
    }

    private func when(_ c: SavedConnection) -> String {
        if app.silent.contains(c.id) { return "Didn’t answer" }
        guard app.isPaired(c) else { return "Not paired yet" }
        if let twin = app.twins[c.id] { return "Same computer as “\(twin)”" }
        guard let s = c.lastConnected, let d = ISO8601DateFormatter().date(from: s) else { return c.address }
        guard d.timeIntervalSinceNow < -60 else { return "Just now" }
        let t = d.formatted(.relative(presentation: .named))
        return t.prefix(1).uppercased() + t.dropFirst()
    }

    // MARK: Computers nearby

    /// Only while something shows them.
    private var looks: Bool {
        if case .add = sheet { return true }
        return app.computers.isEmpty
    }

    private func look() { if looks { nearby.start() } else { nearby.stop() } }

    /// It connects at once: the six digits decide whether it is the right one.
    private func pair(_ f: NearbyList.Found) { if let c = f.draft.saved() { add(c, announced: true) } }

    // MARK: What the buttons do

    // Shortcuts can reach this view behind a SwiftUI sheet or a full-screen UIKit session.
    private var listIsActive: Bool {
        guard phase == .active, sheet == nil, question == nil, app.problem == nil,
              let window, window.isKeyWindow, let root = window.rootViewController else { return false }
        return root.presentedViewController == nil
    }

    private func open(_ s: Sheet) {
        // Details can also come from a context menu that is still closing.
        if case let .details(c) = s {
            guard sheet == nil, app.computers.contains(c) else { return }
        } else if !listIsActive { return }
        sheet = s
    }

    private func add(_ c: SavedConnection, announced: Bool) {
        sheet = nil
        if let c = app.add(c, announced: announced) { connect(c) }
    }

    private func connect(_ c: SavedConnection) {
        guard app.computers.contains(c), let m = app.session(for: c) else { return }
        SessionController.open(m, in: window)
    }
}

/// One computer: its screen connects, its name opens the details.
private struct ComputerTile<Actions: View>: View {
    var computer: SavedConnection
    var duplicate: Bool
    var picture: UIImage?
    var isSilent: Bool
    var when: String
    /// It has a row of its own.
    var alone: Bool
    var margin: CGFloat
    var size: CGSize
    var connect: () -> Void
    var details: () -> Void
    @ViewBuilder var actions: Actions
    @State private var press = PressLength()
    @Environment(\.dynamicTypeSize) private var typeSize

    // For an unrenamed host on two ports, the address alone already includes the name.
    private var title: String { duplicate && computer.name == computer.target?.host ? computer.address : computer.name }
    private var needsAddress: Bool { duplicate && title != computer.address }
    private var label: String { needsAddress ? "\(title), \(computer.address)" : title }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button { if press.isTap(at: ProcessInfo.processInfo.systemUptime) { connect() } } label: {
                Group {
                    if let picture { Image(uiImage: picture).resizable().aspectRatio(contentMode: .fill) } else { Ribbons() }
                }
                .frame(width: size.width, height: size.height, alignment: .top).clipped()
                .saturation(isSilent ? 0 : 1).opacity(isSilent ? 0.45 : 1)
                .contentShape(Rectangle())
            }
            .buttonStyle(ScreenButton { down in
                press.press(down, at: ProcessInfo.processInfo.systemUptime)
                // After the button has acted.
                if !down { DispatchQueue.main.async { press.forget() } }
            })
            .contextMenu { actions }
            .accessibilityLabel(label).accessibilityValue(when).accessibilityHint("Connects")
            .accessibilityIdentifier("computer")
            Button(action: details) {
                Group {
                    if alone, !duplicate, size.width < 600, !typeSize.isAccessibilitySize {
                        HStack(alignment: .firstTextBaseline) {
                            name
                            Spacer(minLength: 12)
                            time
                        }
                    } else {
                        VStack(alignment: .leading, spacing: 1) {
                            name
                            if needsAddress, when != computer.address {
                                Text(computer.address).font(.subheadline).foregroundStyle(Theme.faint)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            time
                        }
                    }
                }
                .padding(.leading, margin).padding(.trailing, alone ? 20 : 8).padding(.top, 12)
                .frame(minHeight: 44, alignment: .top)
                .frame(width: size.width, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Details of \(label)")
        }
        .foregroundStyle(Theme.ink)
    }

    private var name: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Text(title).font(alone ? .title2.weight(.bold) : .headline).lineLimit(duplicate ? nil : typeSize.isAccessibilitySize ? 3 : 1).truncationMode(.middle)
            Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.faint)
        }
    }

    private var time: some View { Text(when).font(alone ? .body : .subheadline).foregroundStyle(Theme.faint).lineLimit(typeSize.isAccessibilitySize ? 3 : 1).layoutPriority(-1) }
}

private struct ScreenButton: ButtonStyle {
    var pressed: (Bool) -> Void
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.opacity(configuration.isPressed ? 0.75 : 1).onChange(of: configuration.isPressed) { _, down in pressed(down) }
    }
}

/// Before the first computer: the ones nearby, and how to make one show up.
private struct StartPage: View {
    @ObservedObject var nearby: Nearby
    var pair: (NearbyList.Found) -> Void
    var settings: () -> Void
    var add: () -> Void

    var body: some View {
        ScreenPage {
            VStack(alignment: .leading, spacing: 8) {
                if nearby.list.found.isEmpty {
                    Text("Open Glide on your computer and choose Pair.").font(.title.weight(.bold)).accessibilityAddTraits(.isHeader)
                    if nearby.isBlocked { LocalNetworkOff() } else { Text("Looking nearby…").foregroundStyle(Theme.faint) }
                    WhereToPair()
                } else {
                    ForEach(nearby.list.found) { f in
                        ViewThatFits(in: .horizontal) {
                            HStack(alignment: .top) {
                                words(f)
                                Spacer(minLength: 12)
                                button(f)
                            }
                            VStack(alignment: .leading, spacing: 10) {
                                words(f)
                                button(f)
                            }
                        }
                        .padding(.bottom, 16)
                    }
                }
            }
            .fixedSize(horizontal: false, vertical: true)
        } buttons: {
            RoundButton(title: "Settings", symbol: "gearshape", act: settings).keyboardShortcut(",")
            Spacer()
            Button("Type its address", action: add).buttonStyle(PillButton(isBlue: false)).keyboardShortcut("n")
        }
    }

    private func words(_ f: NearbyList.Found) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(f.name).font(.title.weight(.bold)).accessibilityAddTraits(.isHeader)
            Text("Nearby, ready to pair").foregroundStyle(Theme.faint)
        }
    }

    private func button(_ f: NearbyList.Found) -> some View { PairButton(found: f, pair: pair) }
}

struct PairButton: View {
    var found: NearbyList.Found
    var pair: (NearbyList.Found) -> Void
    var body: some View { Button("Pair") { pair(found) }.buttonStyle(PillButton()).accessibilityLabel("Pair with \(found.name)").accessibilityIdentifier("nearby") }
}

struct LocalNetworkOff: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(AppModel.shared.words.localNetworkOff).foregroundStyle(Theme.faint)
            if let url = URL(string: UIApplication.openSettingsURLString) {
                Button { UIApplication.shared.open(url) } label: { Text("Open Settings").underline() }.buttonStyle(.plain).font(.body.weight(.medium)).frame(minHeight: 44)
            }
        }
    }
}

/// "Where is that?", for each system.
struct WhereToPair: View {
    private struct System: Identifiable {
        var type: HostType, id: String
    }
    private static let all = [System(type: .mac, id: "Mac"), System(type: .windows, id: "Windows"), System(type: .linux, id: "Linux")]
    @State private var shown: System?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Where is that?").foregroundStyle(Theme.faint)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 24) { links }
                VStack(alignment: .leading, spacing: 0) { links }
            }
        }
        .padding(.top, 14)
        .sheet(item: $shown) { s in HelpSheet(title: s.type == .linux ? "On the Linux computer" : "On \(s.type.theOther)", lines: AppModel.shared.words.start(on: s.type)) }
    }

    private var links: some View {
        ForEach(Self.all) { s in
            Button { shown = s } label: { Text(s.id).underline().frame(minHeight: 44).contentShape(Rectangle()) }.buttonStyle(.plain).font(.body.weight(.medium)).fixedSize()
        }
    }
}

/// Asked before a key is forgotten.
enum ComputerQuestion {
    case remove(SavedConnection), unpair(SavedConnection)
}

extension View {
    /// `done`: after a yes.
    func asks(_ q: Binding<ComputerQuestion?>, done: @escaping () -> Void = {}) -> some View { modifier(ComputerQuestions(question: q, done: done)) }
}

private struct ComputerQuestions: ViewModifier {
    @Binding var question: ComputerQuestion?
    var done: () -> Void
    private var app: AppModel { .shared }
    private var removing: SavedConnection? { if case let .remove(c) = question { c } else { nil } }
    private var unpairing: SavedConnection? { if case let .unpair(c) = question { c } else { nil } }

    func body(content: Content) -> some View {
        content
            .confirmationDialog("Remove “\(removing?.name ?? "")”?", isPresented: Binding(get: { removing != nil }, set: { if !$0 { question = nil } }), titleVisibility: .visible, presenting: removing) { c in
                Button("Remove", role: .destructive) { app.remove(c); done() }
            } message: { Text(app.words.removing(twin: app.twins[$0.id])) }
            .confirmationDialog("Unpair “\(unpairing?.name ?? "")”?", isPresented: Binding(get: { unpairing != nil }, set: { if !$0 { question = nil } }), titleVisibility: .visible, presenting: unpairing) { c in
                Button("Unpair", role: .destructive) { app.unpair(c); done() }
            } message: { _ in Text(app.words.unpairing) }
    }
}

/// Which window this is: the session opens in the same one.
private struct WindowReader: UIViewRepresentable {
    var found: (UIWindow?) -> Void
    func makeUIView(context: Context) -> UIView { Reader(found) }
    func updateUIView(_ view: UIView, context: Context) {}

    private final class Reader: UIView {
        let found: (UIWindow?) -> Void
        init(_ found: @escaping (UIWindow?) -> Void) { self.found = found; super.init(frame: .zero) }
        required init?(coder: NSCoder) { nil }
        override func didMoveToWindow() { super.didMoveToWindow(); let w = window; DispatchQueue.main.async { self.found(w) } }
    }
}
