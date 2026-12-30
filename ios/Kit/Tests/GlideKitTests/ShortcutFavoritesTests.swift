import GlideCore
import GlideKit
import XCTest

final class ShortcutFavoritesTests: XCTestCase {
    func testPinsAreLocalToThePlatformAndKeepTheirOrder() throws {
        let suite = "ShortcutFavoritesTests-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        for host in HostType.allCases {
            let key = ShortcutFavorites.storageKey(host)
            XCTAssertNil(defaults.string(forKey: key))
            var favorites = ShortcutFavorites(host, saved: "")
            let choices = KeyNames.shortcuts(host)
            for i in [2, 0, 1, 3] { favorites.toggle(choices[i]) }
            XCTAssertEqual(favorites.pinned, [choices[2], choices[0], choices[1]])
            favorites.toggle(choices[0])
            favorites.toggle(choices[3])
            defaults.set(favorites.saved, forKey: key)
            var restored = ShortcutFavorites(host, saved: try XCTUnwrap(defaults.string(forKey: key)))
            XCTAssertEqual(restored.pinned, [choices[2], choices[1], choices[3]])
            for key in restored.pinned { restored.toggle(key) }
            XCTAssertTrue(ShortcutFavorites(host, saved: restored.saved).pinned.isEmpty)
        }
    }

    func testOnlyNamedChoicesCanBeRestored() {
        for host in HostType.allCases {
            let choices = KeyNames.shortcuts(host)
            let ids = choices.map { key in
                var favorites = ShortcutFavorites(host, saved: "")
                favorites.toggle(key)
                XCTAssertEqual(ShortcutFavorites(host, saved: favorites.saved).pinned, [key])
                return favorites.saved
            }
            let saved = "unknown,\(ids[0]),\(ids[0]),,99999," + ids.joined(separator: ",")
            var favorites = ShortcutFavorites(host, saved: saved)
            XCTAssertEqual(favorites.pinned, Array(choices.prefix(3)))
            favorites.toggle(choices[0])
            favorites.toggle(NamedKeys(choices[0].title, choices[0].spoken, KeyStroke.chord([], Key.enter)))
            XCTAssertEqual(favorites.pinned, [choices[1], choices[2]])
        }
    }

    func testSendRequiresAPinOnTheLiveHostWithInput() {
        var state = LinkState()
        state.host = .linux
        state.phase = .streaming
        var favorites = ShortcutFavorites(.linux, saved: "")
        let key = favorites.choices[0]
        func strokes() -> [KeyStroke]? { favorites.strokes(for: key, state: state, latch: ModifierLatch()) }
        XCTAssertNil(strokes())
        favorites.toggle(key)
        XCTAssertEqual(key.title, "Super")
        XCTAssertEqual(strokes(), key.strokes)
        state.inputReaches = false
        XCTAssertNil(strokes())
        state.inputReaches = true
        state.phase = .paused
        XCTAssertNil(strokes())
        state.phase = .streaming
        state.host = .windows
        XCTAssertNil(strokes())
    }

    func testSendUsesExistingReleasePathAndPreservesLockedModifiers() throws {
        var state = LinkState()
        state.host = .mac
        state.phase = .streaming
        var favorites = ShortcutFavorites(.mac, saved: "")
        let key = try XCTUnwrap(favorites.choices.first { $0.title == "⇧⌘4" })
        let controls = SessionControls(mode: .direct)
        var sent: [LinkInput] = []
        controls.send = { sent.append($0) }
        controls.tapModifier(.command)
        controls.tapModifier(.command)
        controls.tapModifier(.shift)
        sent = []
        favorites.toggle(key)
        let strokes = try XCTUnwrap(favorites.strokes(for: key, state: state, latch: controls.latch))
        XCTAssertTrue(sent.isEmpty)
        controls.press(strokes)
        XCTAssertEqual(sent, [.key(0x21, down: true), .key(0x21, down: false), .key(0xE1, down: false)])
        XCTAssertEqual(controls.latch[.command], .locked)
        XCTAssertEqual(controls.latch[.shift], .off)
        controls.tapModifier(.control)
        XCTAssertNil(favorites.strokes(for: key, state: state, latch: controls.latch))
        XCTAssertEqual(controls.latch[.control], .once)
    }
}
