import GlideCore
import GlideKit
import SwiftUI

extension LinkState {
    /// The pairing and status pages take both touches and VoiceOver focus.
    var showsSessionPage: Bool { pairing != nil || overlay.card.isVisible }
}

extension SessionModel {
    /// Where the overlay takes touches; everything else is the picture's.
    var touchable: [CGRect] {
        if state.showsSessionPage { return [CGRect(x: -1e4, y: -1e4, width: 2e4, height: 2e4)] }
        return [state.phase == .streaming ? controlFrame : .zero, offersUnlock ? unlockFrame : .zero, hints.isEmpty ? .zero : hintFrame,
                transfer == nil ? .zero : transferFrame, received.isEmpty ? .zero : receivedFrame]
    }

    /// The other computer waits for its password, and there is no keyboard yet.
    var offersUnlock: Bool { state.phase == .streaming && state.unlocksHere && !showsKeyboard && !isCovered }
    var offersDisplays: Bool { state.displays?.offersChoice == true }
}

/// Everything over the picture.
struct SessionOverlay: View {
    @ObservedObject var model: SessionModel

    var body: some View {
        ZStack {
            if let p = model.state.pairing {
                PairingPage(model: model, prompt: p).id(p.id).transition(.opacity)
            } else if let w = AppModel.shared.words.page(model.state) {
                // After a picture the room stays black, as it was.
                StatusPage(model: model, words: w).transition(.opacity).modifier(Dark(isOn: model.state.hasStreamed))
            } else if model.state.phase == .streaming {
                if model.isOnMonitor, model.second == nil { TrackpadHint() }
                live
            }
        }
        .animation(.easeOut(duration: 0.2), value: model.state.phase)
        .animation(.easeOut(duration: 0.18), value: model.notice)
        .animation(.easeOut(duration: 0.12), value: model.isLeaving)
        .animation(.easeOut(duration: 0.18), value: model.transfer == nil)
        .animation(.easeOut(duration: 0.18), value: model.received)
        .sheet(isPresented: Binding(get: { model.showsHelp }, set: { if !$0 { model.showsHelp = false } })) {
            GestureSheet(mode: model.mode, picture: model.isOnMonitor ? (model.second == nil ? .monitor : .secondDisplay) : .local)
        }
        .modifier(FilesPages(model: model))
    }

    @ViewBuilder private var live: some View {
        VStack(spacing: 8) {
            if let text = model.state.silence { Toast(text: text, symbol: "wifi.exclamationmark") }
            if let text = model.state.noPicture { Toast(text: text, symbol: "hourglass") }
            if let text = model.state.screenWords {
                if model.offersUnlock { UnlockBar(model: model, text: text) } else { Toast(text: text, symbol: "lock") }
            }
            if model.isLeaving { Toast(text: "Let go to leave") } else if let text = model.notice { Toast(text: text) }
            if let m = model.second { ExtraWords(model: m) }
            if let text = model.clipboardActivity.words { Toast(text: text) }
            if let t = model.transfer { TransferPill(text: t) { model.cancelTransfer() }.background(FrameReader { model.transferFrame = $0 }) }
            if !model.received.isEmpty {
                ReceivedPill(urls: model.received) {
                    model.filesPage = .share(model.received)
                    model.received = []
                } close: { model.received = [] }
                .background(FrameReader { model.receivedFrame = $0 })
            }
            Spacer(minLength: 0)
            if model.showsStats, let s = model.stats { StatsView(stats: s, state: model.state) }
        }
        .padding(12)
        .environment(\.colorScheme, .dark)
        GeometryReader { g in SessionBar(model: model, size: g.size) }
        if !model.hints.isEmpty { HintStrip(model: model) }
    }
}

struct Dark: ViewModifier {
    var isOn: Bool
    @Environment(\.colorScheme) private var scheme
    func body(content: Content) -> some View { content.environment(\.colorScheme, isOn ? .dark : scheme) }
}

struct Toast: View {
    var text: String
    var symbol: String?

    var body: some View {
        HStack(spacing: 8) {
            if let symbol { Image(systemName: symbol).accessibilityHidden(true) }
            Text(text).multilineTextAlignment(.leading)
        }
        .font(.subheadline.weight(.medium))
        .foregroundStyle(.white)
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
        .background(BarBack(shape: RoundedRectangle(cornerRadius: 20, style: .continuous)))
        .frame(maxWidth: 480)
        .transition(.opacity.combined(with: .move(edge: .top)))
        .allowsHitTesting(false)
    }
}

/// The other computer is locked: the keyboard is one tap away.
private struct UnlockBar: View {
    @ObservedObject var model: SessionModel
    var text: String

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: "lock").accessibilityHidden(true)
            Text(text).multilineTextAlignment(.leading)
            Button { model.showsKeyboard = true } label: {
                Image(systemName: "keyboard").touchTarget().background(Theme.accent, in: Circle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Type the password")
        }
        .font(.subheadline.weight(.medium))
        .foregroundStyle(.white)
        .padding(.leading, 16).padding([.trailing, .vertical], 8)
        .background(BarBack(shape: RoundedRectangle(cornerRadius: 30, style: .continuous)))
        .background(FrameReader { model.unlockFrame = $0 })
        .frame(maxWidth: 480)
        .transition(.opacity)
    }
}

/// Above the keyboard while ⌘, ⌃ or ⌥ is held: what goes with it.
struct HintStrip: View {
    @ObservedObject var model: PictureModel

    var body: some View {
        VStack {
            Spacer()
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(model.hints) { k in
                        Button { model.controls.press(k.strokes) } label: {
                            HStack(spacing: 6) {
                                Text(k.title).fontWeight(.semibold)
                                Text(k.spoken).foregroundStyle(.white.opacity(0.65))
                            }
                            .padding(.horizontal, 10).touchTarget()
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(k.spoken)
                    }
                }
                .font(.subheadline)
                .padding(.horizontal, 8)
            }
            .background(BarBack(shape: Rectangle()))
            .background(FrameReader { model.hintFrame = $0 })
        }
        .foregroundStyle(.white)
        .environment(\.colorScheme, .dark)
        .transition(.opacity)
    }
}

private struct StatsView: View {
    var stats: SessionStats
    var state: LinkState
    var body: some View {
        let numbers = SessionNumbers(stats)
        VStack(alignment: .leading, spacing: 6) {
            Text(stats.computer).font(.subheadline.bold()).lineLimit(1).truncationMode(.middle)
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 3) {
                row("Actual", numbers.actual)
                row("Requested", numbers.requested)
                row("Video", numbers.video)
                if let received = numbers.received { row("Received", received) }
                if let route = numbers.route { row("From anywhere", route) }
                row("Round trip", numbers.roundTrip)
                row("Decode", numbers.decode)
            }
            // Under the grid, so that a long line wraps and doesn't widen its columns.
            if let advice = SessionNumbers.decodeAdvice(for: stats, state: state) {
                Text(advice).fixedSize(horizontal: false, vertical: true).frame(maxWidth: 320, alignment: .leading)
            }
        }
        .font(.caption)
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .foregroundStyle(.white)
        .padding(10)
        .background(BarBack(shape: RoundedRectangle(cornerRadius: 10, style: .continuous)))
        .frame(maxWidth: .infinity, alignment: .leading)
        .allowsHitTesting(false)
    }

    private func row(_ label: String, _ value: String) -> some View {
        GridRow(alignment: .firstTextBaseline) {
            Text(label).foregroundStyle(.white.opacity(0.8))
            Text(value).monospacedDigit().fontWeight(.medium)
        }
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.updatesFrequently)
    }
}

private struct TrackpadHint: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("The picture is on the monitor").font(.title.weight(.bold))
            Text("This screen is its trackpad.").foregroundStyle(Theme.faint)
        }
        .foregroundStyle(Theme.ink)
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Theme.page)
        .ignoresSafeArea()
        .allowsHitTesting(false)
        .environment(\.colorScheme, .dark)
    }
}
