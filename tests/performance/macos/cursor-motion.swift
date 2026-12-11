// Observe only motion on a Local Display extended desktop. No events are
// intercepted, synthesized or posted. Output contains no pointer coordinates.
import AppKit
import CoreMedia

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

guard CommandLine.arguments.count == 2,
      let id = UInt32(CommandLine.arguments[1]), id != CGMainDisplayID(),
      let display = NSScreen.screens.first(where: {
          $0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? UInt32 == id
      }), display.localizedName == "Local Display" else {
    fail("Supply the ID of an active Local Display virtual monitor.")
}

func hostTime() -> Int64 {
    CMTimeConvertScale(CMClockGetTime(CMClockGetHostTimeClock()),
                       timescale: 1_000_000_000, method: .default).value
}

let bounds = CGDisplayBounds(id)
var previous: CGPoint?
var start: Int64?
let deadline = hostTime() + 90_000_000_000
while hostTime() < deadline {
    guard CGDisplayIsActive(id) != 0, CGDisplayBounds(id) == bounds else {
        fail("Display disconnected or reconfigured during the sample.")
    }
    guard let point = CGEvent(source: nil)?.location else { fail("Pointer location unavailable.") }
    let now = hostTime()
    if bounds.contains(point) {
        if let last = previous, last != point {
            start = start ?? now
            print("motion_ns=\(now)")
        }
        previous = point
    } else {
        previous = nil
    }
    if let start, now - start >= 12_000_000_000 { break }
    Thread.sleep(forTimeInterval: 1.0 / 120)
}
guard start != nil else { fail("No motion observed on the target display.") }
