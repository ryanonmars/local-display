import AppKit
import AVFoundation
import QuartzCore

// Each phase updates a regular AppKit window. ScreenCaptureKit sees the
// same WindowServer content it would see from any desktop application.
let arguments = CommandLine.arguments
let screenKey = NSDeviceDescriptionKey("NSScreenNumber")
guard arguments.count == 4,
      let target = UInt32(arguments[1]),
      let phaseSeconds = Double(arguments[2]), (10...600).contains(phaseSeconds),
      let screen = NSScreen.screens.first(where: { $0.deviceDescription[screenKey] as? UInt32 == target }),
      screen.localizedName == "Local Display", target != CGMainDisplayID(),
      FileManager.default.isReadableFile(atPath: arguments[3]) else {
    fputs("Supply a Local Display virtual display ID, phase duration from 10 to 600 seconds, and a readable movie.\n", stderr)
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
var phase = -1
let names = ["static", "scroll", "movement", "video"]
let formatter = ISO8601DateFormatter()
formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
func report(_ event: String) {
    print("\(formatter.string(from: Date())) \(event)")
    fflush(stdout)
}
report("workload window=\(window.windowNumber) target=\(target) screen=\(window.screen?.localizedName ?? "unknown")")
let timer = Timer(timeInterval: 1.0 / 60.0, repeats: true) { _ in
    let elapsed = ProcessInfo.processInfo.systemUptime - start
    let next = Int(elapsed / phaseSeconds)
    guard next < names.count else {
        player.pause()
        window.close()
        report("complete")
        exit(0)
    }
    let localTime = elapsed - Double(next) * phaseSeconds
    if phase != next {
        phase = next
        report("phase=\(names[phase])")
        if phase == 3 {
            window.setFrameOrigin(origin)
            scroll.removeFromSuperview()
            content.addSubview(holder)
            player.play()
        }
    }
    if phase == 1 {
        let offset = (230 * localTime).truncatingRemainder(dividingBy: 4300)
        scroll.contentView.scroll(to: NSPoint(x: 0, y: offset))
        scroll.reflectScrolledClipView(scroll.contentView)
    } else if phase == 2 {
        let extentX = area.width * 0.07
        let extentY = area.height * 0.07
        window.setFrameOrigin(NSPoint(x: origin.x + extentX * sin(localTime * 2.1),
                                      y: origin.y + extentY * cos(localTime * 2.6)))
    }
}
RunLoop.main.add(timer, forMode: .common)
withExtendedLifetime(loop) { app.run() }
