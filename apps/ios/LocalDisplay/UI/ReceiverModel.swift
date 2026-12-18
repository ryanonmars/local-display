import Foundation
import Observation
import SwiftUI

struct ReceiverDevice: Identifiable, Equatable {
    let id: String
    let name: String
    let platform: String?

    var icon: String {
        switch platform?.lowercased() {
        case "ios", "iphone": "iphone"
        case "ipados", "ipad": "ipad"
        case "mac", "macos": "laptopcomputer"
        default: "desktopcomputer"
        }
    }

    var platformName: String? {
        switch platform?.lowercased() {
        case "mac", "macos": "macOS"
        case "windows": "Windows"
        case "ios", "iphone": "iOS"
        case "ipados", "ipad": "iPadOS"
        default: nil
        }
    }
}

struct DisplaySession: Equatable {
    let host: String
    let mode: Mode
    let width: Int
    let height: Int
    let refreshMillihertz: Int

    enum Mode: Equatable {
        case extended, mirrored, unknown

        var name: String {
            switch self {
            case .extended: "Extended desktop"
            case .mirrored: "Mirrored desktop"
            case .unknown: "Display session"
            }
        }
    }

    var details: String {
        guard width > 0, height > 0, refreshMillihertz > 0 else { return mode.name }
        let refresh = (Double(refreshMillihertz) / 1000.0).formatted(.number.precision(.fractionLength(0...2)))
        return "\(mode.name) · \(width) × \(height) · \(refresh) Hz"
    }
}

struct IncomingOffer: Identifiable, Equatable {
    let id: UInt64
    let session: DisplaySession
}

enum PairingStep: Equatable {
    case nearby
    case dialing(String)
    case incoming(id: UInt64, name: String)
    case compare(id: UInt64, name: String, code: String)
    case waiting(String)
    case success(String)
    case failure(String)

    var title: String {
        switch self {
        case .nearby: "Add Device"
        case .dialing: "Opening pairing"
        case .incoming: "Pairing request"
        case .compare: "Compare the code"
        case .waiting: "Waiting for confirmation"
        case .success: "Device paired"
        case .failure: "Couldn’t pair"
        }
    }
}

enum ReceiverStatus: Equatable {
    case needsAccess, starting, ready, denied, connecting, connected, interrupted, disconnecting
    case failed(String)

    var isShowingSession: Bool {
        switch self {
        case .connecting, .connected, .interrupted, .disconnecting: true
        default: false
        }
    }

    var title: String {
        switch self {
        case .needsAccess: "Local network access"
        case .starting: "Starting Local Display"
        case .ready: "Ready to receive"
        case .denied: "Local network access is off"
        case .connecting: "Connecting"
        case .connected: "Connected"
        case .interrupted: "Reconnecting"
        case .disconnecting: "Disconnecting"
        case .failed: "Connection unavailable"
        }
    }
}

enum ReceiverAppearance: String, CaseIterable, Identifiable {
    case system = "System"
    case light = "Light"
    case dark = "Dark"

    var id: Self { self }
    var colorScheme: ColorScheme? {
        switch self {
        case .system: nil
        case .light: .light
        case .dark: .dark
        }
    }
}

enum ReceiverPreview: String, CaseIterable, Identifiable {
    case ready = "Waiting"
    case permission = "Local network access"
    case denied = "Permission denied"
    case devices = "Trusted devices"
    case nearby = "Nearby devices"
    case pairIncoming = "Pairing request"
    case pairCode = "Pairing code"
    case pairWaiting = "Pairing confirmation"
    case paired = "Device paired"
    case pairFailed = "Pairing failure"
    case incoming = "Incoming session"
    case connecting = "Connecting"
    case extended = "Extended desktop"
    case mirrored = "Mirrored desktop"
    case interrupted = "Interrupted"
    case disconnected = "Disconnected"
    case error = "Connection error"
    case settings = "Settings"
    case diagnostics = "Diagnostics"

    var id: Self { self }
}

@MainActor @Observable
final class ReceiverModel {
    var status: ReceiverStatus
    var trusted: [ReceiverDevice] = []
    var nearby: [ReceiverDevice] = []
    var pairing: PairingStep?
    var offer: IncomingOffer?
    var session: DisplaySession?
    var statistics: String?
    var mostRecentStatistics: String?
    var availabilityNote: String?
    var lastSessionNotice: String?
    @ObservationIgnored private(set) lazy var video = MobileVideoPipeline()

    var inputMode: InputMode {
        didSet {
            defaults?.set(inputMode.rawValue, forKey: Keys.inputMode)
            if inputMode != oldValue { cancelInput() }
        }
    }
    var sensitivity: Double {
        didSet { defaults?.set(sensitivity, forKey: Keys.sensitivity) }
    }
    private var inputID: UInt64 = 0
    private var inputGeneration: UInt64 = 0
    private var contentRect = CGRect.zero
    @ObservationIgnored private var touchDelays = MobileLatencySamples()

    var inputAvailable: Bool { status == .connected && inputID != 0 }

    var inputSettings: InputSettings? {
        guard inputAvailable, foreground, inputMode != .disabled else { return nil }
        return InputSettings(id: inputID, content: contentRect, mode: inputMode,
                             sensitivity: sensitivity, generation: inputGeneration)
    }

    func sendInput(_ id: UInt64, _ event: PointerEvent, _ time: TimeInterval?) {
        guard id == inputSettings?.id else { return }
        engine?.sendInput(id, event)
        if let time, event.kind != .reset { touchDelays.append(seconds: CACurrentMediaTime() - time) }
    }

    private func cancelInput() {
        if inputID != 0 { engine?.sendInput(inputID, PointerEvent(kind: .reset)) }
    }

    private func stopInput() {
        cancelInput()
        inputID = 0
        contentRect = .zero
    }

    var appearance: ReceiverAppearance {
        didSet { defaults?.set(appearance.rawValue, forKey: Keys.appearance) }
    }
    var automaticAcceptance: Bool {
        didSet {
            defaults?.set(automaticAcceptance, forKey: Keys.autoAccept)
            if engineRunning { engine?.setAutomaticAcceptance(automaticAcceptance && foreground) }
        }
    }
    var displayName: String {
        didSet { defaults?.set(displayName, forKey: Keys.name) }
    }

    let preview: ReceiverPreview?
    private static let logPresentationBenchmark = CommandLine.arguments.contains("--log-presentation-benchmark")
    @ObservationIgnored private let defaults: UserDefaults?
    @ObservationIgnored private var engine: MobileEngine?
    private var foreground = false
    @ObservationIgnored private var engineRunning = false
    @ObservationIgnored private var engineReady = false
    @ObservationIgnored private var localNetworkReady = false
    @ObservationIgnored private var hasStarted: Bool
    private var sessionDetailsJSON: JSONValue?
    private var mostRecentDetailsJSON: JSONValue?

    private enum Keys {
        static let inputMode = "localdisplay.inputMode"
        static let sensitivity = "localdisplay.pointerSensitivity"
        static let onboarding = "localdisplay.localNetworkOnboarding"
        static let appearance = "localdisplay.appearance"
        static let autoAccept = "localdisplay.autoAccept"
        static let name = "localdisplay.displayName"
    }

    init(preview: ReceiverPreview? = nil, defaults: UserDefaults = .standard) {
        self.preview = preview
        self.defaults = preview == nil ? defaults : nil
        inputMode = preview == nil ? InputMode(rawValue: defaults.string(forKey: Keys.inputMode) ?? "") ?? .direct : .direct
        let speed = preview == nil ? defaults.double(forKey: Keys.sensitivity) : 0
        sensitivity = (0.5...4).contains(speed) ? speed : 1.75
        hasStarted = preview == nil && defaults.bool(forKey: Keys.onboarding)
        status = hasStarted ? .starting : .needsAccess
        appearance = preview == nil
            ? ReceiverAppearance(rawValue: defaults.string(forKey: Keys.appearance) ?? "") ?? .system
            : .system
        automaticAcceptance = preview == nil && defaults.bool(forKey: Keys.autoAccept)
        let defaultName = MobileEngine.defaultName
        displayName = preview == nil ? defaults.string(forKey: Keys.name) ?? defaultName : defaultName
        if let preview { loadPreview(preview) }
    }

    var canPair: Bool {
        status == .ready || pairing != nil
    }

    var preventsSleep: Bool {
        preview == nil && status.isShowingSession
    }

    var diagnosticSummary: String? {
        status.isShowingSession ? statistics : mostRecentStatistics
    }

    var diagnosticText: String? {
        guard let diagnosticSummary else { return nil }
        return ["Local Display \(Self.version)", diagnosticSummary, diagnosticMeasurements]
            .compactMap { $0 }.joined(separator: "\n\n")
    }

    var diagnosticMeasurements: String? {
        if let details = statistics == nil ? mostRecentDetailsJSON : sessionDetailsJSON {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
            if let data = try? encoder.encode(details) {
                return String(data: data, encoding: .utf8)
            }
        }
        return nil
    }

    static var version: String {
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String
        return [version, build.map { "(\($0))" }].compactMap { $0 }.joined(separator: " ")
    }

    func updatePanel() {
        engine?.updatePanel()
    }

    func updateScenePhase(_ phase: ScenePhase) {
        guard preview == nil else { return }
        foreground = phase == .active
        switch phase {
        case .active:
            if hasStarted, !engineRunning { startEngine() }
            if engineRunning {
                engine?.updatePanel()
                engine?.setAutomaticAcceptance(automaticAcceptance)
            }
        case .inactive:
            cancelInput()
            if engineRunning { engine?.setAutomaticAcceptance(false) }
        case .background:
            stopEngine()
        @unknown default:
            stopEngine()
        }
    }

    func enableLocalNetwork() {
        guard preview == nil else {
            status = .ready
            return
        }
        hasStarted = true
        defaults?.set(true, forKey: Keys.onboarding)
        if foreground, !engineRunning { startEngine() }
    }

    func retryLocalNetwork() {
        guard preview == nil else {
            status = .ready
            return
        }
        stopEngine()
        enableLocalNetwork()
    }

    func updateName(_ name: String) {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, name.utf8.count <= 63, name != displayName else { return }
        displayName = name
        // Re-publish the name on restart when a session or pairing is already active.
        if foreground, status == .ready, pairing == nil, offer == nil {
            stopEngine()
            startEngine()
        }
    }

    func openPairing() {
        guard canPair else { return }
        pairing = .nearby
        nearby = []
        engine?.setPairing(true)
    }

    func closePairing() {
        guard pairing != nil else { return }
        pairing = nil
        nearby = []
        engine?.setPairing(false)
    }

    func retryPairing() {
        closePairing()
        openPairing()
    }

    func pair(_ peer: ReceiverDevice) {
        guard pairing == .nearby else { return }
        if preview != nil {
            pairing = .compare(id: 1, name: peer.name, code: "28516394")
        } else {
            pairing = .dialing(peer.name)
            engine?.pair(pin: peer.id)
        }
    }

    func pairManually(_ address: String) {
        guard pairing == .nearby else { return }
        let address = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if preview != nil {
            pairing = .compare(id: 1, name: "Studio Mac", code: "28516394")
        } else if !address.isEmpty {
            pairing = .dialing("Nearby computer")
            engine?.pairManually(address: address)
        }
    }

    func confirmPairing(id: UInt64, approve: Bool) {
        let name: String
        let isIncoming: Bool
        switch pairing {
        case let .incoming(pending, host) where id == pending:
            name = host
            isIncoming = true
        case let .compare(pending, host, _) where id == pending:
            name = host
            isIncoming = false
        default:
            return
        }
        if preview != nil {
            if approve {
                pairing = isIncoming ? .compare(id: 2, name: name, code: "28516394") : .success(name)
            } else {
                pairing = .failure("The pairing request was declined.")
            }
            return
        }
        pairing = isIncoming && approve ? .dialing(name) : .waiting(name)
        engine?.confirmPairing(approve, id: id)
    }

    func answerOffer(id: UInt64, approve: Bool) {
        guard let offer, offer.id == id else { return }
        self.offer = nil
        if preview != nil {
            if approve {
                session = offer.session
                status = .connected
            }
            return
        }
        engine?.acceptOffer(approve, id: id)
    }

    func disconnect() {
        guard status.isShowingSession else { return }
        if preview != nil {
            endSession()
        } else {
            stopInput()
            status = .disconnecting
            engine?.disconnect()
        }
    }

    func forget(_ device: ReceiverDevice) {
        if preview != nil {
            trusted.removeAll { $0.id == device.id }
        } else {
            engine?.forget(pin: device.id)
        }
    }

    private func startEngine() {
        guard preview == nil, !engineRunning else { return }
        engineRunning = true
        status = .starting
        if engine == nil {
            engine = MobileEngine(video: video) { [weak self] event in
                guard let self, self.engineRunning else { return }
                self.receive(event)
            }
        }
        engine?.start(name: displayName, automaticAcceptance: automaticAcceptance && foreground)
    }

    private func stopEngine() {
        stopInput()
        engineRunning = false
        engineReady = false
        localNetworkReady = false
        engine?.stop()
        pairing = nil
        nearby = []
        endSession()
        status = hasStarted ? .starting : .needsAccess
    }

    private func endSession() {
        stopInput()
        if status.isShowingSession { lastSessionNotice = "Display session ended." }
        offer = nil
        session = nil
        if let statistics {
            mostRecentStatistics = statistics
            mostRecentDetailsJSON = sessionDetailsJSON
        }
        statistics = nil
        sessionDetailsJSON = nil
        status = .ready
    }

    func receive(_ event: EngineEvent) {
        switch event.kind {
        case "ready":
            engineReady = true
            if localNetworkReady, status == .starting { status = .ready }
            availabilityNote = event.message ?? (event.receiving_available == false ? "Video decoding or Metal is unavailable on this device." : nil)
        case "permission_available":
            localNetworkReady = true
            if engineReady, status == .starting || status == .denied { status = .ready }
        case "permission_denied":
            stopInput()
            localNetworkReady = false
            closePairing()
            status = .denied
        case "trusted":
            trusted = devices(event.trusted)
        case "nearby":
            if pairing != nil { nearby = devices(event.trusted) }
        case "pair_request":
            if pairing != nil, let id = event.id {
                pairing = .incoming(id: id, name: event.name ?? "Nearby computer")
            }
        case "pair_code":
            guard pairing != nil, let id = event.id, let code = event.code,
                  code.utf8.count == 8, code.utf8.allSatisfy({ (48...57).contains($0) }) else { return }
            pairing = .compare(id: id, name: event.name ?? "Nearby computer", code: code)
        case "pair_waiting":
            if pairing != nil { pairing = .waiting(event.name ?? "Nearby computer") }
        case "paired":
            if pairing != nil { pairing = .success(event.name ?? "Nearby computer") }
        case "pair_error":
            if pairing != nil { pairing = .failure(event.message ?? "The pairing request ended.") }
        case "offer":
            guard let id = event.id else { return }
            closePairing()
            offer = IncomingOffer(id: id, session: sessionDetails(event))
        case "offer_ended":
            if offer?.id == event.id { offer = nil }
        case "input":
            stopInput()
            if status == .connecting || status == .connected,
               let id = event.id, id != 0, let content = event.inputContent {
                inputID = id
                // Reconnect can issue a new grant before the first new drawable.
                // Reject contacts against the previous session's last picture.
                inputGeneration = video.display.activeGeneration ?? 0
                contentRect = content
                touchDelays = MobileLatencySamples()
            }
        case "connecting":
            if status != .connecting { stopInput() }
            closePairing()
            offer = nil
            session = sessionDetails(event)
            statistics = nil
            lastSessionNotice = nil
            status = .connecting
        case "disconnecting":
            stopInput()
            status = .disconnecting
        case "reconnecting":
            stopInput()
            status = .interrupted
        case "connected":
            if event.name != nil || event.mode != nil { session = sessionDetails(event) }
            status = .connected
        case "statistics":
            if status.isShowingSession {
                statistics = event.message
                if case .object(var details) = event.statistics {
                    details["sampled_video_offer_to_drawable"] = .object(
                        video.display.presentationDiagnostics().mapValues { .number(Double($0)) }
                    )
                    if inputID != 0 {
                        details["touch_sample_to_input_handoff"] = .object(
                            touchDelays.report().mapValues { .number(Double($0)) }
                        )
                    }
                    if let cursor = video.cursor.diagnostics() {
                        details["cursor_position_callback_to_layer_update"] = .object(
                            cursor.mapValues { .number(Double($0)) }
                        )
                    }
                    sessionDetailsJSON = .object(details)
                    if Self.logPresentationBenchmark {
                        let keys = ["sampled_video_offer_to_drawable", "cursor_position_callback_to_layer_update",
                                    "touch_sample_to_input_handoff", "input_enqueue_to_quic_write"]
                        let metrics = details.filter { keys.contains($0.key) }
                        if let data = try? JSONEncoder().encode(metrics) {
                            print("LOCAL_DISPLAY_PRESENTATION_REPORT " + String(decoding: data, as: UTF8.self))
                        }
                    }
                } else {
                    sessionDetailsJSON = event.statistics
                }
            }
        case "disconnected":
            if case .failed = status { break }
            if status == .denied {
                endSession()
                status = .denied
                break
            }
            endSession()
        case "error", "session_error":
            closePairing()
            endSession()
            status = .failed(event.message ?? "The display session ended unexpectedly.")
        default:
            break
        }
    }

    private func devices(_ entries: [EngineEvent.Device]?) -> [ReceiverDevice] {
        (entries ?? []).map { ReceiverDevice(id: $0.pin, name: $0.name, platform: $0.platform) }
    }

    private func sessionDetails(_ event: EngineEvent) -> DisplaySession {
        let mode: DisplaySession.Mode
        switch event.session_kind {
        case "extend": mode = .extended
        case "mirror": mode = .mirrored
        default: mode = session?.mode ?? .unknown
        }
        return DisplaySession(
            host: event.name ?? session?.host ?? "Mac",
            mode: mode,
            width: event.mode?.width ?? session?.width ?? 0,
            height: event.mode?.height ?? session?.height ?? 0,
            refreshMillihertz: event.mode?.refresh_millihertz ?? session?.refreshMillihertz ?? 0
        )
    }

    private func loadPreview(_ preview: ReceiverPreview) {
        let host = ReceiverDevice(id: "preview-studio", name: "Studio Mac", platform: "macos")
        let laptop = ReceiverDevice(id: "preview-laptop", name: "MacBook Pro", platform: "macos")
        let extended = DisplaySession(host: host.name, mode: .extended, width: 1920, height: 1080, refreshMillihertz: 60_000)
        let mirrored = DisplaySession(host: laptop.name, mode: .mirrored, width: 1280, height: 720, refreshMillihertz: 30_000)
        status = .ready
        switch preview {
        case .ready, .settings:
            break
        case .permission:
            status = .needsAccess
        case .denied:
            status = .denied
        case .devices:
            trusted = [host, laptop]
        case .nearby:
            pairing = .nearby
            nearby = [host, laptop]
        case .pairIncoming:
            pairing = .incoming(id: 1, name: host.name)
        case .pairCode:
            pairing = .compare(id: 1, name: host.name, code: "28516394")
        case .pairWaiting:
            pairing = .waiting(host.name)
        case .paired:
            pairing = .success(host.name)
            trusted = [host]
        case .pairFailed:
            pairing = .failure("The pairing request expired. Open Add Device on both computers and try again.")
        case .incoming:
            offer = IncomingOffer(id: 1, session: extended)
        case .connecting:
            session = extended
            status = .connecting
        case .extended, .mirrored, .interrupted:
            session = preview == .mirrored ? mirrored : extended
            status = preview == .interrupted ? .interrupted : .connected
            statistics = "Preview data\n59.2 FPS submitted to Metal\n12.8 Mbps video\n4.5 ms QUIC RTT"
        case .disconnected:
            trusted = [host]
            lastSessionNotice = "Display session ended."
        case .error:
            status = .failed("The host became unavailable. Open Local Display on your Mac to start a new session.")
        case .diagnostics:
            mostRecentStatistics = "Preview data\n59.2 FPS submitted to Metal\n12.8 Mbps video\n4.5 ms QUIC RTT"
        }
    }
}
