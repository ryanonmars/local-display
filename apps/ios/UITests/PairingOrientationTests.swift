import XCTest

final class PairingOrientationTests: XCTestCase {
    @MainActor
    func testPairingConfirmationRemainsUsableAfterRotation() {
        let device = XCUIDevice.shared
        device.orientation = .portrait
        defer { device.orientation = .portrait }

        let app = XCUIApplication()
        app.launchArguments = ["--design-preview", "Pairing code"]
        app.launch()

        let code = app.descendants(matching: .any)["pairing-code"].firstMatch
        XCTAssertTrue(code.waitForExistence(timeout: 8))
        XCTAssertEqual(code.label, "2, 8, 5, 1, 6, 3, 9, 4")
        let match = app.buttons["Codes Match"]
        XCTAssertTrue(match.isHittable)

        device.orientation = .landscapeLeft
        let landscape = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in app.frame.width > app.frame.height },
            object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [landscape], timeout: 8), .completed)
        XCTAssertTrue(code.exists)
        if !match.isHittable { app.swipeUp() }
        XCTAssertTrue(match.isHittable)
        match.tap()

        XCTAssertTrue(app.navigationBars["Device paired"].waitForExistence(timeout: 5))
        app.buttons["Done"].tap()
        XCTAssertTrue(app.buttons["Design Preview"].waitForExistence(timeout: 5))
    }
}
