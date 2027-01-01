import GlideCore
import GlideKit
import SwiftUI

extension TouchMode {
    var title: String {
        switch self {
        case .direct: return "Direct touch"
        case .pointer: return "Touch and pointer"
        case .trackpad: return "Trackpad"
        }
    }
}

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Preferences.nameKey) private var name = ""
    @AppStorage(Preferences.swapKey) private var swap = true
    @AppStorage(Preferences.keepKey) private var keeps = true
    @AppStorage(Preferences.controllersKey) private var controllers = true
    @AppStorage(SessionPreferences.resolutionKey) private var resolution: StreamResolution = .display
    @AppStorage(SessionPreferences.frameRateKey) private var frameRate: FrameRateLimit = .display
    @AppStorage(SessionPreferences.mutedKey) private var muted = false
    @AppStorage(SessionPreferences.fillKey) private var fillHeight = true
    @AppStorage(SessionPreferences.touchKey) private var mode: TouchMode = Preferences.session.defaultMode
    @AppStorage(SessionPreferences.udpKey) private var udp = true
    @State private var showsGestures = false
    @State private var showsReceived = false
    @State private var identityText: String?
    @State private var key = ""
    private var device: String { AppModel.shared.words.device }

    private func info(_ key: String) -> String { Bundle.main.object(forInfoDictionaryKey: key) as? String ?? "–" }

    var body: some View {
        NavigationStack {
            Form {
                quality
                input
                Section {
                    Toggle("Use UDP for video", isOn: $udp).accessibilityIdentifier("udp-video")
                } header: { Text("Connection") } footer: {
                    Text("Glide tries UDP for less delay and falls back to TCP. If the picture keeps freezing, turn this off to use TCP for video in new sessions.")
                }
                AwaySection(app: AppModel.shared)
                Section {
                    LabeledContent("Name") {
                        TextField("Name", text: $name, prompt: Text(UIDevice.current.name)).multilineTextAlignment(.trailing).autocorrectionDisabled()
                            .touchTarget().accessibilityLabel("Name of this \(device)")
                    }
                } header: { Text("This \(device)") } footer: { Text("Your computers show this name when you pair and in their list of paired devices.") }
                Section {
                    Toggle("Keep the last picture", isOn: $keeps).accessibilityIdentifier("keep-picture")
                } footer: { Text(AppModel.shared.words.keepsPicture) }
                Section {
                    Button { showsReceived = true } label: { row("Received files") }.accessibilityIdentifier("received-files")
                }
                Section("About Glide") {
                    Link(destination: URL(string: "https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md")!) { row("Privacy") }
                    Link(destination: URL(string: "https://github.com/sudoBrandino/glide")!) { row("Source code") }
                    Link(destination: URL(string: "https://getglide.dev")!) { row("Glide for your computers") }
                    LabeledContent("Version", value: "\(info("CFBundleShortVersionString")) (\(info("CFBundleVersion")))")
                }
                Section {
                    Text(key).font(.footnote.monospaced()).textSelection(.enabled)
                    if let identityText {
                        LabeledContent("Identity", value: identityText).font(.footnote)
                    }
                } header: { Text("Key of this \(device)") } footer: { Text("Your computers know this \(device) by it.") }
            }
            .navigationTitle("Settings").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .topBarTrailing) { CloseButton { dismiss() }.keyboardShortcut(.cancelAction) } }
        }
        .task {
            guard SessionProofs.identityVisible else { return }
            while !Task.isCancelled {
                identityText = SessionProofs.ownViewerProblem
                try? await Task.sleep(for: .seconds(1))
            }
        }
        .tint(Theme.accent)
        .sheet(isPresented: $showsGestures) { GestureSheet(mode: mode) }
        .sheet(isPresented: $showsReceived) { ReceivedSheet(received: AppModel.shared.received) }
        // Off deletes the pictures at once.
        .onChange(of: keeps) { _, _ in AppModel.shared.reload() }
        // Also in a session that another window shows.
        .onChange(of: controllers) { _, on in Controllers.shared.turn(on) }
        .onAppear { key = (try? Identity.load()).map { GlideHandshake.fingerprint($0.publicKey.rawRepresentation) } ?? "–" }
    }

    private var quality: some View {
        Section {
            Picker("Resolution", selection: $resolution) {
                Text("Automatic").tag(StreamResolution.display)
                Text("Up to 2560 wide").tag(StreamResolution.max2560)
                Text("Up to 1920 wide").tag(StreamResolution.max1920)
            }.accessibilityIdentifier("stream-resolution")
            Picker("Frame rate", selection: $frameRate) {
                Text("Automatic").tag(FrameRateLimit.display)
                Text("Up to 60 fps").tag(FrameRateLimit.fps60)
                Text("Up to 30 fps").tag(FrameRateLimit.fps30)
            }.accessibilityIdentifier("frame-rate")
            if UIDevice.current.userInterfaceIdiom == .pad {
                Toggle("Fill height in landscape", isOn: $fillHeight).accessibilityIdentifier("fill-height")
            }
            Toggle("Start muted", isOn: $muted).accessibilityIdentifier("start-muted")
        } header: { Text("Quality and sound") } footer: {
            Text("Automatic matches your screen and zoom. Lower resolution uses less data. A lower frame rate can save battery. Changes apply to new sessions.")
        }
    }

    @ViewBuilder private var input: some View {
        Section {
            Picker("Touch mode", selection: $mode) {
                ForEach(TouchMode.allCases, id: \.self) { m in Text(m.title).tag(m) }
            }.accessibilityIdentifier("touch-mode")
            Button { showsGestures = true } label: { row("Gestures") }
        } header: { Text("Input") } footer: { Text(TouchGesture.about(mode)) }
        Section {
            Toggle("Swap ⌘ and ⌃ for PCs", isOn: $swap).accessibilityIdentifier("swap-command-control")
                .accessibilityLabel("Swap Command and Control for PCs")
            Toggle("Use game controllers on the other computer", isOn: $controllers).accessibilityIdentifier("game-controllers")
        } footer: {
            Text("Swap Command and Control to use ⌘C to copy on Windows and Linux with a hardware keyboard. When enabled, controllers work on the computer you’re viewing.")
        }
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
    @ObservedObject var app: AppModel
    private var store: ComputerStore { app.store }
    /// The own server's name. The link itself isn't shown again: it has the server's key in it.
    private var server: String? { app.away.server.flatMap { AwayLink($0)?.name } }
    @State private var link = ""
    @State private var problem: String?

    var body: some View {
        Section {
            Toggle("Connect from anywhere", isOn: Binding { !app.away.off } set: { on in changed(store.turnAway(on: on)) }).accessibilityIdentifier("from-anywhere")
            if let server {
                LabeledContent("Your server", value: server).accessibilityIdentifier("away-server")
                Button("Remove this server", role: .destructive) { changed(store.removeServer()) }.accessibilityIdentifier("away-remove")
            } else {
                TextField("Link of your server", text: $link, prompt: Text(verbatim: "https://meet.example.org/#KEY"))
                    .keyboardType(.URL).textContentType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled().submitLabel(.done)
                    .touchTarget().accessibilityLabel("Server link")
                    .onSubmit(save).onChange(of: link) { _, _ in problem = nil }.accessibilityIdentifier("away-link")
                if !link.isEmpty {
                    HStack {
                        Button { link = "" } label: { Text("Clear").touchTarget() }.accessibilityIdentifier("away-clear")
                        Spacer()
                        Button(action: save) { Text("Save").touchTarget() }.fontWeight(.semibold).accessibilityIdentifier("away-save")
                    }
                    // Two buttons in one row: each only where it is.
                    .buttonStyle(.borderless)
                }
            }
            if let problem { Text(problem).font(.footnote).foregroundStyle(.red).accessibilityIdentifier("away-problem") }
        } header: { Text("From anywhere") } footer: {
            Text(app.away.off ? "Glide connects directly, including over a VPN. Server links are saved but won’t be used or shared while this is off." : app.words.fromAnywhere)
        }
        .onAppear { app.reloadAway() }
    }

    private func save() {
        guard !link.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        let wrong = store.useServer(link)
        if wrong == nil { link = "" }
        changed(wrong)
    }

    private func changed(_ wrong: String?) {
        app.reloadAway()
        problem = wrong
        if let wrong { UIAccessibility.post(notification: .announcement, argument: wrong) }
    }
}
