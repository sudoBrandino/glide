import GlideCore
import GlideKit
import SwiftUI

/// The first screen: the saved computers.
struct ComputerList: View {
    @ObservedObject private var app = AppModel.shared
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var window: UIWindow?
    @State private var editing: Editing?
    @State private var showsSettings = false
    @State private var removing: SavedConnection?
    @State private var unpairing: SavedConnection?

    enum Editing: Identifiable {
        case new, old(SavedConnection)
        var id: String { if case let .old(c) = self { return c.id }; return "new" }
    }

    var body: some View {
        NavigationStack {
            Group { if app.computers.isEmpty { empty } else { list } }
                .background(Theme.background.ignoresSafeArea())
                .navigationTitle(app.computers.isEmpty ? "" : "Computers")
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) { Button(action: settings) { Label("Settings", systemImage: "gearshape") }.keyboardShortcut(",") }
                    ToolbarItem(placement: .topBarTrailing) {
                        if !app.computers.isEmpty { Button(action: add) { Label("Add a Computer", systemImage: "plus") }.keyboardShortcut("n") }
                    }
                }
        }
        .background(WindowReader { window = $0 })
        .sheet(item: $editing) { e in
            switch e {
            case .new: ComputerForm(old: nil) { if let c = app.add($0, announced: $1) { connect(c) } }
            case let .old(c): ComputerForm(old: c) { c, _ in app.save(c) }
            }
        }
        .sheet(isPresented: $showsSettings) { SettingsView() }
        .alert("Glide", isPresented: Binding(get: { app.problem != nil }, set: { if !$0 { app.problem = nil } })) { Button("OK") {} } message: { Text(app.problem ?? "") }
        .confirmationDialog("Remove “\(removing?.name ?? "")”?", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible) {
            Button("Remove", role: .destructive) { if let c = removing { app.remove(c) } }
        } message: { Text(removing.map { app.words.removing(twin: app.twins[$0.id]) } ?? "") }
        .confirmationDialog("Unpair “\(unpairing?.name ?? "")”?", isPresented: Binding(get: { unpairing != nil }, set: { if !$0 { unpairing = nil } }), titleVisibility: .visible) {
            Button("Unpair", role: .destructive) { if let c = unpairing { app.unpair(c) } }
        } message: { Text(app.words.unpairing) }
    }

    /// The first start. Next to each other where there is room, else one below the other.
    private var empty: some View {
        GeometryReader { g in
            let isWide = g.size.width >= 820 && !typeSize.isAccessibilitySize
            ScrollView {
                Group {
                    if isWide {
                        HStack(spacing: 64) {
                            VStack(alignment: .leading, spacing: 22) {
                                GlideMark().frame(width: 96, height: 96)
                                welcome(.leading)
                                addButton.frame(maxWidth: 320)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            steps.frame(maxWidth: 460)
                        }
                        .padding(48)
                        .frame(maxWidth: 1100)
                    } else {
                        VStack(spacing: 18) {
                            GlideMark().frame(width: 84, height: 84)
                            welcome(.center)
                            steps
                            addButton
                        }
                        .padding(24)
                        .frame(maxWidth: 520)
                    }
                }
                .foregroundStyle(Theme.text)
                .frame(maxWidth: .infinity, minHeight: g.size.height)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
    }

    @ViewBuilder
    private func welcome(_ side: TextAlignment) -> some View {
        Text("Your computer, from here").font(side == .leading ? .largeTitle.weight(.bold) : .title.weight(.bold)).multilineTextAlignment(side).accessibilityAddTraits(.isHeader)
        Text("Control a Mac, a Windows PC or a Linux computer that runs Glide. Encrypted from end to end, without an account.")
            .font(side == .leading ? .title3 : .body).foregroundStyle(Theme.muted).multilineTextAlignment(side)
    }

    private var addButton: some View { Button("Add a Computer", action: add).buttonStyle(PrimaryButton()).keyboardShortcut("n") }

    private var steps: some View {
        VStack(alignment: .leading, spacing: 14) {
            step(1, "Install Glide on the computer", "It is free: getglide.dev")
            step(2, "Allow it to be controlled there", "In Glide's settings, or with “glide host on” on Linux")
            step(3, "Add it here", "You compare six digits once. That's all.")
        }
        .padding(18).frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Theme.border))
    }

    private func step(_ n: Int, _ title: String, _ detail: String) -> some View {
        HStack(alignment: .top, spacing: 14) {
            Text("\(n)").font(.subheadline.weight(.bold)).foregroundStyle(Theme.accent).frame(width: 28, height: 28).background(Theme.subtle, in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.subheadline.weight(.semibold)).fixedSize(horizontal: false, vertical: true)
                Text(detail).font(.footnote).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private var list: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 300), spacing: 12)], spacing: 12) {
                ForEach(app.computers, id: \.id) { c in
                    ComputerCard(computer: c, isPaired: app.isPaired(c), twin: app.twins[c.id], connect: { connect(c) }) {
                        Button { connect(c) } label: { Label("Connect", systemImage: "play") }
                        Button { app.setFavorite(c, !c.favorite) } label: { Label(c.favorite ? "Remove from Favorites" : "Favorite", systemImage: c.favorite ? "star.slash" : "star") }
                        Button { editing = .old(c) } label: { Label("Edit", systemImage: "pencil") }
                        if let twin = app.twins[c.id] { Button { app.combine(c) } label: { Label("Combine with “\(twin)”", systemImage: "arrow.triangle.merge") } }
                        if app.isPaired(c) { Button { unpairing = c } label: { Label("Unpair", systemImage: "lock.open") } }
                        Button(role: .destructive) { removing = c } label: { Label("Remove", systemImage: "trash") }
                    }
                }
            }
            .padding(16)
            .frame(maxWidth: 1100)
            .frame(maxWidth: .infinity)
        }
    }

    // The shortcuts also arrive while a form is open.
    private func add() { if editing == nil, !showsSettings { editing = .new } }
    private func settings() { if editing == nil, !showsSettings { showsSettings = true } }

    private func connect(_ c: SavedConnection) {
        guard let m = app.session(for: c) else { return }
        SessionController.open(m, in: window)
    }
}

private struct ComputerCard<Actions: View>: View {
    var computer: SavedConnection
    var isPaired: Bool
    var twin: String?
    var connect: () -> Void
    @ViewBuilder var actions: Actions

    var body: some View {
        HStack(spacing: 14) {
            Button(action: connect) {
                HStack(spacing: 14) {
                    Image(systemName: computer.system.symbol)
                        .font(.system(size: 22)).foregroundStyle(Theme.accent)
                        .frame(width: 48, height: 48).background(Theme.subtle, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 5) {
                            Text(computer.name).font(.headline).lineLimit(1)
                            if computer.favorite { Image(systemName: "star.fill").font(.caption2).foregroundStyle(Theme.warning).accessibilityLabel("Favorite") }
                        }
                        Text(detail).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(1)
                    }
                    Spacer(minLength: 0)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("Connects")
            Menu { actions } label: { Image(systemName: "ellipsis").font(.body.weight(.semibold)).foregroundStyle(Theme.muted).frame(width: 44, height: 44).contentShape(Rectangle()) }
                .accessibilityLabel("More for \(computer.name)")
        }
        .foregroundStyle(Theme.text)
        .padding(14)
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(Theme.border))
        .contextMenu { actions }
    }

    private var detail: String {
        guard isPaired else { return "Not paired yet" }
        if let twin { return "Same computer as “\(twin)”" }
        guard let s = computer.lastConnected, let d = ISO8601DateFormatter().date(from: s) else { return computer.address }
        return "Used \(d.formatted(.relative(presentation: .named)))"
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
