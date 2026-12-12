import SwiftUI

@_silgen_name("ld_phone_network_bench")
private func runBench(_ directory: UnsafePointer<CChar>, _ address: UnsafePointer<CChar>, _ suite: UnsafePointer<CChar>) -> Int32

@main
struct PhoneNetworkBench: App {
    @State private var started = false

    var body: some Scene {
        WindowGroup {
            if CommandLine.arguments.contains("--peer-probe") {
                PeerProbeView()
            } else {
                transportBench
            }
        }
    }

    private var transportBench: some View {
        VStack(spacing: 12) {
            Text("Local Display").font(.headline)
            Text("Wi-Fi transport benchmark")
            Text("Keep this app open during the measurements.")
                .font(.footnote).foregroundStyle(.secondary)
        }
        .task {
            guard !started else { return }
            started = true
            let args = ProcessInfo.processInfo.arguments
            guard let index = args.firstIndex(of: "--run"), index + 3 < args.count,
                  UUID(uuidString: args[index + 1]) != nil else { return }
            let directory = URL.documentsDirectory.appending(path: args[index + 1])
            let address = args[index + 2]
            let suite = args[index + 3]
            UIApplication.shared.isIdleTimerDisabled = true
            DispatchQueue.global(qos: .userInitiated).async {
                let status = directory.path.withCString { path in
                    address.withCString { addr in suite.withCString { runBench(path, addr, $0) } }
                }
                try? FileManager.default.removeItem(at: directory)
                print("Transport suite exit \(status)")
                fflush(nil)
                exit(status)
            }
        }
    }
}
