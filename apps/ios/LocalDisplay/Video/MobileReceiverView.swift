import CoreVideo
import MetalKit
import OSLog
import SwiftUI

struct MobileReceiverView: UIViewRepresentable {
    let pipeline: MobileVideoPipeline
    var input: TouchSurface.Binding? = nil

    func makeUIView(context: Context) -> MTKView {
        let view = PlaybackSurface(frame: .zero, device: pipeline.device)
        view.bind(pipeline)
        view.touchSurface.configure(input)
        return view
    }

    func updateUIView(_ view: MTKView, context: Context) {
        guard let view = view as? PlaybackSurface else { return }
        view.bind(pipeline)
        view.touchSurface.configure(input)
    }

    static func dismantleUIView(_ view: MTKView, coordinator: ()) {
        (view as? PlaybackSurface)?.unbind()
    }

    nonisolated static func aspectScale(video: CGSize, drawable: CGSize) -> SIMD2<Float> {
        guard video.width > 0, video.height > 0, drawable.width > 0, drawable.height > 0
        else { return .zero }
        let source = video.width / video.height
        let destination = drawable.width / drawable.height
        return source > destination
            ? SIMD2(1, Float(destination / source))
            : SIMD2(Float(source / destination), 1)
    }
}

// A diagnostic opt-in. Keep the producer at its negotiated cadence. Ask the
// compositor for shorter intervals only while frames are actually arriving.
struct MotionWindow {
    private var last: CFTimeInterval?
    private var consecutive = 0

    mutating func offer(at now: CFTimeInterval) -> Bool {
        consecutive = active(at: now) ? min(3, consecutive + 1) : 1
        last = now
        return consecutive == 3
    }

    func active(at now: CFTimeInterval) -> Bool {
        guard let last else { return false }
        return now >= last && now - last < 0.125
    }
}

// Only the opt-in high-refresh request is affected. Reassess even during a
// continuous movie without querying the power service on every picture.
struct RefreshBudget {
    private var nextCheck: CFTimeInterval = 0
    private var allowed = false

    mutating func permits(at now: CFTimeInterval, check: () -> Bool) -> Bool {
        if now >= nextCheck {
            allowed = check()
            nextCheck = now + 1
        }
        return allowed
    }
}

// Distinguish actual link ticks from the requested peak and from presented
// video. Capture no frame data and log once when the motion request ends.
struct LinkSample {
    private var previous: CFTimeInterval?
    private var elapsed: CFTimeInterval = 0
    private(set) var intervals = 0
    private(set) var longest: CFTimeInterval = 0
    private(set) var nearPeak = 0
    var rate: Double { elapsed > 0 ? Double(intervals) / elapsed : 0 }

    mutating func record(at now: CFTimeInterval, peak: Float) {
        if let previous {
            let interval = now - previous
            guard interval > 0 else { return }
            elapsed += interval
            intervals += 1
            longest = max(interval, longest)
            if interval * Double(peak) <= 1.25 { nearPeak += 1 }
        }
        previous = now
    }
}

@MainActor
private final class PlaybackSurface: MTKView {
    let touchSurface = TouchSurface()

    private lazy var pencilHover: UIHoverGestureRecognizer = {
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(hovered(_:)))
        hover.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.pencil.rawValue)]
        hover.cancelsTouchesInView = false
        return hover
    }()

    @objc private func hovered(_ hover: UIHoverGestureRecognizer) {
        guard hover.state == .began || hover.state == .changed, hover.zOffset > 0,
              window?.windowScene?.activationState == .foregroundActive else { return }
        touchSurface.hover(hover.location(in: self))
    }

    var pipeline: MobileVideoPipeline?
    private var renderer: MobileMetalRenderer?
    private let surface = UUID()
    private var cursorOverlay: MobileCursorOverlay?
    private var cursorState: CursorSnapshot?
    private static let probe = CommandLine.arguments.contains("--fresh-drawables")
        && Bundle.main.object(forInfoDictionaryKey: "CADisableMinimumFrameDurationOnPhone") as? Bool == true
    private var motion = MotionWindow()
    private var budget = RefreshBudget()
    private var linkSample = LinkSample()
    private var refresh: CADisplayLink?

    private func endRefresh() {
        refresh?.invalidate()
        refresh = nil
        motion = MotionWindow()
        if linkSample.intervals > 0 {
            let marker = "FRAME_PACING_TRACE link intervals=\(linkSample.intervals) near_peak=\(linkSample.nearPeak) mean_hz=\(linkSample.rate) max_ms=\(1000 * linkSample.longest)\n"
            FileHandle.standardError.write(Data(marker.utf8))
            linkSample = LinkSample()
        }
    }

    @objc private func checkIdle(_ link: CADisplayLink) {
        if !motion.active(at: CACurrentMediaTime()) || window?.windowScene?.activationState != .foregroundActive {
            endRefresh()
        } else if FramePacingTrace.enabled {
            linkSample.record(at: link.timestamp, peak: link.preferredFrameRateRange.maximum)
        }
    }

    private func drawIfMoving() -> Bool {
        let now = CACurrentMediaTime()
        guard let scene = window?.windowScene, scene.activationState == .foregroundActive,
              scene.screen.maximumFramesPerSecond > 60,
              motion.offer(at: now) else { return false }
        guard budget.permits(at: now, check: {
            !ProcessInfo.processInfo.isLowPowerModeEnabled &&
                ProcessInfo.processInfo.thermalState.rawValue < ProcessInfo.ThermalState.serious.rawValue
        }) else {
            if refresh != nil { endRefresh() }
            return false
        }
        if refresh == nil {
            // The link never issues draws. The single-flight mailbox wakes
            // Metal once for each newest pending picture, including after idle.
            let link = CADisplayLink(target: self, selector: #selector(checkIdle(_:)))
            let peak = Float(scene.screen.maximumFramesPerSecond)
            link.preferredFrameRateRange = CAFrameRateRange(minimum: peak, maximum: peak, preferred: peak)
            link.add(to: .main, forMode: .common)
            refresh = link
            if FramePacingTrace.enabled {
                let marker = "FRAME_PACING_TRACE motion requested_hz=\(Int(peak))\n"
                FileHandle.standardError.write(Data(marker.utf8))
            }
        }
        draw()
        return true
    }

    func bind(_ pipeline: MobileVideoPipeline) {
        guard self.pipeline !== pipeline else { return }
        unbind()
        self.pipeline = pipeline
        isMultipleTouchEnabled = true
        if pencilHover.view == nil { addGestureRecognizer(pencilHover) }
        isPaused = true
        enableSetNeedsDisplay = true
        autoResizeDrawable = true
        colorPixelFormat = .bgra8Unorm
        clearColor = MTLClearColorMake(0, 0, 0, 1)
        backgroundColor = .black
        isOpaque = true
        if let metalLayer = layer as? CAMetalLayer {
            #if LOCAL_DISPLAY_RECEIVER_BENCH
            if CommandLine.arguments.contains("--two-drawables") { metalLayer.maximumDrawableCount = 2 }
            #endif
            metalLayer.colorspace = CGColorSpace(name: CGColorSpace.itur_709)
        }
        do {
            renderer = try MobileMetalRenderer(view: self, display: pipeline.display, surface: surface)
        } catch {
            Logger(subsystem: "LocalDisplay", category: "Video")
                .error("Metal receiver setup failed: \(String(describing: error), privacy: .public)")
            return
        }
        delegate = renderer
        pipeline.cursor.attach(surface) { [weak self] in
            DispatchQueue.main.async { [weak self] in self?.updateCursor() }
        }
        pipeline.display.attach(surface) { [weak self] in
            DispatchQueue.main.async { [weak self] in
                if Self.probe, self?.drawIfMoving() == true { return }
                #if LOCAL_DISPLAY_RECEIVER_BENCH
                if Self.immediateDraw {
                    self?.draw()
                    return
                }
                #endif
                self?.setNeedsDisplay()
            }
        }
    }

    #if LOCAL_DISPLAY_RECEIVER_BENCH
    static let immediateDraw = CommandLine.arguments.contains("--immediate-draw")
    #endif

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        touchSurface.handle(touches, phase: .began, view: self)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        touchSurface.handle(touches, phase: .moved, view: self)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        touchSurface.handle(touches, phase: .ended, view: self)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        touchSurface.handle(touches, phase: nil, view: self)
    }

    func unbind() {
        touchSurface.update(nil)
        touchSurface.configure(nil)
        endRefresh()
        pipeline?.display.detach(surface)
        pipeline?.cursor.detach(surface)
        cursorState = nil
        cursorOverlay?.remove()
        cursorOverlay = nil
        pipeline = nil
        delegate = nil
        renderer = nil
    }

    private func updateCursor() {
        guard let cursor = pipeline?.cursor.take(surface) else { return }
        cursorState = cursor
        if cursor.shape != nil && cursorOverlay == nil {
            cursorOverlay = MobileCursorOverlay(parent: layer)
        }
        if cursorOverlay?.update(window == nil ? nil : cursor, in: bounds) == true {
            pipeline?.cursor.appliedPosition(cursor)
            #if LOCAL_DISPLAY_RECEIVER_BENCH
            ReceiverSurfaceProbe.shared.appliedCursor(sampleTime: cursor.sampleTime)
            #endif
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        if let viewport = touchSurface.viewport, viewport.bounds != bounds { touchSurface.update(nil) }
        cursorOverlay?.update(window == nil ? nil : cursorState, in: bounds)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil { touchSurface.update(nil) }
        cursorOverlay?.update(window == nil ? nil : cursorState, in: bounds)
        if window != nil { setNeedsDisplay() } else { endRefresh() }
    }
}

@MainActor
private final class MobileMetalRenderer: NSObject, MTKViewDelegate {
    private enum Failure: Error { case metalUnavailable, textureCacheUnavailable }

    // CoreVideo owns the IOSurface. Retain the pixel buffer and the zero-copy
    // Metal texture wrappers together until the GPU completes the draw.
    private struct Textures: @unchecked Sendable {
        let picture: Picture
        let luma: CVMetalTexture
        let chroma: CVMetalTexture
    }

    private struct ColorConversion {
        var offsetAndScale: SIMD4<Float>
        var colorMatrix: SIMD4<Float>

        init(buffer: CVPixelBuffer) {
            let fullRange = CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
            offsetAndScale = fullRange ? SIMD4(0, 1, 128.0 / 255.0, 1)
                : SIMD4(16.0 / 255.0, 255.0 / 219.0, 128.0 / 255.0, 255.0 / 224.0)
            let matrix = CVBufferCopyAttachment(buffer, kCVImageBufferYCbCrMatrixKey, nil) as? String
            if matrix == kCVImageBufferYCbCrMatrix_ITU_R_601_4 as String {
                colorMatrix = SIMD4(1.402, -0.344136, -0.714136, 1.772)
            } else if matrix == kCVImageBufferYCbCrMatrix_ITU_R_2020 as String {
                colorMatrix = SIMD4(1.4746, -0.164553, -0.571353, 1.8814)
            } else {
                // The Local Display Mac encoder signals BT.709.
                colorMatrix = SIMD4(1.5748, -0.187324, -0.468124, 1.8556)
            }
        }
    }

    private let commands: MTLCommandQueue
    private let cache: CVMetalTextureCache
    private let pipeline: MTLRenderPipelineState
    private let display: MobileVideoDisplay
    private let surface: UUID
    private var repaint = true

    init(view: MTKView, display: MobileVideoDisplay, surface: UUID) throws {
        guard let device = view.device, let commands = device.makeCommandQueue(),
              let library = device.makeDefaultLibrary(),
              let vertex = library.makeFunction(name: "local_display_video_vertex"),
              let fragment = library.makeFunction(name: "local_display_video_fragment")
        else { throw Failure.metalUnavailable }
        var textureCache: CVMetalTextureCache?
        guard CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &textureCache) == kCVReturnSuccess,
              let textureCache
        else { throw Failure.textureCacheUnavailable }

        let descriptor = MTLRenderPipelineDescriptor()
        descriptor.label = "Local Display Video"
        descriptor.vertexFunction = vertex
        descriptor.fragmentFunction = fragment
        descriptor.colorAttachments[0].pixelFormat = view.colorPixelFormat
        pipeline = try device.makeRenderPipelineState(descriptor: descriptor)
        self.commands = commands
        self.cache = textureCache
        self.display = display
        self.surface = surface
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        (view as? PlaybackSurface)?.touchSurface.update(nil)
        repaint = true
        view.setNeedsDisplay()
    }

    func draw(in view: MTKView) {
        guard view.window != nil, view.drawableSize.width > 0, view.drawableSize.height > 0,
              let drawing = display.take(surface, repaint: repaint)
        else { return }

        let id = drawing.picture.id
        let trace = drawing.isNew ? drawing.picture.frameTrace : nil
        let drawStart = trace == nil ? 0 : CACurrentMediaTime()
        let buffer = drawing.picture.buffer
        let luma = plane(.r8Unorm, in: buffer, plane: 0)
        let chroma = plane(.rg8Unorm, in: buffer, plane: 1)
        // MTKView may acquire its drawable while building the pass descriptor.
        #if LOCAL_DISPLAY_RECEIVER_BENCH
        let measureAcquisition = trace != nil || drawing.isNew
        #else
        let measureAcquisition = trace != nil
        #endif
        let acquireStart = measureAcquisition ? CACurrentMediaTime() : 0
        let pass = view.currentRenderPassDescriptor
        let drawable = view.currentDrawable
        let acquired = measureAcquisition ? CACurrentMediaTime() : 0
        guard let luma, let chroma, let pass, let drawable,
              let lumaTexture = CVMetalTextureGetTexture(luma),
              let chromaTexture = CVMetalTextureGetTexture(chroma),
              let command = commands.makeCommandBuffer(),
              let encoder = command.makeRenderCommandEncoder(descriptor: pass)
        else {
            // No drawable can be acquired while the system is hiding the view.
            // Drop this presentation, and let the next decoded picture wake it.
            trace?.renderFailed(id, at: CACurrentMediaTime())
            display.complete(drawing, dropped: true)
            return
        }

        repaint = false
        let size = CGSize(width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer))
        var scale = MobileReceiverView.aspectScale(video: size, drawable: view.drawableSize)
        var conversion = ColorConversion(buffer: buffer)
        encoder.setRenderPipelineState(pipeline)
        encoder.setVertexBytes(&scale, length: MemoryLayout.size(ofValue: scale), index: 0)
        encoder.setFragmentBytes(&conversion, length: MemoryLayout.size(ofValue: conversion), index: 0)
        encoder.setFragmentTexture(lumaTexture, index: 0)
        encoder.setFragmentTexture(chromaTexture, index: 1)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        encoder.endEncoding()

        let textures = Textures(picture: drawing.picture, luma: luma, chroma: chroma)
        command.addCompletedHandler { [display] command in
            let failed = command.status != .completed
            trace?.completed(id, at: CACurrentMediaTime(), gpuStart: command.gpuStartTime,
                             gpuEnd: command.gpuEndTime, failed: failed)
            withExtendedLifetime(textures) {
                display.complete(drawing, dropped: failed)
            }
        }
        #if LOCAL_DISPLAY_RECEIVER_BENCH
        if drawing.isNew {
            ReceiverSurfaceProbe.shared.observe(drawing.picture.id, command, drawable, acquisitionTime: acquired - acquireStart)
        }
        #endif
        #if !targetEnvironment(simulator)
        if let trace {
            drawable.addPresentedHandler { shown in
                trace.presented(id, at: shown.presentedTime)
            }
        }
        if let offeredAt = drawing.sampledOfferTime {
            // The callback captures no pixel buffer, texture or window. The age
            // is entirely in the receiver's monotonic clock domain.
            let generation = drawing.generation
            drawable.addPresentedHandler { [weak display] shown in
                guard shown.presentedTime > 0 else { return }
                display?.presented(generation: generation, age: shown.presentedTime - offeredAt)
            }
        }
        #endif
        command.present(drawable)
        display.submit(drawing)
        trace?.submitting(id, at: CACurrentMediaTime(), captureState: view.traitCollection.sceneCaptureState.rawValue,
                          drawStart: drawStart, acquireStart: acquireStart, acquired: acquired)
        command.commit()
        (view as? PlaybackSurface)?.touchSurface.update(
            TouchViewport(bounds: view.bounds, video: size, drawable: view.drawableSize, generation: drawing.generation)
        )
    }

    private func plane(_ format: MTLPixelFormat, in buffer: CVPixelBuffer, plane index: Int) -> CVMetalTexture? {
        var texture: CVMetalTexture?
        let status = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, buffer, nil, format,
            CVPixelBufferGetWidthOfPlane(buffer, index), CVPixelBufferGetHeightOfPlane(buffer, index),
            index, &texture
        )
        return status == kCVReturnSuccess ? texture : nil
    }
}
