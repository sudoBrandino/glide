import GlideCore
import SwiftUI

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Preferences.nameKey) private var name = ""
    @AppStorage(Preferences.swapKey) private var swap = true
    @AppStorage(Preferences.keepKey) private var keeps = true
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
                    Toggle("Swap ⌘ and ⌃ for PCs", isOn: $swap)
                } footer: { Text("For a hardware keyboard: ⌘C then copies on a PC, too.") }
                Section {
                    Toggle("Use game controllers on the other computer", isOn: $controllers).accessibilityIdentifier("game-controllers")
                } footer: { Text("A controller that is connected to this \(device) works there while you see that computer.") }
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
