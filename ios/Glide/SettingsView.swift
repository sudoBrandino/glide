import GlideCore
import GlideKit
import SwiftUI

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Preferences.nameKey) private var name = ""
    @AppStorage(Preferences.swapKey) private var swap = true
    @AppStorage(Preferences.keepKey) private var keeps = true
    @AppStorage(Preferences.frameRateKey) private var frameRate = FrameRateLimit.display
    @AppStorage(Preferences.controllersKey) private var controllers = true
    @State private var showsGestures = false
    @State private var showsReceived = false
    @State private var key = ""
    private var device: String { AppModel.shared.words.device }

    private func info(_ key: String) -> String { Bundle.main.object(forInfoDictionaryKey: key) as? String ?? "–" }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Name") { TextField("Name", text: $name, prompt: Text(UIDevice.current.name)).multilineTextAlignment(.trailing).autocorrectionDisabled() }
                } footer: { Text("Your computers show it when you pair, and in their list of paired devices.") }
                Section {
                    Toggle("Keep the last picture", isOn: $keeps).accessibilityIdentifier("keep-picture")
                } footer: { Text(AppModel.shared.words.keepsPicture) }
                Section {
                    Picker("Frame rate", selection: $frameRate) {
                        Text("Automatic").tag(FrameRateLimit.display)
                        Text("Up to 60 fps").tag(FrameRateLimit.fps60)
                        Text("Up to 30 fps").tag(FrameRateLimit.fps30)
                    }
                    .accessibilityIdentifier("frame-rate")
                } footer: {
                    Text("Automatic uses this \(device)’s maximum frame rate. A lower limit can save battery and help on slower connections. Applies to new connections.")
                }
                Section {
                    Toggle("Swap ⌘ and ⌃ for PCs", isOn: $swap)
                } footer: { Text("For a hardware keyboard: ⌘C then copies on a PC, too.") }
                Section {
                    Toggle("Use game controllers on the other computer", isOn: $controllers).accessibilityIdentifier("game-controllers")
                } footer: { Text("A controller that is connected to this \(device) works there while you see that computer.") }
                AwaySection(store: AppModel.shared.store, words: AppModel.shared.words)
                Section {
                    Button { showsGestures = true } label: { row("Gestures") }
                    Button { showsReceived = true } label: { row("Received files") }.accessibilityIdentifier("received-files")
                    Link(destination: URL(string: "https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md")!) { row("Privacy") }
                    Link(destination: URL(string: "https://github.com/sudoBrandino/glide")!) { row("Source code") }
                    Link(destination: URL(string: "https://getglide.dev")!) { row("Glide for your computers") }
                    LabeledContent("Version", value: "\(info("CFBundleShortVersionString")) (\(info("CFBundleVersion")))")
                }
                Section {
                    Text(key).font(.footnote.monospaced()).textSelection(.enabled)
                } header: { Text("Key of this \(device)") } footer: { Text("Your computers know this \(device) by it.") }
            }
            .navigationTitle("Settings").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .topBarTrailing) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) } }
        }
        .tint(Theme.accent)
        .sheet(isPresented: $showsGestures) { GestureSheet(mode: Preferences.touchMode) }
        .sheet(isPresented: $showsReceived) { ReceivedSheet(received: AppModel.shared.received) }
        // Off deletes the pictures at once.
        .onChange(of: keeps) { _, _ in AppModel.shared.reload() }
        // Also in a session that another window shows.
        .onChange(of: controllers) { _, on in Controllers.shared.turn(on) }
        .onAppear { key = (try? Identity.load()).map { GlideHandshake.fingerprint($0.publicKey.rawRepresentation) } ?? "–" }
    }

    private func row(_ title: String) -> some View {
        HStack {
            Text(title).foregroundStyle(Theme.ink)
            Spacer()
            Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.faint).accessibilityHidden(true)
        }
        .contentShape(Rectangle())
    }
}

/// "From anywhere" (docs/design/AWAY.md): the switch, and the link of a server that the user or somebody they know runs.
/// A session that goes through a server notices a change here by itself.
private struct AwaySection: View {
    var store: ComputerStore
    var words: DeviceWords
    @State private var isOn = true
    /// The own server's name. The link itself isn't shown again: it has the server's key in it.
    @State private var server: String?
    @State private var link = ""
    @State private var problem: String?

    var body: some View {
        Section {
            Toggle("Connect from anywhere", isOn: Binding { isOn } set: { on in changed(store.turnAway(on: on)) }).accessibilityIdentifier("from-anywhere")
            if let server {
                LabeledContent("Your server", value: server).accessibilityIdentifier("away-server")
                Button("Remove this server", role: .destructive) { changed(store.removeServer()) }.accessibilityIdentifier("away-remove")
            } else {
                TextField("Link of your server", text: $link, prompt: Text(verbatim: "https://meet.example.org/#KEY"))
                    .keyboardType(.URL).textContentType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled().submitLabel(.done)
                    .onSubmit(save).onChange(of: link) { _, _ in problem = nil }.accessibilityIdentifier("away-link")
                if !link.isEmpty {
                    HStack {
                        Button("Clear") { link = "" }.accessibilityIdentifier("away-clear")
                        Spacer()
                        Button("Save", action: save).fontWeight(.semibold).accessibilityIdentifier("away-save")
                    }
                    // Two buttons in one row: each only where it is.
                    .buttonStyle(.borderless)
                }
            }
            if let problem { Text(problem).font(.footnote).foregroundStyle(.red).accessibilityIdentifier("away-problem") }
        } header: { Text("From anywhere") } footer: { Text(words.fromAnywhere) }
        .onAppear(perform: read)
    }

    private func save() {
        guard !link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        let wrong = store.useServer(link)
        if wrong == nil { link = "" }
        changed(wrong)
    }

    private func changed(_ wrong: String?) {
        read()
        problem = wrong
        if let wrong { UIAccessibility.post(notification: .announcement, argument: wrong) }
    }

    private func read() {
        let now = store.away
        (isOn, server) = (!now.off, now.server.flatMap { AwayLink($0)?.name })
    }
}
