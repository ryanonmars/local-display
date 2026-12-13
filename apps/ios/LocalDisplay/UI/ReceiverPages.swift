import SwiftUI

struct ReceiverPageBody<Content: View>: View {
    var centered = false
    var columnWidth: CGFloat = 570
    @ViewBuilder var content: Content

    var body: some View {
        // Measure the navigation container's usable region outside the scroll
        // view. Only the background should extend underneath floating bars.
        GeometryReader { viewport in
            ScrollView {
                VStack(alignment: .leading, spacing: 22) { content }
                    .frame(maxWidth: columnWidth, alignment: .leading)
                    .padding(.horizontal, 20)
                    .padding(.vertical, 16)
                    .frame(maxWidth: .infinity, minHeight: centered ? viewport.size.height : nil)
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(width: viewport.size.width, height: viewport.size.height)
            .clipped()
        }
        .background(ReceiverPalette.background.ignoresSafeArea())
    }
}

struct DisplaysPage: View {
    let model: ReceiverModel
    @Environment(\.openURL) private var openURL

    @Environment(\.verticalSizeClass) private var heightClass
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let wide = heightClass == .compact && !typeSize.isAccessibilitySize
        ReceiverPageBody(centered: true, columnWidth: wide ? 780 : 570) {
            Surface {
                let layout = wide ? AnyLayout(HStackLayout(spacing: 24)) : AnyLayout(VStackLayout(spacing: 13))
                layout {
                    if model.status == .denied || model.status == .needsAccess {
                        Image(systemName: "wifi")
                            .font(.system(size: 38, weight: .light))
                            .foregroundStyle(ReceiverPalette.accent)
                            .padding(14)
                            .accessibilityHidden(true)
                    } else {
                        DeviceLinkArtwork(state: model.status == .connecting ? .working : .idle, landscapeCard: wide)
                            .frame(maxWidth: wide ? 360 : nil)
                    }
                    VStack(alignment: wide ? .leading : .center, spacing: 13) {
                        HStack {
                            ReceiverStatusBadge(title: model.status.title, color: badgeColor)
                            if wide && showsAddButton {
                                Spacer()
                                addButton.background(ReceiverPalette.tint, in: Circle())
                            }
                        }
                        Text(title)
                            .font(.title2.weight(.semibold))
                            .accessibilityAddTraits(.isHeader)
                        Text(message)
                            .font(.subheadline)
                            .foregroundStyle(ReceiverPalette.secondary)
                        if let note = model.availabilityNote, model.status == .ready {
                            Text(note).font(.footnote).foregroundStyle(ReceiverPalette.secondary)
                        }
                        if let notice = model.lastSessionNotice, model.status == .ready {
                            Text(notice).font(.footnote).foregroundStyle(ReceiverPalette.secondary)
                        }
                        action
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity)
                }
                .multilineTextAlignment(wide ? .leading : .center)
                .frame(maxWidth: .infinity)
                .padding(.vertical, wide ? 32 : 24)
                .padding(.horizontal, 20)
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("receiver-readiness")
        }
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if !wide && showsAddButton {
                ToolbarItem(placement: .primaryAction) { addButton }
            }
        }
    }

    private var showsAddButton: Bool { model.canPair && !model.trusted.isEmpty }

    private var addButton: some View {
        Button(action: model.openPairing) {
            Label("Add Device", systemImage: "plus")
                .labelStyle(.iconOnly)
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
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
                : "Keep this app open and select “\(model.displayName)” in Local Display on your Mac."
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
        ReceiverPageBody(centered: model.trusted.isEmpty) {
            ReceiverSection(title: "Trusted devices") {
                if model.trusted.isEmpty {
                    Surface {
                        ReceiverRow(
                            title: "No paired computers",
                            subtitle: "Computers you pair with will be listed here.",
                            icon: "laptopcomputer"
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
        .navigationBarTitleDisplayMode(.inline)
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
    @Environment(\.dynamicTypeSize) private var typeSize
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
                        ReceiverRow(
                            title: "Device name",
                            subtitle: typeSize.isAccessibilitySize ? model.displayName : nil,
                            icon: "person.text.rectangle"
                        ) {
                            if !typeSize.isAccessibilitySize {
                                Text(model.displayName).font(.subheadline).foregroundStyle(ReceiverPalette.secondary).lineLimit(1)
                            }
                            Image(systemName: "chevron.right").font(.caption.weight(.semibold))
                        }
                    }
                    .buttonStyle(.plain)
                    ReceiverDivider()
                    ReceiverRow(title: "Appearance", subtitle: nil, icon: "circle.lefthalf.filled", stackAtLargeSizes: true) {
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
                    ReceiverRow(title: "Version", subtitle: nil, icon: "info.circle", stackAtLargeSizes: true) {
                        Text(ReceiverModel.version).font(.footnote).monospacedDigit().foregroundStyle(ReceiverPalette.secondary)
                    }
                }
            }
        }
        .navigationBarTitleDisplayMode(.inline)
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
