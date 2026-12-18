import Foundation
import XCTest
@testable import LocalDisplay

final class TouchGestureTests: XCTestCase {
    private let full = CGRect(x: 0, y: 0, width: 1, height: 1)
    private let middle = CGPoint(x: 683, y: 512)
    private let destination = CGPoint(x: 700, y: 500)
    private let native = TouchViewport(bounds: CGRect(x: 0, y: 0, width: 1366, height: 1024),
                                       video: CGSize(width: 2732, height: 2048),
                                       drawable: CGSize(width: 2732, height: 2048))

    private func gestures(_ mode: InputMode = .direct) -> TouchGestures {
        TouchGestures(settings: InputSettings(id: 12, content: full, mode: mode, sensitivity: 2), viewport: native)
    }

    func testNativeTabletRotationAndMirrorBars() throws {
        let center = CGPoint(x: 0.5, y: 0.5)
        XCTAssertEqual(native.normalized(middle, content: full), center)
        XCTAssertEqual(native.normalized(CGPoint(x: 341.5, y: 768), content: full), CGPoint(x: 0.25, y: 0.75))
        let portrait = TouchViewport(bounds: CGRect(x: 0, y: 0, width: 1024, height: 1366), video: native.video,
                                     drawable: CGSize(width: 2048, height: 2732))
        XCTAssertNil(portrait.normalized(CGPoint(x: 512, y: 290), content: full))
        XCTAssertEqual(portrait.normalized(CGPoint(x: 512, y: 683), content: full), center)
        let mirror = CGRect(x: 0.15, y: 0, width: 0.7, height: 1)
        XCTAssertNil(portrait.normalized(CGPoint(x: 100, y: 683), content: mirror))
        XCTAssertNil(portrait.normalized(CGPoint(x: 930, y: 683), content: mirror))
        XCTAssertEqual(portrait.normalized(CGPoint(x: 768, y: 683), content: mirror), CGPoint(x: 0.75, y: 0.5))
        let phone = TouchViewport(bounds: CGRect(x: 0, y: 0, width: 874, height: 402), video: native.video,
                                  drawable: CGSize(width: 2622, height: 1206))
        XCTAssertNil(phone.normalized(CGPoint(x: 45, y: 201), content: full))
        XCTAssertEqual(try XCTUnwrap(phone.normalized(CGPoint(x: 437, y: 201), content: full)).x, 0.5, accuracy: 0.00001)
    }

    func testReconnectRejectsThePreviousDrawableAndDelayedTaps() {
        let fresh = InputSettings(id: 23, content: full, mode: .direct, sensitivity: 1, generation: 2)
        var g = TouchGestures(settings: fresh, viewport: native)
        XCTAssertEqual(g.sample(.began, points: [middle], time: 2), [])
        XCTAssertEqual(g.sample(.ended, points: [middle], time: 2.1), [])
        var current = native
        current.generation = 2
        g = TouchGestures(settings: fresh, viewport: current)
        XCTAssertEqual(g.sample(.ended, points: [middle], time: 2.2), [])
        XCTAssertEqual(g.sample(.began, points: [middle], time: 2.3), [])
        XCTAssertEqual(g.sample(.ended, points: [middle], time: 2.4).count, 2)
    }

    func testDirectTapDoubleClickAndPrecisePencil() {
        var g = gestures()
        let normalized = CGPoint(x: 0.5, y: 0.5)
        for count: UInt8 in 1...2 {
            let time = Double(count) * 0.2
            XCTAssertEqual(g.sample(.began, points: [middle], time: time), [])
            XCTAssertEqual(g.sample(.ended, points: [middle], time: time + 0.05), [
                .pointer(PointerEvent(kind: .leftDown, position: .absolute, point: normalized, clicks: count)),
                .pointer(PointerEvent(kind: .leftUp, position: .absolute, point: normalized, clicks: count))
            ])
        }
        XCTAssertEqual(g.sample(.began, points: [middle], pencil: true, time: 1), [])
        let drag = g.sample(.moved, points: [CGPoint(x: 684, y: 512)], pencil: true, time: 1.01)
        XCTAssertEqual(drag.count, 2)
        XCTAssertEqual(drag.last, .pointer(PointerEvent(kind: .move, position: .absolute, point: CGPoint(x: 684.0 / 1366, y: 0.5))))
        XCTAssertEqual(g.cancel(), [.pointer(PointerEvent(kind: .reset))])
    }

    func testDragCancelsOnInterruptionOrLeavingTheDesktop() {
        for mode in [InputMode.direct, .trackpad] {
            var g = gestures(mode)
            XCTAssertEqual(g.sample(.began, points: [middle], time: 0), [])
            XCTAssertEqual(g.sample(.moved, points: [destination], time: 0.4).count, 2)
            XCTAssertEqual(g.sample(.moved, points: [CGPoint(x: -1, y: 20)], time: 0.5), [.pointer(PointerEvent(kind: .reset))])
            XCTAssertEqual(g.cancel(), [])
            XCTAssertEqual(g.sample(.ended, points: [middle], time: 0.6), [])
        }
    }

    func testTrackpadSensitivityAndTapDrag() {
        var g = gestures(.trackpad)
        let movement = TouchGestures.Action.pointer(
            PointerEvent(kind: .move, position: .relative, point: CGPoint(x: 34, y: -24))
        )
        XCTAssertEqual(g.sample(.began, points: [middle], time: 0), [])
        XCTAssertEqual(g.sample(.moved, points: [destination], time: 0.08), [movement])
        XCTAssertEqual(g.sample(.ended, points: [destination], time: 0.1), [])
        XCTAssertEqual(g.sample(.began, points: [middle], time: 1), [])
        XCTAssertEqual(g.sample(.ended, points: [middle], time: 1.05), [
            .pointer(PointerEvent(kind: .leftDown, clicks: 1)), .pointer(PointerEvent(kind: .leftUp, clicks: 1))
        ])
        XCTAssertEqual(g.sample(.began, points: [middle], time: 1.2), [])
        XCTAssertEqual(g.sample(.moved, points: [destination], time: 1.3), [
            .pointer(PointerEvent(kind: .leftDown, clicks: 2)), movement
        ])
        XCTAssertEqual(g.sample(.ended, points: [destination], time: 1.4), [.pointer(PointerEvent(kind: .leftUp, clicks: 2))])
    }

    func testStaggeredScrollCannotBecomeAClickOrDrag() {
        let pair = [CGPoint(x: 663, y: 512), CGPoint(x: 703, y: 512)]
        let moved = [CGPoint(x: 683, y: 500), CGPoint(x: 723, y: 500)]
        for mode in [InputMode.direct, .trackpad] {
            var g = gestures(mode)
            XCTAssertEqual(g.sample(.began, points: [middle], time: 0), [])
            // Trackpad motion can begin immediately without button risk.
            let early = g.sample(.moved, points: [pair[0]], time: 0.02)
            XCTAssertEqual(early, mode == .direct ? [] : [
                .pointer(PointerEvent(kind: .move, position: .relative, point: CGPoint(x: -40, y: 0)))
            ])
            XCTAssertEqual(g.sample(.began, points: pair, time: 0.04), [])
            let scroll = TouchGestures.Action.pointer(PointerEvent(kind: .scroll, point: CGPoint(x: 20, y: -12)))
            let position = TouchGestures.Action.pointer(
                PointerEvent(kind: .move, position: .absolute, point: CGPoint(x: 0.5, y: 0.5))
            )
            XCTAssertEqual(g.sample(.moved, points: moved, time: 0.1), mode == .direct ? [position, scroll] : [scroll])
            XCTAssertEqual(g.sample(.ended, points: moved, time: 0.13), [])
            XCTAssertEqual(g.sample(.ended, points: [middle], time: 0.14), [])
        }
    }

    func testTwoFingerTapAndControlsHold() {
        let pair = [middle, destination]
        var g = gestures(.trackpad)
        XCTAssertEqual(g.sample(.began, points: pair, time: 0), [])
        XCTAssertEqual(g.sample(.ended, points: pair, time: 0.1), [
            .pointer(PointerEvent(kind: .rightDown, clicks: 1)), .pointer(PointerEvent(kind: .rightUp, clicks: 1))
        ])
        XCTAssertEqual(g.sample(.began, points: pair, time: 1), [])
        XCTAssertEqual(g.sample(.ended, points: pair, time: 1.6), [.controls])
        var disabled = gestures(.disabled)
        XCTAssertEqual(disabled.sample(.began, points: [middle], time: 0), [])
        XCTAssertEqual(disabled.sample(.ended, points: [middle], time: 0.1), [])
    }

    @MainActor
    func testReceiverRequiresLiveGrantAndRemembersOnlyPreferences() throws {
        let name = "InputPreferences-\(UUID())"
        let suite = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { suite.removePersistentDomain(forName: name) }
        let model = ReceiverModel(defaults: suite)
        model.updateScenePhase(.active)
        XCTAssertEqual(model.inputMode, .direct)
        model.receive(EngineEvent(kind: "connected"))
        XCTAssertNil(model.inputSettings)
        model.receive(EngineEvent(kind: "input", id: 5, x: 0.1, y: 0, width: 0.8, height: 1))
        XCTAssertEqual(model.inputSettings?.content.minX, 0.1)
        model.updateScenePhase(.inactive)
        XCTAssertNil(model.inputSettings)
        model.updateScenePhase(.active)
        model.inputMode = .disabled
        XCTAssertNil(model.inputSettings)
        model.inputMode = .trackpad
        model.sensitivity = 3
        XCTAssertEqual(model.inputSettings?.id, 5)
        model.receive(EngineEvent(kind: "reconnecting"))
        model.receive(EngineEvent(kind: "connected"))
        XCTAssertNil(model.inputSettings)
        model.receive(EngineEvent(kind: "input", id: 6, x: 0.1, y: 0, width: 1, height: 1))
        XCTAssertNil(model.inputSettings)
        model.receive(EngineEvent(kind: "input", id: 7))
        XCTAssertEqual(model.inputSettings?.id, 7)
        model.receive(EngineEvent(kind: "input", id: 0))
        XCTAssertNil(model.inputSettings)
        let fresh = ReceiverModel(defaults: suite)
        XCTAssertEqual(fresh.sensitivity, 3)
        XCTAssertEqual(fresh.inputMode, .trackpad)
        XCTAssertFalse(fresh.inputAvailable)
    }
}
