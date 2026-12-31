import AppKit
import GlideCore
import SwiftUI

final class SessionControlsMenu: NSMenu {
    private weak var sessionWindow: NSWindow?
    private var reference: SessionShortcutReference?

    func addShortcutReference(_ items: [SessionMenuItem]) {
        reference = SessionShortcutReference(items)
        addItem(withTitle: "Session Shortcuts…", action: #selector(showShortcuts), keyEquivalent: "").target = self
    }

    // Keep the window that opened Controls, even if focus moves to another display during tracking.
    override func popUp(positioning item: NSMenuItem?, at location: NSPoint, in view: NSView?) -> Bool {
        sessionWindow = view?.window
        return super.popUp(positioning: item, at: location, in: view)
    }

    @objc private func showShortcuts() {
        guard let parent = sessionWindow, parent.isVisible, parent.attachedSheet == nil, let reference else { return }
        // An attached sheet keeps search input on this Mac via ViewerSession.capturingKeys.
        let panel = SessionShortcutPanel(contentRect: NSRect(x: 0, y: 0, width: 440, height: 400), styleMask: [.titled], backing: .buffered, defer: false)
        panel.title = "Session Shortcuts"
        panel.isReleasedWhenClosed = false
        panel.contentView = NSHostingView(rootView: SessionShortcutSheet(reference: reference) { [weak panel] in panel?.closeSheet() })
        parent.beginSheet(panel)
    }
}

/// Its own class, so that a session window that closes can end it first.
final class SessionShortcutPanel: NSPanel {
    func closeSheet() { sheetParent?.endSheet(self) }
}

private struct SessionShortcutSheet: View {
    let reference: SessionShortcutReference
    let close: () -> Void
    @State private var query = ""
    @FocusState private var searching: Bool

    var body: some View {
        let rows = reference.results(for: query)
        VStack(alignment: .leading, spacing: 12) {
            Text("Session Shortcuts").font(.headline).accessibilityAddTraits(.isHeader)
            Text("Use Control + Option + Shift on this Mac, even when modifier keys are remapped.")
                .foregroundStyle(.secondary)
            HStack {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary).accessibilityHidden(true)
                TextField("Search by action or key", text: $query)
                    .textFieldStyle(.plain)
                    .focused($searching)
                if !query.isEmpty {
                    Button {
                        query = ""
                        searching = true
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Clear search")
                }
            }
            .padding(7)
            .background(.quaternary, in: RoundedRectangle(cornerRadius: 7))
            List(rows, id: \.shortcut) { row in
                HStack {
                    Text(row.title)
                    Spacer()
                    Text(row.keys).monospaced()
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel("\(row.title), \(row.spokenKeys)")
            }
            .listStyle(.inset)
            .overlay {
                if rows.isEmpty { Text("No matching shortcuts").foregroundStyle(.secondary) }
            }
            Button("Done", action: close)
                .keyboardShortcut(.cancelAction)
                .frame(maxWidth: .infinity, alignment: .trailing)
        }
        .padding(20)
        .frame(width: 440, height: 400)
        .onAppear { searching = true }
    }
}
