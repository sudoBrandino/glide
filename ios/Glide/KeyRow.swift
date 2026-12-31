import GlideCore
import GlideKit
import SwiftUI
import UIKit

/// The keys that the keyboard on the screen doesn't have, above it.
@MainActor
final class KeyRowView: UIInputView {
    private let host: UIHostingController<KeyRow>

    init(_ model: PictureModel) {
        host = UIHostingController(rootView: KeyRow(model: model))
        super.init(frame: CGRect(x: 0, y: 0, width: 320, height: Self.height(nil)), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        autoresizingMask = .flexibleWidth
        host.view.backgroundColor = .clear
        host.safeAreaRegions = []
        host.view.frame = bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        addSubview(host.view)
        registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (row: KeyRowView, _) in
            row.invalidateIntrinsicContentSize()
        }
    }

    required init?(coder: NSCoder) { nil }
    override var intrinsicContentSize: CGSize { CGSize(width: UIView.noIntrinsicMetric, height: Self.height(traitCollection)) }

    // Leave room for the tallest key and the mark under a locked modifier.
    private static func height(_ traits: UITraitCollection?) -> CGFloat {
        let key = UIFont.preferredFont(forTextStyle: .title3, compatibleWith: traits).lineHeight + 16
        let favorite = UIFont.preferredFont(forTextStyle: .subheadline, compatibleWith: traits).lineHeight
            + UIFont.preferredFont(forTextStyle: .caption1, compatibleWith: traits).lineHeight + 8
        return max(52, ceil(key), ceil(favorite))
    }
}

struct KeyRow: View {
    @ObservedObject var model: PictureModel
    @State private var page = Page.main
    private enum Page { case main, arrows, functions, favorites }

    private var host: HostType { model.state.host }

    var body: some View {
        GeometryReader { g in
            let wide = g.size.width >= 700
            HStack(spacing: 0) {
                // Keep the way back in reach even at the end of a long row.
                if page != .main { back.fixedSize(horizontal: true, vertical: false) }
                if page == .favorites {
                    FavoriteKeys(model: model, host: host) { page = .main }.id(host)
                } else {
                    ViewThatFits(in: .horizontal) {
                        keys(wide: wide)
                        ScrollView(.horizontal) { keys(wide: wide) }
                            .accessibilityIdentifier("key-scroll")
                            .id(page)
                    }
                }
                key("keyboard.chevron.compact.down", "Hide keyboard", symbol: true) { model.showsKeyboard = false }
                    .fixedSize(horizontal: true, vertical: false).accessibilityIdentifier("hide-keys")
            }
            .padding(.horizontal, g.size.width < 360 ? 2 : 6)
            .frame(width: g.size.width, height: g.size.height)
            .onChange(of: wide) { _, _ in if page == .arrows { page = .main } }
            .onDisappear { page = .main }
        }
        // The system's keyboard ends below it, and behind it may be a white window.
        .background(.thickMaterial)
        .onChange(of: model.showsKeyboard) { _, shown in if !shown { page = .main } }
        .onChange(of: host) { page = .main }
        .foregroundStyle(Theme.ink)
    }

    private func keys(wide: Bool) -> some View {
        HStack(spacing: 0) {
            switch page {
            case .main:
                main
                if wide { arrows; more }
                key("fn", "Function keys") { page = .functions }
                if !wide { key("arrow.up.and.down.and.arrow.left.and.right", "Arrow keys", symbol: true) { page = .arrows } }
                key("star", "Favorite shortcuts", symbol: true) { page = .favorites }
            case .arrows: arrows; more
            case .functions: functions
            case .favorites: EmptyView()
            }
        }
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

    private var back: some View {
        key("chevron.left", "Back to the other keys", symbol: true) { page = .main }
    }

    @ViewBuilder private var functions: some View {
        ForEach(1...12, id: \.self) { n in stroke("F\(n)", "F\(n)", Key.f(n)) }
        stroke(host == .mac ? "⌦" : "del", "Delete forward", Key.delete)
        stroke("home", "Home", Key.home)
        stroke("end", "End", Key.end)
        if host != .mac { stroke("ins", "Insert", Key.insert) }
    }

    private func stroke(_ title: String, _ spoken: String, _ usage: UInt16, symbol: Bool = false) -> some View {
        RepeatingKey(title: title, spoken: spoken, symbol: symbol) {
            if model.showsKeyboard, model.acceptsKeys { model.controls.press(KeyStroke.chord([], usage)) }
        }
    }

    private func key(_ title: String, _ spoken: String, symbol: Bool = false, _ act: @escaping () -> Void) -> some View {
        Button(action: act) { KeyCap(title: title, symbol: symbol) }.buttonStyle(.plain).accessibilityLabel(spoken)
    }

    private func modifier(_ m: ModifierLatch.Modifier) -> some View {
        let hold = model.latch[m]
        return Button {
            guard model.showsKeyboard, model.acceptsKeys else { return }
            UISelectionFeedbackGenerator().selectionChanged()
            model.controls.tapModifier(m)
        } label: {
            KeyCap(title: KeyNames.title(m, host), isOn: hold != .off, isLocked: hold == .locked)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(KeyNames.spoken(m, host))
        .accessibilityValue(hold == .off ? "Off" : hold == .once ? "Held for the next key" : "Locked")
        .accessibilityHint(hold == .off ? "Holds for the next key" : hold == .once ? "Locks the key" : "Releases the key")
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
            .font((title.count == 1 ? Font.title3 : .callout).weight(.medium))
            .fixedSize()
            .foregroundStyle(isOn ? Theme.page : Theme.ink)
            .padding(.horizontal, 6)
            .padding(.vertical, 6)
            .frame(minWidth: 38, minHeight: 38)
            .background(isOn ? Theme.ink : isPressed ? Theme.ink.opacity(0.15) : .clear, in: Capsule())
            .overlay(alignment: .bottom) { if isLocked { Capsule().fill(Theme.page).frame(width: 14, height: 2).padding(.bottom, 5) } }
            .frame(minWidth: 44, maxWidth: .infinity, minHeight: 44, maxHeight: .infinity)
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

/// Keep editing inside the accessory. There are no send buttons while choosing favorites.
private struct FavoriteKeys: View {
    @ObservedObject var model: PictureModel
    let host: HostType
    let close: () -> Void
    @AppStorage private var saved: String
    @State private var editing = false

    init(model: PictureModel, host: HostType, close: @escaping () -> Void) {
        self.model = model
        self.host = host
        self.close = close
        _saved = AppStorage(wrappedValue: "", ShortcutFavorites.storageKey(host))
    }

    var body: some View {
        let favorites = ShortcutFavorites(host, saved: saved)
        if editing || favorites.pinned.isEmpty {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 4) {
                    ForEach(favorites.editingChoices) { key in choice(key, favorites) }
                }
            }
            Button {
                if favorites.pinned.isEmpty { close() } else { editing = false }
            } label: {
                VStack(spacing: 0) {
                    Text("Done").font(.subheadline.bold())
                    Text("\(favorites.pinned.count)/\(ShortcutFavorites.limit)").font(.caption)
                }
                .frame(minWidth: 54, minHeight: 44, maxHeight: .infinity)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Done editing favorites")
            .accessibilityValue("\(favorites.pinned.count) of \(ShortcutFavorites.limit) pinned")
        } else {
            ViewThatFits(in: .horizontal) {
                buttons(favorites)
                ScrollView(.horizontal, showsIndicators: false) { buttons(favorites) }
            }
            Button { editing = true } label: {
                Text("Edit").font(.subheadline.bold())
                    .frame(minWidth: 48, minHeight: 44, maxHeight: .infinity)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Edit favorite shortcuts")
        }
    }

    private func choice(_ key: NamedKeys, _ favorites: ShortcutFavorites) -> some View {
        let index = favorites.pinned.firstIndex(of: key)
        let pinned = index != nil
        let earlier = index.map { $0 > 0 } ?? false
        let later = index.map { $0 + 1 < favorites.pinned.count } ?? false
        return HStack(spacing: 0) {
            if earlier { moveButton(key, .earlier) }
            Button {
                var current = ShortcutFavorites(host, saved: saved)
                current.toggle(key)
                editing = true
                saved = current.saved
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: pinned ? "star.fill" : "star").font(.subheadline)
                    label(key)
                }
                .padding(.horizontal, 10)
                .frame(minHeight: 44, maxHeight: .infinity)
                .contentShape(Rectangle())
            }
            .disabled(!pinned && favorites.pinned.count == ShortcutFavorites.limit)
            .accessibilityLabel("\(pinned ? "Unpin" : "Pin") \(key.spoken)")
            .accessibilityValue(index.map { "\(key.title), \($0 + 1) of \(favorites.pinned.count)" } ?? key.title)
            .accessibilityActions {
                if earlier { Button("Move earlier") { move(key, .earlier) } }
                if later { Button("Move later") { move(key, .later) } }
            }
            if later { moveButton(key, .later) }
        }
        .buttonStyle(.plain)
        .background(pinned ? Theme.ink.opacity(0.08) : .clear, in: Capsule())
    }

    private func moveButton(_ key: NamedKeys, _ direction: ShortcutFavorites.Move) -> some View {
        Button { move(key, direction) } label: {
            Image(systemName: direction == .earlier ? "chevron.backward" : "chevron.forward")
                .font(.subheadline.bold())
                .touchTarget()
        }
        .accessibilityLabel("Move \(key.spoken) \(direction == .earlier ? "earlier" : "later")")
    }

    private func move(_ key: NamedKeys, _ direction: ShortcutFavorites.Move) {
        var current = ShortcutFavorites(host, saved: saved)
        current.move(key, direction)
        saved = current.saved
    }

    private func buttons(_ favorites: ShortcutFavorites) -> some View {
        HStack(spacing: 0) {
            ForEach(favorites.pinned) { key in
                Button {
                    let current = ShortcutFavorites(host, saved: saved)
                    guard !editing, model.showsKeyboard, model.acceptsKeys,
                          let strokes = current.strokes(for: key, state: model.state, latch: model.controls.latch) else { return }
                    model.controls.press(strokes)
                } label: {
                    label(key)
                        .padding(.horizontal, 8)
                        .frame(minWidth: 52, maxWidth: .infinity, minHeight: 44, maxHeight: .infinity)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(!model.showsKeyboard || !model.acceptsKeys || favorites.strokes(for: key, state: model.state, latch: model.latch) == nil)
                .accessibilityLabel("Send \(key.spoken)")
                .accessibilityValue(key.title)
            }
        }
    }

    private func label(_ key: NamedKeys) -> some View {
        VStack(spacing: 1) {
            Text(key.title).font(.subheadline.weight(.medium))
            if key.spoken != key.title { Text(key.spoken).font(.caption) }
        }
        .lineLimit(1)
        .minimumScaleFactor(0.7)
    }
}
