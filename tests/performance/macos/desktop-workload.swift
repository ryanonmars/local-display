import AppKit
import AVFoundation
import QuartzCore

// Each phase updates a regular AppKit window. ScreenCaptureKit sees the
// same WindowServer content it would see from any desktop application.
let arguments = CommandLine.arguments
let screenKey = NSDeviceDescriptionKey("NSScreenNumber")
let workloads = ["static", "scroll", "movement", "video"]
let selected = arguments.count == 5 ? [arguments[4]] : workloads
guard (4...5).contains(arguments.count), selected.allSatisfy({ workloads.contains($0) || $0 == "resize" }),
      let target = UInt32(arguments[1]),
      let phaseSeconds = Double(arguments[2]), (10...600).contains(phaseSeconds),
      let screen = NSScreen.screens.first(where: { $0.deviceDescription[screenKey] as? UInt32 == target }),
      screen.localizedName == "Local Display", target != CGMainDisplayID(),
      FileManager.default.isReadableFile(atPath: arguments[3]) else {
    fputs("Supply a Local Display virtual display ID, phase duration from 10 to 600 seconds, a readable movie and optionally one workload (static, scroll, movement, resize, video).\n", stderr)
    exit(1)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let area = screen.visibleFrame
let size = NSSize(width: floor(area.width * 0.75), height: floor(area.height * 0.75))
let origin = NSPoint(x: area.midX - size.width / 2, y: area.midY - size.height / 2)
let window = NSWindow(contentRect: NSRect(origin: origin, size: size),
    styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
window.title = "Extended desktop workload"
window.isReleasedWhenClosed = false
window.setFrameOrigin(origin)
let content = window.contentView!
let scroll = NSScrollView(frame: content.bounds)
scroll.autoresizingMask = [.width, .height]
scroll.hasVerticalScroller = true
let text = NSTextView(frame: NSRect(origin: .zero, size: NSSize(width: content.bounds.width, height: 9000)))
text.autoresizingMask = [.width]
text.isVerticallyResizable = true
text.isEditable = false
text.textContainerInset = NSSize(width: 30, height: 30)
text.font = .monospacedSystemFont(ofSize: 14, weight: .regular)
text.string = (1...400).map {
    String(format: "%03d", $0) + "   Local Display native desktop text — 0123456789 abcdef ABCDEF"
}.joined(separator: "\n")
scroll.documentView = text
content.addSubview(scroll)
window.orderFrontRegardless()

let player = AVQueuePlayer()
player.isMuted = true
let item = AVPlayerItem(url: URL(fileURLWithPath: arguments[3]))
let loop = AVPlayerLooper(player: player, templateItem: item)
let video = AVPlayerLayer(player: player)
video.videoGravity = .resizeAspect
let holder = NSView(frame: content.bounds)
holder.autoresizingMask = [.width, .height]
holder.wantsLayer = true
holder.layer = video
let start = ProcessInfo.processInfo.systemUptime
var phase: String?
let formatter = ISO8601DateFormatter()
formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
func report(_ event: String) {
    print("\(formatter.string(from: Date())) \(event)")
    fflush(stdout)
}
report("workload window=\(window.windowNumber) target=\(target) screen=\(window.screen?.localizedName ?? "unknown")")
// Record application updates on the same Mac host clock as capture. These
// timestamps prove when mutations ran, not when WindowServer composited them.
// Defer all additional I/O until the measurement is over.
let traceUpdates = ProcessInfo.processInfo.environment["LOCAL_DISPLAY_TRACE_UPDATES"] == "1"
var updates: [Int64] = []
if traceUpdates { updates.reserveCapacity(Int(phaseSeconds * Double(selected.count) * 60) + 1) }
let finish: () -> Never = {
    player.pause()
    window.close()
    report("complete")
    if traceUpdates {
        print("updates_ns=" + updates.map(String.init).joined(separator: ","))
    }
    exit(0)
}
let tick: () -> Void = {
    let elapsed = ProcessInfo.processInfo.systemUptime - start
    let next = Int(elapsed / phaseSeconds)
    guard next < selected.count else { finish() }
    let localTime = elapsed - Double(next) * phaseSeconds
    if phase != selected[next] {
        phase = selected[next]
        report("phase=\(selected[next])")
        if phase == "video" {
            window.setFrameOrigin(origin)
            scroll.removeFromSuperview()
            content.addSubview(holder)
            player.play()
        }
    }
    if phase == "scroll" {
        let offset = (230 * localTime).truncatingRemainder(dividingBy: 4300)
        scroll.contentView.scroll(to: NSPoint(x: 0, y: offset))
        scroll.reflectScrolledClipView(scroll.contentView)
    } else if phase == "resize" {
        let width = floor(size.width * (0.87 + 0.13 * sin(localTime * 2.1)))
        let height = floor(size.height * (0.87 + 0.13 * cos(localTime * 2.6)))
        window.setFrame(NSRect(x: floor(area.midX - width / 2), y: floor(area.midY - height / 2),
                               width: width, height: height), display: true)
    } else if phase == "movement" {
        let extentX = area.width * 0.07
        let extentY = area.height * 0.07
        window.setFrameOrigin(NSPoint(x: origin.x + extentX * sin(localTime * 2.1),
                                      y: origin.y + extentY * cos(localTime * 2.6)))
    }
    if traceUpdates {
        let time = CMClockGetTime(CMClockGetHostTimeClock())
        updates.append(CMTimeConvertScale(time, timescale: 1_000_000_000, method: .default).value)
    }
}

// Compare a free-running app timer with work synchronized to the leased
// display. Neither update count is evidence of distinct composed frames.
@available(macOS 14, *)
final class ScreenClock: NSObject {
    @objc func fire(_ link: CADisplayLink) { tick() }
}

// Display-link callbacks can stop before the last tick. A separate watchdog
// flushes the trace even when the target disappears without a notification.
let watchdog = Timer(timeInterval: 0.25, repeats: true) { _ in
    var ids = [CGDirectDisplayID](repeating: 0, count: 64)
    var count: UInt32 = 0
    if ProcessInfo.processInfo.systemUptime - start >= phaseSeconds * Double(selected.count)
        || CGGetActiveDisplayList(64, &ids, &count) != .success
        || !ids.prefix(Int(count)).contains(target) {
        finish()
    }
}
RunLoop.main.add(watchdog, forMode: .common)
if ProcessInfo.processInfo.environment["LOCAL_DISPLAY_WORKLOAD_CLOCK"] == "display" {
    guard #available(macOS 14, *) else {
        fputs("The display-link workload requires macOS 14 or later.\n", stderr)
        exit(1)
    }
    let clock = ScreenClock()
    let link = screen.displayLink(target: clock, selector: #selector(ScreenClock.fire(_:)))
    link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 60, preferred: 60)
    link.add(to: .main, forMode: .common)
    withExtendedLifetime((loop, link, clock)) { app.run() }
} else {
    let timer = Timer(timeInterval: 1.0 / 60.0, repeats: true) { _ in tick() }
    RunLoop.main.add(timer, forMode: .common)
    withExtendedLifetime(loop) { app.run() }
}
