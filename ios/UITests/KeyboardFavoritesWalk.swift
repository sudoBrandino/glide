import XCTest

/// In the mock Mac session, with the main key row open on either device.
@MainActor
func checkKeyboardFavorites(in app: XCUIApplication, shot: (String) -> Void) throws {
    func tap(_ name: String) throws {
        let button = app.buttons[name].firstMatch
        if name == "Favorite shortcuts" {
            let row = app.scrollViews["key-scroll"]
            for _ in 0..<5 where row.exists && !(button.exists && button.isHittable) { row.swipeLeft() }
        }
        guard button.waitForExistence(timeout: 5), button.isHittable else {
            throw MissingFavoriteButton(name: name)
        }
        button.tap()
    }

    // The hint is visible for as long as Command is held for the next key.
    let hint = app.buttons["Switch apps"]
    // A failed lookup mustn't leave the rest of the walk editing or holding Command.
    defer {
        if app.buttons["Edit favorite shortcuts"].exists { app.buttons["Edit favorite shortcuts"].tap() }
        if app.buttons["Unpin Spotlight"].exists { app.buttons["Unpin Spotlight"].tap() }
        if app.buttons["Unpin Switch apps"].exists { app.buttons["Unpin Switch apps"].tap() }
        if app.buttons["Back to the other keys"].exists { app.buttons["Back to the other keys"].tap() }
        if hint.exists, app.buttons["Command"].exists {
            app.buttons["Command"].tap()
            app.buttons["Command"].tap()
        }
    }
    try tap("Command")
    XCTAssertTrue(hint.waitForExistence(timeout: 3))
    try tap("Favorite shortcuts")
    try tap("Pin Switch apps")
    XCTAssertTrue(app.buttons["Unpin Switch apps"].waitForExistence(timeout: 3))
    XCTAssertFalse(app.buttons["Move Switch apps later"].exists)
    try tap("Pin Spotlight")
    try tap("Move Switch apps later")
    XCTAssertTrue(app.buttons["Move Spotlight later"].waitForExistence(timeout: 3))
    XCTAssertFalse(app.buttons["Move Spotlight earlier"].exists)
    XCTAssertFalse(app.buttons["Send Switch apps"].exists)
    XCTAssertFalse(app.buttons["Send Spotlight"].exists)
    XCTAssertTrue(hint.exists, "Reordering favorites must not consume Command")
    shot("keyboard-edit-favorites")
    try tap("Done editing favorites")
    try tap("Back to the other keys")
    try tap("Favorite shortcuts")
    XCTAssertTrue(hint.exists, "Choosing a favorite must not consume Command")
    XCTAssertLessThan(app.buttons["Send Spotlight"].frame.midX, app.buttons["Send Switch apps"].frame.midX)
    shot("keyboard-favorites")
    try tap("Send Switch apps")
    let released = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: hint)
    XCTAssertEqual(XCTWaiter.wait(for: [released], timeout: 3), .completed, "The shortcut used Command once")

    try tap("Edit favorite shortcuts")
    try tap("Unpin Spotlight")
    try tap("Unpin Switch apps")
    XCTAssertTrue(app.buttons["Pin Switch apps"].waitForExistence(timeout: 3))
    try tap("Done editing favorites")
    XCTAssertTrue(app.buttons["Escape"].waitForExistence(timeout: 3))
}

private struct MissingFavoriteButton: Error { let name: String }
