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
    private var last = -1
    private var output = [Output]()
    private var submissionAge = [Double]()
    private var gpuTimes = [Double]()
    private var width = 0
    private var height = 0
    private var interruptions = 0
    var interruptionCount: Int { lock.withLock { interruptions } }
    func interrupted() { lock.withLock { interruptions += 1 } }
    func prepare(epoch: Double, firstFrame: Int) {
        lock.withLock {
            self.epoch = epoch
            self.firstFrame = firstFrame
            interruptions = 0
        }
    }
    func observe(_ id: UInt64, _ command: MTLCommandBuffer, _ drawable: CAMetalDrawable) {
        let frame = Int(id)
        let submit = CACurrentMediaTime()
        let deadline: Double? = lock.withLock {
            guard frame >= firstFrame else { return nil }
            let deadline = epoch + Double(frame) / 60
            submissionAge.append(submit - deadline)
            width = drawable.texture.width
            height = drawable.texture.height
            callbacks.enter()
            callbacks.enter()
            last = frame
            return deadline
        }
        guard let deadline else { return }
        command.addCompletedHandler { [self] completed in
            lock.withLock {
                if completed.status == .completed, completed.gpuEndTime > completed.gpuStartTime {
                    gpuTimes.append(completed.gpuEndTime - completed.gpuStartTime)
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
                "submitted": submissionAge.count, "source_deadline_to_submit": summary(submissionAge),
                "gpu_execution": summary(gpuTimes), "unshown_drawables": output.count - shown.count,
                "last_submitted": last, "drained": drained, "drawable_width": width, "drawable_height": height
            ])
        }
    }
}
