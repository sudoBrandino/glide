import GlideCore
import SwiftUI

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Preferences.nameKey) private var name = ""
    @AppStorage(Preferences.swapKey) private var swap = true
    @State private var key = ""
    private var device: String { AppModel.shared.words.device }

    private func info(_ key: String) -> String { Bundle.main.object(forInfoDictionaryKey: key) as? String ?? "–" }

    var body: some View {
        NavigationStack {
            Form {
                Group {
                    Section {
                        TextField("Name", text: $name, prompt: Text(UIDevice.current.name)).autocorrectionDisabled()
                    } header: { Text("Name of this \(device)") } footer: { Text("Computers show it when you pair, and in their list of paired devices.") }
                    Section {
                        Toggle("Swap ⌘ and ⌃ for PCs", isOn: $swap)
                    } header: { Text("Hardware keyboard") } footer: { Text("⌘C then copies on a PC, too. A Mac always gets the keys as they are.") }
                    Section {
                        LabeledContent("Key") { Text(key).font(.caption.monospaced()).textSelection(.enabled) }
                        LabeledContent("Version", value: "\(info("CFBundleShortVersionString")) (\(info("CFBundleVersion")))")
                        Link("getglide.dev", destination: URL(string: "https://getglide.dev")!)
                        Link("Privacy", destination: URL(string: "https://github.com/sudoBrandino/glide/blob/main/docs/PRIVACY.md")!)
                        Link("Source code", destination: URL(string: "https://github.com/sudoBrandino/glide")!)
                    } header: { Text("About") } footer: { Text("Glide is free and open source. The connection to your computers is encrypted from end to end. There is no account and no tracking.") }
                }
                .listRowBackground(Theme.surface)
            }
            .scrollContentBackground(.hidden)
            .background(Theme.background)
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .tint(Theme.accent)
        .onAppear { key = (try? Identity.load()).map { GlideHandshake.fingerprint($0.publicKey.rawRepresentation) } ?? "–" }
    }
}
