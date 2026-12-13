import SwiftUI

struct PairingSheet: View {
    let model: ReceiverModel
    @State private var manualAddress = ""
    @State private var manualExpanded = false
    @FocusState private var addressFocused: Bool
    @Environment(\.dynamicTypeSize) private var textSize

    var body: some View {
        NavigationStack {
            ReceiverPageBody(centered: true) {
                if let step = model.pairing {
                    switch step {
                    case .nearby: nearby
                    case let .dialing(name):
                        center(artwork: .working, message: "Opening a pairing request with \(name).")
                    case let .incoming(id, name):
                        center(artwork: .idle, message: "\(name) wants to pair with this device.") {
                            actionLayout {
                                Button("Decline", role: .cancel) { model.confirmPairing(id: id, approve: false) }
                                    .buttonStyle(.bordered)
                                    .controlSize(.large)
                                Button("Compare Code") { model.confirmPairing(id: id, approve: true) }
                                    .buttonStyle(.copper)
                            }
                        }
                    case let .compare(id, name, code):
                        center(artwork: .working, message: "Confirm that \(name) shows the same code.") {
                            ViewThatFits {
                                Text(Self.group(code))
                                    .font(.system(size: 35, weight: .semibold, design: .monospaced))
                                Text(Self.group(code))
                                    .font(.title2.monospaced().weight(.semibold))
                            }
                            .textSelection(.disabled)
                            .accessibilityLabel(code.map(String.init).joined(separator: ", "))
                            .accessibilityIdentifier("pairing-code")
                            .padding(.vertical, 10)
                            actionLayout {
                                Button("Code Doesn’t Match", role: .cancel) { model.confirmPairing(id: id, approve: false) }
                                    .buttonStyle(.bordered)
                                    .controlSize(.large)
                                Button("Codes Match") { model.confirmPairing(id: id, approve: true) }
                                    .buttonStyle(.copper)
                            }
                        }
                    case let .waiting(name):
                        center(artwork: .working, message: "Waiting for approval on \(name).")
                    case let .success(name):
                        center(artwork: .paired, message: "Start an extended or mirrored desktop from \(name).") {
                            Button("Done", action: model.closePairing).buttonStyle(.copper)
                        }
                    case let .failure(reason):
                        center(artwork: .idle, message: reason) {
                            Button("Try Again", action: model.retryPairing).buttonStyle(.copper)
                        }
                    }
                }
            }
            .navigationTitle(model.pairing?.title ?? "Add Device")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    switch model.pairing {
                    case .success, .none: EmptyView()
                    default: Button("Cancel", action: model.closePairing)
                    }
                }
            }
        }
        .tint(ReceiverPalette.accent)
    }

    private var nearby: some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .center, spacing: 10) {
                DeviceLinkArtwork(state: .idle, compact: true)
                Text("Open Add Device on your Mac to make it visible here.")
                    .font(.subheadline)
                    .foregroundStyle(ReceiverPalette.secondary)
                    .multilineTextAlignment(.center)
            }
            .frame(maxWidth: .infinity)
            ReceiverSection(title: "Nearby devices") {
                Surface {
                    if model.nearby.isEmpty {
                        ReceiverRow(title: "Waiting for a computer", subtitle: "Keep both devices on the same local network.", icon: "wifi") {
                            EmptyView()
                        }
                    } else {
                        ForEach(model.nearby) { peer in
                            if peer.id != model.nearby.first?.id { ReceiverDivider() }
                            Button {
                                model.pair(peer)
                            } label: {
                                ReceiverRow(title: peer.name, subtitle: peer.platformName, icon: peer.icon) {
                                    Image(systemName: "chevron.right").font(.caption.weight(.semibold))
                                }
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
            DisclosureGroup("Enter address manually", isExpanded: $manualExpanded) {
                TextField("IP address and pairing port", text: $manualAddress)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.numbersAndPunctuation)
                    .textFieldStyle(.roundedBorder)
                    .focused($addressFocused)
                    .submitLabel(.go)
                    .onSubmit(pairManually)
                Button("Pair", action: pairManually)
                    .buttonStyle(.bordered)
                    .disabled(manualAddress.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .font(.footnote)
        }
    }

    private func pairManually() {
        addressFocused = false
        model.pairManually(manualAddress)
    }

    private var actionLayout: AnyLayout {
        textSize.isAccessibilitySize ? AnyLayout(VStackLayout()) : AnyLayout(HStackLayout())
    }

    private func center(artwork: DeviceLinkArtwork.State, message: String) -> some View {
        center(artwork: artwork, message: message) { EmptyView() }
    }

    private func center<Actions: View>(
        artwork: DeviceLinkArtwork.State,
        message: String,
        @ViewBuilder actions: () -> Actions
    ) -> some View {
        Surface {
            VStack(spacing: 14) {
                DeviceLinkArtwork(state: artwork)
                Text(message).font(.subheadline).foregroundStyle(ReceiverPalette.secondary)
                actions()
            }
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 14)
            .padding(.vertical, 21)
        }
    }

    static func group(_ code: String) -> String {
        "\(code.prefix(4)) \(code.suffix(4))"
    }
}
