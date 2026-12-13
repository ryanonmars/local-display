import AppKit
import AVFoundation
import QuartzCore

// Each phase updates a regular AppKit window. ScreenCaptureKit sees the
// same WindowServer content it would see from any desktop application.
let arguments = CommandLine.arguments
let screenKey = NSDeviceDescriptionKey("NSScreenNumber")
let workloads = ["static", "scroll", "movement", "video"]
let selected = arguments.count == 5 ? [arguments[4]] : workloads
// Manual cross-product comparisons only. Never select an arbitrary screen
// when there are multiple candidates, a mirrored desktop, or a new primary.
func comparisonScreen() -> CGDirectDisplayID? {
    let screens = NSScreen.screens
    let main = CGMainDisplayID()
    guard screens.count == 2, CGDisplayIsBuiltin(main) != 0, CGDisplayIsInMirrorSet(main) == 0,
          let other = screens.compactMap({ $0.deviceDescription[screenKey] as? UInt32 }).first(where: { $0 != main }),
          CGDisplayIsActive(other) != 0, CGDisplayIsBuiltin(other) == 0, CGDisplayIsInMirrorSet(other) == 0 else {
        return nil
    }
    return other
}
let comparison = arguments.count > 1 && arguments[1] == "--compare-extension"
guard (4...5).contains(arguments.count), selected.allSatisfy({ workloads.contains($0) || $0 == "resize" }),
      let target = comparison ? comparisonScreen() : UInt32(arguments[1]),
      let phaseSeconds = Double(arguments[2]), (10...600).contains(phaseSeconds),
      let screen = NSScreen.screens.first(where: { $0.deviceDescription[screenKey] as? UInt32 == target }),
      comparison || screen.localizedName == "Local Display", target != CGMainDisplayID(),
      FileManager.default.isReadableFile(atPath: arguments[3]) else {
    fputs("Supply a Local Display ID or --compare-extension (one extended screen with built-in primary), phase duration from 10 to 600 seconds, a readable movie and optionally one workload (static, scroll, movement, resize, video).\n", stderr)
    exit(1)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
// A guarded strip in the same AppKit transaction as the text scroll.
// The stamp times the mutation, not WindowServer or the physical panel.
// Never advance it until the document actually moves.
final class ScrollStamp: NSView {
    var serial: UInt16 = 0
    override var isOpaque: Bool { true }
    override func draw(_ dirtyRect: NSRect) {
        let bits = 0xa5 | (UInt64(serial) << 8) | (UInt64(~serial) << 24)
        for i in 0..<40 {
            let left = floor(CGFloat(i) * bounds.width / 40)
            let right = floor(CGFloat(i + 1) * bounds.width / 40)
            (bits & (1 << i) == 0 ? NSColor.black : NSColor.white).setFill()
            NSRect(x: left, y: 0, width: right - left, height: bounds.height).fill()
        }
    }
}
let taggedDocument = selected == ["scroll"] && ProcessInfo.processInfo.environment["LOCAL_DISPLAY_DOCUMENT_TAG"] == "1"
let area = taggedDocument ? screen.frame : screen.visibleFrame
let size = taggedDocument ? area.size : NSSize(width: floor(area.width * 0.75), height: floor(area.height * 0.75))
let origin = NSPoint(x: area.midX - size.width / 2, y: area.midY - size.height / 2)
let window = NSWindow(contentRect: NSRect(origin: origin, size: size),
    styleMask: taggedDocument ? [.borderless] : [.titled, .closable, .resizable], backing: .buffered, defer: false)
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
let stamp = ScrollStamp(frame: NSRect(x: 0, y: floor(content.bounds.midY) - 3, width: area.width, height: 6))
if taggedDocument { content.addSubview(stamp) }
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
let reportSchedule = ProcessInfo.processInfo.environment["LOCAL_DISPLAY_WORKLOAD_SCHEDULE"] == "1"
func mediaHostSeconds() -> Double { CMTimeGetSeconds(CMClockGetTime(CMClockGetHostTimeClock())) }
let scheduleStart = reportSchedule ? mediaHostSeconds() : 0
var phase: String?
let formatter = ISO8601DateFormatter()
formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
func report(_ event: String) {
    print("\(formatter.string(from: Date())) \(event)")
    fflush(stdout)
}
report("workload window=\(window.windowNumber) target=\(target) screen=\(comparison ? "extension" : window.screen?.localizedName ?? "unknown")")
if comparison {
    report("desktop=\(Int(screen.frame.width))x\(Int(screen.frame.height)) scale=\(screen.backingScaleFactor) maximum_fps=\(screen.maximumFramesPerSecond)")
}
// Record application updates on the same Mac host clock as capture. These
// timestamps prove when mutations ran, not when WindowServer composited them.
// Defer all additional I/O until the measurement is over.
let traceUpdates = taggedDocument || ProcessInfo.processInfo.environment["LOCAL_DISPLAY_TRACE_UPDATES"] == "1"
// Preserve the original reversal fixture. In the continuous control both
// axes have one angular velocity, so they never stop together at a corner.
let elliptical = comparison || ProcessInfo.processInfo.environment["LOCAL_DISPLAY_ELLIPSE"] == "1"
var updates: [Int64] = []
var changedFrames: [Int64] = []
var lastGeometry = window.frame
if traceUpdates { updates.reserveCapacity(Int(phaseSeconds * Double(selected.count) * 60) + 1) }
let finish: () -> Never = {
    player.pause()
    window.close()
    report("complete")
    if reportSchedule, ProcessInfo.processInfo.systemUptime - start >= phaseSeconds * Double(selected.count) {
        print("finished \(mediaHostSeconds())")
    }
    if traceUpdates {
        print("updates_ns=" + updates.map(String.init).joined(separator: ","))
        if !changedFrames.isEmpty {
            print("geometry_ns=" + changedFrames.map(String.init).joined(separator: ","))
        }
    }
    exit(0)
}
// The trial driver ends each workload at a monotonic deadline instead
// of relying on process startup time. Flush on the main queue, not in a signal handler.
let shutdown = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
if traceUpdates {
    signal(SIGTERM, SIG_IGN)
    shutdown.setEventHandler { finish() }
    shutdown.resume()
}
// Change exactly once after the initial window has settled, then remain idle.
// No recurring motion can conceal a failed final update.
var idleStep = selected == ["static"] &&
    ProcessInfo.processInfo.environment["LOCAL_DISPLAY_IDLE_STEP"] == "1"
let tick: () -> Void = {
    let elapsed = ProcessInfo.processInfo.systemUptime - start
    let next = Int(elapsed / phaseSeconds)
    guard next < selected.count else { finish() }
    let localTime = elapsed - Double(next) * phaseSeconds
    if phase != selected[next] {
        phase = selected[next]
        report("phase=\(selected[next])")
        if reportSchedule {
            let begin = scheduleStart + Double(next) * phaseSeconds
            let actual = max(begin, mediaHostSeconds())
            print("block \(next) \(selected[next]) \(begin) \(begin + phaseSeconds) \(actual)")
            fflush(stdout)
        }
        if phase == "video" {
            window.setFrameOrigin(origin)
            scroll.removeFromSuperview()
            content.addSubview(holder)
            player.play()
        }
    }
    if idleStep && localTime >= 6 {
        idleStep = false
        report("idle_step_ns=\(DispatchTime.now().uptimeNanoseconds)")
        text.backgroundColor = .systemIndigo
        text.needsDisplay = true
    }
    if phase == "scroll" {
        let offset = (230 * localTime).truncatingRemainder(dividingBy: 4300)
        let previous = scroll.contentView.bounds.origin
        scroll.contentView.scroll(to: NSPoint(x: 0, y: offset))
        scroll.reflectScrolledClipView(scroll.contentView)
        if taggedDocument {
            guard scroll.contentView.bounds.origin != previous else { return }
            stamp.serial += 1
            stamp.needsDisplay = true
        }
    } else if phase == "resize" {
        let width = floor(size.width * (0.87 + 0.13 * sin(localTime * 2.1)))
        let height = floor(size.height * (0.87 + 0.13 * cos(localTime * 2.6)))
        window.setFrame(NSRect(x: floor(area.midX - width / 2), y: floor(area.midY - height / 2),
                               width: width, height: height), display: true)
    } else if phase == "movement" {
        let extentX = area.width * 0.07
        let extentY = area.height * 0.07
        window.setFrameOrigin(NSPoint(x: origin.x + extentX * sin(localTime * 2.1),
                                      y: origin.y + extentY * cos(localTime * (elliptical ? 2.1 : 2.6))))
    }
    if traceUpdates {
        let time = CMClockGetTime(CMClockGetHostTimeClock())
        let now = CMTimeConvertScale(time, timescale: 1_000_000_000, method: .default).value
        updates.append(now)
        if phase == "movement" || phase == "resize" {
            // Count geometry changes returned by AppKit separately from
            // timer ticks. No user-window names, coordinates or pixels.
            let geometry = window.frame
            if geometry != lastGeometry {
                changedFrames.append(now)
                lastGeometry = geometry
            }
        }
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
    if comparison && (comparisonScreen() != target || window.screen?.deviceDescription[screenKey] as? UInt32 != target) {
        fputs("Comparison stopped because the target changed. Discard this run.\n", stderr)
        exit(1)
    }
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
