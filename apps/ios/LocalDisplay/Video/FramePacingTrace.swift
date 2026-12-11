import Foundation

// Enabled only by an explicit developer launch argument. Each access unit gets
// one slot. Callbacks update scalar fields in place and retain no video content.
final class FramePacingTrace: @unchecked Sendable {
    static let enabled = CommandLine.arguments.contains("--trace-frame-pacing")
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
    }

    init(capacity: Int = 18_000) {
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

    func submitting(_ id: UInt64, at time: Double, captureState: Int) {
        update(id) { $0.submit = time; $0.captureState = captureState }
    }

    func presented(_ id: UInt64, at time: Double) {
        guard time > 0 else { return }
        update(id) { $0.presented = time }
    }

    func snapshot() -> (rows: [Row], omitted: Int) {
        lock.withLock { (frames, omitted) }
    }

    func save() {
        Self.writer.async {
            let (rows, omitted) = self.snapshot()
            let url = URL.cachesDirectory.appending(path: "frame-pacing.csv")
            func micros(_ seconds: Double?) -> String {
                seconds.map { String(Int64(($0 * 1_000_000).rounded())) } ?? ""
            }
            var csv = "# omitted=\(omitted)\n"
            csv += "sequence,host_capture_id,receiver_read_elapsed_us,keyframe,avcc_bytes,decode_start_us,decoded_us,submit_us,presented_us,scene_capture_state\n"
            for (index, row) in rows.enumerated() {
                let values = [String(index + 1), String(row.hostID), String(row.readUs),
                              row.keyframe ? "1" : "0", String(row.bytes), micros(row.decodeStart),
                              micros(row.decoded), micros(row.submit), micros(row.presented),
                              row.captureState.map(String.init) ?? ""]
                csv += values.joined(separator: ",") + "\n"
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
