import AppKit
import GameController
import GlideCore
import Testing
@testable import glide_host

// The pen and game controllers in Apple's terms (PROTOCOL.md §3.10, §11). The logic is in glide-selftest.
// Nothing here posts an event.

@Suite struct PenAndPadTests {
    /// What this Mac's host makes of a pen is what this Mac's viewer reads as the same pen.
    @Test func aPenComesOutAsItWentIn() throws {
        var pen = PenState(flags: [.inRange, .touches, .barrel], x: 0.25, y: 0.75, pressure: 40000, tiltX: 30, tiltY: -45, rotation: 90)
        for (type, button) in [(CGEventType.leftMouseDown, UInt8(0)), (.leftMouseDragged, 0), (.rightMouseDown, 1)] {
            let e = try #require(InputInjector.penEvent(pen, type, button, at: CGPoint(x: 50, y: 60), nil).flatMap(NSEvent.init(cgEvent:)))
            #expect(e.subtype == .tabletPoint)
            var back = VideoView.penState(e, touches: true, eraser: false, x: 0.25, y: 0.75)
            #expect(abs(Int(back.pressure) - 40000) < 70)
            back.pressure = 40000
            #expect(back == pen)
        }
        pen = PenState(flags: [.inRange, .eraser], x: 0.25, y: 0.75)
        let e = try #require(InputInjector.penEvent(pen, .mouseMoved, nil, at: .zero, nil).flatMap(NSEvent.init(cgEvent:)))
        #expect(VideoView.penState(e, touches: false, eraser: true, x: 0.25, y: 0.75) == pen)
    }

    @Test func aPenComesNear() throws {
        for (entering, eraser) in [(true, false), (true, true), (false, true)] {
            let e = try #require(InputInjector.proximity(entering: entering, eraser: eraser, at: .zero, nil).flatMap(NSEvent.init(cgEvent:)))
            #expect(e.type == .tabletProximity)
            #expect(e.isEnteringProximity == entering)
            #expect(e.pointingDeviceType == (eraser ? .eraser : .pen))
        }
    }

    @Test func whatAControllerSays() throws {
        let g = try #require(GCController.withExtendedGamepad().extendedGamepad)
        #expect(PadReading.state(g, labels: false).atRest)
        g.buttonA.setValue(1)
        g.buttonX.setValue(1)
        g.dpad.setValueForXAxis(-1, yAxis: 1)
        g.leftThumbstick.setValueForXAxis(1, yAxis: 1)
        g.rightThumbstick.setValueForXAxis(-1, yAxis: -1)
        g.rightTrigger.setValue(1)
        var s = PadState()
        s.buttons = [.south, .west, .left, .up]
        (s.leftX, s.leftY, s.rightX, s.rightY) = (32767, -32768, -32768, 32767)
        s.rightTrigger = 65535
        #expect(PadReading.state(g, labels: false) == s)
        s.buttons = [.east, .north, .left, .up]
        #expect(PadReading.state(g, labels: true) == s)
        #expect(PadReading.kind(g, category: "Switch Pro Controller") == .nintendo)
        #expect(PadReading.kind(g, category: "MFi") == .unknown)
    }

    @Test func theSettingIsKept() throws {
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8)).controllers)
        #expect(try !JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(ViewerConfig(controllers: false))).controllers)
    }
}
