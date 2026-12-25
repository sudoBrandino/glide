import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// A thin handle at the edge. Pulled or tapped it is the bar; a touch on the picture puts it away again.
struct SessionBar: View {
    @ObservedObject var model: SessionModel
    var size: CGSize
    @Environment(\.accessibilityReduceMotion) private var still
    @State private var place = Preferences.handle
    @State private var drag: CGPoint?
    @State private var means: EdgeHandle.Drag?

    private static let button: CGFloat = 48, margin: CGFloat = 8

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
            .gesture(DragGesture(minimumDistance: 2, coordinateSpace: .named("bar")).onChanged(dragged).onEnded(dropped))
            .position(drag ?? place.center(EdgeHandle.touch, in: size))
            .accessibilityElement()
            .accessibilityLabel("Session controls")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { model.showsBar = true }
            .accessibilityIdentifier("session-controls")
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

    private func dropped(_ v: DragGesture.Value) {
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
    private var lies: Bool { size.height < length + 2 * Self.margin }
    private var length: CGFloat { CGFloat(count) * Self.button + 8 + Self.button }
    private var count: Int { 2 + (model.offersPaste ? 1 : 0) + (model.offersDisplays ? 1 : 0) }

    private var whole: CGSize { lies ? CGSize(width: length, height: Self.button) : CGSize(width: Self.button, height: length) }
    private var middle: CGPoint { place.center(CGSize(width: whole.width + 2 * Self.margin, height: whole.height + 2 * Self.margin), in: size) }

    private var bar: some View {
        (lies ? AnyLayout(HStackLayout(spacing: 8)) : AnyLayout(VStackLayout(spacing: 8))) {
            (lies ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))) {
                BarButton(title: "Keyboard", symbol: "keyboard", isRight: place.isRight, side: Self.button) {
                    model.showsBar = false
                    model.showsKeyboard = true
                }
                if model.offersPaste { paste }
                if model.offersDisplays, let d = model.state.displays { DisplayMenu(displays: d, side: Self.button) { model.link.selectDisplay($0); model.showsBar = false } }
                MoreMenu(model: model, side: Self.button)
            }
            .background(BarBack(shape: Capsule()))
            BarButton(title: "Leave \(model.state.name)", symbol: "xmark", isRight: place.isRight, side: Self.button) { model.close() }
                .background(BarBack(shape: Circle()))
                .accessibilityIdentifier("disconnect")
        }
        .foregroundStyle(.white)
        .position(middle)
        .accessibilityAction(.escape) { model.showsBar = false }
    }

    /// The system's own button: iOS then doesn't ask whether Glide may read the clipboard.
    private var paste: some View {
        PasteButton(payloadType: String.self) { texts in
            DispatchQueue.main.async { if let t = texts.first { model.paste(t) } }
        }
        .labelStyle(.iconOnly)
        .buttonBorderShape(.capsule)
        .tint(Color(white: 0.2))
        // It grows with the text, the bar doesn't.
        .dynamicTypeSize(.large)
        .frame(width: Self.button, height: Self.button)
    }
}

/// Under everything that lies on the picture: white words can be read on it, also over a white window.
struct BarBack<S: InsettableShape>: View {
    var shape: S
    var body: some View {
        shape.fill(.ultraThinMaterial).overlay(shape.fill(.black.opacity(0.55))).overlay(shape.strokeBorder(.white.opacity(0.16), lineWidth: 1))
    }
}

/// A symbol. A long press shows its name.
private struct BarButton: View {
    var title: String
    var symbol: String
    var isRight: Bool
    var side: CGFloat
    var act: () -> Void
    @State private var named = false

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 18, weight: .medium))
            .frame(width: side, height: side)
            .contentShape(Rectangle())
            .overlay(alignment: isRight ? .trailing : .leading) {
                if named {
                    Text(title).font(.subheadline.weight(.medium)).fixedSize()
                        .padding(.horizontal, 12).padding(.vertical, 8)
                        .background(BarBack(shape: Capsule()))
                        .padding(isRight ? .trailing : .leading, side + 10)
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

private struct BarSymbol: View {
    var name: String
    var side: CGFloat
    var body: some View { Image(systemName: name).font(.system(size: 18, weight: .medium)).frame(width: side, height: side).contentShape(Rectangle()) }
}

private struct DisplayMenu: View {
    var displays: ViewerDisplays
    var side: CGFloat
    var choose: (UInt32) -> Void

    var body: some View {
        Menu {
            ForEach(displays.list, id: \.id) { d in
                Toggle(displays.shortName(d.id), isOn: Binding(get: { d.id == displays.streamed }, set: { _ in choose(d.id) })).accessibilityIdentifier("display")
            }
        } label: { BarSymbol(name: "rectangle.on.rectangle", side: side) }
            .menuOrder(.fixed)
            .accessibilityLabel("Displays")
    }
}

private struct MoreMenu: View {
    @ObservedObject var model: SessionModel
    var side: CGFloat
    private var state: LinkState { model.state }

    /// What was chosen is done, and the bar isn't needed any more.
    private func done(_ act: () -> Void) {
        model.showsBar = false
        act()
    }

    var body: some View {
        Menu {
            Section {
                if state.clipboard, state.inputReaches { Button { done { model.copy() } } label: { Label("Copy from \(state.name)", systemImage: "doc.on.doc") } }
                if state.typesClipboard { Button { model.typeClipboard() } label: { Label("Type the clipboard", systemImage: "character.cursor.ibeam") } }
                if state.inputReaches {
                    Menu {
                        ForEach(KeyNames.shortcuts(state.host)) { k in Button(k.title == k.spoken ? k.title : "\(k.spoken)  \(k.title)") { done { model.controls.press(k.strokes) } } }
                    } label: { Label("Send keys", systemImage: "command") }
                }
            }
            Section {
                if state.soundOffered || state.muted {
                    Button { done { model.toggleMute() } } label: { Label(state.muted ? "Sound on" : "Mute", systemImage: state.muted ? "speaker.wave.2" : "speaker.slash") }
                }
                if !model.isOnMonitor {
                    Button { done { model.controls.toggleZoom() } } label: {
                        Label(model.isZoomed ? "Whole picture" : "Zoom in", systemImage: model.isZoomed ? "arrow.down.right.and.arrow.up.left" : "plus.magnifyingglass")
                    }
                    Toggle(isOn: Binding(get: { model.mode == .trackpad }, set: { on in done { model.setMode(on ? .trackpad : Preferences.ownMode) } })) { Label("Use as a trackpad", systemImage: "rectangle.and.hand.point.up.left") }
                }
                if UIDevice.current.userInterfaceIdiom == .pad, state.caps.contains(.relative) {
                    Button { done { model.isCaptured = true } } label: { Label("Capture the pointer", systemImage: "cursorarrow.motionlines") }
                }
            }
            Section {
                Button { done { model.showsHelp = true } } label: { Label("Gestures", systemImage: "hand.tap") }
                Menu {
                    Toggle("Show the numbers", isOn: $model.showsStats)
                    Button("Refresh the picture") { done { model.link.refreshPicture() } }
                } label: { Label("Connection", systemImage: "gauge.with.dots.needle.33percent") }
            }
        } label: { BarSymbol(name: "ellipsis", side: side) }
            .menuOrder(.fixed)
            .accessibilityLabel("More")
            .accessibilityIdentifier("more")
            .confirmationDialog(model.toType?.question.title ?? "", isPresented: Binding(get: { model.toType != nil }, set: { if !$0 { model.toType = nil } }), titleVisibility: .visible) {
                if let t = model.toType { Button(t.question.yes) { model.typeOut(t.text) } }
            } message: { Text(model.toType?.question.text ?? "") }
    }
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
