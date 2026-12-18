import Foundation

enum InputMode: String, CaseIterable {
    case direct = "Direct Touch"
    case trackpad = "Trackpad"
    case disabled = "Disabled"

    var icon: String {
        switch self {
        case .direct: "hand.tap"
        case .trackpad: "hand.draw"
        case .disabled: "hand.raised.slash"
        }
    }
}

struct InputSettings: Equatable {
    let id: UInt64
    let content: CGRect
    let mode: InputMode
    let sensitivity: Double
    var generation: UInt64 = 0
}

/// The Metal quad can have outer bars and the captured desktop can have
/// additional padding inside the encoded image. The host expects coordinates
/// in the full encoded image and independently checks the content rectangle.
struct TouchViewport: Equatable {
    let bounds: CGRect
    let video: CGSize
    let drawable: CGSize
    var generation: UInt64 = 0

    var image: CGRect {
        let scale = MobileReceiverView.aspectScale(video: video, drawable: drawable)
        let width = bounds.width * CGFloat(scale.x)
        let height = bounds.height * CGFloat(scale.y)
        return CGRect(x: bounds.midX - width / 2, y: bounds.midY - height / 2,
                      width: width, height: height)
    }

    func normalized(_ point: CGPoint, content: CGRect) -> CGPoint? {
        let rect = image
        guard !rect.isEmpty, rect.contains(point) else { return nil }
        let value = CGPoint(x: (point.x - rect.minX) / rect.width,
                            y: (point.y - rect.minY) / rect.height)
        return content.contains(value) ? value : nil
    }
}

struct PointerEvent: Equatable {
    // Values match ld_mobile_input. Keep clicks and absolute targets in one
    // event so a delayed cursor update cannot change the click location.
    enum Kind: UInt8 { case reset, move, leftDown, leftUp, rightDown, rightUp, scroll }
    enum Position: UInt8 { case current, absolute, relative }
    let kind: Kind
    var position: Position = .current
    var point: CGPoint = .zero
    var clicks: UInt8 = 0
}

/// Decide gestures on real samples only. Do not predict a cursor, or put
/// a button down on first finger contact while a second may still arrive.
struct TouchGestures {
    enum Phase { case began, moved, ended }
    enum Action: Equatable {
        case pointer(PointerEvent)
        case controls
    }

    let settings: InputSettings
    let viewport: TouchViewport

    private enum State { case idle, possibleTap, dragging, pointing, possibleRightTap, scrolling }
    private var state = State.idle
    private var anchor = CGPoint.zero
    private var last = CGPoint.zero
    private var beganAt = 0.0
    private var spacing: CGFloat = 0
    private var pencil = false
    private var clicks: UInt8 = 1
    private var previousTap: (at: TimeInterval, point: CGPoint, pencil: Bool)?

    init(settings: InputSettings, viewport: TouchViewport) {
        self.settings = settings
        self.viewport = viewport
    }

    private var direct: Bool { pencil || settings.mode == .direct }

    mutating func cancel() -> [Action] {
        let release = state == .dragging
        state = .idle
        previousTap = nil
        return release ? [.pointer(PointerEvent(kind: .reset))] : []
    }

    private func button(_ kind: PointerEvent.Kind, at point: CGPoint, count: UInt8) -> Action {
        if direct, let value = viewport.normalized(point, content: settings.content) {
            return .pointer(PointerEvent(kind: kind, position: .absolute, point: value, clicks: count))
        }
        return .pointer(PointerEvent(kind: kind, clicks: count))
    }

    /// Contacts include the lifting finger on the first end. The caller
    /// drains the rest of a multi-touch sequence before beginning another.
    mutating func sample(_ phase: Phase, points: [CGPoint], pencil: Bool = false, time: TimeInterval) -> [Action] {
        guard settings.mode != .disabled, settings.id != 0, settings.generation == viewport.generation,
              (1...2).contains(points.count),
              points.allSatisfy({ viewport.normalized($0, content: settings.content) != nil })
        else { return cancel() }

        let first = points[0]
        if points.count == 2 {
            guard !pencil, !self.pencil || state == .idle else { return cancel() }
            let second = points[1]
            let center = CGPoint(x: (first.x + second.x) / 2, y: (first.y + second.y) / 2)
            let separation = hypot(first.x - second.x, first.y - second.y)
            if phase == .began {
                guard state == .idle || state == .possibleTap || state == .pointing else { return cancel() }
                self.pencil = false
                previousTap = nil
                beganAt = time
                spacing = separation
                anchor = center
                last = center
                state = .possibleRightTap
                return []
            }
            return twoFinger(center, separation: separation, ending: phase == .ended, time: time)
        }

        if phase == .began {
            self.pencil = pencil
            beganAt = time
            anchor = first
            last = first
            clicks = 1
            if let tap = previousTap, tap.pencil == pencil,
               (0...0.32).contains(time - tap.at), hypot(first.x - tap.point.x, first.y - tap.point.y) <= 18 {
                clicks = 2
            }
            previousTap = nil
            state = .possibleTap
            return []
        }
        return oneFinger(first, ending: phase == .ended, time: time)
    }

    private mutating func oneFinger(_ point: CGPoint, ending: Bool, time: TimeInterval) -> [Action] {
        var actions = [Action]()
        if state == .possibleTap {
            let distance = hypot(point.x - anchor.x, point.y - anchor.y)
            // Briefly defer a finger drag so staggered two-finger touches
            // can settle into a scroll. A stylus needs no such delay.
            let dragging = direct || clicks == 2 || time - beganAt >= 0.32
            let threshold: CGFloat = pencil ? 0.75 : (dragging ? 5 : 3)
            if distance >= threshold, !dragging || pencil || ending || time - beganAt >= 0.06 {
                if dragging {
                    actions.append(button(.leftDown, at: anchor, count: clicks))
                    state = .dragging
                } else {
                    state = .pointing
                }
            } else if ending {
                state = .idle
                if clicks == 1, time - beganAt <= 0.32 {
                    previousTap = (time, anchor, pencil)
                }
                return [button(.leftDown, at: anchor, count: clicks), button(.leftUp, at: anchor, count: clicks)]
            }
        }
        guard state == .dragging || state == .pointing else { return [] }
        if point != last {
            if direct, let value = viewport.normalized(point, content: settings.content) {
                actions.append(.pointer(PointerEvent(kind: .move, position: .absolute, point: value)))
            } else {
                let delta = CGPoint(x: max(-4096, min(4096, (point.x - last.x) * settings.sensitivity)),
                                    y: max(-4096, min(4096, (point.y - last.y) * settings.sensitivity)))
                actions.append(.pointer(PointerEvent(kind: .move, position: .relative, point: delta)))
            }
            last = point
        }
        if ending {
            if state == .dragging { actions.append(button(.leftUp, at: point, count: clicks)) }
            state = .idle
        }
        return actions
    }

    private mutating func twoFinger(_ center: CGPoint, separation: CGFloat, ending: Bool, time: TimeInterval) -> [Action] {
        var actions = [Action]()
        if state == .possibleRightTap {
            guard abs(separation - spacing) < 18 else { return cancel() }
            if hypot(center.x - anchor.x, center.y - anchor.y) >= 4 {
                if direct, let value = viewport.normalized(anchor, content: settings.content) {
                    actions.append(.pointer(PointerEvent(kind: .move, position: .absolute, point: value)))
                }
                state = .scrolling
            } else if ending {
                state = .idle
                if time - beganAt >= 0.5 { return [.controls] }
                return [button(.rightDown, at: anchor, count: 1), button(.rightUp, at: anchor, count: 1)]
            }
        }
        if state == .scrolling {
            if center != last {
                let delta = CGPoint(x: center.x - last.x, y: center.y - last.y)
                actions.append(.pointer(PointerEvent(kind: .scroll, point: delta)))
                last = center
            }
            if ending { state = .idle }
        }
        return actions
    }
}
