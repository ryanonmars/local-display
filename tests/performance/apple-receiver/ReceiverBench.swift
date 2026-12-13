import CoreVideo
import Foundation
import Metal
import QuartzCore

enum Stage: String { case decode, present, surface }

private struct Sample {
    var sps = Data()
    var pps = Data()
    var video = Data()
}

// The existing 360-frame receiver fixtures use access-unit delimiters and IDRs
// at the clip boundary. Prepare AVCC off the clock, identically for every run.
private func loadFixture(_ url: URL) throws -> [Sample] {
    let data = try Data(contentsOf: url)
    var samples = [Sample]()
    var current = Sample()
    try data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
        let b = raw.bindMemory(to: UInt8.self)
        var start: Int?
        func consume(_ end: Int) throws {
            guard let start, end > start else { return }
            let bytes = Data(b[start..<end])
            switch b[start] & 31 {
            case 9:
                if !current.video.isEmpty { samples.append(current) }
                current = Sample()
            case 7: current.sps = bytes
            case 8: current.pps = bytes
            case 1, 5:
                var size = UInt32(bytes.count).bigEndian
                withUnsafeBytes(of: &size) { current.video.append(contentsOf: $0) }
                current.video.append(bytes)
            case 6, 12: break
            default: throw Usage("Unsupported fixture NAL unit")
            }
        }
        var index = 0
        var zeros = 0
        while index < b.count {
            if b[index] == 1 && zeros >= 2 {
                try consume(index - zeros)
                start = index + 1
            }
            zeros = b[index] == 0 ? zeros + 1 : 0
            index += 1
        }
        try consume(index - zeros)
        if !current.video.isEmpty { samples.append(current) }
    }
    guard samples.count == 360, !samples[0].sps.isEmpty, !samples[0].pps.isEmpty
    else { throw Usage("Expected the 360-frame AUD-delimited synthetic fixture from build-receiver-bench-fixtures.sh.") }
    return samples
}

func summary(_ values: [Double]) -> [String: Any] {
    let sorted = values.sorted()
    guard !sorted.isEmpty else { return ["count": 0] }
    func at(_ q: Double) -> Double {
        let index = max(0, Int(ceil(Double(sorted.count) * q)) - 1)
        return (sorted[index] * 1_000_000).rounded() / 1000
    }
    return ["count": sorted.count, "p50_ms": at(0.5), "p95_ms": at(0.95),
            "p99_ms": at(0.99), "max_ms": at(1),
            "over_25ms": values.filter { $0 > 0.025 }.count,
            "over_50ms": values.filter { $0 > 0.050 }.count]
}

struct Output {
    let frame: Int
    let deadline: Double
    let time: Double
    var submitted: Double? = nil
}

func syntheticNV12(width: Int, height: Int, phase: Int) throws -> CVPixelBuffer {
    let attrs: [String: Any] = [
        kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        kCVPixelBufferMetalCompatibilityKey as String: true
    ]
    var value: CVPixelBuffer?
    guard CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                              attrs as CFDictionary, &value) == 0, let source = value
    else { throw Usage("Could not allocate the NV12 IOSurface") }
    guard CVPixelBufferLockBaseAddress(source, []) == 0 else { throw Usage("Could not fill the source") }
    defer { CVPixelBufferUnlockBaseAddress(source, []) }
    for plane in 0..<2 {
        guard let address = CVPixelBufferGetBaseAddressOfPlane(source, plane) else { throw Usage("Missing plane") }
        let rows = CVPixelBufferGetHeightOfPlane(source, plane)
        let stride = CVPixelBufferGetBytesPerRowOfPlane(source, plane)
        for y in 0..<rows {
            memset(address + y * stride, plane == 0 ? 64 + Int32((y + phase) / 9 % 24) : 128, stride)
        }
    }
    return source
}

private final class Presentation {
    let layer: CAMetalLayer
    let queue: MTLCommandQueue
    let state: MTLRenderPipelineState
    let cache: CVMetalTextureCache
    let source: CVPixelBuffer
    let lock = NSLock()
    var outputs = [Output]()
    var gpuTimes = [Double]()
    var gpuErrors = 0
    var acquisitionTimes = [Double]()
    let gpu = DispatchSemaphore(value: 1)
    let callbacks = DispatchGroup()
    var misses = 0

    init(_ layer: CAMetalLayer, width: Int, height: Int) throws {
        guard let device = layer.device, let queue = device.makeCommandQueue(),
              let library = device.makeDefaultLibrary(),
              let vs = library.makeFunction(name: "local_display_video_vertex"),
              let fs = library.makeFunction(name: "local_display_video_fragment")
        else { throw Usage("Missing Metal device, queue, or production video shader") }
        self.layer = layer
        self.queue = queue
        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.vertexFunction = vs
        descriptor.fragmentFunction = fs
        descriptor.colorAttachments[0].pixelFormat = .bgra8Unorm
        state = try device.makeRenderPipelineState(descriptor: descriptor)
        var cache: CVMetalTextureCache?
        guard CVMetalTextureCacheCreate(nil, nil, device, nil, &cache) == 0, let cache
        else { throw Usage("Could not create the NV12 texture cache") }
        self.cache = cache
        self.source = try syntheticNV12(width: width, height: height, phase: 0)
    }

    func textures() throws -> [CVMetalTexture] {
        try [MTLPixelFormat.r8Unorm, .rg8Unorm].enumerated().map { plane, format in
            var value: CVMetalTexture?
            guard CVMetalTextureCacheCreateTextureFromImage(nil, cache, source, nil, format,
                CVPixelBufferGetWidthOfPlane(source, plane), CVPixelBufferGetHeightOfPlane(source, plane),
                plane, &value) == 0, let value else { throw Usage("Could not map the NV12 texture") }
            return value
        }
    }

    func draw(frame: Int, deadline: Double, measured: Bool) throws {
        guard gpu.wait(timeout: .now()) == .success else {
            if measured { misses += 1 }
            return
        }
        var committed = false
        defer { if !committed { gpu.signal() } }
        let planes = try textures()
        let acquireStart = measured ? CACurrentMediaTime() : 0
        guard let drawable = layer.nextDrawable(), let command = queue.makeCommandBuffer()
        else { if measured { misses += 1 }; return }
        if measured { acquisitionTimes.append(CACurrentMediaTime() - acquireStart) }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .dontCare
        pass.colorAttachments[0].storeAction = .store
        guard let encoder = command.makeRenderCommandEncoder(descriptor: pass) else { throw Usage("Metal encoder unavailable") }
        var scale = SIMD2<Float>(1, 1)
        // Small luminance change distinguishes images without flashing or CPU pixel copies.
        let conversion = [SIMD4<Float>(Float(frame % 32) / 4096, 1, 128.0/255.0, 1),
                          SIMD4<Float>(1.5748, -0.187324, -0.468124, 1.8556)]
        encoder.setRenderPipelineState(state)
        encoder.setVertexBytes(&scale, length: MemoryLayout.size(ofValue: scale), index: 0)
        conversion.withUnsafeBytes { bytes in
            encoder.setFragmentBytes(bytes.baseAddress!, length: bytes.count, index: 0)
        }
        for plane in 0..<2 { encoder.setFragmentTexture(CVMetalTextureGetTexture(planes[plane]), index: plane) }
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        encoder.endEncoding()
        if measured {
            let submitted = CACurrentMediaTime()
            callbacks.enter()
            drawable.addPresentedHandler { [self] shown in
                lock.withLock { outputs.append(Output(frame: frame, deadline: deadline, time: shown.presentedTime, submitted: submitted)) }
                callbacks.leave()
            }
        }
        callbacks.enter()
        command.addCompletedHandler { [self] done in
            withExtendedLifetime(planes) {
                if measured {
                    lock.withLock {
                        if done.status == .completed, done.gpuEndTime > done.gpuStartTime {
                            gpuTimes.append(done.gpuEndTime - done.gpuStartTime)
                        } else if done.status == .error { gpuErrors += 1 }
                    }
                }
                gpu.signal()
                callbacks.leave()
            }
        }
        command.present(drawable)
        committed = true
        command.commit()
    }
}

func benchmark(stage: Stage, width: Int, height: Int, layer: CAMetalLayer, fixtures: URL,
               surface: MobileVideoPipeline?, seconds: Int, fixture: ArrivalFixture) throws -> [String: Any] {
    let warmup = fixture.firstMeasured, measured = fixture.offsets.count - warmup
    var measuredUsage = rusage()
    let rssAtStart = getrusage(RUSAGE_SELF, &measuredUsage) == 0 ? measuredUsage.ru_maxrss : 0
    var output = [Output]()
    var calls = [Double]()
    var wake = [Double]()
    let samples = stage == .decode ? try loadFixture(fixtures.appendingPathComponent("\(height)p60.h264")) : []
    let pipeline = stage == .decode ? MobileVideoPipeline() : nil
    if let pipeline, !pipeline.start(width: width, height: height) { throw Usage("Decoder startup failed") }
    defer { pipeline?.finish() }
    let render = stage == .present ? try Presentation(layer, width: width, height: height) : nil
    #if LOCAL_DISPLAY_RECEIVER_BENCH
    let pictures: [CVPixelBuffer]
    if stage == .surface {
        guard let surface else { throw Usage("Missing mobile receiver view") }
        surface.display.start()
        pictures = try (0..<8).map { try syntheticNV12(width: width, height: height, phase: $0) }
    } else { pictures = [] }
    defer { surface?.display.finish() }
    #else
    guard stage != .surface else { throw Usage("The production MTKView probe runs on iOS") }
    #endif
    #if LOCAL_DISPLAY_RECEIVER_BENCH
    let overlay = stage == .surface && CommandLine.arguments.contains("--cursor-overlay")
    let cursorTimer = overlay ? surface.map { cursorFixture($0.cursor, width: width, height: height) } : nil
    defer { cursorTimer?.cancel(); surface?.cursor.finish() }
    #endif
    let initialThermal = ProcessInfo.processInfo.thermalState.rawValue
    let epoch = CACurrentMediaTime() + 0.1
    #if LOCAL_DISPLAY_RECEIVER_BENCH
    ReceiverSurfaceProbe.shared.prepare(epoch: epoch, fixture: fixture)
    #endif
    for (frame, offset) in fixture.offsets.enumerated() {
        let deadline = epoch + offset
        let delay = deadline - CACurrentMediaTime()
        if delay > 0 { Thread.sleep(forTimeInterval: delay) }
        let now = CACurrentMediaTime()
        if frame >= warmup { wake.append(now - deadline) }
        try autoreleasepool {
            if let pipeline {
                let sample = samples[frame % samples.count]
                let ok = sample.video.withUnsafeBytes { video in
                    sample.sps.withUnsafeBytes { sps in
                        sample.pps.withUnsafeBytes { pps in
                            pipeline.decode(video: video, sps: sps, pps: pps, frameID: UInt64(frame))
                        }
                    }
                }
                let end = CACurrentMediaTime()
                guard ok else { throw Usage("Decoder rejected frame \(frame)") }
                if frame >= warmup {
                    output.append(Output(frame: frame, deadline: deadline, time: end))
                    calls.append(end - now)
                }
            } else if let render {
                try render.draw(frame: frame, deadline: deadline, measured: frame >= warmup)
                if frame >= warmup { calls.append(CACurrentMediaTime() - now) }
            } else {
                #if LOCAL_DISPLAY_RECEIVER_BENCH
                surface?.display.publish(Picture(buffer: pictures[frame % pictures.count], id: UInt64(frame)),
                                         decodeNanoseconds: 0, hardware: nil)
                if frame >= warmup { calls.append(CACurrentMediaTime() - now) }
                #endif
            }
        }
    }
    var result: [String: Any] = ["stage": stage.rawValue, "width": width, "height": height, "target_hz": 60,
                                "warmup": warmup, "offered": measured, "seconds": seconds,
                                "arrival_pattern": fixture.pattern,
                                "wake_lateness": summary(wake),
                                "stage_call": summary(calls)]
    result["resident_peak_at_start_bytes"] = rssAtStart
    if getrusage(RUSAGE_SELF, &measuredUsage) == 0 { result["resident_peak_bytes"] = measuredUsage.ru_maxrss }
    result["thermal_initial"] = initialThermal
    result["thermal_final"] = ProcessInfo.processInfo.thermalState.rawValue
    #if LOCAL_DISPLAY_RECEIVER_BENCH
    result["cursor_fixture_enabled"] = overlay
    result["two_drawables"] = CommandLine.arguments.contains("--two-drawables")
    result["immediate_draw"] = CommandLine.arguments.contains("--immediate-draw")
    result["motion_refresh_requested"] = CommandLine.arguments.contains("--fresh-drawables")
    result["foreground_interruptions"] = ReceiverSurfaceProbe.shared.interruptionCount
    if let surface {
        let probe = ReceiverSurfaceProbe.shared
        let collected = probe.finish(lastFrame: warmup + measured - 1)
        output = collected.output
        result.merge(collected.metrics) { _, new in new }
        result["mailbox_dropped_including_warmup"] = surface.statistics().dropped
    }
    #endif
    if let pipeline {
        let stats = pipeline.statistics()
        guard stats.decoded == warmup + measured else { throw Usage("Some decoded outputs were missing. Recheck stream and fixture.") }
        result["hardware_decoder"] = stats.hardwareDecoder
    }
    if let render {
        let drained = render.callbacks.wait(timeout: .now() + 3) == .success
        render.lock.withLock {
            output = render.outputs.filter { $0.time > 0 }.sorted { $0.frame < $1.frame }
            result["gpu_execution"] = summary(render.gpuTimes)
            result["gpu_errors"] = render.gpuErrors
            result["unshown_drawables"] = render.outputs.count - output.count
            result["missing_presentation_callbacks"] = render.acquisitionTimes.count - render.outputs.count
        }
        result["drained"] = drained
        result["admission_misses"] = render.misses
        result["submitted"] = render.acquisitionTimes.count
        result["drawable_acquisition"] = summary(render.acquisitionTimes)
        result["drawable_width"] = Int(layer.drawableSize.width)
        result["drawable_height"] = Int(layer.drawableSize.height)
    }
    // Count the first actual presentation of each synthetic source frame.
    let earliest = Dictionary(grouping: output, by: \.frame).values.compactMap { frames in
        frames.min { $0.time < $1.time }
    }
    let ordered = earliest.sorted { $0.time < $1.time }
    result["outputs"] = ordered.count
    result["unique_output_fps"] = Double(ordered.count) / Double(seconds)
    result["duplicate_outputs"] = output.count - ordered.count
    result["source_deadline_to_output"] = summary(ordered.map { $0.time - $0.deadline })
    result["offer_to_output"] = summary(ordered.map { $0.time - $0.deadline - wake[$0.frame - warmup] })
    let pairs = zip(ordered, ordered.dropFirst())
    result["output_gap"] = summary(pairs.map { $1.time - $0.time })
    if stage != .decode {
        // An estimate of refresh slots holding the previous image. The actual
        // number of repeated HDMI frames is not exposed by Metal.
        result["estimated_held_refresh_slots"] = pairs.reduce(0) {
            $0 + max(0, Int((($1.1.time - $1.0.time) * 60).rounded()) - 1)
        }
    }
    result["longest_gaps"] = pairs.sorted { a, b in
        a.1.time - a.0.time > b.1.time - b.0.time
    }.prefix(5).map { previous, next in
        ["previous_id": previous.frame, "next_id": next.frame,
         "gap_ms": (next.time - previous.time) * 1000, "next_wake_late_ms": wake[next.frame - warmup] * 1000]
        as [String: Any]
    }
    if stage != .decode {
        // Age just before a fresh drawable replaces the previous image, including
        // time spent holding an image during a stall between successful callbacks.
        result["submit_to_drawable"] = summary(ordered.compactMap { frame in
            frame.submitted.map { frame.time - $0 }
        })
        result["held_image_peak_age"] = summary(pairs.map { $1.time - $0.deadline })
        result["held_image_over_50ms_seconds"] = pairs.reduce(0.0) { sum, pair in
            sum + max(0, pair.1.time - max(pair.0.time, pair.0.deadline + 0.050))
        }
    }
    return result
}
