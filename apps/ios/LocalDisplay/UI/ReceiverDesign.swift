import SwiftUI

private struct PreviewReduceMotionKey: EnvironmentKey {
    static let defaultValue = false
}

extension EnvironmentValues {
    var localDisplayPreviewReduceMotion: Bool {
        get { self[PreviewReduceMotionKey.self] }
        set { self[PreviewReduceMotionKey.self] = newValue }
    }
}

enum ReceiverPalette {
    private static func adaptive(_ light: UInt32, _ dark: UInt32) -> Color {
        Color(uiColor: UIColor { traits in
            let value = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(
                red: Double((value >> 16) & 255) / 255,
                green: Double((value >> 8) & 255) / 255,
                blue: Double(value & 255) / 255,
                alpha: 1
            )
        })
    }

    static let background = adaptive(0xf9f8f5, 0x1a1c20)
    static let surface = adaptive(0xffffff, 0x222429)
    static let raised = adaptive(0xf2efe9, 0x2b2d32)
    static let border = adaptive(0xdcd8d1, 0x3c3d42)
    static let secondary = adaptive(0x4f4d48, 0xc5c0b9)
    static let accent = adaptive(0x8c4328, 0xf2ae89)
    static let buttonInk = adaptive(0xffffff, 0x281811)
    static let tint = adaptive(0xf4e7dd, 0x362921)
    static let success = adaptive(0x2a684c, 0x97ceb0)
    static let warning = adaptive(0x87551e, 0xe8bd83)
    static let error = adaptive(0x9e3737, 0xf29792)
}

struct CopperButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.localDisplayPreviewReduceMotion) private var previewReduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(isEnabled ? ReceiverPalette.buttonInk : Color.secondary)
            .padding(.horizontal, 14)
            .frame(minHeight: 44)
            .background(
                isEnabled ? ReceiverPalette.accent.opacity(configuration.isPressed ? 0.80 : 1) : ReceiverPalette.raised,
                in: Capsule()
            )
            .animation(reduceMotion || previewReduceMotion ? nil : .easeOut(duration: 0.10), value: configuration.isPressed)
    }
}

extension ButtonStyle where Self == CopperButtonStyle {
    static var copper: Self { CopperButtonStyle() }
}

struct Surface<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 0) { content }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(ReceiverPalette.surface, in: RoundedRectangle(cornerRadius: 16))
            .overlay {
                RoundedRectangle(cornerRadius: 16).strokeBorder(ReceiverPalette.border, lineWidth: 1)
                    .allowsHitTesting(false)
            }
    }
}

struct ReceiverRow<Accessory: View>: View {
    let title: String
    let subtitle: String?
    let icon: String
    var stackAtLargeSizes = false
    @ViewBuilder var accessory: Accessory

    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let stacked = stackAtLargeSizes && typeSize.isAccessibilitySize
        let layout = stacked
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8))
            : AnyLayout(HStackLayout(spacing: 12))
        layout {
            HStack(spacing: 12) {
                if !typeSize.isAccessibilitySize {
                    Image(systemName: icon)
                        .font(.system(size: 16, weight: .medium))
                        .foregroundStyle(ReceiverPalette.accent)
                        .frame(width: 36, height: 36)
                        .background(ReceiverPalette.tint, in: RoundedRectangle(cornerRadius: 9))
                        .accessibilityHidden(true)
                }
                VStack(alignment: .leading, spacing: 4) {
                    Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(.primary)
                    if let subtitle {
                        Text(subtitle).font(.footnote).foregroundStyle(ReceiverPalette.secondary)
                    }
                }
                Spacer(minLength: 0)
            }
            accessory
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .frame(minHeight: 56)
        .contentShape(Rectangle())
    }
}

struct ReceiverDivider: View {
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        Divider().padding(.leading, typeSize.isAccessibilitySize ? 14 : 62).padding(.trailing, 14)
    }
}

struct ReceiverSection<Content: View>: View {
    let title: String
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            Text(title).font(.headline).accessibilityAddTraits(.isHeader)
            content
        }
    }
}

struct ReceiverStatusBadge: View {
    let title: String
    var color: Color = ReceiverPalette.accent

    var body: some View {
        HStack(spacing: 6) {
            Circle().fill(color).frame(width: 6, height: 6).accessibilityHidden(true)
            Text(title).font(.caption.weight(.semibold)).foregroundStyle(color)
        }
        .padding(.vertical, 5).padding(.horizontal, 9)
        .background(ReceiverPalette.raised, in: Capsule())
    }
}

struct DeviceLinkArtwork: View {
    enum State {
        case idle, working, paired
    }

    let state: State
    var compact = false
    var landscapeCard = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.localDisplayPreviewReduceMotion) private var previewReduceMotion
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    private var isTablet: Bool {
        UIDevice.current.userInterfaceIdiom == .pad
    }

    private var animated: Bool { state == .working && !reduceMotion && !previewReduceMotion }

    var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 24, paused: !animated)) { timeline in
            let progress = animated ? (timeline.date.timeIntervalSinceReferenceDate / 1.5).truncatingRemainder(dividingBy: 1) : nil
            Canvas { context, size in
                let canvas = CGSize(width: isTablet ? 292 : 248, height: 104)
                let lineEnd: CGFloat = isTablet ? 197 : 185
                let scale = min(size.width / canvas.width, size.height / canvas.height)
                let corner = CGPoint(x: (size.width - canvas.width * scale) / 2, y: (size.height - canvas.height * scale) / 2)
                var context = context
                context.translateBy(x: corner.x, y: corner.y)
                context.scaleBy(x: scale, y: scale)

                laptop(in: context, lit: true)
                let line = Path { path in
                    path.move(to: CGPoint(x: 140, y: 53))
                    path.addLine(to: CGPoint(x: lineEnd, y: 53))
                }
                let settled = state == .paired
                let linkColor = settled ? ReceiverPalette.success : ReceiverPalette.accent
                context.stroke(line, with: .color(linkColor.opacity(settled ? 0.57 : 0.35)), style: StrokeStyle(lineWidth: 1.5, lineCap: .round, dash: settled ? [] : [2, 4]))
                if let progress, progress < 0.70 {
                    let p = progress / 0.70
                    let center = CGPoint(x: 140 + (lineEnd - 140) * p, y: 53)
                    let opacity = min(1, p * 6, (1 - p) * 6)
                    dot(in: context, center: center, radius: 5.5, color: ReceiverPalette.accent.opacity(0.13 * opacity))
                    dot(in: context, center: center, radius: 2.3, color: ReceiverPalette.accent.opacity(opacity))
                } else if settled {
                    rounded(in: context, rect: CGRect(x: 161, y: 45, width: 16, height: 16), radius: 8, color: ReceiverPalette.success)
                    let check = Path { path in
                        path.move(to: CGPoint(x: 165, y: 53))
                        path.addLine(to: CGPoint(x: 168, y: 56))
                        path.addLine(to: CGPoint(x: 173, y: 50))
                    }
                    context.stroke(check, with: .color(ReceiverPalette.surface), style: StrokeStyle(lineWidth: 1.5, lineCap: .round, lineJoin: .round))
                }
                receiver(in: context, lit: settled)
            }
        }
        .frame(height: landscapeCard ? 154 : compact ? 93 : horizontalSizeClass == .regular ? 146 : 112)
        .frame(maxWidth: 390)
        .accessibilityHidden(true)
    }

    private func laptop(in context: GraphicsContext, lit: Bool) {
        rounded(in: context, rect: CGRect(x: 17, y: 12, width: 111, height: 77), radius: 7, color: Color(rgb: 0x2a292d))
        rounded(in: context, rect: CGRect(x: 18, y: 13, width: 109, height: 75), radius: 6, color: Color(rgb: 0x514742))
        rounded(in: context, rect: CGRect(x: 21, y: 16, width: 103, height: 69), radius: 4, color: Color(rgb: 0x25272b))
        wallpaper(in: context, rect: CGRect(x: 25, y: 20, width: 95, height: 61), radius: 2, lit: lit)
        rounded(in: context, rect: CGRect(x: 6, y: 88, width: 133, height: 5), radius: 2.5, color: Color(rgb: 0x888184))
        rounded(in: context, rect: CGRect(x: 53, y: 88, width: 39, height: 3), radius: 1.5, color: Color(rgb: 0x55535c))
    }

    private func receiver(in context: GraphicsContext, lit: Bool) {
        let outer = isTablet ? CGRect(x: 200, y: 25, width: 88, height: 62) : CGRect(x: 195, y: 7, width: 46, height: 90)
        let screen = outer.insetBy(dx: 4.5, dy: 4.5)
        rounded(in: context, rect: outer, radius: 8, color: Color(rgb: 0x776c69))
        rounded(in: context, rect: outer.insetBy(dx: 1, dy: 1), radius: 7, color: Color(rgb: 0x25272b))
        wallpaper(in: context, rect: screen, radius: 4.5, lit: lit)
        if !isTablet {
            rounded(in: context, rect: CGRect(x: screen.midX - 6, y: screen.minY + 2.5, width: 12, height: 3), radius: 1.5, color: Color(rgb: 0x28272a))
        }
    }

    private func wallpaper(in context: GraphicsContext, rect: CGRect, radius: CGFloat, lit: Bool) {
        let border = Path(roundedRect: rect, cornerRadius: radius)
        let shades = lit ? [Color(rgb: 0xf2c6a9), Color(rgb: 0xb5694e)] : [Color(rgb: 0x494345), Color(rgb: 0x2d2d33)]
        context.fill(border, with: .linearGradient(Gradient(colors: shades), startPoint: CGPoint(x: rect.minX, y: rect.minY), endPoint: CGPoint(x: rect.maxX, y: rect.maxY)))
        var clipped = context
        clipped.clip(to: border)
        let horizon = Path { path in
            path.move(to: CGPoint(x: rect.minX, y: rect.minY + rect.height * 0.69))
            path.addQuadCurve(to: CGPoint(x: rect.maxX, y: rect.minY + rect.height * 0.52), control: CGPoint(x: rect.midX, y: rect.minY + rect.height * 0.96))
            path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY))
            path.addLine(to: CGPoint(x: rect.minX, y: rect.maxY))
            path.closeSubpath()
        }
        clipped.fill(horizon, with: .color(Color(rgb: lit ? 0xffd4b8 : 0x81726d).opacity(0.40)))
    }

    private func rounded(in context: GraphicsContext, rect: CGRect, radius: CGFloat, color: Color) {
        context.fill(Path(roundedRect: rect, cornerRadius: radius), with: .color(color))
    }

    private func dot(in context: GraphicsContext, center: CGPoint, radius: CGFloat, color: Color) {
        context.fill(Path(ellipseIn: CGRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2)), with: .color(color))
    }
}

private extension Color {
    init(rgb: UInt32) {
        self.init(red: Double((rgb >> 16) & 255) / 255, green: Double((rgb >> 8) & 255) / 255, blue: Double(rgb & 255) / 255)
    }
}
