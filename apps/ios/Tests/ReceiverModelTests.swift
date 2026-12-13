import Foundation
import SwiftUI
import XCTest
@testable import LocalDisplay

final class ReceiverModelTests: XCTestCase {
    func testPanelReportsNativePixelsSeparatelyFromSceneOrientation() throws {
        let tablet = try XCTUnwrap(ReceiverPanel(
            native: CGSize(width: 2048, height: 2732), orientation: .landscapeLeft
        ))
        XCTAssertEqual(tablet.width, 2732)
        XCTAssertEqual(tablet.height, 2048)
        XCTAssertFalse(tablet.portrait)

        let phone = try XCTUnwrap(ReceiverPanel(
            native: CGSize(width: 2622, height: 1206), orientation: .portrait
        ))
        XCTAssertEqual(phone.width, 2622)
        XCTAssertEqual(phone.height, 1206)
        XCTAssertTrue(phone.portrait)
        XCTAssertNil(ReceiverPanel(native: .zero, orientation: .portrait))
        XCTAssertNil(ReceiverPanel(native: CGSize(width: 2048, height: 2732), orientation: .unknown))
    }

    @MainActor
    func testPreviewNeverPersistsItsPreferences() throws {
        let suite = try XCTUnwrap(UserDefaults(suiteName: "LocalDisplayPreview-\(UUID())"))
        XCTAssertTrue(suite.dictionaryRepresentation().keys.allSatisfy { !$0.hasPrefix("localdisplay.") })

        let model = ReceiverModel(preview: .ready, defaults: suite)
        model.automaticAcceptance = true
        model.updateName("Preview only")
        model.appearance = .dark
        model.updateScenePhase(.background)
        model.updateScenePhase(.active)
        model.openPairing()
        model.closePairing()

        XCTAssertFalse(model.preventsSleep)
        XCTAssertTrue(suite.dictionaryRepresentation().keys.allSatisfy { !$0.hasPrefix("localdisplay.") })
    }

    @MainActor
    func testExpiredPromptCannotAuthorizeAnotherPrompt() throws {
        let model = ReceiverModel(preview: .pairIncoming)
        model.confirmPairing(id: 99, approve: true)
        XCTAssertEqual(model.pairing, .incoming(id: 1, name: "Studio Mac"))

        model.confirmPairing(id: 1, approve: true)
        XCTAssertEqual(model.pairing, .compare(id: 2, name: "Studio Mac", code: "28516394"))

        model.confirmPairing(id: 1, approve: true)
        XCTAssertEqual(model.pairing, .compare(id: 2, name: "Studio Mac", code: "28516394"))

        model.confirmPairing(id: 2, approve: true)
        XCTAssertEqual(model.pairing, .success("Studio Mac"))
        XCTAssertEqual(PairingSheet.group("28516394"), "2851 6394")
    }

    @MainActor
    func testNearbyEventsRequireAnActivePairingSheet() throws {
        let model = ReceiverModel(preview: .ready)
        let nearby = try event(#"{"kind":"nearby","trusted":[{"name":"Studio Mac","pin":"pair-preview","platform":"macos"}]}"#)
        model.receive(nearby)
        XCTAssertTrue(model.nearby.isEmpty)
        XCTAssertTrue(model.trusted.isEmpty)

        model.openPairing()
        model.receive(nearby)
        XCTAssertEqual(model.nearby.first?.id, "pair-preview")
        XCTAssertTrue(model.trusted.isEmpty)

        model.closePairing()
        model.receive(nearby)
        XCTAssertTrue(model.nearby.isEmpty)
    }

    @MainActor
    func testSessionDetailsAndFailureStayVisibleAfterTeardown() throws {
        let model = ReceiverModel(preview: .ready)
        model.receive(try event(#"{"kind":"offer","id":101,"session_kind":"extend","name":"Studio Mac","mode":{"width":1920,"height":1080,"refresh_millihertz":60000}}"#))
        XCTAssertEqual(model.offer?.session.mode, .extended)
        XCTAssertEqual(model.offer?.session.width, 1920)
        XCTAssertEqual(model.offer?.session.refreshMillihertz, 60_000)
        model.answerOffer(id: 100, approve: true)
        XCTAssertNotNil(model.offer)
        model.answerOffer(id: 101, approve: true)
        XCTAssertEqual(model.status, .connected)
        XCTAssertNil(model.offer)

        model.receive(try event(#"{"kind":"statistics","message":"12.8 Mbps video","statistics":{"receiver":{"video_bps":12800000}}}"#))
        model.receive(try event(#"{"kind":"session_error","message":"The Mac disconnected."}"#))
        model.receive(try event(#"{"kind":"disconnected"}"#))
        XCTAssertEqual(model.status, .failed("The Mac disconnected."))
        XCTAssertNil(model.session)
        XCTAssertTrue(model.diagnosticText?.contains("12.8 Mbps video") == true)
        XCTAssertTrue(model.diagnosticText?.contains("video_bps") == true)
    }

    @MainActor
    func testPermissionAndReadinessAreIndependent() throws {
        let model = ReceiverModel(preview: .permission)
        model.status = .starting
        model.receive(try event(#"{"kind":"ready","receiving_available":true}"#))
        XCTAssertEqual(model.status, .starting)
        model.receive(try event(#"{"kind":"permission_available"}"#))
        XCTAssertEqual(model.status, .ready)
        model.receive(try event(#"{"kind":"permission_denied"}"#))
        XCTAssertEqual(model.status, .denied)
        model.receive(try event(#"{"kind":"disconnected"}"#))
        XCTAssertEqual(model.status, .denied)
    }

    private func event(_ json: String) throws -> EngineEvent {
        try JSONDecoder().decode(EngineEvent.self, from: Data(json.utf8))
    }
}
