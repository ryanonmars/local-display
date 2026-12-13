import SwiftUI

@main
struct LocalDisplayTV: App {
    var body: some Scene {
        WindowGroup { TelevisionReceiver() }
    }
}

private struct TelevisionReceiver: View {
    @Environment(\.scenePhase) private var scenePhase
    @State private var model = ReceiverModel()
    @State private var offeredInitialPairing = false
    @State private var settings = false
    @State private var forgetting: ReceiverDevice?
    @FocusState private var focusedAction: MainAction?

    private enum MainAction: Hashable {
        case primary, settings, back
    }

    var body: some View {
        Group {
            if model.status.isShowingSession {
                TelevisionPlayback(model: model)
            } else {
                receiverShell
            }
        }
        .tint(ReceiverPalette.accent)
        .preferredColorScheme(model.appearance.colorScheme)
        .onGeometryChange(for: CGSize.self) { $0.size } action: { _ in
            model.updatePanel()
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            model.updateScenePhase(phase)
        }
        .onChange(of: model.status, initial: true) { _, status in
            if status == .ready, !offeredInitialPairing {
                offeredInitialPairing = true
                if model.trusted.isEmpty { model.openPairing() }
            }
        }
        .alert("Incoming display request", isPresented: Binding(
            get: { model.offer != nil }, set: { _ in }
        ), presenting: model.offer) { offer in
            Button("Accept") { model.answerOffer(id: offer.id, approve: true) }
            Button("Decline", role: .cancel) { model.answerOffer(id: offer.id, approve: false) }
        } message: { offer in
            Text("\(offer.session.host) · \(offer.session.details)")
        }
        .alert("Forget this device?", isPresented: Binding(
            get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }
        ), presenting: forgetting) { device in
            Button("Forget", role: .destructive) { model.forget(device) }
            Button("Cancel", role: .cancel) {}
        } message: { device in
            Text(device.name)
        }
    }

    private var receiverShell: some View {
        VStack(alignment: .leading, spacing: 38) {
            Label("Local Display", systemImage: "rectangle.on.rectangle")
                .font(.title3.weight(.semibold))
                .foregroundStyle(ReceiverPalette.accent)
            if let step = model.pairing {
                pairing(step).onExitCommand { dismissSubpage() }
            } else if settings {
                preferences.onExitCommand { dismissSubpage() }
            } else {
                home
            }
        }
        .padding(.horizontal, 64)
        .padding(.vertical, 36)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(ReceiverPalette.background.ignoresSafeArea())
    }

    private var home: some View {
        HStack(spacing: 92) {
            VStack(alignment: .leading, spacing: 26) {
                Text(model.status.title).font(.largeTitle.weight(.semibold))
                Text(homeDetail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                HStack(spacing: 32) {
                    switch model.status {
                    case .needsAccess:
                        primary("Get Started", action: model.enableLocalNetwork)
                    case .denied, .failed:
                        primary("Try Again", action: model.retryLocalNetwork)
                    case .ready:
                        primary("Add Device", action: model.openPairing)
                        Button("Settings") {
                            settings = true
                            focusedAction = .back
                        }
                        .focused($focusedAction, equals: .settings)
                    default:
                        ProgressView()
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            TelevisionArtwork().frame(maxWidth: 640)
        }
        .frame(maxHeight: .infinity)
    }

    private var homeDetail: String {
        switch model.status {
        case .needsAccess: "Connect this Apple TV to the same local network as your Mac."
        case .ready:
            model.availabilityNote ?? model.lastSessionNotice ?? "Choose this Apple TV from Displays on your Mac."
        case .denied: "Check Local Network access in Apple TV Settings."
        case .failed(let message): message
        default: "Waiting for the local network."
        }
    }

    private func dismissSubpage() {
        if model.pairing != nil { model.closePairing() }
        if settings { settings = false }
        focusedAction = .primary
    }

    private func primary(_ title: String, action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .buttonStyle(.borderedProminent)
            .focused($focusedAction, equals: .primary)
    }

    private func pairing(_ step: PairingStep) -> some View {
        HStack(spacing: 92) {
            VStack(alignment: .leading, spacing: 26) {
                Text(step.title).font(.largeTitle.weight(.semibold))
                switch step {
                case .nearby:
                    Text("On your Mac, open Local Display and choose Add Device.")
                        .foregroundStyle(.secondary)
                    ForEach(model.nearby.prefix(4)) { device in
                        Button {
                            model.pair(device)
                        } label: {
                            Label(device.name, systemImage: device.icon)
                        }
                    }
                    Button("Cancel", action: model.closePairing)
                case .incoming(let id, let name):
                    Text("\(name) wants to pair with this Apple TV.")
                    HStack(spacing: 32) {
                        primary("Compare Code") { model.confirmPairing(id: id, approve: true) }
                        Button("Decline") { model.confirmPairing(id: id, approve: false) }
                    }
                case .compare(let id, let name, let code):
                    Text("Confirm that \(name) shows the same eight-digit code.")
                    Text(code).font(.system(size: 76, weight: .semibold, design: .monospaced))
                        .foregroundStyle(ReceiverPalette.accent)
                    HStack(spacing: 32) {
                        primary("Codes Match") { model.confirmPairing(id: id, approve: true) }
                        Button("Do Not Pair") { model.confirmPairing(id: id, approve: false) }
                    }
                case .dialing(let name), .waiting(let name):
                    Text(name).foregroundStyle(.secondary)
                    ProgressView()
                    Button("Cancel", action: model.closePairing)
                case .success(let name):
                    Text(name)
                    primary("Done", action: model.closePairing)
                case .failure(let reason):
                    Text(reason)
                    HStack(spacing: 32) {
                        primary("Try Again", action: model.retryPairing)
                        Button("Close", action: model.closePairing)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            TelevisionArtwork().frame(maxWidth: 640)
        }
        .frame(maxHeight: .infinity)
        .onChange(of: step, initial: true) { _, _ in focusedAction = .primary }
    }

    private var preferences: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                Text("Settings").font(.largeTitle.weight(.semibold))
                Toggle("Automatically accept trusted Macs", isOn: $model.automaticAcceptance)
                Picker("Appearance", selection: $model.appearance) {
                    ForEach(ReceiverAppearance.allCases) { Text($0.rawValue).tag($0) }
                }
                if !model.trusted.isEmpty {
                    Text("Trusted devices").font(.title3.weight(.semibold))
                    ForEach(model.trusted) { device in
                        Button {
                            forgetting = device
                        } label: {
                            Label(device.name, systemImage: device.icon)
                        }
                        .accessibilityHint("Manage this trusted device")
                    }
                }
                if let stats = model.mostRecentStatistics {
                    Text(stats).foregroundStyle(.secondary)
                }
                Button("Back") {
                    settings = false
                    focusedAction = .settings
                }
                .focused($focusedAction, equals: .back)
            }
            .frame(maxWidth: 900, alignment: .leading)
        }
    }
}

private struct TelevisionArtwork: View {
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 20)
                .fill(ReceiverPalette.raised)
                .overlay {
                    RoundedRectangle(cornerRadius: 20)
                        .strokeBorder(ReceiverPalette.accent.opacity(0.55), lineWidth: 3)
                }
            RoundedRectangle(cornerRadius: 12)
                .fill(LinearGradient(
                    colors: [ReceiverPalette.accent.opacity(0.66), ReceiverPalette.accent.opacity(0.12)],
                    startPoint: .topLeading, endPoint: .bottomTrailing
                ))
                .padding(12)
            Image(systemName: "rectangle.on.rectangle")
                .font(.system(size: 100, weight: .light))
                .foregroundStyle(.primary)
        }
        .aspectRatio(16 / 9, contentMode: .fit)
        .accessibilityHidden(true)
    }
}

private struct TelevisionPlayback: View {
    let model: ReceiverModel
    @State private var controls = false
    @State private var showStatistics = false
    @FocusState private var selected: Bool
    @FocusState private var videoFocused: Bool

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()
            MobileReceiverView(pipeline: model.video).ignoresSafeArea().accessibilityHidden(true)
            if model.status != .connected && model.status != .disconnecting {
                Text(model.status.title)
                    .padding(26)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 20))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            if controls {
                VStack(alignment: .leading, spacing: 18) {
                    Text(model.session?.details ?? model.status.title).font(.headline)
                    HStack(spacing: 30) {
                        Button("Resume") { controls = false }
                            .focused($selected)
                        Button(showStatistics ? "Hide Statistics" : "Show Statistics") {
                            showStatistics.toggle()
                            controls = false
                        }
                        Button("Disconnect", action: model.disconnect)
                    }
                }
                .padding(32)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 22))
                .padding(.top, 28)
                .onAppear { selected = true }
            } else {
                Button { controls = true } label: {
                    Color.clear.contentShape(Rectangle()).ignoresSafeArea()
                }
                    .buttonStyle(PlaybackControlsButtonStyle())
                    .focusEffectDisabled()
                    .accessibilityLabel("Show session controls")
                    .focused($videoFocused)
                    .onAppear { videoFocused = true }
            }
            if !controls, showStatistics, let stats = model.statistics {
                Text(stats)
                    .font(.footnote.monospacedDigit())
                    .padding(20)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
                    .padding(28)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
                    .allowsHitTesting(false)
            }
        }
        .onPlayPauseCommand { controls.toggle() }
        .onExitCommand { controls.toggle() }
        .preferredColorScheme(.dark)
    }
}

private struct PlaybackControlsButtonStyle: ButtonStyle {
    // A focused system button can paint its background over the entire video.
    // Keep the remote input target invisible and let the real controls highlight.
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
    }
}
