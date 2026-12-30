import CryptoKit
import Foundation
import GlideCore
import XCTest
@testable import GlideKit

final class SessionPreferencesTests: XCTestCase {
    private func defaults() throws -> UserDefaults {
        let suite = "glide-preferences-\(UUID().uuidString)"
        let store = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { store.removePersistentDomain(forName: suite) }
        return store
    }

    func testDefaultsAndUnknownValues() throws {
        let store = try defaults()
        let phone = SessionPreferences(isPad: false, defaults: store)
        let pad = SessionPreferences(isPad: true, defaults: store)
        XCTAssertEqual(phone.touchMode, .pointer)
        XCTAssertEqual(pad.touchMode, .direct)
        XCTAssertNil(phone.fillHeight)
        XCTAssertEqual(pad.fillHeight, true)
        var setup = SessionLink.Setup(target: ViewerTarget(host: "localhost", port: 7420), label: "Desk", identity: .init(),
                                      deviceName: "Test phone", words: DeviceWords(device: "iPhone"))
        phone.apply(to: &setup, screenFps: 120)
        XCTAssertEqual(setup.resolution, .display)
        XCTAssertEqual(setup.maxFps, 120)
        XCTAssertTrue(setup.udp)
        XCTAssertFalse(setup.muted)

        store.set("unknown", forKey: SessionPreferences.resolutionKey)
        store.set(90, forKey: SessionPreferences.frameRateKey)
        store.set("unknown", forKey: SessionPreferences.touchKey)
        pad.apply(to: &setup, screenFps: 120)
        XCTAssertEqual(setup.resolution, .display)
        XCTAssertEqual(setup.maxFps, 120)
        XCTAssertEqual(pad.touchMode, .direct)
        store.set(60, forKey: SessionPreferences.frameRateKey)
        phone.apply(to: &setup, screenFps: 50)
        XCTAssertEqual(setup.maxFps, 50)
    }

    func testSettingsAndSessionMenuShareExistingChoices() throws {
        let store = try defaults()
        store.set("trackpad", forKey: "touchMode")
        store.set(true, forKey: "muted")
        store.set(false, forKey: "fillHeight")
        let menu = SessionPreferences(isPad: true, defaults: store)
        XCTAssertEqual(menu.touchMode, .trackpad)
        XCTAssertTrue(menu.muted)
        XCTAssertEqual(menu.fillHeight, false)
        menu.touchMode = .pointer
        menu.muted = false
        menu.fillHeight = true
        let reopened = SessionPreferences(isPad: true, defaults: store)
        XCTAssertEqual(reopened.touchMode, .pointer)
        XCTAssertFalse(reopened.muted)
        XCTAssertEqual(reopened.fillHeight, true)
        XCTAssertNil(SessionPreferences(isPad: false, defaults: store).fillHeight)
    }
}
