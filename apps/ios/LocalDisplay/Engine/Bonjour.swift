import Darwin
import Foundation
import Network

/// The system Bonjour client publishes the Rust sockets and resolves pairing
/// hints. Trust and permission to receive a stream are decided by Rust.
@MainActor
final class Bonjour: NSObject, @preconcurrency NetServiceDelegate {
    private static let presenceType = "_ldpresence._udp"
    private static let pairingType = "_ldpair._tcp"
    private let nearby: ([EngineEvent.Device]) -> Void
    private let permission: (Bool) -> Void
    private var permissionBrowser: NWBrowser?
    private var pairingBrowser: NWBrowser?
    private var advertisements: [String: NetService] = [:]
    private var retries: [NWEndpoint: Task<Void, Never>] = [:]
    private var attempts: [NWEndpoint: Int] = [:]
    private var resolutions: [NWEndpoint: NetService] = [:]
    private var resolved: [NWEndpoint: Candidate] = [:]
    private var wanted: [NWEndpoint: NWBrowser.Result] = [:]
    private var name = ""
    private var platform = "ios"
    private var ourPin: String?
    private(set) var devices: [EngineEvent.Device] = []

    init(nearby: @escaping ([EngineEvent.Device]) -> Void, permission: @escaping (Bool) -> Void) {
        self.nearby = nearby
        self.permission = permission
    }

    func start(name: String, platform: String) {
        stop()
        self.name = name
        self.platform = platform
        let browser = NWBrowser(for: .bonjour(type: Self.presenceType, domain: "local."), using: .udp)
        browser.stateUpdateHandler = { [weak self, weak browser] state in
            MainActor.assumeIsolated {
                guard let self, let browser, self.permissionBrowser === browser else { return }
                switch state {
                case .ready: self.permission(false)
                case .waiting(.dns(-65_570)), .failed(.dns(-65_570)): self.permission(true)
                default: break
                }
            }
        }
        permissionBrowser = browser
        browser.start(queue: .main)
    }

    func publishPresence(port: UInt16, pin: String) {
        guard advertisements[Self.presenceType] == nil else { return }
        let label = "ldp-" + UUID().uuidString.lowercased()
        publish(Self.presenceType, label: label, port: port, txt: [
            "v": "1", "os": platform, "name": "Local Display", "fp": pin,
        ])
    }

    func stopPresence() {
        advertisements.removeValue(forKey: Self.presenceType)?.stop()
    }

    func startPairing(port: UInt16, pin: String) {
        stopPairing()
        ourPin = pin
        publish(Self.pairingType, label: "ld-" + String(pin.prefix(32)), port: port, txt: [
            "v": "1", "os": platform, "name": name, "fp": pin,
        ])
        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: Self.pairingType, domain: "local."), using: .tcp)
        browser.browseResultsChangedHandler = { [weak self, weak browser] results, _ in
            MainActor.assumeIsolated {
                guard let self, let browser, self.pairingBrowser === browser else { return }
                self.update(results)
            }
        }
        pairingBrowser = browser
        browser.start(queue: .main)
    }

    func stopPairing() {
        pairingBrowser?.browseResultsChangedHandler = nil
        pairingBrowser?.cancel()
        pairingBrowser = nil
        advertisements.removeValue(forKey: Self.pairingType)?.stop()
        for service in resolutions.values {
            service.delegate = nil
            service.stop()
        }
        for task in retries.values { task.cancel() }
        retries.removeAll()
        attempts.removeAll()
        resolutions.removeAll()
        resolved.removeAll()
        wanted.removeAll()
        ourPin = nil
        publishSnapshot()
    }

    func stop() {
        stopPairing()
        permissionBrowser?.stateUpdateHandler = nil
        permissionBrowser?.cancel()
        permissionBrowser = nil
        for service in advertisements.values { service.stop() }
        advertisements.removeAll()
    }

    func routes(for pin: String) -> [String]? {
        let routes = Set(resolved.values.filter { $0.device.pin == pin }.flatMap(\.routes))
        return routes.isEmpty ? nil : Array(routes.sorted().prefix(8))
    }

    private func publish(_ type: String, label: String, port: UInt16, txt: [String: String]) {
        advertisements.removeValue(forKey: type)?.stop()
        let service = NetService(domain: "local.", type: type + ".", name: label, port: Int32(port))
        service.setTXTRecord(NetService.data(fromTXTRecord: txt.mapValues { Data($0.utf8) }))
        advertisements[type] = service
        service.publish()
    }

    private func update(_ results: Set<NWBrowser.Result>) {
        guard pairingBrowser != nil else { return }
        var discovered: [NWEndpoint: NWBrowser.Result] = [:]
        for result in results.sorted(by: { String(describing: $0.endpoint) < String(describing: $1.endpoint) }).prefix(32) {
            guard case .bonjour(let txt) = result.metadata,
                  let pin = txt["fp"], pin != ourPin, Self.validPin(pin), txt["v"] == "1"
            else { continue }
            discovered[result.endpoint] = result
        }
        for endpoint in wanted.keys where discovered[endpoint] != wanted[endpoint] {
            let old = resolutions.removeValue(forKey: endpoint)
            old?.delegate = nil
            old?.stop()
            resolved.removeValue(forKey: endpoint)
            retries.removeValue(forKey: endpoint)?.cancel()
            attempts.removeValue(forKey: endpoint)
        }
        let added = discovered.keys.filter { discovered[$0] != wanted[$0] }
        wanted = discovered
        for endpoint in added { resolve(endpoint) }
        publishSnapshot()
    }

    private func resolve(_ endpoint: NWEndpoint) {
        guard case let .service(label, type, domain, _) = endpoint else { return }
        let service = NetService(domain: domain, type: type, name: label)
        service.delegate = self
        resolutions[endpoint] = service
        attempts[endpoint, default: 0] += 1
        service.resolve(withTimeout: 4)
    }

    func netService(_ sender: NetService, didNotResolve errorDict: [String: NSNumber]) {
        guard let endpoint = resolutions.first(where: { $0.value === sender })?.key else { return }
        resolutions.removeValue(forKey: endpoint)
        guard let attempt = attempts[endpoint], attempt < 3 else { return }
        retries[endpoint] = Task { [weak self] in
            try? await Task.sleep(for: .seconds(attempt * 2))
            guard let self, !Task.isCancelled, self.wanted[endpoint] != nil else { return }
            self.retries.removeValue(forKey: endpoint)
            self.resolve(endpoint)
        }
    }

    func netServiceDidResolveAddress(_ sender: NetService) {
        guard let endpoint = resolutions.first(where: { $0.value === sender })?.key,
              let result = wanted[endpoint], case let .bonjour(txt) = result.metadata,
              let pin = txt["fp"]?.lowercased(), pin != ourPin, Self.validPin(pin),
              let name = txt["name"]?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty,
              name.utf8.count <= 63, !name.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }),
              let os = txt["os"], ["macos", "windows", "ios", "ipados", "tvos"].contains(os),
              (1...65535).contains(sender.port)
        else { return }
        // The current desktop presence and pairing endpoints bind IPv4.
        let routes = (sender.addresses ?? []).compactMap { Self.route($0, port: sender.port) }
        guard !routes.isEmpty else { return }
        resolved[endpoint] = Candidate(
            device: EngineEvent.Device(pin: pin, name: name, platform: os), routes: routes
        )
        publishSnapshot()
    }

    private static func validPin(_ pin: String) -> Bool {
        pin.utf8.count == 64 && pin.utf8.allSatisfy {
            (48...57).contains($0) || (97...102).contains($0) || (65...70).contains($0)
        }
    }

    private static func route(_ data: Data, port: Int) -> String? {
        guard data.count >= MemoryLayout<sockaddr_in>.size else { return nil }
        var address = data.withUnsafeBytes { $0.loadUnaligned(as: sockaddr_in.self) }
        guard address.sin_family == AF_INET else { return nil }
        var ip = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
        guard inet_ntop(AF_INET, &address.sin_addr, &ip, socklen_t(ip.count)) != nil else { return nil }
        let host = String(decoding: ip.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        return "\(host):\(port)"
    }

    private func publishSnapshot() {
        let ordered = resolved.values.map(\.device).sorted { ($0.name, $0.pin) < ($1.name, $1.pin) }
        var seen = Set<String>()
        let updated = ordered.filter { seen.insert($0.pin).inserted }
        guard updated != devices else { return }
        devices = updated
        nearby(devices)
    }

    private struct Candidate {
        let device: EngineEvent.Device
        let routes: [String]
    }
}
