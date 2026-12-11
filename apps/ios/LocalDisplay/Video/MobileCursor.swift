import CoreGraphics
import Foundation
import QuartzCore

final class CursorShape: Sendable {
    let revision: UInt32
    let pixels: Data
    let width: Int
    let height: Int
    let sizeFraction: CGSize
    let hotspotFraction: CGPoint

    init(revision: UInt32, pixels: Data, width: Int, height: Int,
         sizeFraction: CGSize, hotspotFraction: CGPoint) {
        self.revision = revision
        self.pixels = pixels
        self.width = width
        self.height = height
        self.sizeFraction = sizeFraction
        self.hotspotFraction = hotspotFraction
    }
}

struct CursorSnapshot: Sendable {
    var videoSize: CGSize = .zero
    var shape: CursorShape?
    var position: CGPoint?
    var sampleTime = 0.0
    var generation: UInt64 = 0

    /// Clip the image to the same letterboxed viewport as the Metal quad.
    /// The hotspot and glyph sizes are fractions of the captured display.
    func geometry(in bounds: CGRect) -> (viewport: CGRect, image: CGRect)? {
        guard let shape, let position, !bounds.isEmpty,
              videoSize.width > 0, videoSize.height > 0 else { return nil }
        let fit = min(bounds.width / videoSize.width, bounds.height / videoSize.height)
        let width = videoSize.width * fit, height = videoSize.height * fit
        let viewport = CGRect(x: bounds.midX - width / 2, y: bounds.midY - height / 2,
                              width: width, height: height)
        let image = CGRect(x: (position.x - shape.hotspotFraction.x) * width,
                           y: (position.y - shape.hotspotFraction.y) * height,
                           width: shape.sizeFraction.width * width,
                           height: shape.sizeFraction.height * height)
        return (viewport, image)
    }
}

/// One latest cursor state and at most one queued main-thread wake. The Rust
/// session validates sequence numbers, expires positions and orders shapes.
final class MobileCursorDisplay: @unchecked Sendable {
    private let lock = NSLock()
    private var state = CursorSnapshot()
    private var surface: UUID?
    private var wake: (@Sendable () -> Void)?
    private var scheduled = false
    private var shapes = 0
    private var positions = 0
    private var hides = 0
    private var applied = MobileLatencySamples()

    func diagnostics() -> [String: Int]? {
        let (shapes, positions, hides, samples) = lock.withLock { (self.shapes, self.positions, self.hides, applied) }
        guard shapes > 0 || positions > 0 else { return nil }
        var result = samples.report()
        result["shape_callbacks"] = shapes
        result["position_callbacks"] = positions
        result["visible_to_hidden"] = hides
        return result
    }

    func appliedPosition(_ snapshot: CursorSnapshot) {
        guard snapshot.position != nil else { return }
        let age = CACurrentMediaTime() - snapshot.sampleTime
        lock.withLock {
            if state.generation == snapshot.generation { applied.append(seconds: age) }
        }
    }

    private func change(_ mutate: (inout CursorSnapshot) -> Bool) {
        let notify: (@Sendable () -> Void)? = lock.withLock {
            guard mutate(&state), let wake, !scheduled else { return nil }
            scheduled = true
            return wake
        }
        notify?()
    }

    func start(width: Int, height: Int) {
        change { state in
            let redraw = state.shape != nil
            let generation = state.generation &+ 1
            state = CursorSnapshot(videoSize: CGSize(width: width, height: height), generation: generation)
            if width > 0 {
                shapes = 0
                positions = 0
                hides = 0
                applied = MobileLatencySamples()
            }
            return redraw
        }
    }

    func finish() { start(width: 0, height: 0) }

    func setShape(revision: UInt32, rgba: Data, width: Int, height: Int,
                  widthFraction: Double, heightFraction: Double,
                  hotspotX: Double, hotspotY: Double) {
        let valid = revision != 0 && (1...128).contains(width) && (1...128).contains(height)
            && rgba.count == width * height * 4
            && widthFraction.isFinite && heightFraction.isFinite
            && widthFraction > 0 && widthFraction <= 1 && heightFraction > 0 && heightFraction <= 1
            && (0...widthFraction).contains(hotspotX) && (0...heightFraction).contains(hotspotY)
        change { state in
            guard state.videoSize != .zero else { return false }
            shapes += 1
            state.position = nil
            state.shape = valid ? CursorShape(revision: revision, pixels: rgba, width: width, height: height,
                                              sizeFraction: CGSize(width: widthFraction, height: heightFraction),
                                              hotspotFraction: CGPoint(x: hotspotX, y: hotspotY)) : nil
            return true
        }
    }

    func setPosition(revision: UInt32, x: Double, y: Double, visible: Bool) {
        change { state in
            guard state.videoSize != .zero else { return false }
            positions += 1
            let valid = visible && revision == state.shape?.revision && (0...1).contains(x) && (0...1).contains(y)
            let position = valid ? CGPoint(x: x, y: y) : nil
            guard state.position != position else { return false }
            if position == nil { hides += 1 }
            state.position = position
            state.sampleTime = CACurrentMediaTime()
            return true
        }
    }

    func attach(_ token: UUID, wake: @escaping @Sendable () -> Void) {
        let dirty = lock.withLock {
            surface = token
            self.wake = wake
            scheduled = state.shape != nil
            return scheduled
        }
        if dirty { wake() }
    }

    func take(_ token: UUID) -> CursorSnapshot? {
        lock.withLock {
            guard surface == token else { return nil }
            scheduled = false
            return state
        }
    }

    func detach(_ token: UUID) {
        lock.withLock {
            guard surface == token else { return }
            wake = nil
            surface = nil
            scheduled = false
        }
    }
}

@MainActor
final class MobileCursorOverlay {
    private let clip = CALayer()
    private let glyph = CALayer()
    private var cachedShape: CursorShape?

    init(parent: CALayer) {
        clip.masksToBounds = true
        clip.isHidden = true
        glyph.contentsGravity = .resize
        clip.addSublayer(glyph)
        parent.addSublayer(clip)
    }

    @discardableResult
    func update(_ cursor: CursorSnapshot?, in bounds: CGRect) -> Bool {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }

        guard let cursor, let shape = cursor.shape else {
            clip.isHidden = true
            glyph.contents = nil
            cachedShape = nil
            return false
        }
        if cachedShape !== shape {
            // Cursor rasters are small, bounded and uploaded only on shape changes.
            guard let provider = CGDataProvider(data: shape.pixels as CFData),
                  let image = CGImage(width: shape.width, height: shape.height,
                                      bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: shape.width * 4,
                                      space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                      bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
                                          .union(.byteOrder32Big), provider: provider, decode: nil,
                                      shouldInterpolate: true, intent: .defaultIntent) else {
                clip.isHidden = true
                return false
            }
            glyph.contents = image
            cachedShape = shape
        }
        guard let layout = cursor.geometry(in: bounds) else {
            clip.isHidden = true
            return false
        }
        clip.frame = layout.viewport
        glyph.frame = layout.image
        clip.isHidden = false
        return true
    }

    func remove() {
        clip.removeFromSuperlayer()
        glyph.contents = nil
        cachedShape = nil
    }
}
