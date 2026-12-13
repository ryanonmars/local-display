struct ArrivalFixture: Sendable {
    let pattern: String
    let offsets: [Double]
    let firstMeasured = 60

    init(seconds: Int, paired: Bool) {
        pattern = paired ? "paired" : "steady"
        offsets = (0..<((seconds + 1) * 60)).map { frame in
            let nominal = Double(frame) / 60
            return paired && !frame.isMultiple(of: 2) ? nominal - (1.0 / 60 - 0.002) : nominal
        }
    }
}
