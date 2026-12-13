import CoreVideo
import Foundation
import SwiftUI
import UIKit
import VideoToolbox
import XCTest
@testable import LocalDisplay

final class VideoPipelineTests: XCTestCase {
    func testMotionRequestRechecksPowerDuringSustainedPlaybackAndRecovers() {
        var budget = RefreshBudget()
        XCTAssertTrue(budget.permits(at: 10) { true })
        XCTAssertTrue(budget.permits(at: 10.5) { XCTFail("redundant power query"); return false })
        XCTAssertFalse(budget.permits(at: 11) { false })
        XCTAssertFalse(budget.permits(at: 11.9) { XCTFail("power query on every picture"); return true })
        XCTAssertTrue(budget.permits(at: 12) { true })
    }

    func testLinkSamplesCountElapsedTicksWithoutTreatingThemAsDraws() {
        var sample = LinkSample()
        XCTAssertEqual(sample.rate, 0)
        for tick in [0, 1, 2, 2, 4] {
            sample.record(at: Double(tick) / 120, peak: 120)
        }
        XCTAssertEqual(sample.intervals, 3)
        XCTAssertEqual(sample.nearPeak, 2)
        XCTAssertEqual(sample.longest, 1.0 / 60, accuracy: 0.00001)
        XCTAssertEqual(sample.rate, 90, accuracy: 0.001)
    }

    func testMotionWindowExpiresAndRequiresNewInputAfterAStall() {
        var motion = MotionWindow()
        XCTAssertFalse(motion.active(at: 1))
        XCTAssertFalse(motion.offer(at: 1))
        XCTAssertFalse(motion.offer(at: 1.02))
        XCTAssertTrue(motion.offer(at: 1.04))
        XCTAssertTrue(motion.active(at: 1.15))
        XCTAssertFalse(motion.active(at: 1.17))
        XCTAssertFalse(motion.offer(at: 1.18))
        XCTAssertFalse(motion.offer(at: 1.5))
    }

    private final class WakeCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0
        func wake() { lock.withLock { count += 1 } }
        var value: Int { lock.withLock { count } }
    }

    private func mailboxBuffer() throws -> CVPixelBuffer {
        var buffer: CVPixelBuffer?
        XCTAssertEqual(CVPixelBufferCreate(nil, 32, 32, kCVPixelFormatType_32BGRA, nil, &buffer), kCVReturnSuccess)
        return try XCTUnwrap(buffer)
    }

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
        trace.offered(1, at: 1.02, replacing: nil)
        trace.offered(2, at: 2.021, replacing: 1)
        trace.submitting(2, at: 2.03, captureState: 0, drawStart: 2.023, acquireStart: 2.024, acquired: 2.027)
        trace.presented(2, at: 0)
        XCTAssertNil(trace.snapshot().rows[1].presented)
        XCTAssertEqual(trace.snapshot().rows[1].skipped, true)
        trace.presented(2, at: 2.04)
        // Completion and drawable callbacks can run in either order.
        trace.completed(2, at: 2.046, gpuStart: 2.031, gpuEnd: 2.033, failed: false)
        trace.presented(3, at: 3.04)
        let sample = trace.snapshot()
        XCTAssertEqual(sample.omitted, 1)
        XCTAssertEqual(sample.rows.map(\.readUs), [20, 40])
        XCTAssertEqual(sample.rows.map(\.keyframe), [false, true])
        XCTAssertNil(sample.rows[0].submit)
        XCTAssertNil(sample.rows[0].presented)
        XCTAssertNil(sample.rows[0].offerToPresent)
        XCTAssertNil(sample.rows[0].skipped)
        XCTAssertEqual(sample.rows[0].replaced, 2.021)
        XCTAssertEqual(sample.rows[1].captureState, 0)
        XCTAssertEqual(sample.rows[1].presented, 2.04)
        XCTAssertEqual(sample.rows[1].skipped, false)
        XCTAssertEqual(sample.rows[1].completion, 2.046)
        XCTAssertEqual(sample.rows[1].offerToPresent ?? -1, 0.019, accuracy: 1e-6)
        XCTAssertNil(sample.rows[1].replaced)
    }

    func testFramePacingCSVPreservesExistingFieldsAndUnavailableTimings() {
        let trace = FramePacingTrace(capacity: 1)
        trace.begin(1, row: .init(hostID: 9000, readUs: 500, keyframe: true, bytes: 72, decodeStart: 1))
        trace.decoded(1, at: 1.002)
        trace.offered(1, at: 1.003, replacing: nil)
        trace.submitting(1, at: 1.007, captureState: 0, drawStart: 1.004, acquireStart: 1.005, acquired: 1.006)
        trace.completed(1, at: 1.008, gpuStart: 0, gpuEnd: 0, failed: true)
        let header = FramePacingTrace.Row.header.components(separatedBy: ",")
        let row = trace.snapshot().rows[0].csv(sequence: 1).components(separatedBy: ",")
        XCTAssertEqual(header.count, row.count)
        XCTAssertEqual(Array(row.prefix(10)), ["1", "9000", "500", "1", "72", "1000000",
                                              "1002000", "1007000", "", "0"])
        let values = Dictionary(uniqueKeysWithValues: zip(header, row))
        XCTAssertEqual(values["offered_us"], "1003000")
        XCTAssertEqual(values["draw_start_us"], "1004000")
        XCTAssertEqual(values["acquire_start_us"], "1005000")
        XCTAssertEqual(values["acquired_us"], "1006000")
        XCTAssertEqual(values["gpu_start_us"], "")
        XCTAssertEqual(values["gpu_end_us"], "")
        XCTAssertEqual(values["completion_us"], "1008000")
        XCTAssertEqual(values["render_failed_us"], "1008000")
        XCTAssertEqual(values["offer_to_present_us"], "")
        XCTAssertEqual(values["presentation_skipped"], "")
    }

    func testFramePacingReplacementOnlyMarksWaitingPictures() throws {
        let buffer = try mailboxBuffer()
        let display = MobileVideoDisplay()
        let surface = UUID()
        display.start()
        display.attach(surface) {}
        let trace = FramePacingTrace(capacity: 3)
        func offer(_ id: UInt64) {
            trace.begin(id, row: .init(hostID: 99, readUs: 1, keyframe: false, bytes: 5, decodeStart: 1))
            display.publish(Picture(buffer: buffer, id: id, frameTrace: trace), decodeNanoseconds: 120, hardware: nil)
        }
        offer(1)
        offer(2)
        let drawing = try XCTUnwrap(display.take(surface, repaint: false))
        offer(3)
        display.complete(drawing, dropped: false)
        let rows = trace.snapshot().rows
        XCTAssertNotNil(rows[0].replaced)
        XCTAssertEqual(rows[0].replaced, rows[1].offered)
        XCTAssertNil(rows[1].replaced)
        XCTAssertNil(rows[2].replaced)
    }

    func testRotationDuringInFlightDrawSchedulesOneStaticRepaintEvenOnFailure() throws {
        let display = MobileVideoDisplay()
        let surface = UUID()
        let counter = WakeCounter()
        display.start()
        display.attach(surface) { counter.wake() }
        display.publish(Picture(buffer: try mailboxBuffer(), id: 1), decodeNanoseconds: 120, hardware: nil)
        let drawing = try XCTUnwrap(display.take(surface, repaint: false))
        display.submit(drawing)
        XCTAssertNil(display.take(surface, repaint: true))
        XCTAssertNil(display.take(surface, repaint: true))
        XCTAssertEqual(counter.value, 1)
        display.complete(drawing, dropped: false)
        XCTAssertEqual(counter.value, 2)
        let repaint = try XCTUnwrap(display.take(surface, repaint: false))
        XCTAssertEqual(repaint.picture.id, drawing.picture.id)
        XCTAssertFalse(repaint.isNew)
        display.complete(repaint, dropped: true)
        XCTAssertEqual(counter.value, 2)
        XCTAssertNil(display.take(surface, repaint: false))
        XCTAssertEqual(display.statistics().submitted, 1)
        XCTAssertEqual(display.statistics().dropped, 0)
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

    func testDecoderDiscardsStaleReferencesAndRestartsWithIdenticalParameterSets() throws {
        let decoder = MobileH264Decoder(width: 320, height: 240)
        let faults: [OSStatus] = [kVTInvalidSessionErr, kVTVideoDecoderReferenceMissingErr,
                                  kVTVideoDecoderBadDataErr, kVTVideoDecoderMalfunctionErr, noErr]
        try withFixture { video, sps, pps in
            let empty = UnsafeRawBufferPointer(start: nil, count: 0)
            var frameID: UInt64 = 0
            func decode(sync: Bool) throws -> MobileH264Decoder.Output {
                frameID += 1
                return try decoder.decode(video: video, sps: sync ? sps : empty,
                                          pps: sync ? pps : empty, frameID: frameID)
            }
            guard case .frame = try decode(sync: true) else { return XCTFail("initial sync") }
            for fault in faults {
                guard case .dropped = try decoder.missingOutput(status: fault) else {
                    return XCTFail("missing output should request repair")
                }
                guard case .waitingForParameterSets = try decode(sync: false) else {
                    return XCTFail("stale session consumed input without parameter sets")
                }
                guard case .frame = try decode(sync: true) else { return XCTFail("repair sync") }
            }
        }
    }

    func testDecoderDoesNotRetryConfigurationOrAuthorizationFailures() {
        let decoder = MobileH264Decoder(width: 320, height: 240)
        for fault in [kVTVideoDecoderUnsupportedDataFormatErr, kVTVideoDecoderAuthorizationErr,
                      kVTParameterErr, kVTAllocationFailedErr] {
            XCTAssertThrowsError(try decoder.missingOutput(status: fault))
        }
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
        withFixture { video, sps, pps in
            pipeline.decode(video: video, sps: sps, pps: pps, frameID: frameID)
        }
    }

    private func withFixture<T>(_ body: (UnsafeRawBufferPointer, UnsafeRawBufferPointer,
                                         UnsafeRawBufferPointer) throws -> T) rethrows -> T {
        // One 320 × 240 SDR solid-color IDR generated for this test. The AVCC slice
        // begins with its four-byte length and the parameter sets are separate.
        let sps = Data(base64Encoded: "Z0LAFdwUH7ARAAADAAEAAAMAeI8WL4A=")!
        let pps = Data(base64Encoded: "aM4PyA==")!
        let video = Data(base64Encoded:
            "AAAA+GWIhDoRigACAzHAAEB+OAAIIEnJycnJycnJycnJycnJycnJycnXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXg"
        )!
        return try video.withUnsafeBytes { videoBytes in
            try sps.withUnsafeBytes { spsBytes in
                try pps.withUnsafeBytes { ppsBytes in
                    try body(videoBytes, spsBytes, ppsBytes)
                }
            }
        }
    }
}
