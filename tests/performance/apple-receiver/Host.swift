// Isolated development probe. No network, application identity, or trust store.
import Foundation
import Metal
import QuartzCore
#if os(macOS)
import AppKit
#else
import UIKit
import SwiftUI
#endif

struct Usage: LocalizedError {
    let message: String
    var errorDescription: String? { message }
    init(_ message: String) { self.message = message }
}

private func runProbe(layer: CAMetalLayer, surface: MobileVideoPipeline? = nil,
                      finish: @escaping (String, Bool) -> Void) {
    let args = CommandLine.arguments
    do {
        guard let stageIndex = args.firstIndex(of: "--stage"),
              let heightIndex = args.firstIndex(of: "--height"),
              args.indices.contains(stageIndex + 1), args.indices.contains(heightIndex + 1),
              let height = Int(args[heightIndex + 1]),
              let width = [720: 1280, 1080: 1920, 1440: 2560][height],
              let stage = Stage(rawValue: args[stageIndex + 1]),
              let device = MTLCreateSystemDefaultDevice()
        else { throw Usage("Supply --stage decode|present|surface and --height 720|1080|1440 on a Metal device.") }
        func integerOption(_ option: String, default value: Int, allowed: ClosedRange<Int>) throws -> Int {
            guard let index = args.firstIndex(of: option) else { return value }
            guard args.indices.contains(index + 1), let selected = Int(args[index + 1]), allowed.contains(selected)
            else { throw Usage("\(option) must be between \(allowed.lowerBound) and \(allowed.upperBound).") }
            return selected
        }
        let seconds = try integerOption("--seconds", default: 10, allowed: 5...120)
        let layerHeight = try integerOption("--drawable-height", default: height, allowed: 720...2160)
        let paired = args.contains("--paired-arrivals")
        guard stage != .decode || !paired else { throw Usage("Paired arrivals require presentation.") }
        if args.contains("--drawable-height"), stage != .present {
            throw Usage("Set --drawable-height only for the direct Metal presentation stage.")
        }
        let directory: URL
        if let index = args.firstIndex(of: "--fixtures"), args.indices.contains(index + 1) {
            directory = URL(fileURLWithPath: args[index + 1], isDirectory: true)
        } else {
            directory = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        }
        let fixture = ArrivalFixture(seconds: seconds, paired: paired)
        layer.device = device
        layer.pixelFormat = .bgra8Unorm
        layer.drawableSize = CGSize(width: layerHeight * 16 / 9, height: layerHeight)
        layer.maximumDrawableCount = 3
        DispatchQueue(label: "LocalDisplay.ReceiverBench", qos: .userInitiated).async {
            do {
                let result = try benchmark(stage: stage, width: width, height: height, layer: layer, fixtures: directory,
                                           surface: surface, seconds: seconds, fixture: fixture)
                let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
                DispatchQueue.main.async { finish(String(decoding: data, as: UTF8.self), true) }
            } catch {
                DispatchQueue.main.async { finish(error.localizedDescription, false) }
            }
        }
    } catch {
        finish(error.localizedDescription, false)
    }
}

#if os(macOS)
@main
final class Host: NSObject, NSApplicationDelegate {
    var window: NSWindow?
    static func main() {
        let delegate = Host()
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }
    func applicationDidFinishLaunching(_ notification: Notification) {
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 640, height: 360))
        let metal = CAMetalLayer()
        view.layer = metal
        view.wantsLayer = true
        let window = NSWindow(contentRect: view.bounds, styleMask: [.titled, .closable],
                              backing: .buffered, defer: false)
        window.title = "Local Display Receiver Benchmark"
        window.contentView = view
        window.center()
        window.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate(ignoringOtherApps: true)
        self.window = window
        runProbe(layer: metal) { result, ok in
            print(result)
            exit(ok ? EXIT_SUCCESS : EXIT_FAILURE)
        }
    }
}
#else
@main
final class Host: UIResponder, UIApplicationDelegate {
    func application(_ application: UIApplication,
                     configurationForConnecting session: UISceneSession,
                     options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: "Receiver benchmark", sessionRole: session.role)
        config.delegateClass = BenchScene.self
        return config
    }
}

final class BenchScene: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession,
               options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        window.rootViewController = BenchScreen()
        self.window = window
        window.makeKeyAndVisible()
    }
}

final class BenchScreen: UIViewController {
    private var started = false
    private var refreshProbe: CADisplayLink?
    private var refreshTicks = 0
    private var fastTicks = 0

    @objc private func tick(_ link: CADisplayLink) {
        refreshTicks += 1
        let interval = link.targetTimestamp - link.timestamp
        if interval > 0 && interval < 1.0 / 90 { fastTicks += 1 }
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        guard !started else { return }
        started = true
        let layer = CAMetalLayer()
        view.layer.addSublayer(layer)
        layer.frame = view.bounds
        layer.contentsGravity = .resizeAspect
        var surface: MobileVideoPipeline?
        if CommandLine.arguments.contains("surface") {
            let pipeline = MobileVideoPipeline()
            let host = UIHostingController(rootView: MobileReceiverView(pipeline: pipeline).ignoresSafeArea())
            addChild(host)
            host.view.frame = view.bounds
            host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
            view.addSubview(host.view)
            host.didMove(toParent: self)
            surface = pipeline
            // Isolate compositor scheduling from the 60 Hz producer. Neither
            // rate issues draws or duplicates a video frame on display ticks.
            if CommandLine.arguments.contains("--probe-refresh") {
                let high = CommandLine.arguments.contains("--high-refresh")
                let hz: Float = high ? 120 : 60
                let link = CADisplayLink(target: self, selector: #selector(tick(_:)))
                link.preferredFrameRateRange = CAFrameRateRange(minimum: hz, maximum: hz, preferred: hz)
                link.add(to: .main, forMode: .common)
                refreshProbe = link
            }
        }
        NotificationCenter.default.addObserver(forName: UIApplication.willResignActiveNotification, object: nil,
                                               queue: nil) { _ in ReceiverSurfaceProbe.shared.interrupted() }
        UIApplication.shared.isIdleTimerDisabled = true
        runProbe(layer: layer, surface: surface) { result, succeeded in
            if let link = self.refreshProbe {
                link.invalidate()
                self.refreshProbe = nil
                print("refresh_probe requested=\(link.preferredFrameRateRange.preferred ?? 0) ticks=\(self.refreshTicks) above90=\(self.fastTicks)")
            }
            print(result)
            fflush(stdout)
            let label = UILabel(frame: self.view.bounds.insetBy(dx: 20, dy: 50))
            label.numberOfLines = 0
            label.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
            label.text = result
            label.backgroundColor = .systemBackground
            self.view.addSubview(label)
            UIApplication.shared.isIdleTimerDisabled = false
            let reportDirectory = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
            let url = reportDirectory
                .appendingPathComponent("receiver-benchmark.json")
            do { try result.write(to: url, atomically: true, encoding: .utf8) }
            catch { print("Could not export result: \(error)") }
            if CommandLine.arguments.contains("--exit-after-report") {
                fflush(stdout)
                exit(succeeded ? EXIT_SUCCESS : EXIT_FAILURE)
            }
        }
    }
}
#endif
