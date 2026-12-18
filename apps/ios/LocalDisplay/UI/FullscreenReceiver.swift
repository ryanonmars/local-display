import SwiftUI

struct FullscreenReceiver: View {
    let model: ReceiverModel
    @State private var controlsVisible = true
    @State private var controlSequence = 0
    @State private var statisticsVisible = false
    @State private var inputVisible = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.localDisplayPreviewReduceMotion) private var previewReduceMotion

    private var touchBinding: TouchSurface.Binding? {
        guard !statisticsVisible, !inputVisible, let settings = model.inputSettings else { return nil }
        return TouchSurface.Binding(settings: settings, send: model.sendInput, controls: toggleControls)
    }

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let preview = model.preview, model.status == .connected {
                previewContent(mirrored: preview == .mirrored)
                    .ignoresSafeArea()
            } else if model.preview == nil {
                MobileReceiverView(pipeline: model.video, input: touchBinding)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .ignoresSafeArea()
            }
            if model.status != .connected {
                phaseCard
            } else if model.inputSettings == nil {
                Color.clear.ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture { toggleControls() }
            }
        }
        .overlay(alignment: .top) {
            if controlsVisible || model.status != .connected { controls }
        }
        .statusBarHidden(model.status == .connected)
        .persistentSystemOverlays(model.status == .connected && !controlsVisible ? .hidden : .visible)
        .preferredColorScheme(.dark)
        .interactiveDismissDisabled()
        .task(id: controlSequence) {
            guard controlsVisible, model.status == .connected, !statisticsVisible, !inputVisible, model.preview == nil else { return }
            do {
                try await Task.sleep(for: .seconds(4))
                changeControls(false)
            } catch {
                // A fresh tap or leaving the receiver cancels this timer.
            }
        }
        .onChange(of: model.inputAvailable) { _, _ in
            changeControls(true)
            controlSequence += 1
        }
        .onChange(of: model.status) { _, _ in
            inputVisible = false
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
            if model.inputSettings != nil {
                Text("Hold two fingers still, then lift for controls.")
                    .font(.caption).foregroundStyle(ReceiverPalette.secondary)
            }
        }
    }

    private var actionButtons: some View {
        HStack(spacing: 6) {
            Button("Input Mode", systemImage: model.inputAvailable ? model.inputMode.icon : InputMode.disabled.icon) {
                controlSequence += 1
                inputVisible = true
            }
            .accessibilityValue(model.inputAvailable ? model.inputMode.rawValue : "View only")
            .labelStyle(.iconOnly)
            .buttonStyle(.bordered)
            .disabled(model.status != .connected)
            .popover(isPresented: $inputVisible) {
                InputPicker(model: model)
                    .presentationCompactAdaptation(.popover)
                    .onDisappear { controlSequence += 1 }
            }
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

private struct InputPicker: View {
    @Bindable var model: ReceiverModel

    var body: some View {
        ViewThatFits(in: .vertical) {
            options
            ScrollView { options }
        }
        .frame(width: 280)
    }

    private var options: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Input Mode").font(.headline)
            ForEach(InputMode.allCases, id: \.self) { mode in
                Button {
                    model.inputMode = mode
                } label: {
                    HStack {
                        Label(mode.rawValue, systemImage: mode.icon)
                        Spacer()
                        if model.inputMode == mode { Image(systemName: "checkmark") }
                    }
                    .frame(minHeight: 36)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(model.inputMode == mode ? .isSelected : [])
            }
            Divider()
            Text(hint)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if model.inputMode == .trackpad {
                Text("Pointer sensitivity").font(.subheadline)
                Slider(value: $model.sensitivity, in: 0.5...4, step: 0.25)
                    .accessibilityLabel("Pointer sensitivity")
            }
        }
        .padding()
    }

    private var hint: String {
        if !model.inputAvailable {
            return "View only. To use touch, enable remote input for this device on a compatible Mac."
        }
        switch model.inputMode {
        case .direct: return "Tap to click under your finger. Drag to select. Slide two fingers to scroll or tap with two to right-click."
        case .trackpad: return "Slide one finger to move the pointer. Tap anywhere on the desktop to click where the pointer is. Hold, then slide to drag. Slide two fingers to scroll or tap with two to right-click."
        case .disabled: return "Tap anywhere to show or hide controls."
        }
    }
}
