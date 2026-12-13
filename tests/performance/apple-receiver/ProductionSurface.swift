// Included only in the isolated phone benchmark target. Correlate the fixture
// frame ID with the actual SwiftUI-hosted production renderer's Metal drawable.
import Foundation
import Metal
import QuartzCore

final class ReceiverSurfaceProbe: @unchecked Sendable {
    static let shared = ReceiverSurfaceProbe()
    private let lock = NSLock()
    private let callbacks = DispatchGroup()
    private var epoch: Double = 0
    private var firstFrame = 0
    private var offsets = [Double]()
    private var last = -1
    private var output = [Output]()
    private var submissionAge = [Double]()
    private var gpuTimes = [Double]()
    private var completionTimes = [Double]()
    private var acquisitionTimes = [Double]()
    private var gpuErrors = 0
    private var cursorApply = [Double]()
    func appliedCursor(sampleTime: Double) {
        let now = CACurrentMediaTime()
        lock.withLock {
            guard epoch > 0, sampleTime >= epoch + Double(firstFrame) / 60 else { return }
            cursorApply.append(now - sampleTime)
        }
    }
    private var width = 0
    private var height = 0
    private var interruptions = 0
    var interruptionCount: Int { lock.withLock { interruptions } }
    func interrupted() { lock.withLock { interruptions += 1 } }
    func prepare(epoch: Double, fixture: ArrivalFixture) {
        lock.withLock {
            self.epoch = epoch
            firstFrame = fixture.firstMeasured
            offsets = fixture.offsets
            interruptions = 0
        }
    }
    func observe(_ id: UInt64, _ command: MTLCommandBuffer, _ drawable: CAMetalDrawable, acquisitionTime: Double) {
        let frame = Int(id)
        let submit = CACurrentMediaTime()
        let deadline: Double? = lock.withLock {
            guard frame >= firstFrame else { return nil }
            let deadline = epoch + offsets[frame]
            submissionAge.append(submit - deadline)
            acquisitionTimes.append(acquisitionTime)
            width = drawable.texture.width
            height = drawable.texture.height
            callbacks.enter()
            callbacks.enter()
            last = frame
            return deadline
        }
        guard let deadline else { return }
        command.addCompletedHandler { [self] completed in
            let completion = CACurrentMediaTime()
            lock.withLock {
                if completed.status == .completed, completed.gpuEndTime > completed.gpuStartTime {
                    gpuTimes.append(completed.gpuEndTime - completed.gpuStartTime)
                    completionTimes.append(completion - submit)
                } else if completed.status == .error {
                    gpuErrors += 1
                }
            }
            callbacks.leave()
        }
        drawable.addPresentedHandler { [self] shown in
            lock.withLock { output.append(Output(frame: frame, deadline: deadline, time: shown.presentedTime, submitted: submit)) }
            callbacks.leave()
        }
    }
    func finish(lastFrame: Int) -> (output: [Output], metrics: [String: Any]) {
        let timeout = CACurrentMediaTime() + 1
        while lock.withLock({ last < lastFrame }), CACurrentMediaTime() < timeout {
            Thread.sleep(forTimeInterval: 0.005)
        }
        let drained = callbacks.wait(timeout: .now() + 3) == .success
        return lock.withLock {
            let shown = output.filter { $0.time > 0 }
            return (shown, [
                "cursor_offer_to_layer_update": summary(cursorApply),
                "submitted": submissionAge.count, "source_deadline_to_submit": summary(submissionAge),
                "gpu_execution": summary(gpuTimes), "submit_to_gpu_completion_callback": summary(completionTimes),
                "gpu_errors": gpuErrors, "drawable_acquisition": summary(acquisitionTimes),
                "unshown_drawables": output.count - shown.count,
                "missing_presentation_callbacks": submissionAge.count - output.count,
                "last_submitted": last, "drained": drained, "drawable_width": width, "drawable_height": height
            ])
        }
    }
}

/// Offer a tiny moving glyph on a separate 120 Hz clock to exercise compositing
/// against the cached desktop even between updates of the video mailbox.
func cursorFixture(_ cursor: MobileCursorDisplay, width: Int, height: Int) -> DispatchSourceTimer {
    cursor.start(width: width, height: height)
    let side = 32
    var pixels = Data(repeating: 0, count: side * side * 4)
    for y in 0..<side {
        for x in 0...min(y / 2, side - 1) {
            let offset = (side * y + x) * 4
            for channel in 0..<4 { pixels[offset + channel] = 255 }
        }
    }
    cursor.setShape(revision: 1, rgba: pixels, width: side, height: side,
                    widthFraction: Double(side) / Double(width), heightFraction: Double(side) / Double(height),
                    hotspotX: 0, hotspotY: 0)
    let origin = CACurrentMediaTime()
    let timer = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "LocalDisplay.CursorFixture", qos: .userInitiated))
    timer.schedule(deadline: .now(), repeating: .nanoseconds(1_000_000_000 / 120), leeway: .microseconds(100))
    timer.setEventHandler {
        let elapsed = CACurrentMediaTime() - origin
        cursor.setPosition(revision: 1, x: 0.5 + 0.35 * sin(elapsed * 3.7),
                           y: 0.5 + 0.35 * cos(elapsed * 3.7), visible: true)
    }
    timer.resume()
    return timer
}
