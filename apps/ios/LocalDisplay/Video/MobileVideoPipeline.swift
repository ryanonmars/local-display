import CoreMedia
import CoreVideo
import Foundation
import IOSurface
import Metal
import OSLog
import QuartzCore
import VideoToolbox

// Snapshot and sort only when a diagnostic report is produced. No samples
// contain frame payloads, coordinates, device identifiers or remote timestamps.
struct MobileLatencySamples: Sendable {
    private var values = [Int]()
    private var count = 0
    private var maximum = 0

    mutating func append(seconds: Double) {
        guard seconds.isFinite, seconds >= 0, seconds < 86400 else { return }
        let us = Int(seconds * 1_000_000)
        if values.count < 512 { values.append(us) } else { values[count % 512] = us }
        count += 1
        maximum = max(maximum, us)
    }

    func report() -> [String: Int] {
        guard !values.isEmpty else { return ["count": 0] }
        let sorted = values.sorted()
        func percentile(_ p: Double) -> Int { sorted[Int(ceil(Double(sorted.count) * p)) - 1] }
        return ["count": count, "recent_count": sorted.count, "p50_us": percentile(0.50),
                "p95_us": percentile(0.95), "p99_us": percentile(0.99), "max_us": maximum]
    }
}

struct MobileVideoStatistics: Sendable {
    var submitted: UInt64 = 0
    var decoded: UInt64 = 0
    var decodeNanoseconds: UInt64 = 0
    var input: UInt64 = 0
    var dropped: UInt64 = 0
    var hardwareDecoder: Bool?
}

private let videoLogger = Logger(subsystem: "LocalDisplay", category: "Video")

// One decoder per stream. The Rust worker supplies validated AVCC slices.
final class MobileVideoPipeline: @unchecked Sendable {
    private let decoderLock = NSLock()
    #if LOCAL_DISPLAY_RECOVERY_BENCH
    private var previousCapture: UInt64 = 0
    private var rejectAfterIdle = false
    #endif
    private var frameTrace: FramePacingTrace?
    private var decoder: MobileH264Decoder?
    let display = MobileVideoDisplay()
    let cursor = MobileCursorDisplay()
    let device = MTLCreateSystemDefaultDevice()

    func start(width: Int, height: Int) -> Bool {
        decoderLock.withLock {
            decoder = nil
            display.finish()
            cursor.finish()
            guard (320...4096).contains(width), (200...4096).contains(height),
                  width.isMultiple(of: 2), height.isMultiple(of: 2),
                  width * height <= 4096 * 2160, device != nil
            else {
                return false
            }
            #if LOCAL_DISPLAY_RECOVERY_BENCH
            previousCapture = 0
            rejectAfterIdle = CommandLine.arguments.contains("--probe-idle-loss")
            #endif
            frameTrace = FramePacingTrace.enabled ? FramePacingTrace() : nil
            if frameTrace != nil {
                print("FRAME_PACING_TRACE start thermal=\(ProcessInfo.processInfo.thermalState.rawValue)")
            }
            decoder = MobileH264Decoder(width: width, height: height)
            display.start()
            cursor.start(width: width, height: height)
            return true
        }
    }

    func decode(video: UnsafeRawBufferPointer, sps: UnsafeRawBufferPointer,
                pps: UnsafeRawBufferPointer, frameID: UInt64, hostID: UInt64 = 0,
                readElapsedUs: UInt64 = 0) -> Bool {
        // Tokio owns the worker thread, so it has no run-loop autorelease pool.
        autoreleasepool {
            decoderLock.withLock {
                guard let decoder else { return false }
                do {
                    let started = DispatchTime.now().uptimeNanoseconds
                    frameTrace?.begin(frameID, row: .init(hostID: hostID, readUs: readElapsedUs,
                                                         keyframe: !sps.isEmpty, bytes: video.count,
                                                         decodeStart: CACurrentMediaTime()))
                    #if LOCAL_DISPLAY_RECOVERY_BENCH
                    // Refuse the first fresh input following a real pause. The
                    // fixture verifies this is its one and only desktop change.
                    if frameTrace != nil, rejectAfterIdle, previousCapture > 0,
                       hostID > previousCapture, hostID - previousCapture >= 1_000_000_000,
                       readElapsedUs >= 5_000_000 {
                        rejectAfterIdle = false
                        display.recordDecoderDrop()
                        print("FRAME_PACING_TRACE idle_loss input=\(frameID)")
                        return true
                    }
                    previousCapture = hostID
                    // Reproducible downstream stall on the media worker. The
                    // injected interval is included in input 240's trace and
                    // must be excluded from decoder service-time statistics.
                    if frameTrace != nil, frameID == 240,
                       CommandLine.arguments.contains("--probe-receiver-hold") {
                        Thread.sleep(forTimeInterval: 0.300)
                    }
                    // Dedicated signed test binary only. Withhold exactly one
                    // input, exercising the real return path for a missing
                    // synchronous output. No transport fault or bit corruption.
                    if frameTrace != nil, frameID == 240,
                       CommandLine.arguments.contains("--probe-reference-loss") {
                        display.recordDecoderDrop()
                        return true
                    }
                    // Exercise teardown and reconfiguration even if the repair
                    // has byte-identical parameter sets to the original stream.
                    if frameTrace != nil, frameID == 240,
                       CommandLine.arguments.contains("--probe-decoder-restart") {
                        _ = try decoder.missingOutput(status: kVTInvalidSessionErr)
                        display.recordDecoderDrop()
                        print("FRAME_PACING_TRACE decoder_restart input=240")
                        return true
                    }
                    #endif
                    switch try decoder.decode(video: video, sps: sps, pps: pps, frameID: frameID) {
                    case .waitingForParameterSets:
                        return true
                    case .dropped:
                        display.recordDecoderDrop()
                    case .frame(let buffer, let hardware):
                        frameTrace?.decoded(frameID, at: CACurrentMediaTime())
                        display.publish(
                            Picture(buffer: buffer, id: frameID, frameTrace: frameTrace),
                            decodeNanoseconds: DispatchTime.now().uptimeNanoseconds - started,
                            hardware: hardware
                        )
                    }
                    return true
                } catch {
                    videoLogger.error("VideoToolbox receiver failed: \(String(describing: error), privacy: .public)")
                    #if os(tvOS) && DEBUG
                    FileHandle.standardError.write(Data("VideoToolbox receiver failed: \(error)\n".utf8))
                    #endif
                    return false
                }
            }
        }
    }

    func statistics() -> MobileVideoStatistics {
        display.statistics()
    }

    func finish() {
        decoderLock.withLock {
            if let frameTrace {
                print("FRAME_PACING_TRACE end thermal=\(ProcessInfo.processInfo.thermalState.rawValue)")
                frameTrace.save()
            }
            frameTrace = nil
            decoder = nil
            display.finish()
            cursor.finish()
        }
    }
}

final class MobileH264Decoder {
    enum Output {
        case waitingForParameterSets
        case dropped
        case frame(CVPixelBuffer, hardware: Bool?)
    }

    enum Failure: Error {
        case missingParameterSet
        case unexpectedDimensions(CMVideoDimensions)
        case emptySample
        case native(OSStatus)
        case sessionCreation(OSStatus)
        case hardwareUnavailable
        case hardwareStatusUnavailable(OSStatus)
        case incompatiblePixelBuffer
    }

    // VideoToolbox's synchronous call joins the callback before returning, so
    // the decoder thread never accesses these fields while the callback writes.
    private final class SynchronousOutput: @unchecked Sendable {
        var status: OSStatus = noErr
        var buffer: CVPixelBuffer?
    }

    private let width: Int
    private let height: Int
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var hardware: Bool?
    private var checkedHardware = false

    init(width: Int, height: Int) {
        self.width = width
        self.height = height
    }

    deinit {
        invalidate()
    }

    private func invalidate() {
        if let session {
            VTDecompressionSessionInvalidate(session)
        }
        session = nil
        format = nil
        hardware = nil
        checkedHardware = false
    }

    // Only synchronous decode outcomes reach this path. A missing picture
    // reports zero output to the shared reference chain. Discard both the
    // session and cached format so even an unchanged SPS/PPS recreates the
    // decoder. Legacy streams wait for their next ordinary sync picture.
    func missingOutput(status: OSStatus) throws -> Output {
        switch status {
        case noErr, kVTInvalidSessionErr, kVTVideoDecoderReferenceMissingErr,
             kVTVideoDecoderBadDataErr, kVTVideoDecoderMalfunctionErr:
            invalidate()
            return .dropped
        default:
            throw Failure.native(status)
        }
    }

    private func configure(sps: UnsafeRawBufferPointer, pps: UnsafeRawBufferPointer) throws {
        guard let spsAddress = sps.bindMemory(to: UInt8.self).baseAddress,
              let ppsAddress = pps.bindMemory(to: UInt8.self).baseAddress,
              !sps.isEmpty, !pps.isEmpty
        else {
            throw Failure.missingParameterSet
        }

        var description: CMVideoFormatDescription?
        try check(CMVideoFormatDescriptionCreateFromH264ParameterSets(
            allocator: kCFAllocatorDefault, parameterSetCount: 2,
            parameterSetPointers: [spsAddress, ppsAddress],
            parameterSetSizes: [sps.count, pps.count], nalUnitHeaderLength: 4,
            formatDescriptionOut: &description
        ))
        guard let description else { throw Failure.missingParameterSet }
        let dimensions = CMVideoFormatDescriptionGetDimensions(description)
        guard dimensions.width == width, dimensions.height == height else {
            throw Failure.unexpectedDimensions(dimensions)
        }
        if let format, CMFormatDescriptionEqual(format, otherFormatDescription: description) {
            return
        }

        invalidate()
        #if targetEnvironment(simulator)
        let specification: CFDictionary? = nil
        #else
        let specification = [
            kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder as String: true
        ] as CFDictionary
        #endif
        let pixelAttributes: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any](),
            kCVPixelBufferMetalCompatibilityKey as String: true
        ]
        let status = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault, formatDescription: description,
            decoderSpecification: specification, imageBufferAttributes: pixelAttributes as CFDictionary,
            outputCallback: nil, decompressionSessionOut: &session
        )
        guard status == noErr else { throw Failure.sessionCreation(status) }
        guard let session else { throw Failure.hardwareUnavailable }
        // VideoToolbox defaults to real-time. Keep the hint explicit where supported.
        VTSessionSetProperty(session, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        format = description
    }

    func decode(video: UnsafeRawBufferPointer, sps: UnsafeRawBufferPointer,
                pps: UnsafeRawBufferPointer, frameID: UInt64) throws -> Output {
        if !sps.isEmpty || !pps.isEmpty {
            try configure(sps: sps, pps: pps)
        }
        guard let session, let format else { return .waitingForParameterSets }
        guard let memory = video.baseAddress, !video.isEmpty else { throw Failure.emptySample }

        // With both asynchronous and temporal processing flags clear, VideoToolbox
        // completes decoding and returns from the callback before this call returns.
        // CoreMedia borrows Rust's compressed payload only for that synchronous call.
        var block: CMBlockBuffer?
        try check(CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: UnsafeMutableRawPointer(mutating: memory),
            blockLength: video.count, blockAllocator: kCFAllocatorNull, customBlockSource: nil,
            offsetToData: 0, dataLength: video.count, flags: 0, blockBufferOut: &block
        ))
        var sample: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: .invalid, presentationTimeStamp: CMTime(value: Int64(clamping: frameID), timescale: 60),
            decodeTimeStamp: .invalid
        )
        var sampleSize = video.count
        try check(CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
            sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 1, sampleSizeArray: &sampleSize, sampleBufferOut: &sample
        ))
        guard let sample else { throw Failure.emptySample }

        let result = SynchronousOutput()
        let status = VTDecompressionSessionDecodeFrame(
            session, sampleBuffer: sample, flags: [], infoFlagsOut: nil,
            outputHandler: { status, flags, pixelBuffer, _, _ in
                result.status = status
                if !flags.contains(.frameDropped) { result.buffer = pixelBuffer }
            }
        )
        if status != noErr { return try missingOutput(status: status) }
        guard result.status == noErr, let output = result.buffer else {
            return try missingOutput(status: result.status)
        }

        if !checkedHardware {
            checkedHardware = true
            var value: Unmanaged<CFTypeRef>?
            let hardwareStatus = VTSessionCopyProperty(
                session, key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
                allocator: nil, valueOut: &value
            )
            if hardwareStatus == noErr {
                hardware = value?.takeRetainedValue() as? Bool
            }
            #if os(tvOS) && !targetEnvironment(simulator)
            if hardwareStatus == kVTPropertyNotSupportedErr {
                // Some Apple TVs decode successfully with RequireHardware but
                // do not expose the optional session property.
                hardware = true
            }
            #endif
            #if !targetEnvironment(simulator)
            if hardwareStatus != noErr, hardware != true {
                throw Failure.hardwareStatusUnavailable(hardwareStatus)
            }
            guard hardware == true else { throw Failure.hardwareUnavailable }
            #endif
        }

        let pixelFormat = CVPixelBufferGetPixelFormatType(output)
        guard CVPixelBufferGetIOSurface(output) != nil,
              pixelFormat == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange ||
              pixelFormat == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        else {
            throw Failure.incompatiblePixelBuffer
        }
        return .frame(output, hardware: hardware)
    }

    private func check(_ status: OSStatus) throws {
        if status != noErr { throw Failure.native(status) }
    }
}

// The decoder publishes retained, immutable IOSurface-backed buffers. Neither
// the mailbox nor the renderer writes to the buffer's storage.
struct Picture: @unchecked Sendable {
    let buffer: CVPixelBuffer
    let id: UInt64
    var frameTrace: FramePacingTrace? = nil
}

// No queue of encoded or decoded frames. Decoder input is synchronous and
// the GPU can work on one picture while the mailbox retains the newest one.
final class MobileVideoDisplay: @unchecked Sendable {
    struct Drawing: Sendable {
        let picture: Picture
        let isNew: Bool
        let generation: UInt64
        let sampledOfferTime: Double?
    }

    private let lock = NSLock()
    private var counters = MobileVideoStatistics()
    private var sampledPresentation = MobileLatencySamples()
    private var sampledOfferTime: Double?
    private var latest: Picture?
    private var pending = false
    private var pendingRepaint = false
    private var generation: UInt64 = 0
    private var active = false
    private var inFlight = false
    private var scheduled = false
    private var surface: UUID?
    private var wake: (@Sendable () -> Void)?

    func start() {
        lock.withLock {
            generation &+= 1
            counters = MobileVideoStatistics()
            sampledPresentation = MobileLatencySamples()
            latest = nil
            pending = false
            pendingRepaint = false
            active = true
        }
    }

    func finish() {
        lock.withLock {
            active = false
            latest = nil
            pending = false
            pendingRepaint = false
        }
    }

    func attach(_ token: UUID, wake: @escaping @Sendable () -> Void) {
        let notify = lock.withLock {
            surface = token
            scheduled = false
            pendingRepaint = false
            self.wake = wake
            return schedule()
        }
        notify?()
    }

    func detach(_ token: UUID) {
        lock.withLock {
            guard surface == token else { return }
            surface = nil
            wake = nil
            scheduled = false
            pendingRepaint = false
        }
    }

    func publish(_ picture: Picture, decodeNanoseconds: UInt64, hardware: Bool?) {
        let notify = lock.withLock {
            counters.input += 1
            counters.decoded += 1
            counters.decodeNanoseconds += decodeNanoseconds
            counters.hardwareDecoder = hardware
            if pending {
                counters.dropped += 1
            }
            let sample = counters.decoded.isMultiple(of: 16)
            if let trace = picture.frameTrace {
                let offered = CACurrentMediaTime()
                trace.offered(picture.id, at: offered, replacing: pending ? latest?.id : nil)
                sampledOfferTime = sample ? offered : nil
            } else {
                sampledOfferTime = sample ? CACurrentMediaTime() : nil
            }
            latest = picture
            pending = true
            return schedule()
        }
        notify?()
    }

    func presented(generation: UInt64, age: Double) {
        lock.withLock {
            if self.generation == generation { sampledPresentation.append(seconds: age) }
        }
    }

    func presentationDiagnostics() -> [String: Int] {
        lock.withLock { sampledPresentation }.report()
    }

    func recordDecoderDrop() {
        lock.withLock {
            counters.input += 1
            counters.dropped += 1
        }
    }

    func statistics() -> MobileVideoStatistics {
        lock.withLock { counters }
    }

    func take(_ token: UUID, repaint: Bool) -> Drawing? {
        lock.withLock {
            guard surface == token else { return nil }
            scheduled = false
            guard active, let picture = latest else { return nil }
            // A resize may be the last wakeup on a static desktop. Carry one
            // repaint through an in-flight draw, then consume it even if that
            // repaint cannot acquire a drawable. Never spin while hidden.
            if repaint { pendingRepaint = true }
            guard !inFlight, pending || pendingRepaint else { return nil }
            let drawing = Drawing(picture: picture, isNew: pending, generation: generation,
                                  sampledOfferTime: pending ? sampledOfferTime : nil)
            pending = false
            pendingRepaint = false
            inFlight = true
            return drawing
        }
    }

    func submit(_ drawing: Drawing) {
        lock.withLock {
            if drawing.generation == generation, drawing.isNew {
                counters.submitted += 1
            }
        }
    }

    func complete(_ drawing: Drawing, dropped: Bool) {
        let notify = lock.withLock {
            if drawing.generation == generation, drawing.isNew, dropped {
                counters.dropped += 1
            }
            inFlight = false
            return schedule()
        }
        notify?()
    }

    private func schedule() -> (@Sendable () -> Void)? {
        guard active, pending || pendingRepaint, !inFlight, !scheduled, let wake else { return nil }
        scheduled = true
        return wake
    }
}
