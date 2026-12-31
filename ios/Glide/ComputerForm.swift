import GlideCore
import GlideKit
import SwiftUI

/// Add a computer: one nearby, or by its address. Nobody has to say which system it is.
struct AddSheet: View {
    @ObservedObject var nearby: Nearby
    var focusAddress: Bool
    var pair: (NearbyList.Found) -> Void
    var add: (ComputerDraft) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var draft = ComputerDraft()
    @FocusState private var types: Bool

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 28) {
                    // Keep the field still as results arrive, including while typing.
                    VStack(alignment: .leading, spacing: 6) {
                        TextField("Address", text: $draft.address, prompt: Text("Computer name or IP address").foregroundStyle(Theme.faint))
                            .font(.title2.weight(.semibold))
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .focused($types).submitLabel(.go).onSubmit(finish)
                            .touchTarget()
                            .accessibilityLabel("Computer address")
                            .accessibilityIdentifier("address")
                        if let issue = draft.addressIssue {
                            Text(issue).font(.subheadline).accessibilityIdentifier("address-issue")
                        } else {
                            Text(DeviceWords.address).font(.subheadline).foregroundStyle(Theme.faint)
                        }
                    }
                    NearbyComputers(nearby: nearby, first: false, pair: pair)
                }
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 560, alignment: .leading).frame(maxWidth: .infinity)
                .padding(24)
            }
            .foregroundStyle(Theme.ink)
            .navigationTitle("Add a Computer").navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) }
                ToolbarItem(placement: .confirmationAction) {
                    // The toolbar's own prominent style: a pill of ours would sit inside the glass around it.
                    Button("Connect", action: finish)
                        .buttonStyle(.borderedProminent).tint(Theme.actionFill)
                        .disabled(draft.target == nil)
                }
            }
        }
        .tint(Theme.accent)
        .onAppear { if focusAddress { types = true } }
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
                    LabeledContent("Name") {
                        TextField("Name", text: $draft.name, prompt: Text("Name")).multilineTextAlignment(.trailing).autocorrectionDisabled()
                            .touchTarget().accessibilityLabel("Computer name").accessibilityIdentifier("name")
                    }
                    LabeledContent("Address") {
                        TextField("Address", text: $draft.address, prompt: Text("Address")).multilineTextAlignment(.trailing)
                            .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                            .touchTarget().accessibilityLabel("Computer address").accessibilityIdentifier("address")
                    }
                } footer: { Text(draft.addressIssue ?? DeviceWords.away) }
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
