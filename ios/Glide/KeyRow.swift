import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// The keys that the keyboard on the screen doesn't have, above it.
@MainActor
final class KeyRowView: UIInputView {
    private let host: UIHostingController<KeyRow>

    init(_ model: SessionModel) {
        host = UIHostingController(rootView: KeyRow(model: model))
        super.init(frame: CGRect(x: 0, y: 0, width: 320, height: KeyRow.height), inputViewStyle: .keyboard)
        allowsSelfSizing = false
        autoresizingMask = .flexibleWidth
        host.view.backgroundColor = .clear
        host.safeAreaRegions = []
        host.view.frame = bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(host.view)
    }

    required init?(coder: NSCoder) { nil }
    override var intrinsicContentSize: CGSize { CGSize(width: UIView.noIntrinsicMetric, height: KeyRow.height) }
}

struct KeyRow: View {
    @ObservedObject var model: SessionModel
    @State private var page = Page.main
    static let height: CGFloat = 52
    private enum Page { case main, arrows, functions }

    private var host: HostType { model.state.host }

    var body: some View {
        GeometryReader { g in
            HStack(spacing: 0) {
                // An iPad has room for the arrows beside the others.
                if g.size.width >= 700, page != .functions {
                    main
                    arrows
                    more
                } else {
                    switch page {
                    case .main: main
                    case .arrows: back; arrows; more
                    case .functions: back; functions
                    }
                }
                if page == .main {
                    key("fn", "Function keys") { page = .functions }
                    if g.size.width < 700 { key("arrow.up.and.down.and.arrow.left.and.right", "Arrow keys", symbol: true) { page = .arrows } }
                    key("keyboard.chevron.compact.down", "Hide keyboard", symbol: true) { model.showsKeyboard = false }.accessibilityIdentifier("hide-keys")
                }
            }
            .padding(.horizontal, 6)
            .frame(width: g.size.width, height: KeyRow.height)
        }
        // The system's keyboard ends below it, and behind it may be a white window.
        .background(.thickMaterial)
        .foregroundStyle(Theme.ink)
        .frame(height: KeyRow.height)
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
    }

    @ViewBuilder private var main: some View {
        stroke("esc", "Escape", Key.escape)
        stroke("tab", "Tab", Key.tab)
        ForEach(KeyNames.modifiers(host).filter { $0 != .shift }, id: \.self) { m in modifier(m) }
    }

    @ViewBuilder private var arrows: some View {
        stroke("arrow.left", "Left", Key.left, symbol: true)
        stroke("arrow.down", "Down", Key.down, symbol: true)
        stroke("arrow.up", "Up", Key.up, symbol: true)
        stroke("arrow.right", "Right", Key.right, symbol: true)
    }

    @ViewBuilder private var more: some View {
        modifier(.shift)
        stroke("arrow.up.to.line", "Page up", Key.pageUp, symbol: true)
        stroke("arrow.down.to.line", "Page down", Key.pageDown, symbol: true)
    }

    private var back: some View { key("chevron.left", "Back to the other keys", symbol: true) { page = .main } }

    private var functions: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 0) {
                ForEach(1...12, id: \.self) { n in stroke("F\(n)", "F\(n)", Key.f(n)).frame(width: 44) }
                Group {
                    stroke(host == .mac ? "⌦" : "del", "Delete forward", Key.delete)
                    stroke("home", "Home", Key.home)
                    stroke("end", "End", Key.end)
                    if host != .mac { stroke("ins", "Insert", Key.insert) }
                }
                .frame(width: 56)
            }
        }
    }

    private func stroke(_ title: String, _ spoken: String, _ usage: UInt16, symbol: Bool = false) -> some View {
        RepeatingKey(title: title, spoken: spoken, symbol: symbol) { model.controls.press(KeyStroke.chord([], usage)) }
    }

    private func key(_ title: String, _ spoken: String, symbol: Bool = false, _ act: @escaping () -> Void) -> some View {
        Button(action: act) { KeyCap(title: title, symbol: symbol) }.buttonStyle(.plain).accessibilityLabel(spoken)
    }

    private func modifier(_ m: ModifierLatch.Modifier) -> some View {
        let hold = model.latch[m]
        return Button {
            UISelectionFeedbackGenerator().selectionChanged()
            model.controls.tapModifier(m)
        } label: {
            KeyCap(title: KeyNames.title(m, host), isOn: hold != .off, isLocked: hold == .locked)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(KeyNames.spoken(m, host))
        .accessibilityValue(hold == .off ? "Off" : hold == .once ? "Held for the next key" : "Locked")
    }
}

/// Without a box, like the letters of the menu bar. What is held is a filled circle.
private struct KeyCap: View {
    var title: String
    var symbol = false
    var isOn = false
    var isLocked = false
    var isPressed = false

    var body: some View {
        Group { if symbol { Image(systemName: title) } else { Text(title) } }
            .font(.system(size: title.count == 1 ? 20 : 16, weight: .medium))
            .lineLimit(1).minimumScaleFactor(0.7)
            .foregroundStyle(isOn ? Theme.page : Theme.ink)
            .padding(.horizontal, 6)
            .frame(minWidth: 38, minHeight: 38)
            .background(isOn ? Theme.ink : isPressed ? Theme.ink.opacity(0.15) : .clear, in: Capsule())
            .overlay(alignment: .bottom) { if isLocked { Capsule().fill(Theme.page).frame(width: 14, height: 2).padding(.bottom, 5) } }
            .frame(maxWidth: .infinity, minHeight: KeyRow.height)
            .contentShape(Rectangle())
    }
}

/// Repeats while it is held, like a real one.
private struct RepeatingKey: View {
    var title: String
    var spoken: String
    var symbol: Bool
    var press: () -> Void

    var body: some View {
        Button(action: press) { EmptyView() }
            .buttonStyle(Cap(title: title, symbol: symbol))
            .buttonRepeatBehavior(.enabled)
            .accessibilityLabel(spoken)
    }

    private struct Cap: ButtonStyle {
        var title: String
        var symbol: Bool
        func makeBody(configuration: Configuration) -> some View { KeyCap(title: title, symbol: symbol, isPressed: configuration.isPressed) }
    }
}
