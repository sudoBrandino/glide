import XCTest

/// Goes once through the whole app against `tools/mock_host.py` and takes a picture at every stop
/// (.github/workflows/ios.yml). Environment: HOST = the mock host's address, SHOTS = the folder for the pictures,
/// ASKS = one that waits for permission, WINDOWS = one more, a Windows PC.
final class WalkThrough: XCTestCase {
    private let app = XCUIApplication()
    private var number = 0, failures = 0
    private var takingShot = false
    private static let env = ProcessInfo.processInfo.environment

    /// Every stop says what is wrong there; only without a connection there is nothing more to see.
    override func setUp() { continueAfterFailure = true }

    override func record(_ issue: XCTIssue) {
        super.record(issue)
        failures += 1
        guard failures <= 12 else { return }
        MainActor.assumeIsolated {
            if !takingShot { shot("failed-\(failures)") }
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

    /// Taps what opens the sheet for an address. A tap was lost once on a busy simulator: then a second one, and the log says so.
    @MainActor
    private func openSheet(_ button: XCUIElement, _ what: String) throws {
        let address = app.textFields["address"]
        try tap(button, what)
        if address.waitForExistence(timeout: 5) { return }
        print("SECOND TAP NEEDED: \(what) opened nothing within 5 s")
        if button.isHittable { button.tap() }
        guard address.waitForExistence(timeout: 10) else { throw Missing(what: "the sheet") }
    }

    @MainActor
    private var controls: XCUIElement { app.descendants(matching: .any)["session-controls"].firstMatch }

    /// Back to the plain session, whatever the step before left open.
    @MainActor
    private func session() throws {
        for id in ["close", "hide-keys"] {
            let b = app.buttons.matching(identifier: id).firstMatch
            if b.exists { b.tap(); pause(1) }
        }
        // A touch on the picture puts the bar away.
        // The first one closes only the menu, if one is open.
        for _ in 0..<3 where !controls.exists && app.buttons["disconnect"].exists { app.descendants(matching: .any)["surface"].firstMatch.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.2)).tap(); pause(1) }
        guard controls.waitForExistence(timeout: 30) else { throw Missing(what: "the session") }
    }

    @MainActor
    private func bar(allowRetry: Bool = true) throws {
        try session()
        try tap(controls, "the handle")
        let leave = app.buttons["disconnect"]
        if !leave.waitForExistence(timeout: 5) {
            // A busy simulator can lose a tap. Only retry on the same plain session, never on the bar itself.
            guard allowRetry, controls.exists, controls.isHittable, !app.keyboards.firstMatch.exists,
                  !app.alerts.firstMatch.exists, !leave.exists else { throw Missing(what: "the bar") }
            print("SECOND TAP NEEDED: the session handle opened nothing within 5 s")
            controls.tap()
            guard leave.waitForExistence(timeout: 5) else { throw Missing(what: "the bar") }
        }
        pause(0.5)
    }

    /// Out of the session, to the list.
    @MainActor
    private func leave() throws {
        try bar()
        try tap(app.buttons["disconnect"], "Leave")
        guard app.buttons["computer"].firstMatch.waitForExistence(timeout: 15) else { throw Missing(what: "the list") }
    }

    /// Opens the bar's menu, and chooses `item` in it.
    @MainActor
    private func more(_ item: String? = nil) throws {
        try bar()
        try tap(app.buttons["More"], "More")
        let gestures = app.buttons["Gestures"]
        // With the largest text it is several screens long, and has only the entries that can be seen.
        if !gestures.waitForExistence(timeout: 3) { for _ in 0..<8 where !gestures.exists { menu.swipeUp(velocity: .slow) } }
        guard gestures.exists else { throw Missing(what: "the menu") }
        XCTAssertFalse(app.keyboards.firstMatch.exists, "no keyboard with the menu")
        pause(0.5)
        guard let item else { return }
        for _ in 0..<8 where !app.buttons[item].exists { menu.swipeDown(velocity: .slow) }
        try choose(item)
    }

    /// An entry of the open menu; one that has just unfolded can be below the edge.
    @MainActor
    private func choose(_ item: String) throws {
        let e = app.buttons[item]
        _ = e.waitForExistence(timeout: 2)
        for _ in 0..<8 where !(e.exists && e.isHittable) { menu.swipeUp(velocity: .slow) }
        try tap(e, item)
    }

    /// The menu that is open, or the list in the sheet.
    @MainActor
    private var menu: XCUIElement { app.collectionViews.firstMatch }

    /// Scrolls to `last`. It has to stay there while the session goes on and changes, and be the one that a tap finds.
    @MainActor
    private func stays(_ last: XCUIElement, in list: XCUIElement, _ what: String, scrollToEnd: Bool = true) {
        let fits = last.exists && last.isHittable
        for _ in 0..<8 where !(last.exists && last.isHittable) { list.swipeUp(velocity: .slow); pause(0.5) }
        guard last.exists, last.isHittable else { return XCTFail("\(what): the end can't be reached") }
        // As far as it goes. Where all of a menu is in sight, a finger that moves over it chooses.
        if !fits && scrollToEnd { list.swipeUp(velocity: .slow) }
        pause(1)
        guard last.exists, last.isHittable else { return XCTFail("\(what): the last entry disappeared after scrolling") }
        let at = last.frame.minY
        for s in 1...5 {
            pause(1)
            guard last.exists, last.isHittable, abs(last.frame.minY - at) < 2 else { return XCTFail("\(what): it moved by itself after \(s) s") }
        }
        print("STAYS \(what)\(fits ? ", without scrolling" : "")")
    }

    @MainActor
    private var lastGesture: XCUIElement { app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'Tap with three fingers'")).firstMatch }

    /// Whatever is scrolled to its end stays there. With the numbers on, the session changes every second.
    @MainActor
    private func scrolledStays(_ isPad: Bool, _ what: String) throws {
        let connection = app.buttons["Connection"]
        XCUIDevice.shared.orientation = .landscapeLeft
        pause(2)
        try more()
        stays(connection, in: menu, "\(what), the menu on its side")
        shot("menu-end")
        connection.tap()
        try choose("Refresh the picture")
        pause(1)
        try more("Send keys")
        pause(1)
        stays(app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Lock screen'")).firstMatch, in: menu, "\(what), the shortcuts")
        shot("shortcuts-end")
        try session()
        try more("Gestures")
        pause(1)
        stays(lastGesture, in: menu, "\(what), the gestures")
        try tap(app.buttons["close"], "Close")
        pause(1)
        XCUIDevice.shared.orientation = isPad ? .landscapeLeft : .portrait
        pause(2)
    }

    @MainActor
    private func toggleNumbers() throws {
        try more("Connection")
        try choose("Show the numbers")
        pause(2)
        try session()
    }

    /// The mock host stands still, or goes on (ios/walk.sh does it).
    private func mockHost(_ signal: String) {
        guard let dir = Self.env["SHOTS"] else { return }
        let file = dir + "/../host-signal"
        try? signal.write(toFile: file, atomically: true, encoding: .utf8)
        for _ in 0..<20 where FileManager.default.fileExists(atPath: file) { pause(0.5) }
    }

    @MainActor
    func testWalkThrough() throws {
        let host = Self.env["HOST"] ?? "127.0.0.1:7520"
        let isPad = UIDevice.current.userInterfaceIdiom == .pad
        XCUIDevice.shared.orientation = isPad ? .landscapeLeft : .portrait
        try appearance("light")
        app.launchArguments.append("-holdKeyboardNotice")
        app.launch()
        let address = app.textFields["address"]
        let surface = app.descendants(matching: .any)["surface"].firstMatch

        // The one that waits to be paired shows up by itself.
        // Only the mock host: a real computer in the same network isn't touched.
        let nearby = app.buttons.matching(identifier: "nearby").matching(NSPredicate(format: "label CONTAINS %@", "Studio Mac")).firstMatch, type = app.buttons["Type its address"]
        step("pairing help") {
            guard type.waitForExistence(timeout: 30) else { throw Missing(what: "Type its address") }
            shot("first-start")
            // The first search inserts Search again above the help links. If the layout
            // changes between XCTest finding Windows and tapping it, the tap misses.
            if app.staticTexts["Looking nearby…"].exists {
                guard app.buttons["Search again"].waitForExistence(timeout: 15) else {
                    throw Missing(what: "the end of the initial search")
                }
            }
            try tap(app.buttons["Windows"], "how to pair on Windows")
            let close = app.buttons["close"]
            guard close.waitForExistence(timeout: 10) else { throw Missing(what: "Close in Windows help") }
            shot("how-to-pair")
            close.tap()
        }
        // Still exercise discovery and pairing if the help check reported a failure.
        step("first start") {
            mockHost("ANNOUNCE")
            XCTAssert(nearby.waitForExistence(timeout: 30), "the computer that announces itself")
            XCTAssert(app.buttons["Windows"].exists, "setup help stays available when another computer appears")
            shot("first-start-found")
            audit("first start")
            try appearance("dark")
            shot("first-start-dark")
            spoken("first start", ["Pair with Studio Mac", "Type its address", "Settings"])
        }

        // On an iPhone by its address, on an iPad by a tap.
        step("add a computer") {
            if isPad { app.typeKey("n", modifierFlags: .command) }
            if !address.waitForExistence(timeout: isPad ? 10 : 1) {
                XCTAssertFalse(isPad, "⌘N adds a computer")
                try openSheet(type, "Type its address")
            }
            pause(1)
            shot("add-dark")
            spoken("add a computer", ["Pair with Studio Mac", "Close", "Connect"])
            XCTAssertEqual(address.label, "Computer address")
            audit("add a computer")
            if isPad {
                // The start page behind the sheet also has a Studio Mac button.
                // Find the one beside the address field, even on a slow accessibility snapshot.
                let sheet = app.scrollViews.containing(.textField, identifier: "address").firstMatch
                let near = sheet.buttons.matching(identifier: "nearby")
                    .matching(NSPredicate(format: "label == %@", "Pair with Studio Mac")).firstMatch
                try tap(near, "the computer nearby in Add a Computer", within: 15)
                return
            }
            address.tap()
            address.typeText("x:0")
            XCTAssert(app.staticTexts["address-issue"].waitForExistence(timeout: 3))
            let connect = app.navigationBars.buttons["Connect"]
            XCTAssert(connect.wait(for: \.isEnabled, toEqual: false, timeout: 3))
            address.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 3))
            address.typeText(host)
            // The address has an error until its port is typed. Give the screen time to follow the last digit.
            XCTAssert(app.staticTexts["address-issue"].waitForNonExistence(timeout: 3))
            XCTAssert(connect.wait(for: \.isEnabled, toEqual: true, timeout: 3))
            shot("add-address-dark")
            try tap(connect, "Connect")
        }

        // Six digits. Without a connection there is nothing more to see.
        let code = app.staticTexts["pairing-code"]
        guard code.waitForExistence(timeout: 60) else { return XCTFail("no pairing code") }
        shot("pairing-dark")
        checkPairingCode(code)
        spoken("pairing", [isPad ? "Yes, the same" : "Yes, they match", "No"])
        let match = app.buttons["pairing-yes"]
        for _ in 0..<20 where !match.isEnabled { pause(0.5) }
        match.tap()
        // The first time the bar is open for four seconds, and slides into its handle. On a busy simulator
        // it can be gone before anybody looks.
        let inSession = app.descendants(matching: .any).matching(NSPredicate(format: "identifier IN %@", ["disconnect", "session-controls"])).firstMatch
        guard inSession.waitForExistence(timeout: 60) else { return XCTFail("no picture") }
        shot("first-session")
        guard controls.waitForExistence(timeout: 15) else { return XCTFail("the bar stays") }

        step("touch") {
            try session()
            shot("session")
            guard surface.exists else { throw Missing(what: "the picture") }
            XCTAssertEqual(surface.label, "Screen of Studio Mac")
            XCTAssertFalse((surface.value as? String ?? "").isEmpty, "the current touch mode")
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
            if isPad {
                // Not at the edges, where the handle is.
                surface.pinch(withScale: 2, velocity: 2)
                pause(1)
                shot("zoomed")
            }
            try more("Whole picture")
            pause(1)
            shot("whole-picture")
            if !isPad { try more("Zoom in") }
        }

        if isPad {
            step("match iPad") {
                try more("Match iPad")
                let resize = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Resize this Mac display'")).firstMatch
                try tap(resize, "Resize this Mac display")
                let confirm = app.buttons["Match iPad and remember"]
                guard confirm.waitForExistence(timeout: 5) else { throw Missing(what: "the resize warning") }
                shot("match-ipad-confirm")
                confirm.tap()
                XCTAssertTrue(app.staticTexts["Mac display matched to this window."].waitForExistence(timeout: 8))
                try more("Match iPad")
                shot("match-ipad")
                let whole = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Fit whole desktop'")).firstMatch
                try tap(whole, "Fit whole desktop")
            }
        }

        step("bar") {
            try bar(allowRetry: false) // This step checks that one tap opens it.
            shot("bar")
            spoken("bar", ["Keyboard", "Copy from Studio Mac", "Displays", "More", "Leave Studio Mac"])
            audit("bar")
            // This host has no selection. Copy gives up and the bar is ready to try again.
            let copy = app.buttons["Copy from Studio Mac"]
            try tap(copy, "Copy from Studio Mac")
            XCTAssertTrue(app.staticTexts["Copying…"].waitForExistence(timeout: 3))
            XCTAssertFalse(copy.isEnabled)
            XCTAssertTrue(app.staticTexts["Nothing was copied. Select something there first."].waitForExistence(timeout: 8))
            XCTAssertTrue(copy.isEnabled)
            // A long press says the name.
            app.buttons["Keyboard"].firstMatch.press(forDuration: 1)
            XCTAssertFalse(app.buttons["Escape"].exists, "a long press doesn't press it")
            try tap(app.buttons["Displays"], "Displays")
            pause(1)
            shot("displays")
            surface.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.1)).tap()
            pause(1)
            try more()
            shot("more")
            try tap(app.buttons["Gestures"], "Gestures")
            pause(1)
            shot("gestures")
            spoken("gestures", ["Close"])
            try tap(app.buttons["close"], "Close")
            pause(1)
        }

        // Pulled along the edge and across: it keeps to the nearer side.
        step("handle") {
            try appearance("light")
            try session()
            let left = controls.frame.midX < app.frame.midX
            controls.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: left ? 0.03 : 0.97, dy: 0.995)))
            pause(2)
            XCTAssertGreaterThan(controls.frame.midY, app.frame.height * 0.8, "it stays at the bottom")
            controls.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: left ? 0.35 : 0.65, dy: 0.3)))
            pause(1)
            // Straight inward opens it; here the way was up and inward, so it moved.
            if !controls.exists { shot("pulled"); try session() } else { XCTAssertLessThan(controls.frame.midY, app.frame.midY) }
            shot("handle-moved")
        }

        if Self.env["FILE_FIXTURES"] == "1" {
            step("files") { try checkFileSearch(in: app, open: { try more("Files"); try choose($0) }, shot: shot) }
        }

        step("menus stay") {
            try toggleNumbers()
            shot("numbers")
            try scrolledStays(isPad, "with changes")
            try toggleNumbers()
        }

        step("keyboard") {
            try bar()
            try tap(app.buttons["Keyboard"], "Keyboard")
            let escape = app.buttons["Escape"]
            guard escape.waitForExistence(timeout: 10) else { throw Missing(what: "the row of keys") }
            pause(1)
            shot("keyboard")
            checkTarget(escape)
            checkTarget(app.buttons["hide-keys"])
            escape.tap()
            for k in ["g", "o"] where app.keys[k].exists { app.keys[k].tap() }
            shot("keyboard-typed")
            spoken("keyboard", ["Escape", "Tab", "Control", "Command", isPad ? "Left" : "Arrow keys", "Function keys", "Hide keyboard"])
            // Held, a modifier shows what goes with it. A second tap locks it, a third lets go.
            let command = app.buttons["Command"]
            command.tap()
            XCTAssert(app.buttons["Switch apps"].waitForExistence(timeout: 3), "the shortcuts for ⌘")
            XCTAssertEqual(command.value as? String, "Held for the next key")
            pause(1)
            shot("keyboard-command")
            command.tap()
            XCTAssertEqual(command.value as? String, "Locked")
            command.tap()
            XCTAssertEqual(command.value as? String, "Off")
            XCTAssertFalse(app.buttons["Switch apps"].exists)
            if !isPad {
                try tap(app.buttons["Arrow keys"], "Arrow keys")
                try tap(app.buttons["Left"], "Left")
                shot("keyboard-arrows")
                XCTAssert(app.buttons["hide-keys"].isHittable)
                try tap(app.buttons["Back to the other keys"], "Back to the other keys")
            }
            try checkKeyboardFavorites(in: app, shot: shot)
            try tap(app.buttons["Option"], "Option")
            try tap(app.buttons["Next word"], "Next word")
            XCTAssertFalse(app.buttons["Next word"].exists)
            command.tap()
            command.tap()
            try tap(app.buttons["Function keys"], "Function keys")
            XCTAssert(app.buttons["F1"].waitForExistence(timeout: 3))
            try tap(app.buttons["hide-keys"], "Hide keyboard from the function keys")
            try bar()
            try tap(app.buttons["Keyboard"], "Keyboard")
            XCTAssert(escape.waitForExistence(timeout: 5))
            XCTAssertFalse(app.buttons["Switch apps"].exists, "closing the keyboard releases locked modifiers")
            try tap(app.buttons["hide-keys"], "Hide keyboard")
            XCTAssertTrue(app.keyboards.firstMatch.waitForNonExistence(timeout: 5), "the keyboard closes")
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
            try appearance("dark")
            try more("Send keys")
            let lock = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Lock screen'")).firstMatch
            guard lock.waitForExistence(timeout: 5) else { throw Missing(what: "Lock screen") }
            for _ in 0..<5 where !lock.isHittable { app.swipeUp(velocity: .slow) }
            lock.tap()
            let unlock = app.buttons["Type the password"]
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
            try appearance("light")
            try session()
            XCUIDevice.shared.orientation = isPad ? .portrait : .landscapeLeft
            pause(2)
            shot("turned")
            try bar()
            shot("turned-bar")
        }

        // Away and back: the session goes on.
        step("away and back") {
            XCUIDevice.shared.press(.home)
            pause(12)
            app.activate()
            pause(2)
            try session()
            pause(1)
            shot("back-again")
        }
        XCUIDevice.shared.orientation = isPad ? .landscapeLeft : .portrait
        pause(1)

        // The other computer falls silent, and comes back.
        step("lost") {
            try session()
            mockHost("STOP")
            defer { mockHost("CONT") }
            guard app.buttons["try-now"].waitForExistence(timeout: 20) else { throw Missing(what: "that the connection is lost") }
            pause(1)
            shot("lost")
            spoken("lost", ["Try now", "More help", "Back to Computers"])
            audit("lost")
            try tap(app.buttons["More help"], "More help")
            pause(1)
            shot("lost-help")
            try tap(app.buttons["close"], "Close")
            mockHost("CONT")
            guard controls.waitForExistence(timeout: 40) else { throw Missing(what: "the session again") }
        }

        let computer = app.buttons["computer"].firstMatch
        step("list") {
            try session()
            // On an iPad by pinching the whole picture small.
            if isPad {
                surface.pinch(withScale: 0.3, velocity: -2)
                XCTAssert(computer.waitForExistence(timeout: 10), "pinching leaves")
            }
            if !computer.exists {
                try bar()
                app.buttons["disconnect"].tap()
            }
            guard computer.waitForExistence(timeout: 15) else { throw Missing(what: "the computer in the list") }
            XCTAssertEqual(computer.label, "Studio Mac", "it has the name it gave itself")
            pause(2)
            shot("list-one")
            audit("list")
            spoken("list", ["Studio Mac", "Details of Studio Mac", "Settings", "Add a Computer"])
        }

        // Nothing of another computer's screen is in the app switcher.
        step("app switcher") {
            let home = XCUIApplication(bundleIdentifier: "com.apple.springboard")
            XCUIDevice.shared.press(.home)
            pause(3)
            home.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.999)).press(forDuration: 0.1, thenDragTo: home.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55)), withVelocity: .slow, thenHoldForDuration: 1.5)
            pause(2)
            shot("app-switcher")
            app.activate()
            pause(2)
        }

        step("details") {
            try tap(app.buttons["Details of Studio Mac"], "the details")
            pause(1)
            shot("details")
            spoken("details", ["Close", "Save"])
            // Further down, where the form may not have made them yet.
            reach(app.buttons["Remove…"])
            shot("details-end")
            spoken("details", ["Close", "Unpair…", "Remove…"])
            try tap(app.buttons["close"], "Close")
            pause(1)
        }

        step("settings") {
            try tap(app.buttons["Settings"], "Settings")
            pause(1)
            shot("settings")
            let mute = app.switches["start-muted"].firstMatch
            guard mute.waitForExistence(timeout: 5), mute.isHittable else { throw Missing(what: "Start muted") }
            let original = try XCTUnwrap(mute.value as? String)
            let changed = original == "1" ? "0" : "1"
            @MainActor func toggleMute(to value: String) throws {
                // SwiftUI can expose the whole form row as the switch. Hit the
                // trailing control even when the middle of that row is blank.
                let inset = min(mute.frame.width / 2, 32)
                mute.coordinate(withNormalizedOffset: CGVector(dx: 1, dy: 0.5))
                    .withOffset(CGVector(dx: -inset, dy: 0)).tap()
                let updated = XCTNSPredicateExpectation(predicate: NSPredicate(format: "value == %@", value), object: mute)
                guard XCTWaiter.wait(for: [updated], timeout: 5) == .completed else {
                    throw Missing(what: "Start muted changing to \(value)")
                }
            }
            try toggleMute(to: changed)
            try tap(app.buttons["close"], "Close")
            guard mute.waitForNonExistence(timeout: 5) else { throw Missing(what: "Settings dismissal") }
            try tap(app.buttons["Settings"], "Settings")
            guard mute.waitForExistence(timeout: 5) else { throw Missing(what: "Start muted") }
            XCTAssertEqual(mute.value as? String, changed)
            if mute.value as? String != original { try toggleMute(to: original) }
            let swap = app.switches["swap-command-control"].firstMatch
            for _ in 0..<4 where !swap.exists { menu.swipeUp(velocity: .slow) }
            XCTAssertEqual(swap.label, "Swap Command and Control for PCs")
            let away = app.switches["from-anywhere"].firstMatch
            for _ in 0..<4 where !(away.exists && away.isHittable) { menu.swipeUp(velocity: .slow) }
            XCTAssertTrue(away.exists && away.isHittable)
            pause(1)
            shot("settings-from-anywhere")
            try tap(app.buttons["close"], "Close")
            pause(1)
        }

        // A computer that isn't there.
        step("no answer") {
            try openSheet(app.buttons["Add a Computer"], "Add a Computer")
            address.tap()
            address.typeText("127.0.0.1:9")
            try tap(app.navigationBars.buttons["Connect"], "Connect")
            guard app.buttons["try-now"].waitForExistence(timeout: 15) else { throw Missing(what: "Try now") }
            shot("no-answer")
            spoken("no answer", ["Try now", "More help", "Back to Computers"])
            try tap(app.buttons["Back to Computers"], "Back to Computers")
            pause(1)
            shot("list-two")
            let tile = app.buttons.matching(NSPredicate(format: "label == '127.0.0.1'")).firstMatch
            tile.press(forDuration: 1.2)
            if !app.buttons["Remove…"].waitForExistence(timeout: 3) {
                // The menu may not come while the simulator is very busy, but then nothing else happens either.
                XCTAssertFalse(app.buttons["Back to Computers"].exists, "a long press doesn't connect")
                print("SECOND PRESS NEEDED: a long press on a computer opened no menu")
                if app.buttons["Back to Computers"].exists { try tap(app.buttons["Back to Computers"], "Back to Computers"); pause(1) }
                tile.press(forDuration: 2.5)
            }
            pause(1)
            shot("list-menu")
            try tap(app.buttons["Remove…"], "Remove…")
            pause(1)
            shot("remove")
            try tap(app.buttons["Remove"], "Remove")
            pause(1)
            XCTAssertFalse(app.buttons["Details of 127.0.0.1"].exists)
        }

        // A Linux desktop that asks somebody there first, and takes only keys (ASKS: a mock host like that).
        step("asks there") {
            guard let asks = Self.env["ASKS"] else { return }
            try appearance("dark")
            try openSheet(app.buttons["Add a Computer"], "Add a Computer")
            address.tap()
            address.typeText(asks)
            try tap(app.navigationBars.buttons["Connect"], "Connect")
            // By the port it is known to be a Linux computer; with another port it isn't yet, and the page says both.
            let accepted = app.buttons["pairing-yes"]
            guard accepted.waitForExistence(timeout: 30) else { throw Missing(what: "the code") }
            XCTAssert(app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Type these digits on'")).firstMatch.exists, "the digits are typed there")
            shot("pairing-linux-dark")
            for _ in 0..<20 where !accepted.isEnabled { pause(0.5) }
            accepted.tap()
            let waits = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'allow this'")).firstMatch
            guard waits.waitForExistence(timeout: 20) else { throw Missing(what: "that somebody there may have to allow it") }
            shot("asks-there-dark")
            for _ in 0..<60 where waits.exists { pause(0.5) }
            XCTAssertFalse(waits.exists, "the picture came")
            try bar()
            try tap(app.buttons["Keyboard"], "Keyboard")
            guard app.keys["g"].waitForExistence(timeout: 10) else { throw Missing(what: "the letter g") }
            app.keys["g"].tap()
            let us = app.staticTexts.matching(NSPredicate(format: "label CONTAINS 'US keyboard'")).firstMatch
            XCTAssert(us.waitForExistence(timeout: 15), "letters may be wrong there")
            shot("us-letters-dark")
        }

        // A Windows PC as the third one. Each has a desktop of its own, and its last picture is in the list.
        step("three computers") {
            guard let windows = Self.env["WINDOWS"] else { return }
            if !app.buttons["Add a Computer"].exists { try leave() }
            try appearance("light")
            try openSheet(app.buttons["Add a Computer"], "Add a Computer")
            address.tap()
            address.typeText(windows)
            try tap(app.navigationBars.buttons["Connect"], "Connect")
            let match = app.buttons["pairing-yes"]
            guard match.waitForExistence(timeout: 30) else { throw Missing(what: "the code") }
            for _ in 0..<20 where !match.isEnabled { pause(0.5) }
            match.tap()
            guard controls.waitForExistence(timeout: 60) else { throw Missing(what: "the session") }
            // A picture is kept once the computer has said for a while that this is its desktop.
            pause(4)
            shot("windows-session")
            try leave()
            for name in ["Studio Mac", "Linux PC", "Windows PC"] { XCTAssert(app.buttons[name].exists, "\(name) is in the list") }
            pause(2)
            shot("list-three")
        }

        // Five computers, light and dark.
        step("many computers") {
            for port in 10...11 {
                try openSheet(app.buttons["Add a Computer"], "Add a Computer")
                address.tap()
                address.typeText("127.0.0.1:\(port)")
                try tap(app.navigationBars.buttons["Connect"], "Connect")
                try tap(app.buttons["Back to Computers"], "Back to Computers", within: 15)
                pause(1)
            }
            shot("list-five")
            try appearance("dark")
            pause(1)
            shot("list-five-dark")
            audit("list in the dark")
        }
        step("quick connect") { verifyQuickConnect(in: app, shot: shot) }
    }

    /// The smallest iPhone with the largest text (ios/walk.sh sets it): everything can be read and reached.
    @MainActor
    func testLargestText() throws {
        app.launch()
        let add = app.buttons["Type its address"]
        XCTAssert(add.waitForExistence(timeout: 30))
        shot("large-first-start")
        reach(add)
        try openSheet(add, "Type its address")
        let address = app.textFields["address"]
        reach(address)
        shot("large-add")
        address.tap()
        XCTAssert(app.keyboards.firstMatch.waitForExistence(timeout: 10))
        pause(1)
        shot("large-add-keyboard")
        XCTAssert(address.isHittable, "the field is above the keyboard")
        let hint = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Use the address shown in Glide")).firstMatch
        let connect = app.navigationBars.buttons["Connect"]
        // The prompt and full address are hidden from VoiceOver to avoid reading
        // the field twice. Check the room they occupy above the next label.
        let promptSpace = hint.frame.minY - address.frame.maxY
        address.typeText("x")
        let shortSpace = hint.frame.minY - address.frame.maxY
        XCTAssertGreaterThan(promptSpace, shortSpace + 44, "the prompt wraps below the first line")
        let longAddress = "x-studio-office.local"
        address.typeText(String(longAddress.dropFirst()))
        XCTAssertEqual(address.value as? String, longAddress)
        XCTAssertTrue(connect.isEnabled)
        XCTAssertGreaterThan(hint.frame.minY - address.frame.maxY, shortSpace + 44, "the full address wraps below the editor")
        shot("large-add-long-address")
        address.typeText(":0")
        let issue = app.staticTexts["address-issue"]
        XCTAssertTrue(issue.waitForExistence(timeout: 3))
        XCTAssertEqual(issue.label, "Use a port from 1 to 65535, or leave it out.")
        XCTAssertGreaterThan(issue.frame.height, address.frame.height, "the error gets multiple lines")
        XCTAssert(connect.wait(for: \.isEnabled, toEqual: false, timeout: 3))
        shot("large-add-invalid-port")
        address.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: (longAddress + ":0").count))
        let host = Self.env["HOST"] ?? "127.0.0.1:7520"
        address.typeText(host)
        // Typing was late or incomplete once on a busy simulator: then once more, and the log says so.
        if !address.wait(for: \.stringValue, toEqual: host, timeout: 3) {
            print("SECOND TYPING NEEDED: the field has \(address.stringValue)")
            address.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: address.stringValue.count))
            address.typeText(host)
        }
        guard address.wait(for: \.stringValue, toEqual: host, timeout: 3) else {
            return XCTFail("expected only the mock host address, not \(address.stringValue)")
        }
        XCTAssertTrue(issue.waitForNonExistence(timeout: 3))
        connect.tap()
        let match = app.buttons["pairing-yes"]
        guard match.waitForExistence(timeout: 30) else { return XCTFail("no pairing code") }
        shot("large-pairing")
        let code = app.descendants(matching: .any)["pairing-code"].firstMatch
        reach(code)
        checkPairingCode(code)
        XCTAssert(code.exists && code.frame.maxY <= app.buttons["No"].frame.minY, "all six digits are above the buttons")
        pause(1.5)
        reach(match)
        checkTarget(match)
        match.tap()
        guard app.descendants(matching: .any)["session-controls"].firstMatch.waitForExistence(timeout: 45) else { return XCTFail("no picture") }
        checkTarget(controls)
        try bar()
        try tap(app.buttons["Keyboard"], "Keyboard")
        let escape = app.buttons["Escape"], hide = app.buttons["hide-keys"]
        guard escape.waitForExistence(timeout: 10) else { return XCTFail("no extra keys") }
        checkTarget(escape)
        checkTarget(hide)
        XCTAssertGreaterThan(escape.frame.height, 52, "the row grows with the text")
        let keys = app.scrollViews["key-scroll"], arrows = app.buttons["Arrow keys"]
        guard keys.exists else { return XCTFail("the large keys need a scrolling row") }
        for _ in 0..<5 where !(arrows.exists && arrows.isHittable) { keys.swipeLeft() }
        checkTarget(arrows)
        checkTarget(hide)
        shot("large-keys")
        try tap(arrows, "Arrow keys")
        try tap(app.buttons["Back to the other keys"], "Back to the other keys")
        try tap(hide, "Hide keyboard")
        try more()
        shot("large-more")
        try choose("Connection")
        try choose("Show the numbers")
        pause(2)
        try session()
        shot("large-numbers")
        try more()
        stays(app.buttons["Connection"], in: menu, "largest text, the menu")
        shot("large-more-end")
        try tap(app.buttons["Gestures"], "Gestures")
        pause(1)
        shot("large-gestures")
        // The help text below the final gesture can fill the screen. Another swipe can take the gesture off it.
        stays(lastGesture, in: menu, "largest text, the gestures", scrollToEnd: false)
        shot("large-last-gesture")
        try bar()
        let end = app.buttons["disconnect"]
        shot("large-bar")
        reach(end)
        end.tap()
        XCTAssert(app.buttons["computer"].firstMatch.waitForExistence(timeout: 15))
        pause(1)
        shot("large-list")
    }

    /// Power commands and the privacy screen, with a mock host that has `--power 31 --privacy 55 --privacy-ends-when "$PRIVACY_GATE"`.
    @MainActor
    func testPower() throws {
        app.launch()
        try openSheet(app.buttons["Type its address"], "Type its address")
        app.textFields["address"].tap()
        app.textFields["address"].typeText(Self.env["HOST"] ?? "127.0.0.1:7520")
        app.navigationBars.buttons["Connect"].tap()
        let match = app.buttons["pairing-yes"], alert = app.alerts.firstMatch
        guard match.waitForExistence(timeout: 30) else { return XCTFail("no pairing code") }
        pause(1.5)
        match.tap()
        guard controls.waitForExistence(timeout: 45) else { return XCTFail("no picture") }

        step("hide the screen") {
            try more("Hide the screen…")
            guard alert.waitForExistence(timeout: 5) else { throw Missing(what: "the question") }
            pause(1)
            shot("power-hide")
            alert.buttons["Hide It"].tap()
            pause(1)
            try more("Show the screen")
            XCTAssertFalse(alert.waitForExistence(timeout: 2), "showing it needs no question")
        }

        step("not locked, behind a sheet") {
            try session()
            app.typeKey("4", modifierFlags: [])
            try more("Gestures")
            guard app.buttons["close"].waitForExistence(timeout: 5) else { throw Missing(what: "the sheet") }
            // The sheet owns the keyboard. Send the key first, then let the mock reply only once the sheet is up.
            if let gate = Self.env["PRIVACY_GATE"] {
                let ack = gate + ".sent-4"
                guard !FileManager.default.fileExists(atPath: gate), !FileManager.default.fileExists(atPath: ack) else {
                    return XCTFail("stale privacy signal")
                }
                try "ready".write(toFile: gate, atomically: true, encoding: .utf8)
                try waitForFile(ack, present: true, within: 10, "the mock's not-locked event")
            }
            XCTAssertFalse(alert.waitForExistence(timeout: 9), "it waits for the sheet")
            app.buttons["close"].firstMatch.tap()
            guard alert.waitForExistence(timeout: 5) else { throw Missing(what: "the offer to lock it") }
            let lock = alert.buttons["Lock It Now"]
            // On a busy runner XCUITest quiescence can outlast the 1 s arming delay, so wait for it like pairing-yes.
            for _ in 0..<20 where !lock.isEnabled { pause(0.5) }
            XCTAssert(lock.isEnabled)
            shot("power-not-locked")
            lock.tap()
            XCTAssert(app.buttons["Type the password"].waitForExistence(timeout: 5), "it is locked")
        }

        step("shut down") {
            try more("Power")
            pause(1)
            shot("power-menu")
            try choose("Shut Down…")
            guard alert.waitForExistence(timeout: 5) else { throw Missing(what: "the question") }
            pause(1)
            shot("power-shut-down")
            alert.buttons["Cancel"].tap()
            try more("Power")
            try choose("Shut Down…")
            guard alert.waitForExistence(timeout: 5) else { throw Missing(what: "the question again") }
            alert.buttons["Shut Down"].tap()
            guard app.buttons["try-now"].waitForExistence(timeout: 10) else { throw Missing(what: "the page") }
            pause(1)
            XCTAssert(app.staticTexts["Studio Mac is shut down."].exists)
            XCTAssertEqual(app.buttons["try-now"].label, "Try again")
            shot("power-off")
            spoken("power off", ["Try again", "Back to Computers"])
        }
    }

    @MainActor
    private func checkPairingCode(_ code: XCUIElement) {
        XCTAssert(code.label.range(of: #"^Pairing code, [0-9]( [0-9]){5}$"#, options: .regularExpression) != nil, "six digits spoken separately")
        let surface = app.descendants(matching: .any)["surface"].firstMatch
        XCTAssertFalse(surface.exists && surface.isHittable, "the prompt covers the remote screen")
    }

    @MainActor
    private func checkTarget(_ e: XCUIElement) {
        guard e.exists && e.isHittable else { return XCTFail("\(e) can't be reached") }
        XCTAssertGreaterThanOrEqual(e.frame.width, 44, e.label)
        XCTAssertGreaterThanOrEqual(e.frame.height, 44, e.label)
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

    private func waitForFile(_ path: String, present: Bool, within seconds: Double, _ what: String) throws {
        let deadline = ProcessInfo.processInfo.systemUptime + seconds
        while FileManager.default.fileExists(atPath: path) != present {
            guard ProcessInfo.processInfo.systemUptime < deadline else { throw Missing(what: what) }
            pause(0.1)
        }
    }

    /// Light or dark: ios/walk.sh reads the file and tells the simulator.
    private func appearance(_ name: String) throws {
        guard let dir = Self.env["SHOTS"] else { return }
        let file = dir + "/../appearance"
        print("APPEARANCE requesting \(name)")
        // Don't race the next screenshot against simctl on a busy runner.
        guard !FileManager.default.fileExists(atPath: file) else { throw Missing(what: "the previous appearance change") }
        try name.write(toFile: file, atomically: true, encoding: .utf8)
        try waitForFile(file, present: false, within: 90, "the \(name) appearance after 90 s")
        if FileManager.default.fileExists(atPath: file + "-failed") {
            try FileManager.default.removeItem(atPath: file + "-failed")
            throw Missing(what: "the \(name) appearance (simctl failed)")
        }
        print("APPEARANCE switched to \(name)")
        pause(2)
    }

    @MainActor
    private func shot(_ name: String) {
        takingShot = true
        defer { takingShot = false }
        print("SHOT \(name)")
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

private extension XCUIElement {
    var stringValue: String { value as? String ?? "" }
}
