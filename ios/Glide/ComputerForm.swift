import GlideCore
import GlideKit
import SwiftUI

/// Add a computer: one nearby, or by its address. Nobody has to say which system it is.
struct AddSheet: View {
    @ObservedObject var nearby: Nearby
    var pair: (NearbyList.Found) -> Void
    var add: (ComputerDraft) -> Void
    @ObservedObject private var app = AppModel.shared
    @Environment(\.dismiss) private var dismiss
    @State private var draft = ComputerDraft()
    @FocusState private var types: Bool

    private var found: [NearbyList.Found] { nearby.list.found.filter { !app.isSaved($0) } }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 28) {
                    ForEach(found) { f in
                        ViewThatFits(in: .horizontal) {
                            HStack(spacing: 16) {
                                Ribbons().aspectRatio(ScreenRows.unseen, contentMode: .fit).frame(width: 112).clipShape(RoundedRectangle(cornerRadius: 4))
                                words(f)
                                Spacer(minLength: 8)
                                PairButton(found: f, pair: pair)
                            }
                            VStack(alignment: .leading, spacing: 10) {
                                words(f)
                                PairButton(found: f, pair: pair)
                            }
                        }
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        TextField("Address", text: $draft.address, prompt: Text(found.isEmpty ? "Type its address" : "Or type its address"))
                            .font(.title2.weight(.semibold))
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .focused($types).submitLabel(.go).onSubmit(finish)
                            .frame(minHeight: 44)
                            .accessibilityIdentifier("address")
                        Text(DeviceWords.address + " " + DeviceWords.away).font(.subheadline).foregroundStyle(Theme.faint)
                    }
                    if nearby.isBlocked { LocalNetworkOff() }
                    if found.isEmpty {
                        VStack(alignment: .leading, spacing: 4) {
                            if !nearby.isBlocked { Text("Looking nearby…").font(.headline) }
                            Text("A computer shows up here when you choose Pair in Glide on it.").foregroundStyle(Theme.faint)
                            WhereToPair()
                        }
                    }
                }
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 560, alignment: .leading).frame(maxWidth: .infinity)
                .padding(24)
            }
            .foregroundStyle(Theme.ink)
            .navigationTitle("Add a Computer").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) }
                ToolbarItem(placement: .confirmationAction) { Button("Connect", action: finish).disabled(draft.target == nil) }
            }
        }
        .tint(Theme.accent)
        // The keyboard only where it doesn't hide what is found nearby.
        .onAppear { if UIDevice.current.userInterfaceIdiom == .pad { types = true } }
    }

    private func words(_ f: NearbyList.Found) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(f.name).font(.headline)
            Text("Nearby").font(.subheadline).foregroundStyle(Theme.faint)
        }
    }

    private func finish() { if draft.target != nil { add(draft) } }
}

/// What Glide knows about a computer.
struct DetailsSheet: View {
    var computer: SavedConnection
    @ObservedObject private var app = AppModel.shared
    @Environment(\.dismiss) private var dismiss
    @State private var draft: ComputerDraft
    @State private var question: ComputerQuestion?

    init(computer: SavedConnection) {
        self.computer = computer
        _draft = State(initialValue: ComputerDraft(computer))
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Name") { TextField("Name", text: $draft.name, prompt: Text("Name")).multilineTextAlignment(.trailing).autocorrectionDisabled().accessibilityIdentifier("name") }
                    LabeledContent("Address") {
                        TextField("Address", text: $draft.address, prompt: Text("Address")).multilineTextAlignment(.trailing)
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled().accessibilityIdentifier("address")
                    }
                } footer: { Text(DeviceWords.away) }
                if let addresses = app.savedAddresses(computer, draft: draft) {
                    Section {
                        DisclosureGroup("Other addresses") {
                            ForEach(addresses.alternatives, id: \.self) { address in
                                Text(verbatim: address.display).font(.footnote.monospaced()).privacySensitive()
                            }
                            if !addresses.alternatives.isEmpty {
                                Text("Glide saved these addresses on this \(app.words.device) for future connections. It doesn’t test them here.")
                                    .font(.footnote).foregroundStyle(Theme.faint)
                            }
                            if addresses.localOnly {
                                Text("Only .local names are saved, and they may not work over a VPN. Connect on the same network so Glide can learn an IP address.")
                                    .font(.footnote).foregroundStyle(Theme.faint)
                            }
                        }
                    }
                }
                if let key = app.key(computer) {
                    Section {
                        Text(GlideHandshake.fingerprint(key)).font(.footnote.monospaced()).textSelection(.enabled)
                    } header: { Text("Its key") } footer: { Text("Glide on that computer shows the same one. If they ever differ, it is another computer.") }
                }
                if let server = app.meetingPoint(computer) {
                    Section {
                        LabeledContent("Meeting point", value: server).accessibilityIdentifier("meeting-point")
                    } footer: { Text(DeviceWords.learnedServer) }
                }
                if let twin = app.twins[computer.id] {
                    Section {
                        Button("Combine with “\(twin)”") { app.combine(computer); dismiss() }
                    } footer: { Text("It is the same computer. Glide then tries both addresses.") }
                }
                Section {
                    if app.isPaired(computer) { Button("Unpair…") { question = .unpair(computer) } }
                    Button("Remove…", role: .destructive) { question = .remove(computer) }
                }
            }
            .navigationTitle(computer.name).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) }
                ToolbarItem(placement: .confirmationAction) { Button("Save", action: save).disabled(draft.target == nil || draft == ComputerDraft(computer)) }
            }
            .asks($question) { dismiss() }
        }
        .tint(Theme.accent)
    }

    private func save() {
        if let c = draft.saved(computer) { app.save(c) }
        dismiss()
    }
}
