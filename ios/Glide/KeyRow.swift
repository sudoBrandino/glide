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
    @State private var showsFunctionKeys = false
    static let height: CGFloat = 52

    private var host: HostType { model.state.host }

    var body: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    if showsFunctionKeys {
                        key("Keys", "Back to the other keys", wide: true) { showsFunctionKeys = false }
                        ForEach(1...12, id: \.self) { n in stroke("F\(n)", "F\(n)", Key.f(n)) }
                    } else {
                        stroke("Esc", "Escape", Key.escape)
                        stroke("Tab", "Tab", Key.tab)
                        ForEach(KeyNames.modifiers(host), id: \.self) { m in modifier(m) }
                        stroke("arrow.left", "Left", Key.left, symbol: true)
                        stroke("arrow.down", "Down", Key.down, symbol: true)
                        stroke("arrow.up", "Up", Key.up, symbol: true)
                        stroke("arrow.right", "Right", Key.right, symbol: true)
                        key("F1–12", "Function keys", wide: true) { showsFunctionKeys = true }
                        stroke(host == .mac ? "⌦" : "Del", "Delete forward", Key.delete)
                        stroke("Home", "Home", Key.home)
                        stroke("End", "End", Key.end)
                        stroke("PgUp", "Page up", Key.pageUp)
                        stroke("PgDn", "Page down", Key.pageDown)
                        if host != .mac { stroke("Ins", "Insert", Key.insert) }
                    }
                }
                .padding(.horizontal, 8)
            }
            Button { model.showsKeyboard = false } label: {
                KeyCap(title: "keyboard.chevron.compact.down", symbol: true).padding(.horizontal, 6).frame(height: KeyRow.height).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Hide keyboard")
            .accessibilityIdentifier("hide-keys")
        }
        .foregroundStyle(Theme.text)
        .frame(height: KeyRow.height)
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
    }

    private func stroke(_ title: String, _ spoken: String, _ usage: UInt16, symbol: Bool = false) -> some View {
        RepeatingKey(title: title, spoken: spoken, symbol: symbol) { model.controls.press(KeyStroke.chord([], usage)) }
    }

    private func key(_ title: String, _ spoken: String, wide: Bool = false, _ act: @escaping () -> Void) -> some View {
        Button(action: act) { KeyCap(title: title, wide: wide) }.buttonStyle(.plain).accessibilityLabel(spoken)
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

private struct KeyCap: View {
    var title: String
    var symbol = false
    var wide = false
    var isOn = false
    var isLocked = false
    var isPressed = false

    var body: some View {
        Group { if symbol { Image(systemName: title) } else { Text(title) } }
            .font(.system(size: 15, weight: .medium))
            .padding(.horizontal, 10)
            .frame(minWidth: wide ? 60 : 42, minHeight: 38)
            .foregroundStyle(isOn ? Color.white : Theme.text)
            .background(isOn ? Theme.accent : isPressed ? Theme.border : Theme.surface, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .overlay(alignment: .bottom) { if isLocked { Capsule().fill(.white).frame(width: 16, height: 2).padding(.bottom, 5) } }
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
