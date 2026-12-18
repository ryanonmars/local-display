import UIKit

/// Main-thread adapter for the Metal view. The viewport is updated only
/// when the submitted geometry changes. Touches never request a draw.
@MainActor
final class TouchSurface {
    struct Binding {
        let settings: InputSettings
        let send: @MainActor (UInt64, PointerEvent, TimeInterval?) -> Void
        let controls: @MainActor () -> Void
    }

    private var binding: Binding?
    private(set) var viewport: TouchViewport?
    private var gestures: TouchGestures?
    private var fingers = Set<UITouch>()
    private var draining = false

    func configure(_ binding: Binding?) {
        if self.binding?.settings != binding?.settings { cancel() }
        self.binding = binding
    }

    func update(_ viewport: TouchViewport?) {
        guard self.viewport != viewport else { return }
        cancel()
        self.viewport = viewport
    }

    private func cancel() {
        if let binding, let actions = gestures?.cancel() {
            dispatch(actions, binding: binding, time: CACurrentMediaTime())
        }
        gestures = nil
        draining = !fingers.isEmpty
    }

    func hover(_ point: CGPoint) {
        guard let binding, binding.settings.mode == .direct, fingers.isEmpty,
              let viewport, viewport.generation == binding.settings.generation,
              let normalized = viewport.normalized(point, content: binding.settings.content) else { return }
        binding.send(binding.settings.id, PointerEvent(kind: .move, position: .absolute, point: normalized), nil)
    }

    func handle(_ touches: Set<UITouch>, phase: TouchGestures.Phase?, view: UIView) {
        if phase == .began { fingers.formUnion(touches) }
        defer {
            if phase == .ended || phase == nil {
                fingers.subtract(touches)
                // Never reinterpret the last finger of a scroll as a tap.
                draining = !fingers.isEmpty
            }
        }
        guard let phase, let binding, !draining, fingers.count <= 2,
              view.window?.windowScene?.activationState == .foregroundActive,
              fingers.allSatisfy({ $0.type == .direct || $0.type == .pencil })
        else { cancel(); return }
        guard let viewport, viewport.generation == binding.settings.generation else {
            // Before the first drawable, keep local controls accessible.
            if phase == .began, fingers.count == 1 { binding.controls() }
            cancel()
            return
        }

        let points = fingers.map { $0.preciseLocation(in: view) }
        guard points.allSatisfy({ viewport.normalized($0, content: binding.settings.content) != nil })
        else { cancel(); return }

        if gestures == nil {
            guard phase == .began else { return }
            gestures = TouchGestures(settings: binding.settings, viewport: viewport)
        }
        let time = touches.map(\.timestamp).max() ?? CACurrentMediaTime()
        let actions = gestures?.sample(phase, points: points, pencil: fingers.contains { $0.type == .pencil }, time: time)
        dispatch(actions ?? [], binding: binding, time: time)
    }

    private func dispatch(_ actions: [TouchGestures.Action], binding: Binding, time: TimeInterval) {
        for action in actions {
            switch action {
            case .controls: binding.controls()
            case .pointer(let event): binding.send(binding.settings.id, event, time)
            }
        }
    }
}
