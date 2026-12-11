import Foundation
import SwiftUI
import UIKit
import XCTest
@testable import LocalDisplay

final class VideoPipelineTests: XCTestCase {
    func testAspectFitPreservesVideoProportions() {
        XCTAssertEqual(
            MobileReceiverView.aspectScale(video: CGSize(width: 1920, height: 1080),
                                           drawable: CGSize(width: 1200, height: 1600)),
            SIMD2<Float>(1, 0.421875)
        )
        XCTAssertEqual(
            MobileReceiverView.aspectScale(video: CGSize(width: 1080, height: 1920),
                                           drawable: CGSize(width: 1600, height: 1200)),
            SIMD2<Float>(0.421875, 1)
        )
    }

    func testFramePacingRetainsInputOrderAndMissingOutcomes() {
        let trace = FramePacingTrace(capacity: 2)
        // A recovery can reuse the same host capture. Receiver sequence
        // distinguishes the two even when one never reaches a drawable.
        for id in 1...3 {
            trace.begin(UInt64(id), row: .init(hostID: 99, readUs: UInt64(id * 20),
                                               keyframe: id == 2, bytes: id, decodeStart: Double(id)))
        }
        trace.decoded(1, at: 1.01)
        trace.decoded(2, at: 2.02)
        trace.submitting(2, at: 2.03, captureState: 0)
        trace.presented(2, at: 0)
        XCTAssertNil(trace.snapshot().rows[1].presented)
        trace.presented(2, at: 2.04)
        trace.presented(3, at: 3.04)
        let sample = trace.snapshot()
        XCTAssertEqual(sample.omitted, 1)
        XCTAssertEqual(sample.rows.map(\.readUs), [20, 40])
        XCTAssertEqual(sample.rows.map(\.keyframe), [false, true])
        XCTAssertNil(sample.rows[0].submit)
        XCTAssertNil(sample.rows[0].presented)
        XCTAssertEqual(sample.rows[1].captureState, 0)
        XCTAssertEqual(sample.rows[1].presented, 2.04)
    }

    func testLatencySamplesAreBoundedAndPreserveSessionMaximum() {
        var samples = MobileLatencySamples()
        samples.append(seconds: .nan)
        samples.append(seconds: -1)
        XCTAssertEqual(samples.report(), ["count": 0])
        samples.append(seconds: 0.5)
        for _ in 0..<1000 { samples.append(seconds: 0.002) }
        XCTAssertEqual(samples.report(), ["count": 1001, "recent_count": 512,
                                         "p50_us": 2000, "p95_us": 2000, "p99_us": 2000, "max_us": 500000])
    }

    @MainActor
    func testCursorGeometryCoalescingAndLifecycle() throws {
        let cursor = MobileCursorDisplay()
        let token = UUID()
        final class WakeCounter: @unchecked Sendable {
            private let lock = NSLock()
            private var count = 0
            func wake() { lock.withLock { count += 1 } }
            var value: Int { lock.withLock { count } }
        }
        let counter = WakeCounter()
        cursor.attach(token) { counter.wake() }
        cursor.start(width: 1920, height: 1080)
        cursor.setShape(revision: 1, rgba: Data(repeating: 255, count: 16 * 16 * 4),
                        width: 16, height: 16, widthFraction: 0.05, heightFraction: 0.10,
                        hotspotX: 0.01, hotspotY: 0.02)
        for i in 0...50 {
            cursor.setPosition(revision: 1, x: Double(i) / 100, y: 0.25, visible: true)
        }
        XCTAssertEqual(counter.value, 1)
        let state = try XCTUnwrap(cursor.take(token))
        let bounds = CGRect(x: 0, y: 0, width: 320, height: 600)
        let layout = try XCTUnwrap(state.geometry(in: bounds))
        XCTAssertEqual(layout.viewport, CGRect(x: 0, y: 210, width: 320, height: 180))
        XCTAssertEqual(layout.image.minX, 156.8, accuracy: 0.001)
        XCTAssertEqual(layout.image.minY, 41.4, accuracy: 0.001)
        XCTAssertEqual(layout.image.size, CGSize(width: 16, height: 18))

        let parent = CALayer()
        let overlay = MobileCursorOverlay(parent: parent)
        overlay.update(state, in: bounds)
        let clip = try XCTUnwrap(parent.sublayers?.first)
        XCTAssertFalse(clip.isHidden)
        XCTAssertNotNil(clip.sublayers?.first?.contents)
        XCTAssertTrue(clip.masksToBounds)
        cursor.appliedPosition(state)
        XCTAssertEqual(cursor.diagnostics()?["count"], 1)
        XCTAssertEqual(cursor.diagnostics()?["position_callbacks"], 51)
        cursor.detach(token)
        let next = UUID()
        cursor.attach(next) {}
        XCTAssertNil(cursor.take(token))
        cursor.setPosition(revision: 2, x: 0.5, y: 0.5, visible: true)
        overlay.update(cursor.take(next), in: bounds)
        XCTAssertTrue(clip.isHidden)
        cursor.setPosition(revision: 1, x: 0.5, y: 0.5, visible: true)
        cursor.setPosition(revision: 1, x: 0, y: 0, visible: false)
        XCTAssertNil(cursor.take(next)?.position)
        cursor.finish()
        overlay.update(cursor.take(next), in: bounds)
        XCTAssertNil(clip.sublayers?.first?.contents)
        overlay.remove()
        XCTAssertNil(clip.superlayer)
        cursor.setPosition(revision: 1, x: 0.5, y: 0.5, visible: true)
        XCTAssertNil(cursor.take(next)?.position)
    }

    func testNegotiatedDimensionsBoundDecoderAllocation() {
        let pipeline = MobileVideoPipeline()
        XCTAssertFalse(pipeline.start(width: 4096, height: 4096))
        XCTAssertFalse(pipeline.start(width: 1279, height: 720))
        XCTAssertTrue(pipeline.start(width: 1280, height: 720))
        XCTAssertFalse(decodeFixture(with: pipeline, frameID: 1))
        XCTAssertEqual(pipeline.statistics().input, 0)
    }

    func testDecoderPublishesNewestFrameAndCleansUpAcrossSessions() {
        let pipeline = MobileVideoPipeline()
        for session in 1...3 {
            XCTAssertTrue(pipeline.start(width: 320, height: 240))
            XCTAssertTrue(decodeFixture(with: pipeline, frameID: UInt64(session * 2)))
            XCTAssertTrue(decodeFixture(with: pipeline, frameID: UInt64(session * 2 + 1)))
            let statistics = pipeline.statistics()
            XCTAssertEqual(statistics.input, 2)
            XCTAssertEqual(statistics.decoded, 2)
            XCTAssertGreaterThan(statistics.decodeNanoseconds, 0)
            XCTAssertEqual(statistics.submitted, 0)
            XCTAssertEqual(statistics.dropped, 1)
            #if !targetEnvironment(simulator)
            XCTAssertEqual(statistics.hardwareDecoder, true)
            #endif
            pipeline.finish()
            XCTAssertFalse(decodeFixture(with: pipeline, frameID: UInt64(session * 2 + 2)))
        }
    }

    @MainActor
    func testDecodedFrameSubmitsThroughMetalKitWithoutPeriodicRedraw() async throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let previousWindow = scene.keyWindow
        let pipeline = MobileVideoPipeline()
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: MobileReceiverView(pipeline: pipeline))
        window.makeKeyAndVisible()
        defer {
            pipeline.finish()
            window.isHidden = true
            window.rootViewController = nil
            previousWindow?.makeKey()
        }

        XCTAssertTrue(pipeline.start(width: 320, height: 240))
        XCTAssertTrue(decodeFixture(with: pipeline, frameID: 1))
        for _ in 0..<100 {
            if pipeline.statistics().submitted == 1 { break }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(pipeline.statistics().submitted, 1)
        // Cursor-only updates must leave the last Metal desktop drawable alone.
        pipeline.cursor.setShape(revision: 1, rgba: Data(repeating: 255, count: 4),
                                 width: 1, height: 1, widthFraction: 0.01, heightFraction: 0.01,
                                 hotspotX: 0, hotspotY: 0)
        for i in 0...100 {
            pipeline.cursor.setPosition(revision: 1, x: Double(i) / 100, y: 0.5, visible: true)
        }
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(pipeline.statistics().submitted, 1)
    }

    private func decodeFixture(with pipeline: MobileVideoPipeline, frameID: UInt64) -> Bool {
        // One 320 × 240 SDR solid-color IDR generated for this test. The AVCC slice
        // begins with its four-byte length and the parameter sets are separate.
        let sps = Data(base64Encoded: "Z0LAFdwUH7ARAAADAAEAAAMAeI8WL4A=")!
        let pps = Data(base64Encoded: "aM4PyA==")!
        let video = Data(base64Encoded:
            "AAAA+GWIhDoRigACAzHAAEB+OAAIIEnJycnJycnJycnJycnJycnJycnXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXg"
        )!
        return video.withUnsafeBytes { videoBytes in
            sps.withUnsafeBytes { spsBytes in
                pps.withUnsafeBytes { ppsBytes in
                    pipeline.decode(video: videoBytes, sps: spsBytes, pps: ppsBytes, frameID: frameID)
                }
            }
        }
    }
}
