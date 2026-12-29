#if targetEnvironment(simulator)
import XCTest

/// Run on a fresh simulator. Two closed loopback ports give us identical names and different addresses.
final class QuickConnectTests: XCTestCase {
    @MainActor
    func testQuickConnect() throws {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launch()
        let first = app.buttons["Type its address"]
        try XCTSkipUnless(first.waitForExistence(timeout: 10), "Requires an empty saved list")
        let find = app.buttons["Find a Computer"]
        let field = app.textFields["computer-search"]
        let back = app.buttons["Back to Computers"]
        let pad = UIDevice.current.userInterfaceIdiom == .pad

        for port in [9, 10] {
            (port == 9 ? first : app.buttons["Add a Computer"]).tap()
            let address = app.textFields["address"]
            XCTAssertTrue(address.waitForExistence(timeout: 5))
            if pad { app.typeKey("f", modifierFlags: .command) }
            address.tap()
            address.typeText("127.0.0.1:\(port)")
            app.navigationBars.buttons["Connect"].tap()
            XCTAssertTrue(back.waitForExistence(timeout: 15))
            if pad { app.typeKey("f", modifierFlags: .command) }
            back.tap()
            XCTAssertTrue(find.waitForExistence(timeout: 10))
            XCTAssertFalse(field.exists, "Find must not open behind the sheet or session")
        }

        if pad { app.typeKey("f", modifierFlags: .command) } else { find.tap() }
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        let results = app.buttons.matching(identifier: "computer-result")
        field.typeText("127.0.0.1\n")
        XCTAssertEqual(results.count, 2, "Return must leave ambiguous matches alone")
        XCTAssertTrue(results.element(boundBy: 0).label.contains(":9"))
        XCTAssertTrue(results.element(boundBy: 1).label.contains(":10"))
        app.buttons["Clear search"].tap()
        app.buttons["Favorites only"].tap()
        XCTAssertTrue(app.staticTexts["No matching favorites"].waitForExistence(timeout: 5))
        app.buttons["Show all computers"].tap()
        XCTAssertEqual(results.count, 2)
        field.tap()
        field.typeText(":10")
        XCTAssertEqual(results.count, 1)
        XCTAssertFalse(back.exists, "Typing alone must not connect")
        field.typeText("\n")
        XCTAssertTrue(back.waitForExistence(timeout: 15))
        back.tap()
        XCTAssertTrue(find.waitForExistence(timeout: 10))
        XCTAssertFalse(field.exists)
    }
}
#endif
