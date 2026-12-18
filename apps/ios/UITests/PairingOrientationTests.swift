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

@MainActor
final class ReceiverLayoutTests: XCTestCase {
    private func launch(_ state: String, arguments: [String] = []) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["--design-preview", state, "--preview-content-only"] + arguments
        app.launch()
        return app
    }

    private func capture(_ name: String) {
        #if targetEnvironment(simulator)
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
        #endif
    }

    func testFullscreenInputPickerInViewOnlyPreview() {
        let app = launch("Extended desktop")
        let picker = app.buttons["Input Mode"].firstMatch
        XCTAssertTrue(picker.waitForExistence(timeout: 8))
        picker.tap()
        let trackpad = app.buttons["Trackpad"].firstMatch
        XCTAssertTrue(trackpad.waitForExistence(timeout: 4))
        trackpad.tap()
        XCTAssertTrue(app.sliders["Pointer sensitivity"].firstMatch.waitForExistence(timeout: 4))
        app.buttons["Disabled"].firstMatch.tap()
        XCTAssertFalse(app.sliders["Pointer sensitivity"].firstMatch.exists)
        XCTAssertTrue(app.buttons["Direct Touch"].firstMatch.exists)
    }

    func testReadinessFitsUsableViewport() {
        let device = XCUIDevice.shared
        defer { device.orientation = .portrait }
        for state in ["Waiting", "Disconnected"] {
            device.orientation = .portrait
            let app = launch(state)
            let card = app.descendants(matching: .any)["receiver-readiness"].firstMatch
            XCTAssertTrue(card.waitForExistence(timeout: 8))
            for orientation in [UIDeviceOrientation.portrait, .landscapeLeft] {
                device.orientation = orientation
                let wide = orientation == .landscapeLeft
                let rotated = XCTNSPredicateExpectation(
                    predicate: NSPredicate { _, _ in (app.frame.width > app.frame.height) == wide },
                    object: nil
                )
                XCTAssertEqual(XCTWaiter.wait(for: [rotated], timeout: 8), .completed)
                let add = app.buttons["Add Device"].firstMatch
                XCTAssertTrue(add.isHittable)
                XCTAssertFalse(app.navigationBars["Displays"].exists)
                let viewport = app.scrollViews.containing(.any, identifier: "receiver-readiness").firstMatch
                XCTAssertTrue(viewport.exists)
                if !app.tabBars.firstMatch.exists {
                    let sidebar = app.navigationBars["Local Display"].firstMatch
                    var detail = viewport.frame.intersection(app.frame)
                    if sidebar.exists, sidebar.frame.maxX < app.frame.midX {
                        let leading = max(detail.minX, sidebar.frame.maxX)
                        detail = CGRect(x: leading, y: detail.minY, width: detail.maxX - leading, height: detail.height)
                    }
                    XCTAssertEqual(card.frame.midX, detail.midX, accuracy: 2, "\(state) \(wide)")
                }
                capture(state + (wide ? "-wide" : "-portrait"))
                var bounds = viewport.frame.intersection(app.frame)
                if app.tabBars.firstMatch.exists {
                    bounds.size.height = min(bounds.maxY, app.tabBars.firstMatch.frame.minY) - bounds.minY
                }
                if let bar = app.navigationBars.allElementsBoundByIndex.last, bar.frame.intersects(bounds) {
                    let bottom = bounds.maxY
                    bounds.origin.y = max(bounds.minY, bar.frame.maxY)
                    bounds.size.height = bottom - bounds.minY
                }
                XCTAssertGreaterThan(card.frame.height, 100)
                // The navigation and scroll accessibility frames can include
                // the cutout or floating bar margins. Check visual containment.
                XCTAssertGreaterThanOrEqual(card.frame.minX, bounds.minX)
                XCTAssertLessThanOrEqual(card.frame.maxX, bounds.maxX)
                XCTAssertGreaterThanOrEqual(card.frame.minY, bounds.minY)
                XCTAssertLessThanOrEqual(card.frame.maxY, bounds.maxY)
                if app.tabBars.firstMatch.exists {
                    XCTAssertLessThanOrEqual(card.frame.maxY, app.tabBars.firstMatch.frame.minY)
                }
            }
            app.terminate()
        }
    }

    func testMyDevicesKeepsPairingControlsWithoutDuplicateTitle() {
        let device = XCUIDevice.shared
        device.orientation = .landscapeLeft
        defer { device.orientation = .portrait }
        let app = launch("Trusted devices")
        let section = app.staticTexts["Trusted devices"]
        XCTAssertTrue(section.waitForExistence(timeout: 8))
        XCTAssertFalse(app.navigationBars["My Devices"].exists)
        let add = app.buttons["Add Device"].firstMatch
        XCTAssertTrue(add.isHittable)
        capture("MyDevices-wide")
        add.tap()
        let dialog = app.navigationBars["Add Device"]
        XCTAssertTrue(dialog.waitForExistence(timeout: 5))
        dialog.buttons["Cancel"].tap()
        XCTAssertTrue(dialog.waitForNonExistence(timeout: 5))
        XCTAssertTrue(add.isHittable)
    }

    func testDetailNavigationAndLargerText() {
        XCUIDevice.shared.orientation = .portrait
        let app = launch("Settings", arguments: ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityL"])
        XCTAssertTrue(app.staticTexts["General"].waitForExistence(timeout: 8))
        XCTAssertFalse(app.navigationBars["Settings"].exists)
        capture("Settings-large")
        let link = app.buttons["Diagnostics"].firstMatch
        for _ in 0..<4 where !link.isHittable { app.swipeUp() }
        XCTAssertTrue(link.isHittable)
        link.tap()
        let bar = app.navigationBars["Diagnostics"]
        XCTAssertTrue(bar.waitForExistence(timeout: 5))
        XCTAssertTrue(bar.buttons.firstMatch.isHittable)
        bar.buttons.firstMatch.tap()
        XCTAssertTrue(app.staticTexts["Support"].waitForExistence(timeout: 5))
    }
}
