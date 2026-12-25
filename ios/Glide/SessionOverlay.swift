import GlideCore
import GlideKit
import SwiftUI
import UniformTypeIdentifiers

extension SessionModel {
    /// Where the overlay takes touches; everything else is the picture's.
    var touchable: [CGRect] {
        if showsPanel || showsHelp || state.overlay.card.isVisible || state.pairing != nil || state.keyChanged { return [CGRect(x: -1e4, y: -1e4, width: 2e4, height: 2e4)] }
        return [buttonFrame, zoomFrame, barFrame]
    }
}

/// Everything over the picture.
struct SessionOverlay: View {
    @ObservedObject var model: SessionModel

    var body: some View {
        ZStack {
            if model.isOnMonitor { TrackpadHint(model: model) }
            GeometryReader { g in
                if model.state.phase == .streaming, !model.showsPanel { SessionButton(model: model, size: g.size) }
            }
            .coordinateSpace(name: "overlay")
            VStack(spacing: 8) {
                if let text = model.state.silence { Toast(text: text, symbol: "wifi.exclamationmark") }
                if let text = model.state.noPicture { Toast(text: text, symbol: "hourglass") }
                if let text = model.state.screenWords, !model.offersUnlock { Toast(text: text, symbol: "lock") }
                if let text = model.notice { Toast(text: text) }
                if model.isBusyCopying { Toast(text: "Copying…") }
                Spacer()
                if model.showsStats, let s = model.stats { StatsView(stats: s) }
            }
            .padding(12)
            .allowsHitTesting(false)
            if model.offersUnlock, let text = model.state.screenWords { UnlockBar(model: model, text: text) }
            if let p = model.state.pairing {
                Scrim { PairingCard(model: model, prompt: p) }
            } else if model.state.overlay.card.isVisible {
                Scrim(isClear: model.state.overlay.streaming) { StatusCard(model: model, card: model.state.overlay.card) }
            }
            if model.showsPanel { PanelLayer(model: model) }
            if model.showsHelp { Scrim { HelpCard(model: model) } }
        }
        .animation(.easeOut(duration: 0.18), value: model.showsPanel)
        .animation(.easeOut(duration: 0.18), value: model.showsHelp)
        .animation(.easeOut(duration: 0.18), value: model.notice)
        .animation(.easeOut(duration: 0.18), value: model.state.overlay.card)
    }
}

private struct Toast: View {
    var text: String
    var symbol: String?

    var body: some View {
        HStack(spacing: 8) {
            if let symbol { Image(systemName: symbol).accessibilityHidden(true) }
            Text(text).multilineTextAlignment(.leading)
        }
        .font(.subheadline.weight(.medium))
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .frame(maxWidth: 480)
        .transition(.opacity.combined(with: .move(edge: .top)))
    }
}

extension SessionModel {
    /// The other computer waits for its password, and there is no keyboard yet.
    var offersUnlock: Bool { state.phase == .streaming && state.unlocksHere && !showsKeyboard && !showsPanel && !showsHelp }
}

/// The other computer is locked: the keyboard is one tap away.
private struct UnlockBar: View {
    @ObservedObject var model: SessionModel
    var text: String

    var body: some View {
        VStack {
            HStack(spacing: 12) {
                Image(systemName: "lock").accessibilityHidden(true)
                Text(text).multilineTextAlignment(.leading)
                Button { model.showsKeyboard = true } label: {
                    Label("Keyboard", systemImage: "keyboard").labelStyle(.iconOnly).frame(width: 44, height: 44)
                        .background(Theme.accent, in: RoundedRectangle(cornerRadius: 12, style: .continuous)).foregroundStyle(.white)
                }
                .buttonStyle(.plain)
            }
            .font(.subheadline.weight(.medium))
            .padding(.leading, 16).padding([.trailing, .vertical], 8)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .background(GeometryReader { g in
                Color.clear
                    .onAppear { model.barFrame = g.frame(in: .global) }
                    .onChange(of: g.frame(in: .global)) { _, f in model.barFrame = f }
                    .onDisappear { model.barFrame = .zero }
            })
            .frame(maxWidth: 480)
            Spacer()
        }
        .padding(12)
        .transition(.opacity)
    }
}

/// What the fingers do, for the way of touching that is chosen now.
private struct HelpCard: View {
    @ObservedObject var model: SessionModel

    var body: some View {
        Card {
            Text("Touch").font(.title3.weight(.semibold)).accessibilityAddTraits(.isHeader)
            ModePicker(model: model)
            VStack(alignment: .leading, spacing: 0) {
                ForEach(TouchGesture.allCases, id: \.self) { g in
                    let does = g.meaning(model.mode)
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 12) {
                            Image(systemName: does.symbol).foregroundStyle(Theme.accent).frame(minWidth: 28)
                            Text(g.title).foregroundStyle(Theme.muted).lineLimit(1)
                            Spacer(minLength: 12)
                            Text(does.title).fontWeight(.medium).lineLimit(1)
                        }
                        VStack(alignment: .leading, spacing: 2) {
                            Text(g.title).foregroundStyle(Theme.muted)
                            Text(does.title).fontWeight(.medium)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .font(.subheadline)
                    .padding(.vertical, 8)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("\(g.title): \(does.title)")
                    if g != TouchGesture.allCases.last { Divider() }
                }
            }
            Text(TouchGesture.note(model.mode)).font(.footnote).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            Button("Got It") { model.closeHelp() }.buttonStyle(PrimaryButton()).accessibilityIdentifier("got-it")
        }
        .accessibilityAction(.escape) { model.closeHelp() }
    }
}

private extension TouchGesture.Meaning {
    var symbol: String {
        switch self {
        case .click: return "cursorarrow.click"
        case .scroll: return "arrow.up.and.down"
        case .movePointer: return "cursorarrow"
        case .rightClick: return "contextualmenu.and.cursorarrow"
        case .drag: return "arrow.up.and.down.and.arrow.left.and.right"
        case .zoom: return "plus.magnifyingglass"
        case .keyboard: return "keyboard"
        }
    }
}

private struct ModePicker: View {
    @ObservedObject var model: SessionModel
    var body: some View {
        Picker("Touch", selection: Binding(get: { model.mode }, set: { model.setMode($0) })) {
            Text("Direct Touch").tag(TouchMode.direct)
            Text("Trackpad").tag(TouchMode.trackpad)
        }
        .pickerStyle(.segmented)
        .accessibilityIdentifier("touch-mode")
        .disabled(model.isOnMonitor)
    }
}

/// The other computer's displays: a map to tap where that helps, else a list.
private struct DisplayPicker: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    var displays: ViewerDisplays
    var choose: (UInt32) -> Void
    @State private var width: CGFloat = 0
    private static let height: CGFloat = 120

    private var places: [CGRect]? { typeSize.isAccessibilitySize ? nil : DisplayMap.places(displays.list, in: CGSize(width: width, height: Self.height)) }

    var body: some View {
        Group {
            if width == 0 {
                Color.clear.frame(height: Self.height)
            } else if let places {
                ZStack(alignment: .topLeading) {
                    ForEach(Array(zip(displays.list, places)), id: \.0.id) { d, r in
                        let isShown = d.id == displays.streamed
                        Button { choose(d.id) } label: {
                            Text(displays.shortName(d.id))
                                .font(.caption.weight(.medium)).lineLimit(2).minimumScaleFactor(0.7).multilineTextAlignment(.center)
                                .padding(6)
                                .frame(width: r.width - 4, height: r.height - 4)
                                .foregroundStyle(isShown ? Color.white : Theme.text)
                                .background(isShown ? Theme.accent : Theme.subtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(isShown ? Theme.accent : Theme.border))
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .modifier(Spoken(displays: displays, display: d))
                        .offset(x: r.minX + 2, y: r.minY + 2)
                    }
                }
                .frame(maxWidth: .infinity, minHeight: Self.height, maxHeight: Self.height, alignment: .topLeading)
            } else {
                VStack(spacing: 0) {
                    ForEach(displays.list, id: \.id) { d in
                        Button { choose(d.id) } label: {
                            HStack {
                                Image(systemName: "display").foregroundStyle(Theme.muted)
                                Text(displays.fullName(d)).lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                                Spacer()
                                if d.id == displays.streamed { Image(systemName: "checkmark").foregroundStyle(Theme.accent) }
                            }
                            .frame(minHeight: 44).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .modifier(Spoken(displays: displays, display: d))
                    }
                }
            }
        }
        .background(GeometryReader { g in
            Color.clear.onAppear { width = g.size.width }.onChange(of: g.size.width) { _, w in width = w }
        })
    }

    private struct Spoken: ViewModifier {
        var displays: ViewerDisplays
        var display: DisplayDescriptor
        func body(content: Content) -> some View {
            content.accessibilityLabel(displays.fullName(display)).accessibilityAddTraits(display.id == displays.streamed ? .isSelected : []).accessibilityIdentifier("display")
        }
    }
}

private struct StatsView: View {
    var stats: SessionStats
    var body: some View {
        VStack(alignment: .leading, spacing: 2) { ForEach(stats.lines, id: \.self) { Text($0) } }
            .font(.caption.monospaced())
            .padding(10)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct TrackpadHint: View {
    @ObservedObject var model: SessionModel
    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "rectangle.and.hand.point.up.left").font(.system(size: 40)).foregroundStyle(Theme.accent)
            Text("The picture is on the monitor").font(.headline)
            Text("This screen is its trackpad.").font(.subheadline).foregroundStyle(Theme.muted)
        }
        .foregroundStyle(Theme.text)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.background)
        .ignoresSafeArea()
        .allowsHitTesting(false)
    }
}

/// The one button over the picture. It can be dragged to where it isn't in the way.
private struct SessionButton: View {
    @ObservedObject var model: SessionModel
    var size: CGSize
    @State private var at = Preferences.button
    @State private var drag: CGPoint?
    private static let side: CGFloat = 48

    private var center: CGPoint {
        let half = Self.side / 2 + 6
        return drag ?? CGPoint(x: half + at.x * max(size.width - 2 * half, 0), y: half + at.y * max(size.height - 2 * half, 0))
    }

    var body: some View {
        ZStack {
            if model.offersZoom, drag == nil { zoom }
            mark
        }
    }

    /// One tap between a readable size and the whole picture.
    private var zoom: some View {
        let below = center.y + 2 * Self.side < size.height
        return Button { model.controls.toggleZoom() } label: {
            Image(systemName: model.isZoomed ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(Theme.text)
                .frame(width: 44, height: 44)
                .background(.regularMaterial, in: Circle())
                .overlay(Circle().strokeBorder(Theme.border, lineWidth: 1))
                .opacity(0.8)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(model.isZoomed ? "Whole Picture" : "Zoom In")
        .accessibilityIdentifier("zoom")
        .background(GeometryReader { g in
            Color.clear
                .onAppear { model.zoomFrame = g.frame(in: .global).insetBy(dx: -4, dy: -4) }
                .onChange(of: g.frame(in: .global)) { _, f in model.zoomFrame = f.insetBy(dx: -4, dy: -4) }
                .onDisappear { model.zoomFrame = .zero }
        })
        .position(x: center.x, y: center.y + (below ? 1 : -1) * (Self.side + 10))
    }

    private var mark: some View {
        GlideMark()
            .padding(12)
            .frame(width: Self.side, height: Self.side)
            .background(.regularMaterial, in: Circle())
            .overlay(Circle().strokeBorder(Theme.border, lineWidth: 1))
            .opacity(drag == nil ? 0.8 : 1)
            .contentShape(Circle())
            .background(GeometryReader { g in
                Color.clear
                    .onAppear { model.buttonFrame = g.frame(in: .global).insetBy(dx: -6, dy: -6) }
                    .onChange(of: g.frame(in: .global)) { _, f in model.buttonFrame = f.insetBy(dx: -6, dy: -6) }
            })
            .position(center)
            .onTapGesture { model.showsPanel = true }
            .gesture(DragGesture(minimumDistance: 8, coordinateSpace: .named("overlay")).onChanged { drag = $0.location }.onEnded { v in
                let half = Self.side / 2 + 6
                // It keeps to the nearer side.
                at = CGPoint(x: v.location.x < size.width / 2 ? 0 : 1, y: min(max((v.location.y - half) / max(size.height - 2 * half, 1), 0), 1))
                Preferences.button = at
                withAnimation(.spring(duration: 0.3)) { drag = nil }
            })
            .accessibilityElement()
            .accessibilityLabel("Session controls")
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { model.showsPanel = true }
            .accessibilityIdentifier("session-controls")
    }
}

/// Darkens the picture behind a card.
private struct Scrim<Content: View>: View {
    var isClear = false
    @ViewBuilder var content: Content
    var body: some View {
        ZStack {
            Color.black.opacity(isClear ? 0 : 0.35).ignoresSafeArea()
            // In the middle; one that is taller than the screen starts at its top.
            GeometryReader { g in
                ScrollView { content.frame(maxWidth: 420).padding(20).frame(maxWidth: .infinity, minHeight: g.size.height) }
                    .scrollBounceBehavior(.basedOnSize)
            }
        }
    }
}

private struct Card<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        VStack(spacing: 16) { content }
            .padding(24)
            .frame(maxWidth: .infinity)
            .background(Theme.surface, in: RoundedRectangle(cornerRadius: 26, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 26, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
            .foregroundStyle(Theme.text)
    }
}

/// Connecting, waiting to try again, over.
private struct StatusCard: View {
    @ObservedObject var model: SessionModel
    var card: SessionCard
    @State private var asksToPairAgain = false

    var body: some View {
        Card {
            if card.showsSpinner { ProgressView().controlSize(.large).tint(Theme.accent) } else {
                Image(systemName: model.state.keyChanged ? "exclamationmark.shield" : symbol)
                    .font(.system(size: 32)).foregroundStyle(model.state.keyChanged ? Theme.danger : Theme.muted).accessibilityHidden(true)
            }
            Text(card.title).font(.title3.weight(.semibold)).multilineTextAlignment(.center).accessibilityAddTraits(.isHeader)
            if !card.detail.isEmpty { Text(card.detail).font(.subheadline).foregroundStyle(Theme.muted).multilineTextAlignment(.center) }
            if let c = card.countdownText { Text(c).font(.footnote.monospacedDigit()).foregroundStyle(Theme.muted) }
            if model.state.keyChanged {
                Button("Pair Again…") { asksToPairAgain = true }.buttonStyle(SecondaryButton())
            }
            if model.state.localNetworkOff, let url = URL(string: UIApplication.openSettingsURLString) {
                Button("Open Settings") { UIApplication.shared.open(url) }.buttonStyle(SecondaryButton())
            }
            ForEach(card.actions, id: \.self) { a in
                // Trying again can't help while the key is a different one.
                if !(model.state.keyChanged && a.isPrimary) {
                    if a.isPrimary { Button(a.title) { act(a) }.buttonStyle(PrimaryButton()) } else { Button(a.title) { act(a) }.buttonStyle(SecondaryButton()) }
                }
            }
            if case .hostScreen = card { Button("Disconnect") { model.close() }.buttonStyle(SecondaryButton()) }
        }
        .confirmationDialog("Pair with \(model.state.label) again?", isPresented: $asksToPairAgain, titleVisibility: .visible) {
            Button("Forget the Old Key and Pair", role: .destructive) { model.link.pairAnew() }
        } message: {
            Text("Only do this if you know why the key changed, for example because Glide was installed again there. Compare the six digits carefully.")
        }
    }

    private var symbol: String {
        if case .hostScreen = card { return "lock.display" }
        if case .retrying = card { return "wifi.exclamationmark" }
        return "display.trianglebadge.exclamationmark"
    }

    private func act(_ a: SessionCardAction) {
        switch a {
        case .reconnectNow, .reconnect: model.link.reconnect()
        case .cancel, .backToComputers: model.close()
        case .continueWithout: break  // only on the Mac (PROTOCOL.md §10)
        }
    }
}

/// The six digits. Cancel is the easy way out; the other button waits a second.
private struct PairingCard: View {
    @ObservedObject var model: SessionModel
    var prompt: PairingPrompt
    @State private var ready = false
    private var words: (title: String, hint: String, confirm: String) { AppModel.shared.words.pairing(model.state.label, type: model.state.host) }

    var body: some View {
        Card {
            Image(systemName: "lock.shield").font(.system(size: 32)).foregroundStyle(Theme.accent).accessibilityHidden(true)
            Text(words.title).font(.title3.weight(.semibold)).multilineTextAlignment(.center).accessibilityAddTraits(.isHeader)
            Text(prompt.code)
                .font(.system(size: 46, weight: .bold, design: .rounded).monospacedDigit())
                .minimumScaleFactor(0.5).lineLimit(1)
                .padding(.vertical, 14).frame(maxWidth: .infinity)
                .background(Theme.subtle, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                .accessibilityLabel(prompt.code.filter(\.isNumber).map(String.init).joined(separator: " "))
                .accessibilityIdentifier("pairing-code")
            if prompt.waiting {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Now confirm it on \(model.state.host.theOther).").font(.subheadline).foregroundStyle(Theme.muted)
                }
                .frame(minHeight: 48)
                Button("Cancel") { model.close() }.buttonStyle(SecondaryButton())
            } else {
                Text(words.hint).font(.subheadline).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
                Button(words.confirm) { model.link.confirmPairing(true) }.buttonStyle(PrimaryButton()).disabled(!ready)
                Button("Cancel") { model.link.confirmPairing(false) }.buttonStyle(SecondaryButton()).keyboardShortcut(.defaultAction)
            }
            DisclosureGroup("Keys") {
                VStack(alignment: .leading, spacing: 6) {
                    Text("\(model.state.label): \(prompt.theirs)")
                    Text("This \(AppModel.shared.words.device): \(prompt.ours)")
                }
                .font(.caption.monospaced()).foregroundStyle(Theme.muted).frame(maxWidth: .infinity, alignment: .leading).padding(.top, 6)
                .textSelection(.enabled)
            }
            .font(.footnote).tint(Theme.muted)
        }
        .task {
            try? await Task.sleep(for: .seconds(1))
            ready = true
        }
    }
}

// MARK: The panel

private struct PanelLayer: View {
    @ObservedObject var model: SessionModel

    var body: some View {
        ZStack(alignment: .bottom) {
            Color.black.opacity(0.3).ignoresSafeArea()
                .onTapGesture { model.showsPanel = false }
                .accessibilityElement().accessibilityLabel("Close controls").accessibilityAddTraits(.isButton).accessibilityAction { model.showsPanel = false }
            Panel(model: model)
                .frame(maxWidth: 440)
                .padding(10)
                .transition(.move(edge: .bottom).combined(with: .opacity))
        }
        .accessibilityAction(.escape) { model.showsPanel = false }
    }
}

private struct Panel: View {
    @ObservedObject var model: SessionModel
    @Environment(\.dynamicTypeSize) private var typeSize
    /// With very large text one below the other, so that every word is there.
    private var columns: [GridItem] { typeSize.isAccessibilitySize ? [GridItem(.flexible())] : [GridItem(.adaptive(minimum: 92), spacing: 8)] }
    private var state: LinkState { model.state }

    var body: some View {
        ViewThatFits(in: .vertical) {
            content
            ScrollView { content }
        }
        .background(Theme.surface, in: RoundedRectangle(cornerRadius: 26, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 26, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
        .clipShape(RoundedRectangle(cornerRadius: 26, style: .continuous))
        .foregroundStyle(Theme.text)
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(state.name).font(.headline).lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                    if let v = state.video { Text(verbatim: "\(v.width) × \(v.height)").font(.caption).foregroundStyle(Theme.muted) }
                }
                Spacer()
                Button { model.showsPanel = false } label: { Image(systemName: "xmark").font(.body.weight(.semibold)).frame(width: 44, height: 44).contentShape(Rectangle()) }
                    .accessibilityLabel("Close controls")
                    .accessibilityIdentifier("close-panel")
            }
            ModePicker(model: model)
            LazyVGrid(columns: columns, spacing: 8) {
                PanelButton("Keyboard", "keyboard") { model.showsPanel = false; model.showsKeyboard = true }
                PanelButton(model.isZoomed ? "Whole Picture" : "Zoom In", model.isZoomed ? "minus.magnifyingglass" : "plus.magnifyingglass") {
                    model.controls.toggleZoom(); model.showsPanel = false
                }
                .disabled(model.isOnMonitor)
                PanelButton(state.muted ? "Sound On" : "Mute", state.muted ? "speaker.wave.2" : "speaker.slash") { model.toggleMute() }.disabled(!state.soundOffered && !state.muted)
                PanelButton("Copy", "doc.on.doc") { model.copy() }.disabled(!state.clipboard || !state.inputReaches)
                if UIDevice.current.userInterfaceIdiom == .pad, state.caps.contains(.relative) {
                    PanelButton("Capture Pointer", "cursorarrow.motionlines") { model.showsPanel = false; model.isCaptured = true }
                }
                PanelButton("Touch Help", "hand.tap") { model.showsPanel = false; model.showsHelp = true }
                PanelButton("Refresh", "arrow.clockwise") { model.link.refreshPicture(); model.showsPanel = false }
                PanelButton(model.showsStats ? "Hide Stats" : "Stats", "gauge.with.dots.needle.33percent") { model.showsStats.toggle(); model.showsPanel = false }
            }
            if state.clipboard, state.inputReaches {
                (typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout())) {
                    Text("Text from this \(AppModel.shared.words.device)").font(.subheadline).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    PasteButton(payloadType: String.self) { texts in
                        DispatchQueue.main.async { if let t = texts.first { model.paste(t) } }
                    }
                    .buttonBorderShape(.capsule)
                    .tint(Theme.accent)
                }
            }
            if state.typesClipboard {
                (typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout())) {
                    Text("Type it instead, where pasting doesn’t work").font(.subheadline).foregroundStyle(Theme.muted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    PasteButton(payloadType: String.self) { texts in
                        DispatchQueue.main.async { if let t = texts.first { model.typeOut(t) } }
                    }
                    .buttonBorderShape(.capsule)
                    .tint(Theme.accent)
                    .accessibilityLabel("Type the clipboard")
                }
                .confirmationDialog(model.toType?.question.title ?? "", isPresented: Binding(get: { model.toType != nil }, set: { if !$0 { model.toType = nil } }), titleVisibility: .visible) {
                    if let t = model.toType { Button(t.question.yes) { model.typeOut(t.text) } }
                } message: {
                    Text(model.toType?.question.text ?? "")
                }
            }
            if let d = state.displays, d.offersChoice {
                Section2("Displays") { DisplayPicker(displays: d) { model.link.selectDisplay($0); model.showsPanel = false } }
            }
            Section2("Shortcuts") {
                LazyVGrid(columns: columns, spacing: 8) {
                    ForEach(KeyNames.shortcuts(state.host)) { k in
                        Button { model.controls.press(k.strokes); model.showsPanel = false } label: {
                            VStack(spacing: 2) {
                                Text(k.title).font(.subheadline.weight(.semibold)).lineLimit(1).minimumScaleFactor(0.7)
                                if k.title != k.spoken { Text(k.spoken).font(.caption2).foregroundStyle(Theme.muted).lineLimit(typeSize.isAccessibilitySize ? 3 : 1).minimumScaleFactor(0.7) }
                            }
                            .padding(.horizontal, 6)
                            .frame(maxWidth: .infinity, minHeight: 48)
                            .background(Theme.subtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(k.spoken)
                        .disabled(!state.inputReaches)
                    }
                }
            }
            Button { model.close() } label: { Text("Disconnect").foregroundStyle(Theme.danger) }
                .buttonStyle(SecondaryButton())
                .accessibilityIdentifier("disconnect")
        }
        .padding(18)
    }
}

private struct Section2<Content: View>: View {
    var title: String
    var content: Content
    init(_ title: String, @ViewBuilder _ content: () -> Content) { self.title = title; self.content = content() }
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.footnote.weight(.semibold)).foregroundStyle(Theme.muted).accessibilityAddTraits(.isHeader)
            content
        }
    }
}

private struct PanelButton: View {
    @Environment(\.isEnabled) private var enabled
    @Environment(\.dynamicTypeSize) private var typeSize
    var title: String
    var symbol: String
    var act: () -> Void
    init(_ title: String, _ symbol: String, _ act: @escaping () -> Void) { self.title = title; self.symbol = symbol; self.act = act }

    var body: some View {
        Button(action: act) {
            let large = typeSize.isAccessibilitySize
            (large ? AnyLayout(HStackLayout(spacing: 14)) : AnyLayout(VStackLayout(spacing: 6))) {
                Image(systemName: symbol).font(.system(size: large ? 28 : 20)).frame(width: large ? 40 : nil, height: 24).foregroundStyle(Theme.accent).accessibilityHidden(true)
                Text(title).font(.caption.weight(.medium)).lineLimit(large ? 2 : 1).minimumScaleFactor(0.7)
            }
            .padding(.horizontal, large ? 14 : 6)
            .padding(.vertical, large ? 10 : 0)
            .frame(maxWidth: .infinity, minHeight: 68, alignment: large ? .leading : .center)
            .background(Theme.subtle, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .opacity(enabled ? 1 : 0.4)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}
