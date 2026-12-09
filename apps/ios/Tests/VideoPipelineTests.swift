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
