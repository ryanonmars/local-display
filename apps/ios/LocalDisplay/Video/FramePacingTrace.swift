import Foundation

// Enabled only by an explicit developer launch argument. Each access unit gets
// one slot. Callbacks update scalar fields in place and retain no video content.
final class FramePacingTrace: @unchecked Sendable {
    static let enabled = CommandLine.arguments.contains("--trace-frame-pacing")
    // A 30-minute run at 60 Hz plus five minutes of setup and cooldown.
    static let maxFrames = 126_000
    private static let writer = DispatchQueue(label: "local-display.pacing-report", qos: .utility)
    private let lock = NSLock()
    private let capacity: Int
    private var frames: [Row] = []
    private var omitted = 0

    struct Row {
        let hostID: UInt64
        let readUs: UInt64
        let keyframe: Bool
        let bytes: Int
        let decodeStart: Double
        var decoded: Double?
        var submit: Double?
        var presented: Double?
        var captureState: Int?
        var offered: Double?
        var drawStart: Double?
        var acquireStart: Double?
        var acquired: Double?
        var gpuStart: Double?
        var gpuEnd: Double?
        var completion: Double?
        var replaced: Double?
        var renderFailed: Double?
        var skipped: Bool?

        // The receiver timestamps below share the local host-time clock.
        // hostID and readUs have different epochs and are never subtracted.
        var offerToPresent: Double? {
            guard let presented, let offered, presented >= offered else { return nil }
            return presented - offered
        }

        static let header = "sequence,host_capture_id,receiver_read_elapsed_us,keyframe,avcc_bytes," +
            "decode_start_us,decoded_us,submit_us,presented_us,scene_capture_state," +
            "offered_us,draw_start_us,acquire_start_us,acquired_us,gpu_start_us,gpu_end_us," +
            "completion_us,replaced_us,offer_to_present_us,render_failed_us,presentation_skipped"

        func csv(sequence: Int) -> String {
            func micros(_ seconds: Double?) -> String {
                seconds.map { String(Int64(($0 * 1_000_000).rounded())) } ?? ""
            }
            let fields = [String(sequence), String(hostID), String(readUs), keyframe ? "1" : "0",
                          String(bytes), micros(decodeStart), micros(decoded), micros(submit),
                          micros(presented), captureState.map(String.init) ?? "", micros(offered),
                          micros(drawStart), micros(acquireStart), micros(acquired), micros(gpuStart),
                          micros(gpuEnd), micros(completion), micros(replaced), micros(offerToPresent),
                          micros(renderFailed), skipped.map { $0 ? "1" : "0" } ?? ""]
            return fields.joined(separator: ",")
        }
    }

    init(capacity: Int = maxFrames) {
        self.capacity = capacity
        frames.reserveCapacity(capacity)
    }

    func begin(_ id: UInt64, row: Row) {
        lock.withLock {
            guard frames.count < capacity, id == frames.count + 1 else {
                omitted += 1
                return
            }
            frames.append(row)
        }
    }

    private func update(_ id: UInt64, _ change: (inout Row) -> Void) {
        lock.withLock {
            guard id > 0, id <= frames.count else { return }
            change(&frames[Int(id) - 1])
        }
    }

    func decoded(_ id: UInt64, at time: Double) { update(id) { $0.decoded = time } }

    func offered(_ id: UInt64, at time: Double, replacing pending: UInt64?) {
        lock.withLock {
            if let pending, pending > 0, pending <= frames.count {
                frames[Int(pending) - 1].replaced = time
            }
            if id > 0, id <= frames.count { frames[Int(id) - 1].offered = time }
        }
    }

    func renderFailed(_ id: UInt64, at time: Double) {
        update(id) { $0.renderFailed = time }
    }

    func submitting(_ id: UInt64, at time: Double, captureState: Int,
                    drawStart: Double, acquireStart: Double, acquired: Double) {
        update(id) {
            $0.drawStart = drawStart
            $0.acquireStart = acquireStart
            $0.acquired = acquired
            $0.submit = time
            $0.captureState = captureState
        }
    }

    func completed(_ id: UInt64, at time: Double, gpuStart: Double, gpuEnd: Double, failed: Bool) {
        update(id) {
            $0.completion = time
            if failed {
                $0.renderFailed = time
            } else if gpuStart > 0, gpuEnd >= gpuStart {
                $0.gpuStart = gpuStart
                $0.gpuEnd = gpuEnd
            }
        }
    }

    func presented(_ id: UInt64, at time: Double) {
        update(id) {
            $0.skipped = time == 0
            if time > 0 { $0.presented = time }
        }
    }

    func snapshot() -> (rows: [Row], omitted: Int) {
        lock.withLock { (frames, omitted) }
    }

    func save() {
        // Give pending GPU/presentation callbacks a bounded grace period off the
        // render thread. Detach storage before serialization so late callbacks
        // cannot trigger a full-array copy. Missing timestamps stay empty.
        Self.writer.asyncAfter(deadline: .now() + .milliseconds(250)) {
            let (rows, omitted) = self.lock.withLock {
                defer { self.frames = [] }
                return (self.frames, self.omitted)
            }
            let url = URL.cachesDirectory.appending(path: "frame-pacing.csv")
            var csv = "# omitted=\(omitted)\n\(Row.header)\n"
            for (index, row) in rows.enumerated() {
                csv += row.csv(sequence: index + 1) + "\n"
            }
            do {
                try Data(csv.utf8).write(to: url, options: .atomic)
                print("FRAME_PACING_TRACE saved rows=\(rows.count) omitted=\(omitted)")
            } catch {
                print("FRAME_PACING_TRACE export failed")
            }
        }
    }
}
