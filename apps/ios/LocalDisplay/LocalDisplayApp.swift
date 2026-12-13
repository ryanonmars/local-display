import SwiftUI

@main
struct LocalDisplayApp: App {
    init() {
        if FramePacingTrace.enabled {
            let fullCredit = ProcessInfo.processInfo.environment["LOCAL_DISPLAY_TRIAL_FULL_CREDIT"] == "1"
            let marker = "FRAME_PACING_TRACE ready schema=2 capacity=\(FramePacingTrace.maxFrames) credit_kib=\(fullCredit ? 1024 : 512)\n"
            FileHandle.standardError.write(Data(marker.utf8))
        }
    }

    var body: some Scene {
        WindowGroup {
            #if DEBUG
            if let preview = previewFromArguments {
                if ProcessInfo.processInfo.arguments.contains("--preview-content-only") {
                    ReceiverRoot(preview: preview)
                } else {
                    ReceiverPreviewRoot(initial: preview)
                }
            } else {
                ReceiverRoot()
            }
            #else
            ReceiverRoot()
            #endif
        }
    }

    #if DEBUG
    private var previewFromArguments: ReceiverPreview? {
        let arguments = ProcessInfo.processInfo.arguments
        guard let flag = arguments.firstIndex(of: "--design-preview") else { return nil }
        guard arguments.indices.contains(flag + 1) else { return .ready }
        return ReceiverPreview(rawValue: arguments[flag + 1]) ?? .ready
    }
    #endif
}

enum ReceiverPage: String, CaseIterable, Identifiable {
    case displays = "Displays"
    case myDevices = "My Devices"
    case settings = "Settings"

    var id: Self { self }

    var icon: String {
        switch self {
        case .displays: "rectangle.on.rectangle"
        case .myDevices: "laptopcomputer.and.iphone"
        case .settings: "gearshape"
        }
    }
}

struct ReceiverRoot: View {
    @State private var model: ReceiverModel
    @State private var page: ReceiverPage?
    @State private var diagnostics: Bool
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.horizontalSizeClass) private var sizeClass

    init(preview: ReceiverPreview? = nil) {
        _model = State(initialValue: ReceiverModel(preview: preview))
        _page = State(initialValue: Self.page(for: preview))
        _diagnostics = State(initialValue: preview == .diagnostics)
    }

    var body: some View {
        Group {
            if sizeClass == .regular && UIDevice.current.userInterfaceIdiom == .pad {
                NavigationSplitView {
                    List(ReceiverPage.allCases, selection: $page) { page in
                        Label(page.rawValue, systemImage: page.icon).tag(page)
                    }
                    .scrollContentBackground(.hidden)
                    .background(ReceiverPalette.background)
                    .navigationTitle("Local Display")
                } detail: {
                    NavigationStack {
                        screen(page ?? .displays)
                    }
                }
            } else {
                TabView(selection: $page) {
                    ForEach(ReceiverPage.allCases) { page in
                        NavigationStack {
                            screen(page)
                        }
                        .tabItem { Label(page.rawValue, systemImage: page.icon) }
                        .tag(Optional(page))
                    }
                }
            }
        }
        .tint(ReceiverPalette.accent)
        .preferredColorScheme(model.appearance.colorScheme)
        .sheet(isPresented: pairingPresented, onDismiss: model.closePairing) {
            PairingSheet(model: model)
                .preferredColorScheme(model.appearance.colorScheme)
                .presentationDetents([.height(430), .large])
                .presentationDragIndicator(.visible)
        }
        .alert("Incoming display session", isPresented: offerPresented, presenting: model.offer) { offer in
            Button("Decline", role: .cancel) { model.answerOffer(id: offer.id, approve: false) }
            Button("Accept") { model.answerOffer(id: offer.id, approve: true) }
        } message: { offer in
            Text("\(offer.session.host) wants to use this device as a display.\n\(offer.session.details)")
        }
        .fullScreenCover(isPresented: sessionPresented) {
            FullscreenReceiver(model: model)
        }
        .onGeometryChange(for: CGSize.self) { $0.size } action: { _ in
            model.updatePanel()
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            model.updateScenePhase(phase)
        }
    }

    private var pairingPresented: Binding<Bool> {
        Binding(get: { model.pairing != nil }, set: { if !$0 { model.closePairing() } })
    }

    private var offerPresented: Binding<Bool> {
        // Alert button actions carry the ID for the displayed offer.
        Binding(get: { model.offer != nil }, set: { _ in })
    }

    private var sessionPresented: Binding<Bool> {
        Binding(get: { model.status.isShowingSession }, set: { if !$0 { model.disconnect() } })
    }

    @ViewBuilder
    private func screen(_ page: ReceiverPage) -> some View {
        switch page {
        case .displays:
            DisplaysPage(model: model)
        case .myDevices:
            DevicesPage(model: model)
        case .settings:
            ReceiverSettings(model: model)
                .navigationDestination(isPresented: $diagnostics) {
                    DiagnosticsPage(model: model)
                }
        }
    }

    private static func page(for preview: ReceiverPreview?) -> ReceiverPage {
        switch preview {
        case .devices: .myDevices
        case .settings, .diagnostics: .settings
        default: .displays
        }
    }
}

#if DEBUG
struct ReceiverPreviewRoot: View {
    @State var scenario: ReceiverPreview
    @State private var appearance: ColorScheme?
    @State private var reducedMotion = false
    @State private var refresh = false

    init(initial: ReceiverPreview) { _scenario = State(initialValue: initial) }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Menu {
                    Picker("Scenario", selection: $scenario) {
                        ForEach(ReceiverPreview.allCases) { Text($0.rawValue).tag($0) }
                    }
                    Button("Replay", systemImage: "arrow.clockwise") { refresh.toggle() }
                } label: {
                    Label("Design Preview", systemImage: "hammer")
                }
                Spacer()
                Menu {
                    Picker("Appearance", selection: $appearance) {
                        Text("System").tag(ColorScheme?.none)
                        Text("Light").tag(ColorScheme?.some(.light))
                        Text("Dark").tag(ColorScheme?.some(.dark))
                    }
                    Toggle("Reduce Motion", isOn: $reducedMotion)
                } label: {
                    Label("Preview Options", systemImage: "slider.horizontal.3").labelStyle(.iconOnly)
                }
            }
            .font(.caption.weight(.semibold))
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(ReceiverPalette.raised)
            .tint(ReceiverPalette.accent)

            ReceiverRoot(preview: scenario)
                .id("\(scenario.rawValue)-\(refresh)")
                .environment(\.localDisplayPreviewReduceMotion, reducedMotion)
        }
        .background(ReceiverPalette.background)
        .preferredColorScheme(appearance)
    }
}

#Preview("iPhone receiver") {
    ReceiverRoot(preview: .ready)
}

#Preview("Pairing code · dark") {
    ReceiverRoot(preview: .pairCode).preferredColorScheme(.dark)
}
#endif
