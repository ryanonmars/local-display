import SwiftUI

struct FullscreenReceiver: View {
    let model: ReceiverModel
    @State private var controlsVisible = true
    @State private var controlSequence = 0
    @State private var statisticsVisible = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.localDisplayPreviewReduceMotion) private var previewReduceMotion

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let preview = model.preview, model.status == .connected {
                previewContent(mirrored: preview == .mirrored)
                    .ignoresSafeArea()
            } else if model.preview == nil {
                MobileReceiverView(pipeline: model.video)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .ignoresSafeArea()
            }
            if model.status != .connected {
                phaseCard
            }
        }
        .contentShape(Rectangle())
        .onTapGesture {
            if model.status == .connected { toggleControls() }
        }
        .overlay(alignment: .top) {
            if controlsVisible || model.status != .connected { controls }
        }
        .statusBarHidden(model.status == .connected)
        .persistentSystemOverlays(model.status == .connected && !controlsVisible ? .hidden : .visible)
        .preferredColorScheme(.dark)
        .interactiveDismissDisabled()
        .task(id: controlSequence) {
            guard controlsVisible, model.status == .connected, !statisticsVisible, model.preview == nil else { return }
            do {
                try await Task.sleep(for: .seconds(4))
                changeControls(false)
            } catch {
                // A fresh tap or leaving the receiver cancels this timer.
            }
        }
        .onChange(of: model.status) { _, _ in
            changeControls(true)
            controlSequence += 1
        }
        .onChange(of: model.preventsSleep, initial: true) { _, preventsSleep in
            if model.preview == nil { UIApplication.shared.isIdleTimerDisabled = preventsSleep }
        }
        .onDisappear {
            if model.preview == nil { UIApplication.shared.isIdleTimerDisabled = false }
        }
        .accessibilityAction(named: "Receiver controls") {
            toggleControls()
        }
    }

    private var controls: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .center, spacing: 10) {
                connectionLabel
                Spacer(minLength: 16)
                actionButtons
            }
            VStack(alignment: .leading, spacing: 8) {
                connectionLabel
                actionButtons
            }
        }
        .padding(12)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .sheet(isPresented: $statisticsVisible, onDismiss: { controlSequence += 1 }) {
            NavigationStack {
                DiagnosticsPage(model: model)
                    .toolbar {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("Done") { statisticsVisible = false }
                        }
                    }
            }
            .presentationDetents([.medium, .large])
        }
    }

    private var connectionLabel: some View {
        VStack(alignment: .leading, spacing: 3) {
            if model.preview != nil {
                Text("Design Preview").font(.caption.weight(.semibold)).foregroundStyle(ReceiverPalette.accent)
            }
            Text(model.session?.host ?? "Local Display").font(.headline).lineLimit(1)
            Text(model.session?.details ?? model.status.title).font(.caption).foregroundStyle(ReceiverPalette.secondary)
        }
    }

    private var actionButtons: some View {
        HStack(spacing: 6) {
            Button("Statistics", systemImage: "waveform.path.ecg") {
                controlSequence += 1
                statisticsVisible = true
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.bordered)
            .disabled(model.status != .connected)
            Button("Hide Controls", systemImage: "eye.slash") { changeControls(false) }
                .labelStyle(.iconOnly)
                .buttonStyle(.bordered)
                .disabled(model.status != .connected)
            Button(model.status == .connecting ? "Cancel" : "Disconnect", action: model.disconnect)
                .buttonStyle(.copper)
                .disabled(model.status == .disconnecting)
        }
        .controlSize(.regular)
    }

    private var phaseCard: some View {
        VStack(spacing: 12) {
            DeviceLinkArtwork(state: model.status == .connecting || model.status == .interrupted ? .working : .idle)
            Text(model.status.title).font(.title3.weight(.semibold))
            if model.status == .connecting {
                Text("Waiting for the first frames from your Mac.").font(.subheadline).foregroundStyle(ReceiverPalette.secondary)
            }
        }
        .multilineTextAlignment(.center)
        .padding(20)
        .frame(maxWidth: 370)
    }

    private func previewContent(mirrored: Bool) -> some View {
        ZStack {
            LinearGradient(colors: [Color(white: 0.12), Color(red: 0.42, green: 0.24, blue: 0.19)], startPoint: .topLeading, endPoint: .bottomTrailing)
            VStack(spacing: 10) {
                Image(systemName: mirrored ? "rectangle.on.rectangle" : "rectangle.split.2x1")
                    .font(.system(size: 42, weight: .thin))
                Text("Preview desktop").font(.title2.weight(.semibold))
            }
            .foregroundStyle(.white)
        }
    }

    private func toggleControls() {
        changeControls(!controlsVisible)
        controlSequence += 1
    }

    private func changeControls(_ visible: Bool) {
        withAnimation(reduceMotion || previewReduceMotion ? nil : .easeInOut(duration: 0.16)) {
            controlsVisible = visible
        }
    }
}
