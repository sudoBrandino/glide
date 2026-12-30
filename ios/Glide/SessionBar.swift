import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// A thin handle at the edge. Pulled or tapped it is the bar; a touch on the picture puts it away again.
struct EdgeBar<Items: View, End: View>: View {
    @ObservedObject var model: PictureModel
    var size: CGSize
    /// Of `items`.
    var count: Int
    /// `isRight`: the bar is at the right edge.
    @ViewBuilder var items: (_ isRight: Bool) -> Items
    /// Apart from the others: leaving.
    @ViewBuilder var end: (_ isRight: Bool) -> End
    @Environment(\.accessibilityReduceMotion) private var still
    @State private var place = Preferences.handle
    @State private var drag: CGPoint?
    @State private var means: EdgeHandle.Drag?
    /// iOS can end a drag without a word, at the bottom edge for example.
    @GestureState private var isDragged = false

    private var button: CGFloat { BarButton.side }
    private let margin: CGFloat = 8

    var body: some View {
        ZStack {
            if model.showsBar {
                bar.transition(still ? .opacity : .scale(scale: 0.2, anchor: place.isRight ? .trailing : .leading).combined(with: .opacity))
            } else {
                handle.transition(.opacity)
            }
        }
        .frame(width: size.width, height: size.height)
        // Reckoned, not measured: while the bar shrinks into the handle, both are there, and one of them is scaled.
        .background(GeometryReader { g in
            let from = g.frame(in: .global).origin
            Color.clear.onChange(of: area.offsetBy(dx: from.x, dy: from.y), initial: true) { _, r in model.controlFrame = r }
        })
        .animation(still ? .easeOut(duration: 0.15) : .spring(duration: 0.32, bounce: 0.18), value: model.showsBar)
        .coordinateSpace(name: "bar")
        .onChange(of: isDragged) { _, on in if !on { dropped() } }
        .environment(\.colorScheme, .dark)
    }

    /// What takes touches now, inside `size`.
    private var area: CGRect {
        let s = model.showsBar ? whole : EdgeHandle.touch
        let c = model.showsBar ? middle : drag ?? place.center(EdgeHandle.touch, in: size)
        return CGRect(x: c.x - s.width / 2, y: c.y - s.height / 2, width: s.width, height: s.height)
    }

    // MARK: The handle

    private var handle: some View {
        Capsule().fill(.white)
            .frame(width: 5, height: 52)
            .overlay(Capsule().inset(by: -1).strokeBorder(.black.opacity(0.55), lineWidth: 1))
            .shadow(color: .black.opacity(0.35), radius: 2)
            .opacity(drag == nil ? 0.85 : 1)
            .scaleEffect(drag == nil ? 1 : 1.25)
            .padding(place.isRight ? .trailing : .leading, 6)
            .frame(width: EdgeHandle.touch.width, height: EdgeHandle.touch.height, alignment: place.isRight ? .trailing : .leading)
            .contentShape(Rectangle())
            .onTapGesture { model.showsBar = true }
            .gesture(DragGesture(minimumDistance: 2, coordinateSpace: .named("bar")).updating($isDragged) { _, on, _ in on = true }.onChanged(dragged).onEnded { _ in dropped() })
            .accessibilityElement()
            .accessibilityLabel("Session controls")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { model.showsBar = true }
            .accessibilityIdentifier("session-controls")
            .position(drag ?? place.center(EdgeHandle.touch, in: size))
    }

    private func dragged(_ v: DragGesture.Value) {
        if means == nil {
            means = place.drag(dx: v.translation.width, dy: v.translation.height)
            if means == .pull { model.showsBar = true }
        }
        guard means == .move else { return }
        let from = place.center(EdgeHandle.touch, in: size)
        drag = CGPoint(x: from.x + v.translation.width, y: from.y + v.translation.height)
    }

    /// It stays where the finger was last.
    private func dropped() {
        defer { means = nil }
        guard means == .move, let p = drag else { return }
        withAnimation(still ? nil : .spring(duration: 0.3)) {
            place.drop(at: p, in: size)
            drag = nil
        }
        Preferences.handle = place
    }

    // MARK: The bar

    /// With little height, above a keyboard for example, it lies down.
    private var lies: Bool { size.height < length + 2 * margin }
    private var length: CGFloat { CGFloat(count) * button + 8 + button }

    private var whole: CGSize { lies ? CGSize(width: length, height: button) : CGSize(width: button, height: length) }
    private var middle: CGPoint { place.center(CGSize(width: whole.width + 2 * margin, height: whole.height + 2 * margin), in: size) }

    private var bar: some View {
        (lies ? AnyLayout(HStackLayout(spacing: 8)) : AnyLayout(VStackLayout(spacing: 8))) {
            (lies ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))) { items(place.isRight) }
                .background(BarBack(shape: Capsule()))
            end(place.isRight).background(BarBack(shape: Circle()))
        }
        .foregroundStyle(.white)
        .position(middle)
        .accessibilityAction(.escape) { model.showsBar = false }
    }
}

/// The bar of the session's own window.
struct SessionBar: View {
    @ObservedObject var model: SessionModel
    var size: CGSize

    private var count: Int { 2 + (model.state.canShareClipboard ? 2 : 0) + (model.offersDisplays ? 1 : 0) }

    var body: some View {
        EdgeBar(model: model, size: size, count: count) { isRight in
            KeyboardButton(model: model, isRight: isRight)
            if model.state.canShareClipboard {
                BarButton(title: "Copy from \(model.state.name)", symbol: "doc.on.doc", isRight: isRight) { model.copy() }
                    .disabled(model.clipboardActivity.busy)
                    .opacity(model.clipboardActivity.busy ? 0.5 : 1)
                paste.disabled(model.clipboardActivity.busy)
            }
            if model.offersDisplays { DisplayMenu(model: model, side: BarButton.side) }
            MoreMenu(model: model, side: BarButton.side)
        } end: { isRight in
            BarButton(title: "Leave \(model.state.name)", symbol: "xmark", isRight: isRight) { model.close() }
                .accessibilityIdentifier("disconnect")
        }
    }

    /// The system's own button: iOS then doesn't ask whether Glide may read the clipboard.
    private var paste: some View {
        let visit = model.clipboardActivity.id
        return Group {
            if model.state.clipboardImages {
                PasteButton(payloadType: Pasted.self) { all in
                    DispatchQueue.main.async { if let p = all.first { model.paste(p, visit: visit) } }
                }
            } else {
                PasteButton(payloadType: String.self) { texts in
                    DispatchQueue.main.async { if let t = texts.first { model.paste(Pasted(text: t), visit: visit) } }
                }
            }
        }
        .labelStyle(.iconOnly)
        .buttonBorderShape(.capsule)
        .controlSize(.large)
        .tint(Color(white: 0.2))
        // It grows with the text, the bar doesn't.
        .dynamicTypeSize(.large)
        .frame(width: BarButton.side, height: BarButton.side)
        .accessibilityLabel("Paste to \(model.state.name)")
        .accessibilityShowsLargeContentViewer { Label("Paste", systemImage: "doc.on.clipboard") }
    }
}

extension PictureModel {
    var zoomTitle: String { isZoomed ? "Whole picture" : controls.viewport.canFillHeight ? "Fill height" : "Zoom in" }
    func toggleZoom() {
        controls.toggleZoom()
        if controls.viewport.canFillHeight { Preferences.session.fillHeight = controls.viewport.fillHeight }
    }
    var zoomSymbol: String { isZoomed ? "arrow.down.right.and.arrow.up.left" : "plus.magnifyingglass" }
}

/// Under everything that lies on the picture: white words can be read on it, also over a white window.
struct BarBack<S: InsettableShape>: View {
    var shape: S
    var body: some View {
        shape.fill(.ultraThinMaterial).overlay(shape.fill(.black.opacity(0.55))).overlay(shape.strokeBorder(.white.opacity(0.16), lineWidth: 1))
    }
}

struct KeyboardButton: View {
    @ObservedObject var model: PictureModel
    var isRight: Bool

    var body: some View {
        BarButton(title: model.showsKeyboard ? "Hide keyboard" : "Keyboard",
                  symbol: model.showsKeyboard ? "keyboard.chevron.compact.down" : "keyboard", isRight: isRight) {
            model.showsBar = false
            model.showsKeyboard.toggle()
        }
        .disabled(!model.acceptsKeys)
        .opacity(model.acceptsKeys ? 1 : 0.5)
    }
}

/// A symbol. A long press shows its name.
struct BarButton: View {
    static let side: CGFloat = 48
    var title: String
    var symbol: String
    var isRight: Bool
    var act: () -> Void
    @State private var named = false

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 18, weight: .medium))
            .frame(width: Self.side, height: Self.side)
            .contentShape(Rectangle())
            .overlay(alignment: isRight ? .trailing : .leading) {
                if named {
                    Text(title).font(.subheadline.weight(.medium)).fixedSize()
                        .padding(.horizontal, 12).padding(.vertical, 8)
                        .background(BarBack(shape: Capsule()))
                        .padding(isRight ? .trailing : .leading, Self.side + 10)
                        .transition(.opacity)
                }
            }
            .animation(.easeOut(duration: 0.12), value: named)
            .onTapGesture(perform: act)
            .onLongPressGesture(minimumDuration: 0.35, maximumDistance: 40) { named = true } onPressingChanged: { if !$0 { named = false } }
            .accessibilityElement()
            .accessibilityLabel(title)
            .accessibilityAddTraits(.isButton)
            .accessibilityAction(.default, act)
            .accessibilityShowsLargeContentViewer { Label(title, systemImage: symbol) }
    }
}

private struct DisplayMenu: View {
    var model: SessionModel
    var side: CGFloat

    var body: some View {
        BarMenu(title: "Displays", symbol: "rectangle.on.rectangle", id: "displays") {
            model.keepBar()
            guard let displays = model.state.displays else { return [] }
            let all = displays.list.map { d in
                UIAction(title: displays.shortName(d.id), state: d.id == displays.streamed ? .on : .off) { _ in
                    model.showsBar = false
                    model.link.selectDisplay(d.id)
                }
            }
            return model.state.offersExtraDisplays ? [UIMenu(options: .displayInline, children: all)] + others(displays) : all
        }
        .frame(width: side, height: side)
    }

    /// The others, at the same time.
    private func others(_ displays: ViewerDisplays) -> [UIMenuElement] {
        let state = model.state, more = state.otherDisplays
        var menus: [UIMenuElement] = []
        if model.isOnMonitor {
            menus.append(UIMenu(title: "Show on this \(AppModel.shared.words.device)", image: UIImage(systemName: AppModel.shared.words.device.lowercased()), children: more.map { d in
                let isOn = model.second?.display == d.id
                return UIAction(title: displays.shortName(d.id), attributes: isOn || canOpen(d.id, instead: model.second) ? [] : .disabled, state: isOn ? .on : .off) { _ in
                    model.showsBar = false
                    model.showHere(isOn ? nil : d.id)
                }
            }))
        }
        if UIApplication.shared.supportsMultipleScenes {
            menus.append(UIMenu(title: "Open in new window", image: UIImage(systemName: "macwindow.badge.plus"), children: more.map { d in
                let name = displays.shortName(d.id)
                if let w = ExtraDisplayController.window(of: d.id, model.link) {
                    return UIMenu(title: name, image: UIImage(systemName: "checkmark"), children: [
                        UIAction(title: "Show the window", image: UIImage(systemName: "macwindow")) { _ in
                            model.showsBar = false
                            w.bringForward(from: model.picture.window?.windowScene)
                        },
                        UIAction(title: "Close the window", image: UIImage(systemName: "xmark")) { _ in
                            model.showsBar = false
                            w.model.close()
                        },
                    ])
                }
                return UIAction(title: name, attributes: canOpen(d.id) ? [] : .disabled) { _ in
                    model.showsBar = false
                    ExtraDisplayController.open(d.id, of: model)
                }
            }))
        }
        return menus
    }

    private func canOpen(_ display: UInt32, instead: ExtraDisplayModel? = nil) -> Bool {
        let state = model.state
        return state.extra(showing: display) == nil && (state.hasRoomForExtraDisplay || instead?.pane != nil)
    }
}

private struct MoreMenu: View {
    @ObservedObject var model: SessionModel
    @State private var resize: DisplayDescriptor?
    var side: CGFloat

    var body: some View {
        BarMenu(title: "More", symbol: "ellipsis", id: "more") { entries }
            .frame(width: side, height: side)
            .confirmationDialog(model.toType?.question.title ?? "", isPresented: Binding(get: { model.toType != nil }, set: { if !$0 { model.toType = nil } }), titleVisibility: .visible) {
                if let t = model.toType {
                    let visit = model.clipboardActivity.id
                    Button(t.question.yes) { model.typeOut(t.text, visit: visit) }
                }
            } message: { Text(model.toType?.question.text ?? "") }
            .confirmationDialog("Resize this Mac display?", isPresented: Binding(get: { resize != nil }, set: { if !$0 { resize = nil } }), titleVisibility: .visible, presenting: resize) { d in
                Button("Match iPad and remember") { model.chooseDisplayFit(.physical(d.identity), on: d) }
                Button("Cancel", role: .cancel) {}
            } message: { d in
                Text("“\(d.name)” may flash and windows may move. Glide will match this iPad window when you connect to this display, then restore the resolution when you leave.")
            }
    }

    /// What was chosen is done, and the bar isn't needed any more.
    private func entry(_ title: String, _ symbol: String? = nil, isOn: Bool = false, _ act: @escaping () -> Void) -> UIAction {
        UIAction(title: title, image: symbol.flatMap { UIImage(systemName: $0) }, state: isOn ? .on : .off) { [model] _ in
            model.showsBar = false
            act()
        }
    }

    private func section(_ all: [UIMenuElement]) -> UIMenu { UIMenu(options: .displayInline, children: all) }

    /// Available with just one display, including a Mac too old to change its mode.
    private var matchMenu: UIMenu {
        let s = model.state
        var options: [UIMenuElement] = []
        if let d = s.shownDisplay, d.offersMatch, !d.isGlideVirtual {
            let resizeHere = UIAction(title: "Resize this Mac display…", image: UIImage(systemName: "display"),
                                      state: s.ipadDisplay?.applies(to: d) == true && s.matchResult == .matched ? .on : .off) { _ in
                resize = d
            }
            switch s.matchResult {
            case .matched: resizeHere.subtitle = "Matched at \(d.width) × \(d.height) points"
            case .unavailable: resizeHere.subtitle = "No matching mode for this window"
            default: resizeHere.subtitle = "Keep your current desktop"
            }
            options.append(resizeHere)
        }
        if let d = s.shownDisplay?.isGlideVirtual == true ? s.shownDisplay : s.fittedWorkspace, d.offersMatch {
            let workspace = entry("Fit virtual display", "rectangle.on.rectangle", isOn: s.ipadDisplay == .virtual && s.matchResult == .matched) {
                model.chooseDisplayFit(.virtual, on: d)
            }
            workspace.subtitle = s.displays?.offersChoice == true ? "Separate desktop. Move windows there on the Mac." : "Resize the Mac’s virtual desktop"
            options.append(workspace)
        } else if s.shownDisplay?.offersMatch == true, s.fittedWorkspace == nil {
            let extra = UIAction(title: "Fit virtual display", attributes: .disabled) { _ in }
            extra.subtitle = s.otherDisplays.contains(where: { $0.isGlideVirtual })
                ? "The virtual display is unavailable here."
                : "Enable an extra display on the Mac and reconnect."
            options.append(extra)
        }
        let local = entry("Fit whole desktop", "arrow.down.right.and.arrow.up.left", isOn: s.ipadDisplay == .whole || s.matchResult == .unavailable) {
            model.chooseDisplayFit(.whole)
        }
        local.subtitle = options.isEmpty ? "This Mac hasn’t offered resizing. The picture may have borders." : "Leave the Mac’s resolution alone"
        options.append(local)
        options.append(entry("Use default zoom", isOn: s.ipadDisplay == nil) { model.chooseDisplayFit(nil) })
        return UIMenu(title: "Match iPad", image: UIImage(systemName: "ipad.landscape"), children: options)
    }

    /// As the session is now.
    private var entries: [UIMenuElement] {
        model.keepBar()
        let state = model.state
        var text: [UIMenuElement] = [], picture: [UIMenuElement] = []
        if state.canShareClipboard {
            let copy = entry("Copy from \(state.name)", "doc.on.doc") { model.copy() }
            if model.clipboardActivity.busy { copy.attributes = .disabled }
            text.append(copy)
        }
        if state.typesClipboard, !model.clipboardActivity.busy {
            // The bar stays: the question that may follow points to it.
            text.append(UIAction(title: "Type the clipboard", image: UIImage(systemName: "character.cursor.ibeam")) { [model] _ in model.typeClipboard() })
        }
        if state.inputReaches {
            text.append(UIMenu(title: "Send keys", image: UIImage(systemName: "command"), children: KeyNames.shortcuts(state.host).map { k in
                entry(k.title == k.spoken ? k.title : "\(k.spoken)  \(k.title)") { model.controls.press(k.strokes) }
            }))
        }
        if state.soundOffered || state.muted {
            picture.append(entry(state.muted ? "Sound on" : "Mute", state.muted ? "speaker.wave.2" : "speaker.slash") { model.toggleMute() })
        }
        // With a monitor, what this screen shows beside it.
        if let here: PictureModel = model.isOnMonitor ? model.second : model {
            if UIDevice.current.userInterfaceIdiom == .pad, !model.isOnMonitor, state.host == .mac {
                picture.append(matchMenu)
            }
            picture.append(entry(here.zoomTitle, here.zoomSymbol) { here.toggleZoom() })
            picture.append(UIMenu(title: "Touch mode", image: UIImage(systemName: "rectangle.and.hand.point.up.left"), children: TouchMode.allCases.map { mode in
                entry(mode.title, isOn: model.mode == mode) { model.chooseMode(mode) }
            }))
        }
        if UIDevice.current.userInterfaceIdiom == .pad, state.caps.contains(.relative) {
            picture.append(entry("Capture the pointer", "cursorarrow.motionlines") { model.isCaptured = true })
        }
        var files: [UIMenuElement] = []
        if let f = state.files {
            if f.sends {
                files.append(entry("Send files…", "doc.badge.arrow.up") { model.filesPick = .files })
                files.append(entry("Send photos…", "photo") { model.filesPick = .photos })
            }
            if f.shows { files.append(entry("Browse \(state.name)…", "folder") { model.filesPage = .folders }) }
        }
        if state.files != nil || !AppModel.shared.received.isEmpty {
            files.append(entry("Received files", "tray.and.arrow.down") { model.filesPage = .received })
        }
        let transfers = files.isEmpty ? [] : [UIMenu(title: "Files", image: UIImage(systemName: "folder"), children: files)]
        // Not only where input reaches: a computer that is locked can be restarted, too.
        var power: [UIMenuElement] = []
        if let hidden = state.power?.hidden {
            power.append(entry((hidden ? "Show the screen" : "Hide the screen") + (state.asksToHide ? "…" : ""), hidden ? "eye" : "eye.slash") { model.link.chooseHiding() })
        }
        if let all = state.power?.actions, !all.isEmpty {
            power.append(UIMenu(title: "Power", image: UIImage(systemName: "power"), children: all.map { a in
                let e = entry(a.action.title + (a.asks ? "…" : ""), a.action.symbol) { model.link.choosePower(a.action) }
                if a.action.canLoseWork { e.attributes = .destructive }
                return e
            }))
        }
        let connection = UIMenu(title: "Connection", image: UIImage(systemName: "gauge.with.dots.needle.33percent"), children: [
            entry("Show the numbers", isOn: model.showsStats) { model.showsStats.toggle() },
            entry("Refresh the picture") { model.link.refreshPicture() },
        ])
        return [section(text), section(transfers), section(picture), section(power), section([entry("Gestures", "hand.tap") { model.showsHelp = true }, connection])].filter { !$0.children.isEmpty }
    }
}

private extension PowerAction {
    var symbol: String {
        switch self {
        case .lock: return "lock"
        case .sleep: return "moon"
        case .signOut: return "rectangle.portrait.and.arrow.right"
        case .restart: return "arrow.clockwise"
        case .shutDown: return "power"
        }
    }

    var canLoseWork: Bool {
        switch self {
        case .lock, .sleep: return false
        case .signOut, .restart, .shutDown: return true
        }
    }
}

/// A symbol of the bar that opens a menu. The menu is made when it opens, and stays as it is until it closes. SwiftUI
/// makes its own menus again with every change of the session, and an open one then goes back to its first entry.
private struct BarMenu: UIViewRepresentable {
    var title: String
    var symbol: String
    var id: String
    var entries: @MainActor () -> [UIMenuElement]

    @MainActor final class Coordinator { var entries: @MainActor () -> [UIMenuElement] = { [] } }
    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> UIButton {
        let b = UIButton(type: .system), c = context.coordinator
        var look = UIButton.Configuration.plain()
        look.image = UIImage(systemName: symbol, withConfiguration: UIImage.SymbolConfiguration(pointSize: 18, weight: .medium))
        look.baseForegroundColor = .white
        look.contentInsets = .zero
        b.configuration = look
        b.overrideUserInterfaceStyle = .dark
        b.accessibilityLabel = title
        b.accessibilityIdentifier = id
        b.showsLargeContentViewer = true
        b.largeContentTitle = title
        b.largeContentImage = look.image
        b.addInteraction(UILargeContentViewerInteraction())
        b.showsMenuAsPrimaryAction = true
        b.preferredMenuElementOrder = .fixed
        b.menu = UIMenu(children: [UIDeferredMenuElement.uncached { [weak c] show in MainActor.assumeIsolated { show(c?.entries() ?? []) } }])
        return b
    }

    func updateUIView(_ b: UIButton, context: Context) { context.coordinator.entries = entries }
}

/// Says where something is in the window, and `.zero` when it has gone.
struct FrameReader: View {
    var tell: (CGRect) -> Void
    var body: some View {
        GeometryReader { g in
            Color.clear
                .onAppear { tell(g.frame(in: .global)) }
                .onChange(of: g.frame(in: .global)) { _, f in tell(f) }
        }
    }
}
