import GlideCore
import Testing
@testable import glide_host

@Suite struct SessionShortcutReferenceTests {
    private func reference(_ change: (inout SessionMenuState) -> Void = { _ in }) -> SessionShortcutReference {
        var state = SessionMenuState(computer: "PC", streaming: true)
        state.relativeMouse = false
        state.muted = false
        state.files = .init(sends: true, gets: true, busy: true)
        let displays = [UInt32(1), 2].map { DisplayDescriptor(id: $0, width: 1920, height: 1080, pixelWidth: 1920, pixelHeight: 1080, name: "Monitor") }
        state.displays = ViewerDisplays(streamed: 1, selected: 0, list: displays)
        change(&state)
        return SessionShortcutReference(SessionMenu.build(state))
    }

    @Test func everyBindingAppearsOnceAndFindsItself() {
        let all = reference()
        let rows = all.results(for: "  ")
        #expect(rows.count == ViewerShortcut.allCases.count)
        for shortcut in ViewerShortcut.allCases {
            let keys = ShortcutBindings.label(shortcut)
            #expect(all.results(for: keys).map(\.shortcut) == [shortcut])
            #expect(rows.filter { $0.keys == keys }.map(\.shortcut) == [shortcut])
        }
        // VoiceOver's words are unique too, without symbols, and find the same row.
        #expect(Set(rows.map(\.spokenKeys)).count == rows.count)
        for row in rows {
            #expect(row.spokenKeys.allSatisfy { $0.isASCII })
            #expect(all.results(for: row.spokenKeys).map(\.shortcut) == [row.shortcut])
        }
    }

    @Test func searchesActionsAndPhysicalKeys() {
        let all = reference { $0.keyboardReleased = true; $0.fullScreen = true }
        #expect(all.results(for: "  KEYb   cap ").map(\.title) == ["Capture Keyboard"])
        #expect(all.results(for: "exit full").map(\.title) == ["Exit Full Screen"])
        #expect(all.results(for: "file get").map(\.shortcut) == [.getFiles])
        #expect(all.results(for: "k").map(\.shortcut) == [.releaseKeyboard])
        #expect(all.results(for: "Ctrl+Option+Shift+K").map(\.shortcut) == [.releaseKeyboard])
        #expect(all.results(for: "control-opt-shift-left arrow").map(\.shortcut) == [.previousDisplay])
        #expect(all.results(for: "right").map(\.shortcut) == [.nextDisplay])
        #expect(all.results(for: "space").map(\.shortcut) == [.openMenu])
        #expect(all.results(for: "menu").map(\.shortcut) == [.openMenu])
        #expect(all.results(for: "Task Manager").isEmpty)
        #expect(all.results(for: "⌘K").isEmpty)
    }

    @Test func onlyEnabledSessionCommandsAreShown() {
        let blocked = reference { $0.inputReachesScreen = false; $0.secureScreens = true; $0.files?.busy = false }
        #expect(blocked.results(for: "relative").isEmpty)
        #expect(blocked.results(for: "cancel").isEmpty)
        #expect(blocked.results(for: "administrator").isEmpty)
        #expect(blocked.results(for: "disconnect").map(\.shortcut) == [.disconnect])
        let watching = reference { $0.control = false; $0.displays = nil; $0.muted = nil; $0.files = nil }
        #expect(watching.results(for: "").map(\.shortcut) == [.openMenu, .stats, .toggleFullScreen, .refreshPicture, .reconnect, .disconnect])
        let offline = reference { $0.streaming = false; $0.files = nil }
        #expect(offline.results(for: "").map(\.shortcut) == [.openMenu, .stats, .toggleFullScreen, .reconnect, .disconnect])
    }
}
