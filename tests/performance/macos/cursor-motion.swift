// Passive by default. The explicit --drive mode moves the system pointer
// without posting events. Output never contains pointer coordinates.
import AppKit
import CoreMedia

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

let drive = CommandLine.arguments.count == 3 && CommandLine.arguments.last == "--drive"
guard (CommandLine.arguments.count == 2 || drive),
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
if drive {
    func run() -> Bool {
        guard CGDisplayVendorNumber(id) == 0xF405, CGDisplayModelNumber(id) == 1,
              CGDisplayIsInMirrorSet(id) == 0,
              let saved = CGEvent(source: nil)?.location,
              CGDisplayBounds(CGMainDisplayID()).contains(saved),
              NSEvent.pressedMouseButtons == 0 else { return false }
        var last = saved
        var restore = false
        defer {
            if restore, CGEvent(source: nil)?.location == last, NSEvent.pressedMouseButtons == 0 {
                CGWarpMouseCursorPosition(saved)
            }
        }
        let start = hostTime()
        var slot: Int64 = 0
        while slot < 1440 {
            let due = start + slot * 1_000_000_000 / 120
            let delay = due - hostTime()
            if delay > 0 { Thread.sleep(forTimeInterval: Double(delay) / 1e9) }
            let elapsed = hostTime() - start
            guard elapsed < 12_000_000_000 else { break }
            guard CGDisplayIsActive(id) != 0, CGDisplayBounds(id) == bounds,
                  CGEvent(source: nil)?.location == last, NSEvent.pressedMouseButtons == 0
            else { return false }
            let t = Double(elapsed) / 1e9
            let target = CGPoint(x: round(bounds.midX + bounds.width * 0.29 * sin(6.1 * t)),
                                 y: round(bounds.midY + bounds.height * 0.30 * sin(8.5 * t)))
            if target != last {
                guard bounds.contains(target), CGWarpMouseCursorPosition(target) == .success else { return false }
                last = target
                restore = true
                print("motion_ns=\(hostTime())")
            }
            slot = max(slot + 1, elapsed * 120 / 1_000_000_000 + 1)
        }
        guard restore, CGEvent(source: nil)?.location == last, NSEvent.pressedMouseButtons == 0 else {
            return false
        }
        restore = false
        return CGWarpMouseCursorPosition(saved) == .success
    }
    guard run() else { fail("Pointer probe stopped. Check for input or a topology change.") }
    print("pointer probe complete")
    exit(0)
}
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
