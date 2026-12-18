import Darwin
import Foundation
import LocalDisplayEngine
import Metal
import UIKit
import VideoToolbox

struct EngineEvent: Decodable, Sendable {
    struct Mode: Decodable, Sendable, Equatable {
        let width: Int
        let height: Int
        let refresh_millihertz: Int
    }

    struct Device: Decodable, Sendable, Identifiable, Equatable {
        var id: String { pin }
        let pin: String
        let name: String
        let platform: String?
    }

    let kind: String
    var name: String?
    var code: String?
    var message: String?
    var pin: String?
    var mode: Mode?
    var session_kind: String?
    var trusted: [Device]?
    var id: UInt64?
    var x: Double?
    var y: Double?
    var width: Double?
    var height: Double?

    var inputContent: CGRect? {
        if x == nil, y == nil, width == nil, height == nil {
            return CGRect(x: 0, y: 0, width: 1, height: 1)
        }
        guard let x, let y, let width, let height,
              x >= 0, y >= 0, width > 0, height > 0, x + width <= 1.000001, y + height <= 1.000001
        else { return nil }
        return CGRect(x: x, y: y, width: width, height: height)
    }
    var port: UInt16?
    var receiving_available: Bool?
    var statistics: JSONValue?
}

enum JSONValue: Codable, Sendable {
    case object([String: JSONValue]), number(Double), string(String), bool(Bool), null

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let obj = try? container.decode([String: JSONValue].self) { self = .object(obj) }
        else if let value = try? container.decode(Bool.self) { self = .bool(value) }
        else if let value = try? container.decode(Double.self) { self = .number(value) }
        else if let value = try? container.decode(String.self) { self = .string(value) }
        else if container.decodeNil() { self = .null }
        else { throw DecodingError.dataCorruptedError(in: container, debugDescription: "Unexpected statistic") }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .object(let value): try container.encode(value)
        case .number(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .bool(let value): try container.encode(value)
        case .null: try container.encodeNil()
        }
    }
}

/// Native panel pixels never come from the current window's size in points.
/// Keep the receiver's current orientation separate from its panel dimensions.
struct ReceiverPanel: Equatable {
    let width: UInt16
    let height: UInt16
    let portrait: Bool

    init?(native: CGSize, orientation: UIInterfaceOrientation) {
        guard orientation.isPortrait || orientation.isLandscape,
              let x = UInt16(exactly: native.width), let y = UInt16(exactly: native.height),
              x > 0, y > 0 else { return nil }
        width = max(x, y)
        height = min(x, y)
        portrait = orientation.isPortrait
    }
}

@MainActor
final class MobileEngine {
    private let video: MobileVideoPipeline
    private let onEvent: @MainActor (EngineEvent) -> Void
    private var desiredAutomaticAcceptance = false
    private var bridge: NativeHandle?
    private var lastPanel: ReceiverPanel?
    private var teardown: Task<Void, Never>?
    private var localPin: String?
    private var presencePort: UInt16?
    private var trustedPins = Set<String>()
    private var generation: UInt64 = 0
    private lazy var bonjour = Bonjour(
        nearby: { [weak self] in self?.updateNearby($0) },
        permission: { [weak self] denied in
            self?.onEvent(EngineEvent(kind: denied ? "permission_denied" : "permission_available"))
        }
    )

    init(video: MobileVideoPipeline, onEvent: @escaping @MainActor (EngineEvent) -> Void) {
        self.video = video
        self.onEvent = onEvent
    }

    func start(name: String, automaticAcceptance: Bool) {
        guard bridge == nil else { return }
        desiredAutomaticAcceptance = automaticAcceptance
        generation &+= 1
        let token = generation
        Task { [weak self, teardown] in
            await teardown?.value
            guard let self, self.generation == token, bridge == nil else { return }
            do {
                let name = String(bytes: name.filter { !$0.isNewline && !$0.isASCIIControl }.utf8.prefix(63), encoding: .utf8) ?? "Local Display"
                let directory = try Self.dataDirectory()
                let platform = Self.platform
                let deviceName = name.isEmpty ? Self.defaultName : name
                bonjour.start(name: deviceName, platform: platform)
                let metalAvailable = MTLCreateSystemDefaultDevice() != nil
                #if targetEnvironment(simulator)
                let canReceive = metalAvailable
                #else
                let canReceive = metalAvailable && VTIsHardwareDecodeSupported(kCMVideoCodecType_H264)
                #endif
                bridge = NativeHandle(
                    video: video, path: directory.path, name: deviceName, ipad: platform == "ipados",
                    automatic: desiredAutomaticAcceptance, canReceive: canReceive
                ) { [weak self] event in
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.generation == token else { return }
                        self.consume(event)
                    }
                }
                if bridge == nil { throw StartupError.worker }
                updatePanel()
            } catch {
                bonjour.stop()
                onEvent(EngineEvent(kind: "error", message: error.localizedDescription))
            }
        }
    }

    private static var platform: String {
        UIDevice.current.userInterfaceIdiom == .pad ? "ipados" : "ios"
    }

    static var defaultName: String {
        UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone"
    }

    func stop() {
        generation &+= 1
        bonjour.stop()
        localPin = nil
        presencePort = nil
        lastPanel = nil
        trustedPins.removeAll()
        if let bridge {
            self.bridge = nil
            teardown = Task.detached { bridge.close() }
        }
    }

    func updatePanel() {
        guard let bridge, let screen = Self.foregroundScene else { return }
        let panel = ReceiverPanel(
            native: screen.screen.nativeBounds.size,
            orientation: screen.effectiveGeometry.interfaceOrientation
        )
        guard let panel, panel != lastPanel else { return }

        // This optional hint goes to the pinned presence endpoint only. A full
        // command mailbox must not interrupt pairing or an active session.
        let command: [String: Any] = [
            "command": "set_screen", "width": panel.width, "height": panel.height, "portrait": panel.portrait
        ]
        if let bytes = try? JSONSerialization.data(withJSONObject: command), bridge.send(bytes) {
            lastPanel = panel
        }
    }

    static var foregroundScene: UIWindowScene? {
        UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
            .first { $0.activationState == .foregroundActive && $0.keyWindow != nil }
    }

    func setAutomaticAcceptance(_ enabled: Bool) {
        desiredAutomaticAcceptance = enabled
        if bridge != nil { send(["command": "set_automatic", "enabled": enabled]) }
    }

    func setPairing(_ enabled: Bool) {
        if !enabled { bonjour.stopPairing() }
        send(["command": "set_pairing", "enabled": enabled])
    }

    func pair(pin: String) {
        guard let routes = bonjour.routes(for: pin), !routes.isEmpty else {
            onEvent(EngineEvent(kind: "pair_error", message: "The device is no longer available."))
            return
        }
        send(["command": "pair", "routes": routes, "pin": pin])
    }

    func pairManually(address: String) {
        let route = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !route.isEmpty, route.utf8.count <= 40 else {
            onEvent(EngineEvent(kind: "pair_error", message: "Enter a local IPv4 address and port."))
            return
        }
        send(["command": "pair", "routes": [route], "pin": NSNull()])
    }

    func confirmPairing(_ approve: Bool, id: UInt64) {
        send(["command": "confirm_pairing", "id": id, "approve": approve])
    }

    func acceptOffer(_ approve: Bool, id: UInt64) {
        send(["command": "accept_offer", "id": id, "approve": approve])
    }

    func forget(pin: String) {
        send(["command": "forget", "pin": pin])
    }

    func sendInput(_ id: UInt64, _ event: PointerEvent) {
        bridge?.sendInput(id, event)
    }

    func disconnect() {
        send(["command": "disconnect"])
    }

    private func consume(_ event: EngineEvent) {
        switch event.kind {
        case "ready":
            updatePanel()
            localPin = event.pin
            presencePort = event.receiving_available == true ? event.port : nil
            updatePresence()
        case "trusted":
            trustedPins = Set((event.trusted ?? []).map(\.pin))
            updatePresence()
            updateNearby(bonjour.devices)
        case "pairing_port":
            if let port = event.port, port > 0, let localPin {
                bonjour.startPairing(port: port, pin: localPin)
            } else {
                bonjour.stopPairing()
            }
            return
        default:
            break
        }
        onEvent(event)
    }

    private func updatePresence() {
        if let localPin, let presencePort, !trustedPins.isEmpty {
            bonjour.publishPresence(port: presencePort, pin: localPin)
        } else {
            bonjour.stopPresence()
        }
    }

    private func updateNearby(_ devices: [EngineEvent.Device]) {
        let choices = devices.filter { $0.pin != localPin && !trustedPins.contains($0.pin) }
        onEvent(EngineEvent(kind: "nearby", trusted: choices))
    }

    private func send(_ command: [String: Any]) {
        guard let bridge, let bytes = try? JSONSerialization.data(withJSONObject: command),
              bridge.send(bytes) else {
            onEvent(EngineEvent(kind: "error", message: "The receiver is busy or unavailable."))
            return
        }
    }

    private static func dataDirectory() throws -> URL {
        var directory = try FileManager.default.url(
            for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true
        ).appendingPathComponent("Local Display", isDirectory: true)
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        )
        var resources = URLResourceValues()
        resources.isExcludedFromBackup = true
        try directory.setResourceValues(resources)
        return directory
    }

    private enum StartupError: LocalizedError {
        case worker
        var errorDescription: String? { "The receiver could not start." }
    }
}

private extension Character {
    var isASCIIControl: Bool {
        unicodeScalars.contains { $0.properties.generalCategory == .control }
    }
}

// Only this bridge touches the opaque Rust handle. UI commands and ownership
// transfer are serialized by MobileEngine. After transfer, close runs off-main.
private final class NativeHandle: @unchecked Sendable {
    private let context: NativeContext
    private let handle: OpaquePointer
    private let lock = NSLock()
    private var closed = false

    init?(
        video: MobileVideoPipeline, path: String, name: String, ipad: Bool,
        automatic: Bool, canReceive: Bool, onEvent: @escaping @Sendable (EngineEvent) -> Void
    ) {
        let context = NativeContext(video: video, onEvent: onEvent)
        let retained = Unmanaged.passRetained(context).toOpaque()
        let callbacks = LDCallbacks(
            context: retained,
            event: { ctx, bytes, count in
                guard let ctx, let bytes, count > 0,
                      let event = try? JSONDecoder().decode(EngineEvent.self, from: Data(bytes: bytes, count: count))
                else { return }
                Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().onEvent(event)
            },
            start_video: { ctx, width, height in
                guard let ctx else { return false }
                return Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.start(
                    width: Int(width), height: Int(height)
                )
            },
            decode: { ctx, video, videoCount, sps, spsCount, pps, ppsCount, frame, hostID, readUs in
                guard let ctx, let video, videoCount > 0 else { return false }
                return Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.decode(
                    video: UnsafeRawBufferPointer(start: video, count: videoCount),
                    sps: UnsafeRawBufferPointer(start: sps, count: spsCount),
                    pps: UnsafeRawBufferPointer(start: pps, count: ppsCount),
                    frameID: frame, hostID: hostID, readElapsedUs: readUs
                )
            },
            stats: { ctx, includeResources, output in
                guard let ctx, let output else { return }
                let sample = Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.statistics()
                output.pointee.submitted = sample.submitted
                output.pointee.decoded = sample.decoded
                output.pointee.decode_ns = sample.decodeNanoseconds
                output.pointee.input = sample.input
                output.pointee.dropped = sample.dropped
                if includeResources { output.pointee.resident_bytes = processResidentBytes() }
                output.pointee.hardware_decoder = sample.hardwareDecoder.map { $0 ? 1 : 0 } ?? -1
            },
            finish_video: { ctx in
                guard let ctx else { return }
                Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.finish()
            },
            release: { ctx in
                guard let ctx else { return }
                Unmanaged<NativeContext>.fromOpaque(ctx).release()
            },
            cursor_shape: { ctx, revision, width, height, geometry, rgba, count in
                guard let ctx, let geometry, let rgba else { return }
                Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.cursor.setShape(
                    revision: revision, rgba: Data(bytes: rgba, count: count),
                    width: Int(width), height: Int(height), widthFraction: Double(geometry[0]),
                    heightFraction: Double(geometry[1]), hotspotX: Double(geometry[2]), hotspotY: Double(geometry[3])
                )
            },
            cursor_position: { ctx, revision, x, y, visible in
                guard let ctx else { return }
                Unmanaged<NativeContext>.fromOpaque(ctx).takeUnretainedValue().video.cursor.setPosition(
                    revision: revision, x: Double(x) / 65535, y: Double(y) / 65535, visible: visible
                )
            }
        )
        guard let handle = ld_receiver_create(path, name, ipad, automatic, canReceive, callbacks) else {
            Unmanaged<NativeContext>.fromOpaque(retained).release()
            return nil
        }
        self.context = context
        self.handle = handle
    }

    func sendInput(_ id: UInt64, _ event: PointerEvent) {
        lock.withLock {
            guard !closed else { return }
            ld_mobile_input(handle, id, event.kind.rawValue, event.position.rawValue,
                            Float(event.point.x), Float(event.point.y), event.clicks)
        }
    }

    func send(_ bytes: Data) -> Bool {
        lock.withLock {
            !closed && bytes.withUnsafeBytes {
                ld_receiver_command(handle, $0.bindMemory(to: UInt8.self).baseAddress, $0.count)
            }
        }
    }

    func close() {
        let shouldClose = lock.withLock {
            guard !closed else { return false }
            closed = true
            return true
        }
        if shouldClose { ld_receiver_destroy(handle) }
    }

    deinit { close() }
}

private final class NativeContext: Sendable {
    let video: MobileVideoPipeline
    let onEvent: @Sendable (EngineEvent) -> Void

    init(video: MobileVideoPipeline, onEvent: @escaping @Sendable (EngineEvent) -> Void) {
        self.video = video
        self.onEvent = onEvent
    }
}

private func processResidentBytes() -> UInt64 {
    var info = mach_task_basic_info()
    let capacity = MemoryLayout<mach_task_basic_info>.size / MemoryLayout<integer_t>.size
    var count = mach_msg_type_number_t(capacity)
    let status = withUnsafeMutablePointer(to: &info) { value in
        value.withMemoryRebound(to: integer_t.self, capacity: capacity) {
            task_info(mach_task_self_, task_flavor_t(MACH_TASK_BASIC_INFO), $0, &count)
        }
    }
    return status == KERN_SUCCESS ? UInt64(info.resident_size) : 0
}
