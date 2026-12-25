import XCTest

/// Goes once through the whole app against `tools/mock_host.py` and takes a picture at every stop
/// (.github/workflows/ios.yml). Environment: HOST = the mock host's address, SHOTS = the folder for the pictures,
/// ASKS = one that waits for permission.
final class WalkThrough: XCTestCase {
    private let app = XCUIApplication()
    private var number = 0, failures = 0
    private static let env = ProcessInfo.processInfo.environment

    /// Every stop says what is wrong there; only without a connection there is nothing more to see.
    override func setUp() { continueAfterFailure = true }

    override func record(_ issue: XCTIssue) {
        super.record(issue)
        failures += 1
        guard failures <= 12 else { return }
        MainActor.assumeIsolated {
            shot("failed-\(failures)")
            if failures <= 6 { print("AT FAILURE \(failures): \(app.debugDescription)") }
        }
    }

    /// Something that has to be there for the rest of a step.
    private struct Missing: Error { var what: String }

    /// One part of the walk. What fails in it is written down, and the next part starts from the session again.
    @MainActor
    private func step(_ name: String, _ body: () throws -> Void) {
        print("STEP \(name)")
        do { try body() } catch let e as Missing { XCTFail("\(name): \(e.what) isn't there") } catch { XCTFail("\(name): \(error)") }
    }

    /// Touching something that isn't there would end the whole test.
    @MainActor
    private func tap(_ e: XCUIElement, _ what: String, within seconds: Double = 5) throws {
        guard e.waitForExistence(timeout: seconds) else { throw Missing(what: what) }
        e.firstMatch.tap()
    }

    @MainActor
    private var controls: XCUIElement { app.descendants(matching: .any)["session-controls"].firstMatch }

    /// Back to the plain session, whatever the step before left open.
    @MainActor
    private func session() throws {
        for id in ["got-it", "hide-keys", "close-panel"] {
            let b = app.buttons.matching(identifier: id).firstMatch
            if b.exists { b.tap(); pause(1) }
        }
        guard controls.waitForExistence(timeout: 30) else { throw Missing(what: "the session") }
    }

    @MainActor
    private func panel() throws {
        try session()
        try tap(controls, "the button for the panel")
        guard app.buttons["disconnect"].waitForExistence(timeout: 5) else { throw Missing(what: "the panel") }
        pause(0.5)
    }

    @MainActor
    func testWalkThrough() throws {
        let host = Self.env["HOST"] ?? "127.0.0.1:7520"
        let isPad = UIDevice.current.userInterfaceIdiom == .pad
        XCUIDevice.shared.orientation = isPad ? .landscapeLeft : .portrait
        appearance("light")
        app.launch()
        let address = app.textFields["address"]
        let surface = app.descendants(matching: .any)["surface"].firstMatch

        step("first start") {
            let add = app.buttons["Add a Computer"]
            guard add.waitForExistence(timeout: 30) else { throw Missing(what: "Add a Computer") }
            shot("first-start")
            audit("first start")
            appearance("dark")
            shot("first-start-dark")
            spoken("first start", ["Add a Computer", "Settings"])
        }

        // Add a computer; Glide connects at once. The one that waits to be paired comes first.
        step("add a computer") {
            if isPad { app.typeKey("n", modifierFlags: .command) }
            if !address.waitForExistence(timeout: isPad ? 10 : 1) {
                XCTAssertFalse(isPad, "⌘N adds a computer")
                try tap(app.buttons["Add a Computer"], "Add a Computer")
            }
            guard address.waitForExistence(timeout: 10) else { throw Missing(what: "the form") }
            let nearby = app.buttons["nearby"].firstMatch
            let isNear = nearby.waitForExistence(timeout: 15)
            XCTAssert(isNear, "the computer that announces itself")
            if isNear { XCTAssertLessThan(nearby.frame.minY, address.frame.minY) }
            shot("nearby-dark")
            spoken("add a computer", ["Studio Mac", "Cancel", "Connect"])
            audit("add a computer")
            if isPad, isNear { nearby.tap(); return }
            try tap(app.segmentedControls["system"].buttons["Mac"], "Mac")
            address.tap()
            address.typeText(host)
            try tap(app.textFields["name"], "the name")
            app.textFields["name"].typeText("Studio Mac")
            shot("add-computer-dark")
            try tap(app.navigationBars.buttons["Connect"], "Connect")
        }

        // Six digits. Without a connection there is nothing more to see.
        let code = app.staticTexts["pairing-code"]
        guard code.waitForExistence(timeout: 60) else { return XCTFail("no pairing code") }
        shot("pairing-dark")
        spoken("pairing", ["Codes Match", "Cancel"])
        let match = app.buttons["Codes Match"]
        for _ in 0..<20 where !match.isEnabled { pause(0.5) }
        match.tap()
        guard controls.waitForExistence(timeout: 60) else { return XCTFail("no picture") }

        // What the fingers do: by itself, once.
        step("help") {
            let gotIt = app.buttons["got-it"]
            guard gotIt.waitForExistence(timeout: 15) else { throw Missing(what: "the help") }
            pause(1)
            shot("help-dark")
            spoken("help", ["Got It"])
            gotIt.tap()
            pause(1)
        }

        step("touch") {
            try session()
            shot("session")
            guard surface.exists else { throw Missing(what: "the picture") }
            @MainActor func at(_ x: Double, _ y: Double) -> XCUICoordinate { surface.coordinate(withNormalizedOffset: CGVector(dx: x, dy: y)) }
            at(0.5, 0.5).tap()
            // A drag across: on an upright iPhone the picture follows the pointer.
            at(0.75, 0.5).press(forDuration: 0.05, thenDragTo: at(0.3, 0.45))
            pause(1)
            shot("moved")
            // Held, then lifted: a right-click.
            at(0.6, 0.6).press(forDuration: 1.2)
        }

        step("zoom") {
            try session()
            let zoom = app.buttons["zoom"]
            if isPad {
                XCTAssertFalse(zoom.exists, "an iPad starts with the whole picture")
                // Not at the edges, where the Glide button is.
                surface.pinch(withScale: 2, velocity: 2)
                pause(1)
                shot("zoomed")
            }
            guard zoom.waitForExistence(timeout: 5) else { throw Missing(what: "the button for the whole picture") }
            XCTAssertEqual(zoom.label, "Whole Picture")
            zoom.tap()
            pause(1)
            shot("whole-picture")
            if !isPad {
                XCTAssertEqual(zoom.label, "Zoom In")
                zoom.tap()
                pause(1)
                XCTAssertEqual(zoom.label, "Whole Picture")
            }
        }

        step("panel") {
            try panel()
            shot("panel-dark")
            spoken("panel", ["Close controls", "Keyboard", "Touch Help", "Disconnect"])
            XCTAssertGreaterThan(app.buttons.matching(identifier: "display").count, 1, "the displays")
            audit("panel")
            appearance("light")
            shot("panel-light")
        }

        step("keyboard") {
            try panel()
            try tap(app.buttons["Keyboard"], "Keyboard")
            let escape = app.buttons["Escape"]
            guard escape.waitForExistence(timeout: 10) else { throw Missing(what: "the row of keys") }
            pause(1)
            shot("keyboard")
            escape.tap()
            for k in ["g", "o"] where app.keys[k].exists { app.keys[k].tap() }
            shot("keyboard-typed")
            spoken("keyboard", ["Escape", "Tab", "Control", "Command", "Left", "Function keys", "Hide keyboard"])
            try tap(app.buttons["hide-keys"], "Hide keyboard")
        }

        // Shortcuts belong to the other computer, also those that this app has itself.
        if isPad {
            step("shortcuts") {
                try session()
                for k in ["n", "w", ","] { app.typeKey(k, modifierFlags: .command) }
                pause(1)
                XCTAssert(controls.exists, "the session is still there")
                shot("after-shortcuts")
            }
        }

        // It locks itself (the mock host does so after a Q), and takes the password from here.
        step("locked") {
            appearance("dark")
            try panel()
            // On an iPhone it is further down, and there only once it is in sight.
            let lock = app.buttons["Lock screen"].firstMatch
            for _ in 0..<5 where !(lock.exists && lock.isHittable) { app.swipeUp(velocity: .slow) }
            try tap(lock, "Lock screen")
            let unlock = app.buttons["Keyboard"]
            guard unlock.waitForExistence(timeout: 10) else { throw Missing(what: "the offer of the keyboard") }
            pause(1)
            shot("locked-dark")
            unlock.tap()
            guard app.buttons["Escape"].waitForExistence(timeout: 10) else { throw Missing(what: "the row of keys") }
            pause(1)
            shot("locked-keyboard")
            for k in ["Return", "return"] where app.keyboards.buttons[k].exists { app.keyboards.buttons[k].firstMatch.tap(); break }
            try tap(app.buttons["hide-keys"], "Hide keyboard")
        }

        // The other way round.
        step("turned") {
            appearance("light")
            try session()
            XCUIDevice.shared.orientation = isPad ? .portrait : .landscapeLeft
            pause(2)
            shot("turned")
            if !isPad { XCTAssertFalse(app.buttons["zoom"].exists, "turned, an iPhone shows everything") }
        }

        // Away and back: the session goes on.
        step("away and back") {
            XCUIDevice.shared.press(.home)
            pause(12)
            app.activate()
            guard controls.waitForExistence(timeout: 30) else { throw Missing(what: "the session") }
            pause(1)
            shot("back-again")
        }
        XCUIDevice.shared.orientation = isPad ? .landscapeLeft : .portrait
        pause(1)

        step("list") {
            try panel()
            app.buttons["disconnect"].tap()
            guard app.staticTexts["Studio Mac"].waitForExistence(timeout: 15) else { throw Missing(what: "the computer in the list") }
            pause(1)
            shot("list")
            audit("list")
            spoken("list", ["Settings", "Add a Computer", "More for Studio Mac"])
        }

        step("settings") {
            try tap(app.buttons["Settings"], "Settings")
            pause(1)
            shot("settings")
            try tap(app.buttons["Done"], "Done")
            pause(1)
        }

        // A computer that doesn't answer.
        step("no answer") {
            try tap(app.buttons["Add a Computer"], "Add a Computer")
            guard address.waitForExistence(timeout: 10) else { throw Missing(what: "the form") }
            address.tap()
            address.typeText("127.0.0.1:9")
            try tap(app.navigationBars.buttons["Connect"], "Connect")
            guard app.buttons["Reconnect Now"].waitForExistence(timeout: 15) else { throw Missing(what: "Reconnect Now") }
            shot("no-answer")
            _ = app.buttons["Reconnect Now"].waitForExistence(timeout: 15)
            spoken("no answer", ["Reconnect Now", "Back to Computers"])
        }

        // A Linux desktop that asks somebody there first, and takes only keys (ASKS: a mock host like that).
        step("asks there") {
            guard let asks = Self.env["ASKS"] else { return }
            appearance("dark")
            try tap(app.buttons["Back to Computers"], "Back to Computers")
            try tap(app.buttons["Add a Computer"], "Add a Computer")
            guard address.waitForExistence(timeout: 10) else { throw Missing(what: "the form") }
            try tap(app.segmentedControls["system"].buttons["Linux"], "Linux")
            address.tap()
            address.typeText(asks)
            try tap(app.navigationBars.buttons["Connect"], "Connect")
            let accepted = app.buttons["The Code Was Accepted"]
            guard accepted.waitForExistence(timeout: 30) else { throw Missing(what: "the code") }
            shot("pairing-linux-dark")
            for _ in 0..<20 where !accepted.isEnabled { pause(0.5) }
            accepted.tap()
            let waits = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'allow this'")).firstMatch
            guard waits.waitForExistence(timeout: 20) else { throw Missing(what: "that somebody there may have to allow it") }
            shot("asks-there-dark")
            for _ in 0..<60 where waits.exists { pause(0.5) }
            XCTAssertFalse(waits.exists, "the picture came")
            try panel()
            try tap(app.buttons["Keyboard"], "Keyboard")
            guard app.keys["g"].waitForExistence(timeout: 10) else { throw Missing(what: "the letter g") }
            app.keys["g"].tap()
            let us = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'US keyboard'")).firstMatch
            XCTAssert(us.waitForExistence(timeout: 3), "letters may be wrong there")
            shot("us-letters-dark")
        }
    }

    /// The smallest iPhone with the largest text (ios/walk.sh sets it): everything can be read and reached.
    @MainActor
    func testLargestText() throws {
        app.launch()
        let add = app.buttons["Add a Computer"]
        XCTAssert(add.waitForExistence(timeout: 30))
        shot("large-first-start")
        reach(add)
        add.tap()
        let address = app.textFields["address"]
        reach(address)
        shot("large-form")
        address.tap()
        XCTAssert(app.keyboards.firstMatch.waitForExistence(timeout: 10))
        pause(1)
        shot("large-form-keyboard")
        XCTAssert(address.isHittable, "the field is above the keyboard")
        let how = app.staticTexts["first-time"], keyboard = app.keyboards.firstMatch.frame.minY
        print("LARGE how to pair: \(how.frame), keyboard from \(keyboard)")
        XCTAssert(how.exists && how.frame.maxY > 60 && how.frame.minY < keyboard, "how to pair is in sight")
        address.typeText(Self.env["HOST"] ?? "127.0.0.1:7520")
        app.navigationBars.buttons["Connect"].tap()
        let match = app.buttons["Codes Match"]
        guard match.waitForExistence(timeout: 30) else { return XCTFail("no pairing code") }
        shot("large-pairing")
        pause(1.5)
        reach(match)
        match.tap()
        let gotIt = app.buttons["got-it"]
        guard gotIt.waitForExistence(timeout: 30) else { return XCTFail("no picture") }
        pause(1)
        shot("large-help")
        XCTAssert(app.staticTexts["Touch"].isHittable, "the help starts at its top")
        reach(gotIt)
        gotIt.tap()
        app.descendants(matching: .any)["session-controls"].firstMatch.tap()
        let end = app.buttons["disconnect"]
        XCTAssert(end.waitForExistence(timeout: 5))
        shot("large-panel")
        reach(end)
        end.tap()
    }

    /// Scrolls until `e` can be touched.
    @MainActor
    private func reach(_ e: XCUIElement) {
        for _ in 0..<10 where !(e.exists && e.isHittable) { app.swipeUp(velocity: .slow) }
        XCTAssert(e.exists && e.isHittable, "\(e) can't be reached")
    }

    /// What VoiceOver would say: the buttons in `want` are there by these names, and no button is without words.
    @MainActor
    private func spoken(_ place: String, _ want: [String]) {
        guard let root = try? app.snapshot() else { return XCTFail("\(place): no snapshot") }
        var names: [String] = [], silent: [String] = []
        func look(_ e: XCUIElementSnapshot, named: Bool) {
            if e.elementType == .keyboard { return }  // the system's
            if e.elementType == .button, e.frame.width > 1, e.frame.height > 1 {
                names.append(e.label)
                // An image without a label is spoken by the name of its file.
                // The system builds a menu's button from two; the outer one has the words.
                if !named, e.label.isEmpty || (e.label.contains(".") && !e.label.contains(" ")) { silent.append("\(e.label) \(e.identifier) \(e.frame)") }
            }
            let isNamed = named || (e.elementType == .button && !e.label.isEmpty)
            e.children.forEach { look($0, named: isNamed) }
        }
        look(root, named: false)
        for w in want where !names.contains(where: { $0 == w || $0.hasPrefix(w + ",") }) { XCTFail("\(place): no button “\(w)” in \(names)") }
        XCTAssert(silent.isEmpty, "\(place): buttons without words: \(silent)")
    }

    private func pause(_ seconds: Double) { RunLoop.current.run(until: Date().addingTimeInterval(seconds)) }

    /// Light or dark: ios/walk.sh reads the file and tells the simulator.
    private func appearance(_ name: String) {
        guard let dir = Self.env["SHOTS"] else { return }
        let file = dir + "/../appearance"
        try? name.write(toFile: file, atomically: true, encoding: .utf8)
        // It is gone when the simulator has switched.
        for _ in 0..<60 where FileManager.default.fileExists(atPath: file) { pause(0.5) }
        pause(2)
    }

    @MainActor
    private func shot(_ name: String) {
        number += 1
        pause(0.8)
        // Drawn again, so that a picture of a turned device is upright.
        let image = XCUIScreen.main.screenshot().image
        let format = UIGraphicsImageRendererFormat()
        format.scale = image.scale
        let png = UIGraphicsImageRenderer(size: image.size, format: format).pngData { _ in image.draw(at: .zero) }
        guard let dir = Self.env["SHOTS"] else { return }
        let device = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
        do { try png.write(to: URL(fileURLWithPath: dir).appendingPathComponent(String(format: "%@-%02d-%@.png", device, number, name))) } catch { print("shot \(name): \(error)") }
    }

    /// What Apple's check finds goes to the log; it doesn't stop the test.
    @MainActor
    private func audit(_ place: String) {
        var found = 0
        do {
            try app.performAccessibilityAudit { issue in
                found += 1
                print("AUDIT \(place): \(issue.compactDescription) \(issue.element?.label ?? "")")
                return true
            }
            print("AUDIT \(place): \(found) found")
        } catch { print("AUDIT \(place) didn't run: \(error)") }
    }
}
