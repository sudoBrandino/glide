import AppKit
import GlideCore
import SwiftUI

/// A small floating panel that sits beside System Settings while it shows a privacy list (Screen
/// Recording, Accessibility or Input Monitoring), with Glide's icon to drag into the list. macOS doesn't always
/// list an app that asked (an earlier grant was reset, or the request came from another copy);
/// dropping the app on the list adds it, like the list's + button, without a file dialog.
/// On macOS 27 the lists don't take it: there the panel shows what to click (`MacPermission.steps`).
///
/// The panel follows the System Settings window, and closes when the permission is granted, when
/// System Settings closes or quits, or with its close button.
final class PermissionDragHelper {
    static let shared = PermissionDragHelper()

    private var panel: NSPanel?
    private var timer: Timer?
    private var access: () -> MacPermission.Access = { .missing }
    private var again: () -> Void = {}
    private var wasMissing = false
    /// System Settings may take a moment to open its window; give up if it never shows.
    private var waitUntil = Date.distantPast
    private var sawWindow = false
    /// Where the panel was put. Somewhere else: it was dragged away, and stays there.
    private var placed: NSPoint?
    private var activated: NSObjectProtocol?

    static let settingsBundleID = "com.apple.systempreferences"

    static func openPrivacy(_ permission: MacPermission, retry: Bool = false) {
        if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(permission.pane)"),
           NSWorkspace.shared.open(u) { return }
        guard !retry else { return }
        let alert = NSAlert()
        alert.messageText = "Couldn’t open \(permission.name)"
        alert.informativeText = "Open \(permission.path) and choose the copy of Glide you’re running."
        alert.runModal()
    }

    /// Shows the helper for `permission` until `access()` is `.all`. Allowed for some apps only, it says so, and its button
    /// calls `again`.
    func show(_ permission: MacPermission, again: @escaping () -> Void = {}, access: @escaping () -> MacPermission.Access) {
        close()
        (self.access, self.again, wasMissing) = (access, again, false)
        open(permission.steps.isEmpty ? dragPanel(permission)
             : stepsPanel(permission, button: "Open the Right Page") { PermissionDragHelper.openPrivacy(permission) })
    }

    private func open(_ p: NSPanel) {
        waitUntil = Date().addingTimeInterval(10)
        sawWindow = false
        placed = nil
        panel = p
        position()
        timer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in self?.tick() }
        // It never takes the keyboard from System Settings by itself, but whoever switches to Glide has it here, unless
        // another of Glide's windows is open.
        activated = NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) { [weak self] _ in
            if let p = self?.panel, p.isVisible, !NSApp.windows.contains(where: { $0.isVisible && $0.canBecomeMain }) { p.makeKey() }
        }
    }

    func close() {
        timer?.invalidate(); timer = nil
        activated.map(NotificationCenter.default.removeObserver); activated = nil
        panel?.orderOut(nil); panel = nil
    }

    private func tick() {
        switch access() {
        case .all: close(); return
        case .missing: wasMissing = true
        case .someApps where wasMissing:  // not what is still there from before
            close()
            wasMissing = false
            open(stepsPanel(MacPermission.someApps, button: "Start Again", again))
            return
        case .someApps: break
        }
        position()
    }

    /// Puts the panel beside the System Settings window and the sheet in front of it. Hidden while the window isn't on
    /// screen.
    private func position() {
        guard let panel else { return }
        let windows = Self.settingsWindows()
        guard let front = windows.first else {
            panel.orderOut(nil)
            if sawWindow || Date() > waitUntil { close() }  // closed or quit, or never opened
            return
        }
        sawWindow = true
        if placed == nil || panel.frame.origin == placed {
            let screen = NSScreen.screens.first(where: { $0.frame.contains(NSPoint(x: front.midX, y: front.midY)) }) ?? NSScreen.main
            let origin = HelperPlace.origin(panel.frame.size, windows: windows, visible: screen?.visibleFrame ?? front)
            if panel.frame.origin != origin { panel.setFrameOrigin(origin) }
            placed = panel.frame.origin
        }
        if !panel.isVisible { panel.orderFrontRegardless() }
    }

    /// The windows and sheets of System Settings, front to back, in Cocoa screen coordinates (window bounds need no
    /// Screen Recording permission; titles would).
    static func settingsWindows() -> [NSRect] {
        let pids = Set(NSRunningApplication.runningApplications(withBundleIdentifier: settingsBundleID).map(\.processIdentifier))
        guard !pids.isEmpty,
              let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]
        else { return [] }
        let primaryHeight = NSScreen.screens.first?.frame.height ?? 0
        return list.compactMap { info in
            guard let pid = info[kCGWindowOwnerPID as String] as? pid_t, pids.contains(pid),
                  (info[kCGWindowLayer as String] as? Int) == 0,
                  let b = info[kCGWindowBounds as String] as? [String: CGFloat],
                  let x = b["X"], let y = b["Y"], let width = b["Width"], let height = b["Height"],
                  width > 200, height > 150 else { return nil }
            return NSRect(x: x, y: primaryHeight - y - height, width: width, height: height)
        }
    }

    private func stepsPanel(_ permission: MacPermission, button: String, _ action: @escaping () -> Void) -> NSPanel {
        let view = NSHostingView(rootView: PermissionSteps(permission: permission, button: button, action: action) { [weak self] in self?.close() })
        let size = view.fittingSize, (p, bg) = makePanel(size.width, size.height)
        view.frame = bg.bounds
        bg.addSubview(view)
        p.isMovableByWindowBackground = true
        p.title = permission.title  // for VoiceOver
        return p
    }

    private func makePanel(_ width: CGFloat, _ height: CGFloat) -> (NSPanel, NSView) {
        let p = KeyPanel(contentRect: NSRect(x: 0, y: 0, width: width, height: height),
                         styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        p.level = .floating
        p.isFloatingPanel = true
        p.hidesOnDeactivate = false  // Glide may be a background app; System Settings is active
        p.becomesKeyOnlyIfNeeded = true
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true

        let bg = NSVisualEffectView(frame: NSRect(x: 0, y: 0, width: width, height: height))
        bg.material = .popover
        bg.blendingMode = .behindWindow
        bg.state = .active
        bg.wantsLayer = true
        bg.layer?.cornerRadius = 14
        bg.layer?.masksToBounds = true
        p.contentView = bg
        return (p, bg)
    }

    private func dragPanel(_ permission: MacPermission) -> NSPanel {
        let width: CGFloat = 380, height: CGFloat = 112
        let (p, bg) = makePanel(width, height)

        let app = Bundle.main.bundleURL
        let icon = DragIconView(url: app, icon: NSWorkspace.shared.icon(forFile: app.path))
        icon.frame = NSRect(x: 16, y: (height - 60) / 2, width: 60, height: 60)
        icon.toolTip = "Drag Glide into the \(permission.name) list"
        bg.addSubview(icon)

        let textX: CGFloat = 90, textW = width - textX - 34
        let title = NSTextField(labelWithString: permission.title)
        title.font = .boldSystemFont(ofSize: 13)
        title.frame = NSRect(x: textX, y: height - 16 - 18, width: textW, height: 18)
        bg.addSubview(title)
        let body = NSTextField(wrappingLabelWithString: "Drag this icon into the \(permission.name) list, then switch Glide on. \(MacPermission.alreadyOnDrag)")
        body.font = .systemFont(ofSize: 12)
        body.textColor = .secondaryLabelColor
        body.preferredMaxLayoutWidth = textW
        body.frame = NSRect(x: textX, y: 14, width: textW, height: height - 16 - 18 - 14 - 2)
        bg.addSubview(body)

        let x = NSButton(image: NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: "Close")!,
                         target: self, action: #selector(closeClicked))
        x.isBordered = false
        x.contentTintColor = .tertiaryLabelColor
        x.frame = NSRect(x: width - 30, y: height - 30, width: 20, height: 20)
        bg.addSubview(x)
        return p
    }

    @objc private func closeClicked() { close() }
}

/// Without a title bar a panel can't have the keyboard, unless it says so.
private final class KeyPanel: NSPanel {
    override var canBecomeKey: Bool { true }
}

/// The list can show an older Glide as allowed. Reveal the running bundle without
/// guessing its location or printing a private path in the permission instructions.
struct ScreenRecordingRepair: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if Instance.isAppBundle, !Instance.isTranslocated, !MoveToApplications.isNeeded {
                if let note = MacPermission.screen.note { Text(note).foregroundStyle(.secondary) }
                Button("Show This Copy in Finder") {
                    NSWorkspace.shared.activateFileViewerSelecting([Bundle.main.bundleURL])
                }
                .buttonStyle(.link)
            } else {
                Text("Move Glide to Applications and open it there before you allow Screen Recording.").foregroundStyle(.secondary)
            }
        }
        .font(.callout).fixedSize(horizontal: false, vertical: true)
    }
}

/// What to click. Narrow, so that it fits beside System Settings on a small screen.
struct PermissionSteps: View {
    let permission: MacPermission
    let button: String
    let action: () -> Void
    let close: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(permission.title).font(.headline)
                Spacer()
                Button(action: close) { Image(systemName: "xmark.circle.fill").foregroundStyle(.tertiary) }
                    .buttonStyle(.plain).keyboardShortcut(.cancelAction).accessibilityLabel("Close")
            }
            Text(permission.name).font(.callout.weight(.medium)).fixedSize(horizontal: false, vertical: true)
            ForEach(Array(permission.steps.enumerated()), id: \.offset) { i, step in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text("\(i + 1).").monospacedDigit().foregroundStyle(.secondary)
                    Text(Self.styled(step)).fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityElement(children: .ignore).accessibilityLabel("\(i + 1). \(step.text)")
            }
            if permission.pane == MacPermission.screen.pane {
                ScreenRecordingRepair()
            } else if let note = permission.note {
                Text(note).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Button(button, action: action).keyboardShortcut(.defaultAction).accessibilityHint(permission.path)
        }
        .padding(14)
        .frame(width: 250, alignment: .leading)
    }

    /// The button stands out, and breaks over two lines like the rest.
    private static func styled(_ step: MacPermission.Step) -> AttributedString {
        var button = AttributedString("\u{00A0}\(step.button)\u{00A0}")
        button.font = .body.bold()
        button.backgroundColor = Color.accentColor.opacity(0.2)
        return AttributedString(step.before + " ") + button + AttributedString(step.after)
    }
}

/// Glide's icon as a drag source: the drop is the app bundle's file URL, which a privacy
/// list in System Settings accepts.
private final class DragIconView: NSView, NSDraggingSource {
    let url: URL
    let icon: NSImage

    init(url: URL, icon: NSImage) {
        self.url = url
        self.icon = icon
        super.init(frame: .zero)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func draw(_ dirtyRect: NSRect) { icon.draw(in: bounds) }

    // The panel never becomes key; the first click must still start a drag.
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func resetCursorRects() { addCursorRect(bounds, cursor: .openHand) }

    override func mouseDown(with event: NSEvent) {
        let item = NSDraggingItem(pasteboardWriter: url as NSURL)
        item.setDraggingFrame(bounds, contents: icon)
        beginDraggingSession(with: [item], event: event, source: self)
    }

    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        context == .outsideApplication ? [.copy, .generic, .link] : []
    }
}
