// Development timing only. Sample the Mac's private gateway independently
// from the receiver. Reject off-subnet targets. No traffic capture.
import Foundation

final class GatewayObserver: @unchecked Sendable {
    private let queue = DispatchQueue(label: "peer-test.echo", qos: .userInitiated)
    private let fd: Int32
    private let token = UInt64.random(in: 1...UInt64.max)
    private let reader: DispatchSourceRead
    private let timer: DispatchSourceTimer
    private var sent = [UInt64]()
    private var replies = [Int: UInt64]()

    init?(_ host: String) {
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        guard inet_pton(AF_INET, host, &address.sin_addr) == 1 else { return nil }
        let ip = UInt32(bigEndian: address.sin_addr.s_addr)
        guard ip >> 24 == 10 || ip >> 20 == 0xac1 || ip >> 16 == 0xc0a8 else { return nil }
        var list: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&list) == 0 else { return nil }
        defer { freeifaddrs(list) }
        var cursor = list, matched = false
        while let item = cursor?.pointee {
            cursor = item.ifa_next
            guard let sa = item.ifa_addr, sa.pointee.sa_family == AF_INET,
                  let mask = item.ifa_netmask, String(cString: item.ifa_name).hasPrefix("en") else { continue }
            func ipv4(_ p: UnsafeMutablePointer<sockaddr>) -> UInt32 {
                p.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { UInt32(bigEndian: $0.pointee.sin_addr.s_addr) }
            }
            let netmask = ipv4(mask)
            if netmask != 0, ip & netmask == ipv4(sa) & netmask, ip != ipv4(sa),
               ip & ~netmask != 0, ip & ~netmask != ~netmask { matched = true }
        }
        guard matched else { return nil }
        let socketFD = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP)
        guard socketFD >= 0 else { return nil }
        let result = withUnsafePointer(to: &address) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(socketFD, $0, socklen_t(p.pointee.sin_len)) }
        }
        guard result == 0, fcntl(socketFD, F_SETFL, O_NONBLOCK) == 0 else { close(socketFD); return nil }
        fd = socketFD
        reader = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        timer = DispatchSource.makeTimerSource(queue: queue)
        reader.setEventHandler { [weak self] in self?.readReplies() }
        reader.setCancelHandler { close(socketFD) }
        timer.setEventHandler { [weak self] in self?.sample() }
        timer.schedule(deadline: .now(), repeating: .milliseconds(100), leeway: .milliseconds(1))
        reader.resume()
        timer.resume()
    }

    private func sample() {
        guard sent.count < 7500 else { timer.cancel(); return }
        var bytes = [UInt8](repeating: 0, count: 16)
        bytes[0] = 8
        bytes[6] = UInt8(sent.count >> 8)
        bytes[7] = UInt8(sent.count & 255)
        bytes.withUnsafeMutableBytes { $0.storeBytes(of: token, toByteOffset: 8, as: UInt64.self) }
        var sum = 0
        for i in stride(from: 0, to: 16, by: 2) { sum += (Int(bytes[i]) << 8) + Int(bytes[i+1]) }
        while sum > 65535 { sum = (sum & 65535) + (sum >> 16) }
        bytes[2] = UInt8(255 - (sum >> 8))
        bytes[3] = UInt8(255 - (sum & 255))
        sent.append(DispatchTime.now().uptimeNanoseconds)
        _ = bytes.withUnsafeBytes { send(fd, $0.baseAddress, $0.count, 0) }
    }

    private func readReplies() {
        var bytes = [UInt8](repeating: 0, count: 128)
        for _ in 0..<16 {
            let n = bytes.withUnsafeMutableBytes { recv(fd, $0.baseAddress, $0.count, 0) }
            let now = DispatchTime.now().uptimeNanoseconds
            guard n > 0 else { return }
            let i = Int(bytes[0] & 15) * 4
            guard bytes[0] >> 4 == 4, i >= 20, i+16 == n, bytes[i] == 0, bytes[i+1] == 0,
                  bytes.withUnsafeBytes({ $0.loadUnaligned(fromByteOffset: i+8, as: UInt64.self) }) == token else { continue }
            let seq = Int(bytes[i+6]) * 256 + Int(bytes[i+7])
            if seq < sent.count && replies[seq] == nil { replies[seq] = now }
        }
    }

    func finish() -> String {
        queue.sync {
            timer.cancel()
            reader.cancel()
            return sent.indices.map { "LD_GW \(sent[$0]) \(replies[$0] ?? 0)" }.joined(separator: "\n")
        }
    }
}
