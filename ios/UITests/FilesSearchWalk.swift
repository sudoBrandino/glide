import XCTest

/// Only the two loopback Studio Mac walks with a fresh three-file fixture.
@MainActor
func checkFileSearch(in app: XCUIApplication, open: (String) throws -> Void, shot: (String) -> Void) throws {
    let search = app.searchFields.firstMatch
    func button(_ name: String) throws -> XCUIElement {
        let b = app.buttons[name].firstMatch
        guard b.waitForExistence(timeout: 5) else { throw MissingFileControl(name: name) }
        return b
    }
    func filter(_ text: String) throws {
        guard search.waitForExistence(timeout: 5) else { throw MissingFileControl(name: "Search") }
        search.tap()
        search.typeText(text)
    }
    func close() throws {
        // In compact search the system replaces the toolbar with its own Close
        // (Cancel on older versions). Only the sheet's Close has Glide's identifier.
        let endSearch = app.navigationBars.buttons.matching(NSPredicate(
            format: "identifier != 'close' AND (label == 'Close' OR label == 'Cancel')"
        )).firstMatch
        if endSearch.exists, endSearch.isHittable { endSearch.tap() }
        try button("close").tap()
        XCTAssertTrue(search.waitForNonExistence(timeout: 5))
    }

    try open("Browse Studio Mac…")
    for name in ["map-red.txt", "map-sky.txt", "note.txt"] { _ = try button("Download \(name)") }
    try filter("map")
    XCTAssertFalse(app.buttons["Download note.txt"].exists)
    try button("Select").tap()
    try button("Select All").tap()
    XCTAssertTrue(try button("Download 2").isEnabled)
    shot("files-selected")

    // Both clearing the search and hiding one of three selected rows must drop every pick.
    let clear = search.buttons["Clear text"]
    if clear.exists { clear.tap() } else { try filter(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 3)) }
    XCTAssertFalse(try button("Download 0").isEnabled)
    try button("Select All").tap()
    XCTAssertTrue(try button("Download 3").isEnabled)
    try filter("map")
    XCTAssertFalse(try button("Download 0").isEnabled)
    try button("Select All").tap()
    try button("Download 2").tap()
    // At 100% the receiver can still be flushing the files to disk. Give the
    // receipt the same 60 seconds the mock host allows for FileDone.
    guard app.staticTexts["Received 2 items"].waitForExistence(timeout: 60) else {
        throw MissingFileControl(name: "Received 2 items")
    }
    try close()

    try open("Received files")
    let red = try button("Open or save map-red.txt")
    let sky = try button("Open or save map-sky.txt")
    XCTAssertFalse(app.buttons["Open or save note.txt"].exists)
    try filter("sky")
    XCTAssertTrue(red.waitForNonExistence(timeout: 5))
    XCTAssertTrue(sky.exists)
    XCTAssertFalse(app.buttons["Delete all"].exists)
    shot("received-filtered")
    try close()
}

private struct MissingFileControl: Error { let name: String }
