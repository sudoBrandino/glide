import GlideCore
import GlideKit
import SwiftUI

/// Add a computer, or change one.
struct ComputerForm: View {
    var old: SavedConnection?
    /// `announced`: the entry is as the network announced it, not as the user typed it.
    var done: (_ c: SavedConnection, _ announced: Bool) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var phase
    @StateObject private var nearby = Nearby()
    @State private var draft: ComputerDraft
    @State private var taken: ComputerDraft?
    @FocusState private var focus: Field?
    private enum Field { case address, name }

    init(old: SavedConnection?, done: @escaping (_ c: SavedConnection, _ announced: Bool) -> Void) {
        self.old = old
        self.done = done
        _draft = State(initialValue: old.map(ComputerDraft.init) ?? ComputerDraft())
    }

    private var isPaired: Bool { old.map { AppModel.shared.isPaired($0) } ?? false }

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    if old == nil { nearbySection }
                    Section {
                        Picker("System", selection: $draft.system) {
                            Text("Windows").tag(HostType.windows)
                            Text("Mac").tag(HostType.mac)
                            Text("Linux").tag(HostType.linux)
                        }
                        .pickerStyle(.segmented)
                        .accessibilityIdentifier("system")
                        // Right above the field: there it stays in sight while the keyboard is open.
                        if !isPaired { Text(AppModel.shared.words.firstTime(draft.system)).font(.subheadline).foregroundStyle(Theme.muted).accessibilityIdentifier("first-time") }
                        TextField("Address", text: $draft.address, prompt: Text("192.168.1.20 or a name"))
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .focused($focus, equals: .address).submitLabel(.next).onSubmit { focus = .name }
                            .accessibilityIdentifier("address")
                        TextField("Name", text: $draft.name, prompt: Text("Name (optional)"))
                            .autocorrectionDisabled().focused($focus, equals: .name).submitLabel(old == nil ? .go : .done).onSubmit(finish)
                            .accessibilityIdentifier("name")
                    } header: {
                        if old == nil { Text("By its address") }
                    } footer: { Text(DeviceWords.address) }
                }
                .listRowBackground(Theme.surface)
            }
            .scrollContentBackground(.hidden)
            .background(Theme.background)
            .navigationTitle(old == nil ? "Add a Computer" : "Edit")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction) }
                ToolbarItem(placement: .confirmationAction) { Button(old == nil ? "Connect" : "Save", action: finish).disabled(draft.target == nil) }
            }
        }
        .tint(Theme.accent)
        .onAppear { if old == nil { nearby.start() } }
        .onDisappear { nearby.stop() }
        // Back from Settings, or from another app: iOS has stopped the search.
        .onChange(of: phase) { _, p in
            guard old == nil, p == .active else { return }
            nearby.stop()
            nearby.start()
        }
    }

    private var nearbySection: some View {
        Section {
            ForEach(nearby.list.found) { f in
                Button { take(f) } label: {
                    HStack(spacing: 12) {
                        Image(systemName: f.system.symbol).foregroundStyle(Theme.accent).frame(width: 28).accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(f.name).foregroundStyle(Theme.text)
                            Text(verbatim: f.host).font(.footnote).foregroundStyle(Theme.muted).lineLimit(1).truncationMode(.middle)
                        }
                        Spacer(minLength: 8)
                        Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.muted).accessibilityHidden(true)
                    }
                    .frame(minHeight: 32)
                }
                .accessibilityIdentifier("nearby")
            }
            if nearby.isBlocked {
                Text(AppModel.shared.words.localNetworkOff).font(.subheadline)
                if let url = URL(string: UIApplication.openSettingsURLString) { Button("Open Settings") { UIApplication.shared.open(url) } }
            } else if nearby.list.found.isEmpty {
                HStack(spacing: 12) {
                    ProgressView().frame(width: 28)
                    Text("Looking for computers…").foregroundStyle(Theme.muted)
                }
                .accessibilityElement(children: .combine)
            }
        } header: { Text("Waiting to be paired") } footer: { Text(DeviceWords.nearby) }
    }

    private func finish() {
        guard let c = draft.saved(old) else { return }
        dismiss()
        done(c, taken.map { $0.name == draft.name && $0.address == draft.address } ?? false)
    }

    /// It connects at once: the six digits decide whether it is the right one. Only with an unusual port the
    /// user first says which system it is.
    private func take(_ f: NearbyList.Found) {
        draft = f.draft(draft.system)
        taken = draft
        if f.system != nil { finish() }
    }
}

extension HostType? {
    var symbol: String {
        switch self {
        case .mac: return "macbook"
        case .linux: return "terminal"
        default: return "pc"
        }
    }
}
