import Foundation
import GlideCore
import XCTest

/// Formatted text on the clipboard (PROTOCOL.md §5.1): docs/clipboard-vectors.json, made by tools/glide_clipboard.py.
final class ClipboardTests: XCTestCase {
    private func vectors() throws -> [String: Any] {
        let docs = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../../../../docs/clipboard-vectors.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: docs)) as? [String: Any])
    }

    func testMessages() throws {
        let v = try vectors()
        let hex = { (d: Data) in d.map { String(format: "%02x", $0) }.joined() }
        let formats = ClipboardData.capsText | ClipboardData.capsPNG | ClipboardData.capsFormatted
        XCTAssertEqual(hex(ClientMessage.clipboardTakes(formats: formats).encoded), v["takes"] as? String)
        XCTAssertEqual(hex(HostMessage.clipboardCaps(formats: formats | ClipboardData.capsPrivacy | ClipboardData.capsSwitch, maxBytes: UInt32(ClipboardData.maxBytes)).encoded), v["caps"] as? String)
        let c = ClipboardData(seq: 1, text: "hi", png: Data([0x89]) + Data("PNG".utf8), html: "<b>hi</b>", rtf: Data("{\\rtf1 \\b hi}".utf8))
        XCTAssertEqual(hex(HostMessage.clipboard(c).encoded), v["formatted"] as? String)
        guard case let .clipboard(d) = try HostMessage.decode(HostMessage.clipboard(c).encoded) else { return XCTFail("not a clipboard") }
        XCTAssertEqual(c, d)
    }

    func testCleaning() throws {
        let v = try vectors()
        for kind in ["html", "rtf"] {
            let clean = { (s: String) -> String? in
                if kind == "html" { return ClipboardFormatted.cleanHTML(s) }
                return ClipboardFormatted.cleanRTF(Data(s.unicodeScalars.map { UInt8($0.value) })).map { String(decoding: $0, as: UTF8.self) }
            }
            let cases = try XCTUnwrap(v[kind] as? [[String: Any]])
            XCTAssertGreaterThan(cases.count, 300)
            for c in cases {
                let s = try XCTUnwrap(c["in"] as? String), got = clean(s)
                XCTAssertEqual(got, c["out"] as? String, s)
                if let got { XCTAssertEqual(clean(got), got, "cleaning twice") }
            }
        }
    }

    func testSecretsAndSizes() {
        var c = ClipboardData(seq: 1, text: "hi", html: "<img src=http://x/><b onclick=x>hi</b>", rtf: Data("{\\rtf1 \\b hi}".utf8))
        XCTAssertEqual(c.cleaned.html, "<b>hi</b>")
        c.privacy = .concealed
        XCTAssertFalse(c.cleaned.isFormatted, "never of a secret")
        c.privacy = .ordinary
        c.text = nil
        XCTAssertFalse(c.cleaned.isFormatted, "never without its text")
        let f = FormattedText(text: "0123456789", html: Data("<b>0123456789</b>".utf8), rtf: Data("{\\rtf1 \\b 0123456789}".utf8), png: Data([1, 2, 3]))
        for (max, want) in [(51, [true, true, true]), (50, [true, true, false]), (47, [true, false, false]), (26, [false, false, false])] {
            let m = f.message(seq: 1, maxBytes: max, formats: ClipboardData.capsFormatted) { _ in true }
            XCTAssertEqual([m.html != nil, m.rtf != nil, m.png != nil], want, "\(max)")
        }
    }

    func testManyFontsAreRefused() {
        for font in ["{\\f0 a;}", "\\f0 a;"] {
            let table = { (n: Int) in ClipboardFormatted.cleanRTF(Data("{\\rtf1{\\fonttbl\(String(repeating: font, count: n))}a}".utf8)) }
            XCTAssertNotNil(table(4096))
            XCTAssertNil(table(4097), font)
        }
        let start = Date()
        _ = ClipboardFormatted.cleanRTF(Data(("{\\rtf1" + String(repeating: "{\\fldinst\\bin1 {}", count: 100_000)).utf8))
        XCTAssertLessThan(Date().timeIntervalSince(start), 20)
    }

    func testANewLookOfTheSameTextIsSentOnce() {
        var g = ClipboardEchoGuard()
        XCTAssertTrue(g.shouldSend(hash: 1, marker: 5) && g.shouldSend(hash: 1, look: 7, marker: 6))
        XCTAssertFalse(g.shouldSend(hash: 1, look: 7, marker: 7) || g.shouldSend(hash: 1, marker: 8))
        g.didApply(hash: 2, formatted: true, marker: 9)
        XCTAssertFalse(g.shouldSend(hash: 2, look: 9, marker: 10), "it came from there")
    }
}
