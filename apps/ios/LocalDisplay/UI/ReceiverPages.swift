import SwiftUI

struct ReceiverPageBody<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 22) { content }
                .frame(maxWidth: 570, alignment: .leading)
                .padding(.horizontal, 20)
                .padding(.top, 12)
                .padding(.bottom, 24)
                .frame(maxWidth: .infinity)
        }
        .background(ReceiverPalette.background.ignoresSafeArea())
    }
}

struct DisplaysPage: View {
    let model: ReceiverModel
    @Environment(\.openURL) private var openURL

    var body: some View {
        ReceiverPageBody {
            Surface {
                VStack(spacing: 13) {
                    if model.status == .denied || model.status == .needsAccess {
                        Image(systemName: "wifi")
                            .font(.system(size: 38, weight: .light))
                            .foregroundStyle(ReceiverPalette.accent)
                            .padding(.vertical, 14)
                            .accessibilityHidden(true)
                    } else {
                        DeviceLinkArtwork(state: model.status == .connecting ? .working : .idle)
                    }
                    ReceiverStatusBadge(title: model.status.title, color: badgeColor)
                    Text(title)
                        .font(.title2.weight(.semibold))
                        .accessibilityAddTraits(.isHeader)
                    Text(message)
                        .font(.subheadline)
                        .foregroundStyle(ReceiverPalette.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    if let note = model.availabilityNote, model.status == .ready {
                        Text(note).font(.footnote).foregroundStyle(ReceiverPalette.secondary)
                    }
                    if let notice = model.lastSessionNotice, model.status == .ready {
                        Text(notice).font(.footnote).foregroundStyle(ReceiverPalette.secondary)
                    }
                    action
                }
                .multilineTextAlignment(.center)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 24)
                .padding(.horizontal, 20)
            }
            if model.canPair, !model.trusted.isEmpty {
                ReceiverSection(title: "Start on your Mac") {
                    Surface {
                        ReceiverRow(
                            title: "Extend or mirror your desktop",
                            subtitle: "Select “\(model.displayName)” in Local Display on your Mac.",
                            icon: "laptopcomputer"
                        ) {
                            EmptyView()
                        }
                    }
                }
            }
        }
        .navigationTitle("Displays")
        .toolbar {
            if model.canPair, !model.trusted.isEmpty {
                ToolbarItem(placement: .primaryAction) {
                    Button("Add Device", systemImage: "plus", action: model.openPairing)
                        .labelStyle(.iconOnly)
                }
            }
        }
    }

    private var badgeColor: Color {
        switch model.status {
        case .ready, .connected: ReceiverPalette.success
        case .denied, .interrupted: ReceiverPalette.warning
        case .failed: ReceiverPalette.error
        default: ReceiverPalette.accent
        }
    }

    private var title: String {
        switch model.status {
        case .needsAccess: "Find your Mac nearby"
        case .denied: "Allow Local Network in Settings"
        case .starting: "Getting this display ready"
        case .ready: "Use this device as a display"
        case .failed: "Couldn’t start the display"
        default: model.status.title
        }
    }

    private var message: String {
        switch model.status {
        case .needsAccess:
            "Allow Local Display to discover and securely connect to your Mac over your local network."
        case .denied:
            "Turn on Local Network for Local Display, then return to this screen."
        case .starting:
            "Preparing this device to receive an extended or mirrored desktop."
        case .ready:
            model.trusted.isEmpty
                ? "Pair with your Mac to extend or mirror its desktop wirelessly."
                : "Keep Local Display open and start a session from a trusted Mac."
        case let .failed(message): message
        default: "Waiting for your Mac."
        }
    }

    @ViewBuilder private var action: some View {
        switch model.status {
        case .needsAccess:
            Button("Continue", action: model.enableLocalNetwork).buttonStyle(.copper)
        case .denied:
            if model.preview == nil, let url = URL(string: UIApplication.openSettingsURLString) {
                Button("Open Settings", systemImage: "arrow.up.right") { openURL(url) }
                    .buttonStyle(.copper)
            }
            Button("Try Again", action: model.retryLocalNetwork).buttonStyle(.bordered)
        case .ready where model.trusted.isEmpty:
            Button("Add Device", systemImage: "plus", action: model.openPairing)
                .buttonStyle(.copper)
        case .failed:
            Button("Try Again", action: model.retryLocalNetwork).buttonStyle(.bordered)
        default:
            EmptyView()
        }
    }
}

struct DevicesPage: View {
    let model: ReceiverModel
    @State private var deviceToForget: ReceiverDevice?

    var body: some View {
        ReceiverPageBody {
            ReceiverSection(title: "Trusted devices") {
                if model.trusted.isEmpty {
                    Surface {
                        ReceiverRow(
                            title: "No paired computers",
                            subtitle: "Computers you pair with will be listed here.",
                            icon: "laptopcomputer.and.iphone"
                        ) {
                            EmptyView()
                        }
                    }
                } else {
                    Surface {
                        ForEach(model.trusted) { device in
                            if device.id != model.trusted.first?.id { ReceiverDivider() }
                            ReceiverRow(
                                title: device.name,
                                subtitle: [device.platformName, "Trusted"].compactMap { $0 }.joined(separator: " · "),
                                icon: device.icon
                            ) {
                                Menu {
                                    Button("Forget Device", systemImage: "trash", role: .destructive) {
                                        deviceToForget = device
                                    }
                                } label: {
                                    Image(systemName: "ellipsis").frame(width: 44, height: 44)
                                }
                                .accessibilityLabel("Manage \(device.name)")
                            }
                        }
                    }
                }
            }
        }
        .navigationTitle("My Devices")
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button("Add Device", systemImage: "plus", action: model.openPairing)
                    .labelStyle(.iconOnly)
                    .disabled(!model.canPair)
            }
        }
        .confirmationDialog("Forget Device", isPresented: forgetPresented, titleVisibility: .visible, presenting: deviceToForget) { device in
            Button("Forget \(device.name)", role: .destructive) {
                model.forget(device)
                deviceToForget = nil
            }
        } message: { device in
            Text("\(device.name) will need to pair with this device again.")
        }
    }

    private var forgetPresented: Binding<Bool> {
        Binding(get: { deviceToForget != nil }, set: { if !$0 { deviceToForget = nil } })
    }
}

struct ReceiverSettings: View {
    @Bindable var model: ReceiverModel
    @State private var editingName = false
    @State private var draftName = ""
    @Environment(\.openURL) private var openURL

    var body: some View {
        ReceiverPageBody {
            ReceiverSection(title: "General") {
                Surface {
                    Button {
                        draftName = model.displayName
                        editingName = true
                    } label: {
                        ReceiverRow(title: "Device name", subtitle: nil, icon: "person.text.rectangle") {
                            Text(model.displayName).font(.subheadline).foregroundStyle(ReceiverPalette.secondary).lineLimit(1)
                            Image(systemName: "chevron.right").font(.caption.weight(.semibold))
                        }
                    }
                    .buttonStyle(.plain)
                    ReceiverDivider()
                    ReceiverRow(title: "Appearance", subtitle: nil, icon: "circle.lefthalf.filled") {
                        Picker("Appearance", selection: $model.appearance) {
                            ForEach(ReceiverAppearance.allCases) { Text($0.rawValue).tag($0) }
                        }
                        .labelsHidden()
                    }
                }
            }
            ReceiverSection(title: "Connections") {
                Surface {
                    Toggle(isOn: $model.automaticAcceptance) {
                        ReceiverRow(
                            title: "Automatically accept",
                            subtitle: "Allow incoming sessions from trusted computers while the app is open and active.",
                            icon: "checkmark.shield"
                        ) { EmptyView() }
                    }
                    .padding(.trailing, 14)
                    ReceiverDivider()
                    if model.preview == nil, let url = URL(string: UIApplication.openSettingsURLString) {
                        Button {
                            openURL(url)
                        } label: {
                            ReceiverRow(title: "Local Network", subtitle: nil, icon: "wifi") {
                                Image(systemName: "arrow.up.right").font(.caption.weight(.semibold))
                            }
                        }
                        .buttonStyle(.plain)
                    } else {
                        ReceiverRow(title: "Local Network", subtitle: nil, icon: "wifi") {
                            Image(systemName: "arrow.up.right").font(.caption.weight(.semibold))
                        }
                    }
                }
            }
            ReceiverSection(title: "Support") {
                Surface {
                    NavigationLink {
                        DiagnosticsPage(model: model)
                    } label: {
                        ReceiverRow(title: "Diagnostics", subtitle: nil, icon: "waveform.path.ecg") {
                            Image(systemName: "chevron.right").font(.caption.weight(.semibold))
                        }
                    }
                    .buttonStyle(.plain)
                    ReceiverDivider()
                    ReceiverRow(title: "Version", subtitle: nil, icon: "info.circle") {
                        Text(ReceiverModel.version).font(.footnote).monospacedDigit().foregroundStyle(ReceiverPalette.secondary)
                    }
                }
            }
        }
        .navigationTitle("Settings")
        .alert("Device name", isPresented: $editingName) {
            TextField("Name", text: $draftName).textContentType(.nickname)
            Button("Cancel", role: .cancel) {}
            Button("Save") { model.updateName(draftName) }
        } message: {
            Text("This name appears on computers you pair with.")
        }
    }
}

struct DiagnosticsPage: View {
    let model: ReceiverModel

    var body: some View {
        ReceiverPageBody {
            ReceiverSection(title: "Session report") {
                Surface {
                    VStack(alignment: .leading, spacing: 12) {
                        if let summary = model.diagnosticSummary {
                            Text(summary).font(.subheadline.monospacedDigit()).textSelection(.enabled)
                            if let measurements = model.diagnosticMeasurements {
                                DisclosureGroup("Detailed measurements") {
                                    Text(measurements).font(.caption.monospaced()).textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.top, 8)
                                }
                            }
                            if model.preview == nil, let report = model.diagnosticText {
                                ShareLink(item: report, subject: Text("Local Display session report"))
                            }
                        } else {
                            Text("A report will appear after a display session sends its first statistics.")
                                .font(.subheadline)
                                .foregroundStyle(ReceiverPalette.secondary)
                        }
                    }
                    .padding(14)
                }
            }
        }
        .navigationTitle("Diagnostics")
        .navigationBarTitleDisplayMode(.inline)
    }
}
