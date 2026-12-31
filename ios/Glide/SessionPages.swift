import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// A computer's screen, a few words under it, and at most one blue thing to do.
struct ScreenPage<Words: View, Buttons: View>: View {
    var picture: UIImage?
    /// Nothing there now: without color, and dark.
    var isGone = false
    @ViewBuilder var words: Words
    @ViewBuilder var buttons: Buttons
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        GeometryReader { g in
            let side = g.size.width > g.size.height && g.size.height < 500 && !typeSize.isAccessibilitySize
            ScrollView {
                if side {
                    HStack(alignment: .center, spacing: 28) {
                        screen.frame(width: g.size.width * 0.5)
                        words.frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.trailing, 24)
                    .frame(minHeight: g.size.height)
                } else {
                    VStack(alignment: .leading, spacing: 20) {
                        // Where the list and the session have it, too: a little above the middle.
                        let wide = min(g.size.width, g.size.height * 0.5 * shape)
                        // The largest text needs the room more than a wallpaper does.
                        if picture != nil || !typeSize.isAccessibilitySize {
                            screen.frame(width: wide).frame(maxWidth: .infinity).padding(.top, max(g.size.height * 0.42 - wide / shape / 2, 24))
                        } else { Color.clear.frame(height: 8) }
                        words.padding(.horizontal, 24).frame(maxWidth: max(wide, 560), alignment: .leading).frame(maxWidth: .infinity)
                    }
                    .padding(.bottom, 24)
                }
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .safeAreaInset(edge: .bottom) {
            HStack(spacing: 12) { buttons }.padding(.horizontal, 20).padding(.vertical, 12).background(Theme.page.opacity(typeSize.isAccessibilitySize ? 1 : 0))
        }
        .foregroundStyle(Theme.ink)
        .background(Theme.page.ignoresSafeArea())
    }

    private var shape: CGFloat { picture.map { max($0.size.width, 1) / max($0.size.height, 1) } ?? 1.6 }

    @ViewBuilder private var screen: some View {
        if let picture {
            Image(uiImage: picture).resizable().aspectRatio(contentMode: .fit).saturation(isGone ? 0 : 1).opacity(isGone ? 0.45 : 1).accessibilityHidden(true)
        } else { Ribbons().aspectRatio(1.6, contentMode: .fit).opacity(isGone ? 0.6 : 1) }
    }
}

/// The wallpaper of a screen that Glide hasn't seen: the ribbons of the logo, larger than the screen.
struct Ribbons: View {
    var body: some View {
        GeometryReader { g in
            GlideMark(frame: Theme.ribbonFrame, blade: Theme.ribbonBlade)
                .frame(width: g.size.width * 1.12, height: g.size.width * 1.12)
                .position(x: g.size.width * 0.52, y: g.size.height * 0.5)
        }
        .background(Theme.ribbonBack)
        .clipped()
        .accessibilityHidden(true)
    }
}

/// The round button at the lower left of a page.
struct RoundButton: View {
    var title: String
    var symbol: String
    var act: () -> Void
    var body: some View {
        Button(action: act) { Image(systemName: symbol).font(.system(size: 17, weight: .semibold)).frame(width: 50, height: 50).background(Theme.quiet, in: Circle()).overlay(Circle().strokeBorder(Theme.ink.opacity(0.1))).contentShape(Circle()) }
            .buttonStyle(.plain)
            .accessibilityLabel(title)
            .accessibilityShowsLargeContentViewer { Label(title, systemImage: symbol) }
    }
}

/// Blue only for the one thing to do. Keep disabled labels like “Trying…” readable.
struct PillButton: ButtonStyle {
    var isBlue = true
    var fills = false
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold)).multilineTextAlignment(.center).lineLimit(nil)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, 22).padding(.vertical, 8)
            .frame(maxWidth: fills ? .infinity : nil, minHeight: 50)
            .background(isBlue && enabled ? Theme.actionFill : Theme.quiet, in: RoundedRectangle(cornerRadius: 25))
            .foregroundStyle(!enabled ? Theme.faint : isBlue ? .white : Theme.ink)
            .opacity(configuration.isPressed ? 0.7 : 1)
            .contentShape(Rectangle())
    }
}

/// Connecting, lost, refused, or a screen of the other computer that can't be shown.
struct StatusPage: View {
    @ObservedObject var model: SessionModel
    var words: PageWords
    @State private var showsHelp = false
    @State private var asksToPairAgain = false

    private var isBusy: Bool { model.state.phase != .idle && model.state.overlay.card.showsSpinner }

    var body: some View {
        ScreenPage(picture: model.still ?? model.kept, isGone: model.state.trouble != nil || model.state.overlay.streaming) {
            VStack(alignment: .leading, spacing: 8) {
                Text(words.title).font(.title.weight(.bold)).accessibilityAddTraits(.isHeader)
                if !words.detail.isEmpty { Text(words.detail).font(.body).foregroundStyle(Theme.faint) }
                if words.hasHelp { Button { showsHelp = true } label: { Text("More help").underline().touchTarget() }.buttonStyle(.plain).font(.body.weight(.medium)) }
            }
            .fixedSize(horizontal: false, vertical: true)
        } buttons: {
            RoundButton(title: "Back to Computers", symbol: "xmark") { model.close() }.keyboardShortcut(.cancelAction)
            Spacer()
            action
        }
        .sheet(isPresented: $showsHelp) {
            let app = AppModel.shared
            let paired = app.computers.contains { $0.target?.pinKey == model.target.pinKey && app.isPaired($0) }
            HelpSheet(title: "Still no answer?", lines: app.words.help(model.state, target: model.target, paired: paired))
                .preferredColorScheme(model.state.hasStreamed ? .dark : nil)
        }
        .confirmationDialog("Pair with \(model.state.label) again?", isPresented: $asksToPairAgain, titleVisibility: .visible) {
            Button("Forget the Old Key and Pair", role: .destructive) { model.link.pairAnew() }
        } message: {
            Text("Only do this if you know why the key changed, for example because Glide was installed again there. Check the six digits carefully.")
        }
    }

    @ViewBuilder private var action: some View {
        switch words.action {
        case .tryNow, .tryAgain:
            let title = words.action == .tryNow ? "Try now" : "Try again"
            Button { model.link.reconnect() } label: {
                // While it tries there is nothing to tap, and it says so. Its width stays.
                ZStack {
                    Text(title).opacity(isBusy ? 0 : 1)
                    HStack(spacing: 8) {
                        ProgressView().tint(Theme.ink)
                        Text("Trying…")
                    }
                    .opacity(isBusy ? 1 : 0)
                }
            }
            .buttonStyle(PillButton()).disabled(isBusy).keyboardShortcut(.defaultAction)
            .accessibilityLabel(title)
            .accessibilityValue(isBusy ? "Trying to connect" : "")
            .accessibilityIdentifier("try-now")
        case .allowInSettings:
            if let url = URL(string: UIApplication.openSettingsURLString) { Button("Open Settings") { UIApplication.shared.open(url) }.buttonStyle(PillButton()) }
        case .pairAgain: Button("Pair again…") { asksToPairAgain = true }.buttonStyle(PillButton(isBlue: false))
        case nil: if isBusy { ProgressView().frame(width: 50, height: 50).accessibilityLabel("Connecting") }
        }
    }
}

/// Six digits over the whole screen, one question, two answers. "Yes" waits a second, and Return means no.
struct PairingPage: View {
    @ObservedObject var model: SessionModel
    var prompt: PairingPrompt
    @State private var ready = false
    @Environment(\.dynamicTypeSize) private var typeSize
    private var words: (title: String, yes: String, no: String) { AppModel.shared.words.pairing(model.state.label, type: model.state.host) }
    private var digits: [String] {
        let d = prompt.code.filter(\.isNumber)
        return [String(d.prefix(3)), String(d.dropFirst(3))]
    }

    var body: some View {
        GeometryReader { g in
            let wide = g.size.width > g.size.height
            // Keep all six digits together when the question needs more height.
            let inRow = wide || typeSize > .xLarge
            ScrollView {
                VStack(alignment: wide ? .center : .leading, spacing: 0) {
                    // On a wide screen the question is right above the digits, on an upright phone at the top.
                    if wide { Spacer(minLength: 8) }
                    Text(prompt.waiting ? "Pairing with \(model.state.label)…" : words.title).font((g.size.height > 700 && g.size.width > 700 ? Font.largeTitle : .title2).weight(.bold)).multilineTextAlignment(wide ? .center : .leading)
                        .fixedSize(horizontal: false, vertical: true).accessibilityAddTraits(.isHeader)
                        .padding(.top, wide || typeSize.isAccessibilitySize ? 0 : 44)
                    if !wide { Spacer(minLength: 16) }
                    // As large as the screen lets them be: they are read from an arm's length, next to the other screen.
                    let size = inRow ? min(g.size.width / (wide ? 4.6 : 5), g.size.height * 0.42) : min(g.size.width / 2.05, g.size.height * 0.27)
                    (inRow ? AnyLayout(HStackLayout(spacing: size * 0.35)) : AnyLayout(VStackLayout(alignment: .leading, spacing: -size * 0.12))) {
                        ForEach(digits.indices, id: \.self) { Text(digits[$0]) }
                    }
                    .font(.system(size: size, weight: .semibold).monospacedDigit())
                    .lineLimit(1).minimumScaleFactor(0.5)
                    .frame(maxWidth: .infinity, alignment: wide ? .center : .leading)
                    .accessibilityElement()
                    .accessibilityLabel("Pairing code, \(digits.joined().map(String.init).joined(separator: " "))")
                    .accessibilityAddTraits(.isStaticText)
                    .accessibilityIdentifier("pairing-code")
                    Spacer(minLength: 16)
                    // Never let a tall, fixed footer cover the code in a short window.
                    if typeSize.isAccessibilitySize { buttons.frame(maxWidth: 560).padding(.bottom, 12) }
                }
                .padding(.horizontal, 24)
                .frame(minHeight: g.size.height)
            }
            .scrollBounceBehavior(.basedOnSize)
        }
        .safeAreaInset(edge: .bottom) {
            if !typeSize.isAccessibilitySize {
                buttons.frame(maxWidth: 560).padding(.horizontal, 20).padding(.vertical, 12).frame(maxWidth: .infinity).background(Theme.page)
            }
        }
        .foregroundStyle(Theme.ink)
        .background(Theme.page.ignoresSafeArea())
        .task {
            do { try await Task.sleep(for: .seconds(1)) } catch { return }
            ready = true
        }
    }

    @ViewBuilder private var buttons: some View {
        if prompt.waiting {
            HStack(spacing: 12) {
                RoundButton(title: "Cancel", symbol: "xmark") { model.close() }
                ProgressView().accessibilityHidden(true)
                Text(AppModel.shared.words.pairingWaits(for: model.state.host)).font(.body).foregroundStyle(Theme.faint)
                Spacer()
            }
        } else {
            (typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(spacing: 10)) : AnyLayout(HStackLayout(spacing: 10))) {
                Button(words.no) { model.link.confirmPairing(false, for: prompt) }.buttonStyle(PillButton(isBlue: false, fills: true)).keyboardShortcut(.defaultAction)
                Button(words.yes) { model.link.confirmPairing(true, for: prompt) }.buttonStyle(PillButton(fills: true)).disabled(!ready).accessibilityIdentifier("pairing-yes")
            }
        }
    }
}

/// A few titles with a sentence each.
struct HelpSheet: View {
    var title: String
    var lines: [(title: String, text: String)]
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    ForEach(lines, id: \.title) { l in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(l.title).font(.headline).accessibilityAddTraits(.isHeader)
                            Text(l.text).foregroundStyle(Theme.faint)
                        }
                        .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(24)
            }
            .navigationTitle(title).navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .topBarTrailing) { CloseButton { dismiss() } } }
        }
        // Half of an iPad on its side is too low for the four steps of pairing.
        .presentationDetents([UIDevice.current.userInterfaceIdiom == .pad ? .height(480) : .medium, .large])
        // Not of glass: the words behind it would show through these.
        .presentationBackground(scheme == .dark ? Color(white: 0.11) : .white)
    }
}

struct CloseButton: View {
    var act: () -> Void
    var body: some View { Button(action: act) { Image(systemName: "xmark").touchTarget() }.tint(Theme.ink).accessibilityLabel("Close").accessibilityIdentifier("close") }
}

/// What the fingers do, for the way of touching that is chosen now.
struct GestureSheet: View {
    var mode: TouchMode
    var picture: GestureHelp.Picture = .local
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let help = GestureHelp(mode: mode, picture: picture)
        NavigationStack {
            List {
                Section {
                    ForEach(help.gestures, id: \.self) { gesture in
                        row(gesture.title, action: help.action(for: gesture), hint: help.hint(for: gesture))
                    }
                } header: {
                    Text(help.mode.title).accessibilityAddTraits(.isHeader)
                } footer: { Text(help.controls).font(.footnote) }
            }
            .navigationTitle("Gestures").navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .topBarTrailing) { CloseButton { dismiss() } } }
        }
        .presentationDetents([.large])
    }

    private func row(_ title: String, action: String, hint: String?) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 12) {
                    Text(title).lineLimit(1)
                    Spacer(minLength: 12)
                    Text(action).foregroundStyle(Theme.faint).lineLimit(1)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                    Text(action).foregroundStyle(Theme.faint)
                }
            }
            if let hint { Text(hint).font(.footnote).foregroundStyle(Theme.faint) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(title): \(action)")
        .accessibilityHint(Text(hint ?? ""))
    }
}
