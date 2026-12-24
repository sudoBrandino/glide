import Foundation
import GlideCore
import Testing

/// The names of computers and displays come from the other side, and older versions saved them as they
/// came: control characters, reversed text and endless names must not reach a menu, a title or a file.
@Suite struct DeviceNameTests {
    static let sent = "GAMING\u{0}\u{1B}[2J\n\u{202E}CP-\u{2066}" + String(repeating: "x", count: 500)

    private func check(_ s: String, _ what: Comment) {
        #expect(s.hasPrefix("GAMING[2JCP-xxx") && s.hasSuffix("x…") && s.count == 128, what)
        #expect(!s.unicodeScalars.contains(where: CloudText.isRemoved), what)
    }

    private let key = Data(repeating: 7, count: 32)
    private let target = ViewerTarget.parse("10.0.0.5")!

    @Test func ordinaryNamesStayAsTheyAre() {
        for n in ["GAMING-PC", "Annas Büro 🖥", "デスク", "DELL U2723QE"] { #expect(CloudText.deviceName(n) == n) }
        #expect(CloudText.deviceName("\u{202E}\u{0}\n ") == "")
    }

    @Test func computers() throws {
        check(CloudText.deviceName(Self.sent), "shown")
        var c = ViewerConfig()
        c.pin(target, key: key, name: Self.sent, at: Date())
        check(try #require(c.pinnedHosts[target.pinKey]?.name), "paired")
        c.pin(target, key: key, name: "", at: Date())
        c.renamePin(target, key: key, name: Self.sent)
        check(try #require(c.pinnedHosts[target.pinKey]?.name), "saved")
        c.renamePin(target, key: key, name: "\u{202E}")
        check(try #require(c.pinnedHosts[target.pinKey]?.name), "a name of nothing doesn't replace it")
    }

    /// viewer.json and host.json of an earlier version.
    @Test func savedNames() throws {
        let name = try #require(String(data: JSONEncoder().encode(Self.sent), encoding: .utf8))
        let viewer = """
        {"pinnedHosts": {"10.0.0.5:7421": {"key": "\(key.hex)", "name": \(name), "paired": ""}},
         "lastDisplays": {"10.0.0.5:7421": {"id": 3, "vendor": 0, "model": 0, "serial": 0, "name": \(name)}}}
        """
        let c = try JSONDecoder().decode(ViewerConfig.self, from: Data(viewer.utf8))
        check(try #require(c.pinnedHosts["10.0.0.5:7421"]?.name), "computer")
        #expect(c.pinnedKey(for: target) == key, "still paired")
        let last = try #require(c.lastDisplays["10.0.0.5:7421"])
        check(last.name, "display")
        // It is found again by its name, which is all there is to go by.
        var d = ViewerDisplays(streamed: 1, selected: 0, list: [Self.display(1, "Main"), Self.display(9, Self.sent)])
        #expect(d.restore(last) == 9)

        let host = #"{"name": \#(name), "key": "\#(key.hex)", "paired": "2026-01-01T00:00:00Z"}"#
        let v = try JSONDecoder().decode(PairedViewer.self, from: Data(host.utf8))
        #expect(v.name == PairedViewer.displayName(Self.sent) && v.name.count == 40 && v.keyData == key)
    }

    static func display(_ id: UInt32, _ name: String) -> DisplayDescriptor {
        DisplayDescriptor(id: id, flags: 0, x: 0, y: 0, width: 100, height: 100, pixelWidth: 100, pixelHeight: 100, name: name)
    }

    @Test func displays() throws {
        var d = ViewerDisplays(streamed: 1, selected: 0, list: [Self.display(1, "Main")])
        d.update(streamed: 1, selected: 0, list: [Self.display(1, "Main"), Self.display(2, Self.sent), Self.display(3, "\u{202E}")])
        check(d.name(2), "name")
        #expect(d.name(3) == "Display 3")
        let (toast, memory) = d.changed(to: 2, reason: .selected, requested: 2)
        guard case let .remember(saved) = memory else { Issue.record("not remembered"); return }
        check(saved.name, "saved")
        for s in [toast, d.label(d.list[1]), try #require(d.barLabel)] {
            #expect(!s.unicodeScalars.contains(where: CloudText.isRemoved) && s.count < 200, "\(s)")
        }
    }
}
