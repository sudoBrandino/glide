import XCTest

extension WalkThrough {
    /// At the end of the walk, two saved computers have the same name and different loopback ports.
    @MainActor
    func verifyQuickConnect(in app: XCUIApplication, shot: (String) -> Void) {
        let find = app.buttons["Find a Computer"]
        let field = app.textFields["computer-search"]
        let back = app.buttons["Back to Computers"]
        let pad = UIDevice.current.userInterfaceIdiom == .pad
        for port in [10, 11] {
            let label = "127.0.0.1, port \(port)"
            XCTAssertTrue(app.buttons.matching(NSPredicate(format: "label == %@", label)).firstMatch.exists)
            XCTAssertTrue(app.buttons["Details of \(label)"].exists, "The tiles must distinguish the two ports")
        }
        if pad {
            app.buttons["Settings"].tap()
            let close = app.buttons["close"]
            guard close.waitForExistence(timeout: 5) else { return XCTFail("Settings did not open") }
            app.typeKey("f", modifierFlags: .command)
            close.tap()
            XCTAssertTrue(find.waitForExistence(timeout: 5))
            XCTAssertFalse(field.exists, "Find must not open behind Settings")
            app.typeKey("f", modifierFlags: .command)
        } else { find.tap() }
        guard field.waitForExistence(timeout: 5) else { return XCTFail("Search did not open") }
        let results = app.buttons.matching(identifier: "computer-result")
        field.typeText("127.0.0.1:1")
        guard results.count == 2 else { return XCTFail("Expected both loopback entries") }
        XCTAssertTrue(results.element(boundBy: 0).label.contains("port 10"))
        XCTAssertTrue(results.element(boundBy: 1).label.contains("port 11"))
        shot("quick-connect")
        field.typeText("\n")
        XCTAssertEqual(results.count, 2, "Return must leave ambiguous matches alone")

        app.buttons["Clear search"].tap()
        app.buttons["Favorites only"].tap()
        XCTAssertTrue(app.staticTexts["No matching favorites"].waitForExistence(timeout: 5))
        app.buttons["Show all computers"].tap()
        XCTAssertTrue(results.firstMatch.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("127.0.0.1 :11")
        XCTAssertEqual(results.count, 1)
        XCTAssertFalse(back.exists, "Typing alone must not connect")
        field.typeText("\n")
        guard back.waitForExistence(timeout: 15) else { return XCTFail("Return did not connect") }
        if pad { app.typeKey("f", modifierFlags: .command) }
        back.tap()
        XCTAssertTrue(find.waitForExistence(timeout: 10))
        XCTAssertFalse(field.exists, "Find must not open behind the session")
    }
}
