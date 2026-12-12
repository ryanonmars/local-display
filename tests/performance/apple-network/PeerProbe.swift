// Standalone lab only. One process pair, one run. Exchange only ephemeral
// public keys through the paired development channel. Never accept keys
// from Bonjour, or process unauthenticated data as a command or a reply.
import CryptoKit
import Foundation
import Network
#if os(iOS)
import SwiftUI
#endif

private let service = "_ldprobe._udp"
private let modes = ["lan", "auto", "direct", "direct-video", "lan-video", "rx-only", "tx-only", "dual"]
private let work = DispatchQueue(label: "peer-test", qos: .userInitiated)
private func now() -> UInt64 { DispatchTime.now().uptimeNanoseconds }
private func log(_ line: String) {
    FileHandle.standardError.write(Data((line + "\n").utf8))
}

private struct Keys {
    let data, echo: SymmetricKey

    init(local: Curve25519.KeyAgreement.PrivateKey, peer: String, run: String) throws {
        guard let bytes = Data(base64Encoded: peer) else { throw ProbeError.invalidKey }
        let other = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: bytes)
        let secret = try local.sharedSecretFromKeyAgreement(with: other)
        func derive(_ direction: String) -> SymmetricKey {
            secret.hkdfDerivedSymmetricKey(using: SHA256.self, salt: Data(run.utf8),
                sharedInfo: Data("ld-probe-v1-\(direction)".utf8), outputByteCount: 32)
        }
        data = derive("source")
        echo = derive("echo")
    }
}

private enum ProbeError: Error { case invalidKey }

private func seal(_ fields: [UInt64], key: SymmetricKey, length: Int = 0) throws -> Data {
    var body = fields.map(\.bigEndian).withUnsafeBytes { Data($0) }
    if length > body.count + 28 { body.count = length - 28 }
    return try ChaChaPoly.seal(body, using: key).combined
}

private func openPacket(_ bytes: Data, key: SymmetricKey, fields: Int) -> [UInt64]? {
    guard bytes.count <= 1152, let box = try? ChaChaPoly.SealedBox(combined: bytes),
          let body = try? ChaChaPoly.open(box, using: key), body.count >= fields * 8 else { return nil }
    return body.withUnsafeBytes { p in
        (0..<fields).map { UInt64(bigEndian: p.loadUnaligned(fromByteOffset: 8 * $0, as: UInt64.self)) }
    }
}

private func pathLabel(_ path: NWPath?) -> String {
    guard let path else { return "none" }
    // An address bound to a local interface is stronger evidence than a
    // list of available interfaces. Never emit addresses or peer names.
    var matches = [String]()
    if case .hostPort(let host, _) = path.localEndpoint {
        var head: UnsafeMutablePointer<ifaddrs>?
        if getifaddrs(&head) == 0 {
            defer { freeifaddrs(head) }
            var cursor = head
            while let item = cursor?.pointee {
                cursor = item.ifa_next
                guard let addr = item.ifa_addr else { continue }
                var text = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                if getnameinfo(addr, socklen_t(addr.pointee.sa_len), &text, socklen_t(text.count), nil, 0, NI_NUMERICHOST) == 0,
                   String(decoding: text.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
                    .split(separator: "%").first == String(describing: host).split(separator: "%").first {
                    matches.append(String(cString: item.ifa_name))
                }
            }
        }
    }
    let choices = path.availableInterfaces.map(\.name).sorted().joined(separator: ",")
    return "address_matches=\(matches.sorted().joined(separator: ",")) candidates=\(choices)"
}

private func parameters(_ mode: String) -> NWParameters {
    let p = NWParameters.udp
    #if os(iOS)
    p.includePeerToPeer = !mode.hasPrefix("lan") && mode != "tx-only"
    #else
    p.includePeerToPeer = !mode.hasPrefix("lan") && mode != "rx-only"
    #endif
    if mode.hasSuffix("-video") { p.serviceClass = .interactiveVideo }
    return p
}

#if os(iOS)
// All mutable state and callbacks are confined to the work queue.
private final class Sink: @unchecked Sendable {
    let label: String
    let finished: DispatchGroup
    let observer: GatewayObserver?
    let keys: Keys
    let listener: NWListener
    var active: NWConnection?
    var seen = Set<UInt64>()
    var replies = 0
    var first = [UInt64: UInt64]()
    var last = [UInt64: UInt64]()
    var ended = false

    init(run: String, mode: String, peer: String, gateway: String?,
         identity: Curve25519.KeyAgreement.PrivateKey, finished: DispatchGroup, label: String = "") throws {
        self.label = label
        self.finished = finished
        keys = try Keys(local: identity, peer: peer, run: run)
        observer = gateway.flatMap(GatewayObserver.init)
        listener = try NWListener(using: parameters(mode))
        listener.service = NWListener.Service(name: run, type: service)
        listener.stateUpdateHandler = { state in
            switch state {
            case .ready:
                if label.isEmpty { log("LD_PUBLIC " + identity.publicKey.rawRepresentation.base64EncodedString()) }
            case .failed: log("LD_LISTENER failed")
            case .waiting: log("LD_LISTENER waiting")
            default: break
            }
        }
        listener.newConnectionLimit = 8
        listener.newConnectionHandler = { [weak self] connection in
            guard let self, active == nil else { connection.cancel(); return }
            connection.pathUpdateHandler = { path in log(label + "LD_RX_PATH " + pathLabel(path)) }
            connection.start(queue: work)
            receive(connection)
        }
        finished.enter()
        listener.start(queue: work)
        work.asyncAfter(deadline: .now() + 100) { self.finish() }
    }

    func receive(_ c: NWConnection) {
        c.receiveMessage { [weak self] data, _, _, error in
            let time = now()
            guard let self, !ended, error == nil, let data,
                  active == nil || active === c,
                  let values = openPacket(data, key: keys.data, fields: 4) else { c.cancel(); return }
            let (seq, slot, width, sent) = (values[0], values[1], values[2], values[3])
            guard seq < 5000, width == 1 || width == 40, slot < width,
                  seen.insert(seq * 40 + slot).inserted else { receive(c); return }
            if active == nil {
                active = c
                log(label + "LD_RX_AUTH " + pathLabel(c.currentPath))
            }
            if first[seq] == nil { first[seq] = time }
            last[seq] = time
            if slot == 0, replies < 32, let response = try? seal([seq,sent,time], key: keys.echo) {
                replies += 1
                c.send(content: response, completion: .contentProcessed { _ in self.replies -= 1 })
            }
            if seq == 4999 {
                work.asyncAfter(deadline: .now() + .milliseconds(400)) { self.finish() }
            }
            receive(c)
        }
    }

    func finish() {
        guard !ended else { return }
        ended = true
        let path = pathLabel(active?.currentPath)
        listener.cancel()
        active?.cancel()
        finished.leave()
        finished.notify(queue: work) { self.flush(path) }
    }

    func flush(_ path: String) {
        if let observer { log(observer.finish()) }
        // Flush numeric observations after motion, away from the timing loop.
        for seq in first.keys.sorted() where seq > 0 && seq < 4900 {
            let count = (0..<40).filter { seen.contains(seq * 40 + UInt64($0)) }.count
            log(label + "LD_READ \(seq) \(first[seq]!) \(last[seq]!) \(count)")
        }
        log(label + "LD_DONE \(seen.count) " + path)
    }
}

struct PeerProbeView: View {
    @State private var started = false
    var body: some View {
        Text("Local network timing test").task {
            guard !started else { return }
            started = true
            let args = CommandLine.arguments
            guard let index = args.firstIndex(of: "--peer-probe"), (4...5).contains(args.count - index),
                  UUID(uuidString: args[index+1]) != nil, modes.contains(args[index+2]) else { return }
            UIApplication.shared.isIdleTimerDisabled = true
            work.async {
                do {
                    let group = DispatchGroup()
                    let id = Curve25519.KeyAgreement.PrivateKey()
                    let (run, mode, peer) = (args[index+1], args[index+2], args[index+3])
                    if mode == "dual" {
                        _ = try Sink(run: run + "-B", mode: "direct", peer: peer, gateway: nil,
                                     identity: id, finished: group, label: "B_")
                    }
                    _ = try Sink(run: run, mode: mode == "dual" ? "lan" : mode, peer: peer,
                                 gateway: args.count > index + 4 ? args[index+4] : nil,
                                 identity: id, finished: group)
                    group.notify(queue: work) { work.asyncAfter(deadline: .now() + 0.2) { exit(0) } }
                }
                catch { log("LD_LISTENER initialization failed"); exit(2) }
            }
        }
    }
}
#endif

#if os(macOS)
// No virtual display, payload capture or application storage. The listener
// must prove possession of its out-of-band key before load generation.
private final class Trial: @unchecked Sendable {
    let ready = DispatchGroup()
    let finished = DispatchGroup()
    var start: UInt64?
    func deadline() -> UInt64 {
        if let start { return start }
        let stamp = now() + 300_000_000
        start = stamp
        return stamp
    }
}

private final class Source: @unchecked Sendable {
    let trial: Trial
    let label: String
    var authenticated = false
    let mode, run: String
    let keys: Keys
    let browser: NWBrowser
    let frames, width: Int
    var connection: NWConnection?
    var sent = [UInt64: UInt64]()
    var replies = [UInt64: (UInt64, UInt64)]()
    var started: UInt64 = 0
    var pending = 0, peak = 0, failed = 0, missed = 0
    var ended = false

    init(run: String, mode: String, keys: Keys, seconds: Int, width: Int,
         trial: Trial, label: String = "") {
        self.trial = trial
        self.label = label
        trial.ready.enter()
        trial.finished.enter()
        self.run = run
        self.mode = mode
        self.keys = keys
        self.frames = seconds * 60
        self.width = width
        browser = NWBrowser(for: .bonjour(type: service, domain: "local."), using: parameters(mode))
        browser.stateUpdateHandler = { state in
            switch state {
            case .ready: log("LD_BROWSER ready")
            case .failed: log("LD_BROWSER failed")
            case .waiting: log("LD_BROWSER waiting")
            default: break
            }
        }
        browser.browseResultsChangedHandler = { [weak self] found, _ in
            guard let self, connection == nil else { return }
            for result in found {
                guard case .service(let name, let kind, let domain, _) = result.endpoint, name == run else { continue }
                log("LD_FOUND " + result.interfaces.map(\.name).sorted().joined(separator: ","))
                let p = parameters(mode)
                var endpoint = result.endpoint
                if mode.hasPrefix("direct") {
                    // Only a Bonjour result on the peer interface qualifies.
                    // No fallback to the AP, no manually synthesized IP.
                    guard let peer = result.interfaces.first(where: { $0.name.hasPrefix("awdl") }) else { continue }
                    p.requiredInterface = peer
                    endpoint = .service(name: name, type: kind, domain: domain, interface: peer)
                }
                connect(NWConnection(to: endpoint, using: p))
                return
            }
        }
        browser.start(queue: work)
        work.asyncAfter(deadline: .now() + 20) {
            if self.started == 0 { log("LD_TIMEOUT no authenticated path"); exit(3) }
        }
    }

    func connect(_ c: NWConnection) {
        connection = c
        c.pathUpdateHandler = { path in log("LD_TX_PATH " + pathLabel(path)) }
        c.stateUpdateHandler = { state in
            switch state {
            case .ready:
                self.browser.cancel()
                self.receive(c)
                self.handshake(4900)
            case .waiting: log("LD_CONNECT waiting")
            case .failed: log("LD_CONNECT failed"); exit(4)
            default: break
            }
        }
        c.start(queue: work)
    }

    func handshake(_ seq: UInt64) {
        guard !authenticated, seq < 4999 else { return }
        send(seq, count: 1)
        work.asyncAfter(deadline: .now() + .milliseconds(180)) { self.handshake(seq + 1) }
    }

    func receive(_ c: NWConnection) {
        c.receiveMessage { bytes, _, _, error in
            let time = now()
            if self.ended { return }
            guard error == nil else { log("LD_RECEIVE failed"); exit(4) }
            if let bytes, let fields = openPacket(bytes, key: self.keys.echo, fields: 3),
               self.sent[fields[0]] == fields[1], self.replies[fields[0]] == nil {
                self.replies[fields[0]] = (time, fields[2])
                if !self.authenticated && fields[0] >= 4900 {
                    log(self.label + "LD_TX_AUTH " + pathLabel(c.currentPath))
                    self.authenticated = true
                    self.trial.ready.leave()
                    self.trial.ready.notify(queue: work) {
                        self.started = self.trial.deadline()
                        self.tick()
                    }
                }
            }
            self.receive(c)
        }
    }

    func send(_ seq: UInt64, count: Int) {
        guard let connection else { return }
        if pending + count > 80 { missed += 1; return }
        let stamp = now()
        sent[seq] = stamp
        for slot in 0..<count {
            guard let data = try? seal([seq, UInt64(slot), UInt64(count), stamp],
                                       key: keys.data, length: count == 1 ? 88 : 1152) else { exit(5) }
            pending += 1
            peak = max(peak, pending)
            connection.send(content: data, completion: .contentProcessed { error in
                self.pending -= 1
                if error != nil { self.failed += 1 }
            })
        }
    }

    var next: UInt64 = 1
    func tick() {
        let deadline = started + (next - 1) * 1_000_000_000 / 60
        // Use a short initial wake so timer coalescing on a 300 ms arm
        // doesn't consume an entire frame at startup.
        if next == 1 && deadline > now() + 20_000_000 {
            work.asyncAfter(deadline: .now() + .milliseconds(10)) { self.tick() }
            return
        }
        work.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: deadline)) {
            let actual = now()
            let due = 1 + (max(actual, self.started) - self.started) * 60 / 1_000_000_000
            let seq = min(max(due, self.next), UInt64(self.frames))
            self.missed += Int(seq - self.next)
            self.send(seq, count: self.width)
            self.next = seq + 1
            if seq < self.frames { self.tick(); return }
            work.asyncAfter(deadline: .now() + 1) { self.finish() }
        }
    }
    func finish() {
        ended = true
        send(4999, count: 1)
        log(label + "LD_SENT \(frames) \(width) \(missed) \(failed) \(peak) \(started) " + pathLabel(connection?.currentPath))
        for seq in sent.keys.sorted() where seq < 4900 {
            let pair = replies[seq] ?? (0, 0)
            log(label + "LD_TX \(seq) \(sent[seq]!) \(pair.0) \(pair.1)")
        }
        trial.finished.leave()
    }
}

@main struct ProbeMain {
    static func main() throws {
        let args = CommandLine.arguments
        guard args.count == 5, UUID(uuidString: args[1]) != nil,
              modes.contains(args[2]),
              let seconds = Int(args[3]), (2...60).contains(seconds),
              let width = Int(args[4]), width == 1 || width == 40 else { exit(1) }
        let identity = Curve25519.KeyAgreement.PrivateKey()
        log("LD_PUBLIC " + identity.publicKey.rawRepresentation.base64EncodedString())
        guard let peer = readLine() else { exit(2) }
        let keys = try Keys(local: identity, peer: peer, run: args[1])
        let auxiliary = try Keys(local: identity, peer: peer, run: args[1] + "-B")
        work.async {
            let trial = Trial()
            if args[2] == "dual" {
                // A second authenticated heartbeat, never duplicate media.
                _ = Source(run: args[1] + "-B", mode: "direct", keys: auxiliary, seconds: seconds,
                           width: 1, trial: trial, label: "B_")
            }
            _ = Source(run: args[1], mode: args[2] == "dual" ? "lan" : args[2], keys: keys,
                       seconds: seconds, width: width, trial: trial)
            trial.finished.notify(queue: work) { work.asyncAfter(deadline: .now() + 0.25) { exit(0) } }
        }
        dispatchMain()
    }
}
#endif
