use super::design::{self, Palette};
use gpui::{
    Animation, AnyElement, App, Bounds, Div, ElementId, IntoElement, PathBuilder, Pixels, Point,
    Rgba, Task, Window, canvas, div, fill, point, prelude::*, px, size,
};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

pub(super) const FAST: Duration = Duration::from_millis(100);
pub(super) const STANDARD: Duration = Duration::from_millis(150);
pub(super) const MODAL: Duration = Duration::from_millis(180);
pub(super) const DEVICE: Duration = Duration::from_millis(180);
pub(super) const FEEDBACK: Duration = Duration::from_millis(300);
pub(super) const EXPAND: Duration = Duration::from_millis(180);
const LINK_CYCLE: Duration = Duration::from_millis(1300);
const LINK_TICK: Duration = Duration::from_millis(42);

pub(super) fn enabled(window: &Window, reduce_motion_override: Option<bool>) -> bool {
    window.is_window_active() && !reduce_motion_override.unwrap_or_else(prefers_reduced_motion)
}

#[cfg(target_os = "macos")]
fn prefers_reduced_motion() -> bool {
    display_platform_macos::prefers_reduced_motion()
}

#[cfg(target_os = "windows")]
fn prefers_reduced_motion() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(
            action: u32,
            parameter: u32,
            output: *mut std::ffi::c_void,
            flags: u32,
        ) -> i32;
    }
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    let mut animations: i32 = 0;
    // SAFETY: This read-only action expects space for one Windows BOOL.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&raw mut animations).cast(),
            0,
        )
    };
    read == 0 || animations == 0
}

pub(super) fn ease_out(fraction: f32) -> f32 {
    1. - (1. - fraction).powi(3)
}

pub(super) fn reveal(
    element: Div,
    id: impl Into<ElementId>,
    enabled: bool,
    duration: Duration,
) -> AnyElement {
    Reveal {
        element,
        id: id.into(),
        enabled,
        duration,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct Reveal {
    element: Div,
    id: ElementId,
    enabled: bool,
    duration: Duration,
}

impl RenderOnce for Reveal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let animation = Animation::new(self.duration).with_easing(ease_out);
        match fraction((self.id, "reveal"), self.enabled, animation, window, cx) {
            Some(progress) => self.element.opacity(0.72 + 0.28 * progress),
            None => self.element,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    Idle,
    Pairing,
    Connecting,
    Connected,
    Interrupted,
    Disconnecting,
    Failed,
}

impl Phase {
    fn animation(self) -> Option<(&'static str, Animation)> {
        match self {
            Self::Pairing => Some(("pairing", Animation::new(LINK_CYCLE).repeat())),
            Self::Connecting => Some(("connecting", Animation::new(LINK_CYCLE).repeat())),
            Self::Connected => Some(("connected", Animation::new(FEEDBACK).with_easing(ease_out))),
            Self::Disconnecting => Some((
                "disconnecting",
                Animation::new(FAST + FAST).with_easing(gpui::ease_in_out),
            )),
            Self::Failed => Some(("failed", Animation::new(FEEDBACK).with_easing(ease_out))),
            Self::Idle | Self::Interrupted => None,
        }
    }
}

/// Two devices and a status link. GPUI paints SVG tiles and solid quads into
/// its regular GPU scene. The pulse changes paint coordinates only.
pub(super) fn link(
    p: Palette,
    phase: Phase,
    enabled: bool,
    id: impl Into<ElementId>,
) -> AnyElement {
    LinkIllustration {
        p,
        phase,
        enabled,
        id: id.into(),
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct LinkIllustration {
    p: Palette,
    phase: Phase,
    enabled: bool,
    id: ElementId,
}

impl RenderOnce for LinkIllustration {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let progress = self.phase.animation().and_then(|(key, animation)| {
            fraction((self.id, key), self.enabled, animation, window, cx)
        });
        illustration(self.p, self.phase, progress)
    }
}

fn fraction(
    id: (ElementId, &'static str),
    enabled: bool,
    animation: Animation,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let track = window.use_keyed_state(id, cx, |_, _| Track {
        start: Cell::new(Some(Instant::now())),
        tick: RefCell::new(None),
    });
    let track = track.read(cx);
    if !enabled {
        // Keep this identity alive while the window is inactive so terminal
        // feedback doesn't replay when the window regains focus.
        if animation.oneshot {
            track.start.set(None);
        }
        track.tick.borrow_mut().take();
        return None;
    }
    let now = Instant::now();
    let elapsed = (now - track.start.get()?).as_secs_f32() / animation.duration.as_secs_f32();
    if animation.oneshot && elapsed >= 1. {
        track.start.set(None);
        return None;
    }
    if animation.oneshot {
        window.request_animation_frame();
    } else {
        // The pulse travels only 34 points. Cap its refresh rate independently
        // of the monitor and cancel the timer when this phase leaves the scene.
        let mut tick = track.tick.borrow_mut();
        if tick.as_ref().is_none_or(|(deadline, _)| now >= *deadline) {
            let view = window.current_view();
            let task = window.spawn(cx, async move |cx| {
                cx.background_executor().timer(LINK_TICK).await;
                let _ = cx.update(|window, cx| {
                    if window.is_window_active() {
                        cx.notify(view);
                    }
                });
            });
            *tick = Some((now + LINK_TICK, task));
        }
    }
    Some((animation.easing)(elapsed.fract()))
}

struct Track {
    start: Cell<Option<Instant>>,
    tick: RefCell<Option<(Instant, Task<()>)>>,
}

fn illustration(p: Palette, phase: Phase, progress: Option<f32>) -> Div {
    let fraction = progress.unwrap_or(1.);
    let illumination = match phase {
        Phase::Connected => fraction,
        Phase::Disconnecting => 1. - fraction,
        _ => 0.,
    };
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .child(tile("laptop", p.elevated, p.secondary, p))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_link(bounds, p, phase, progress, window),
            )
            .w(px(46.))
            .h(px(36.)),
        )
        .child(tile(
            "display",
            p.elevated.blend(alpha(p.tint, illumination)),
            p.secondary.blend(alpha(p.accent, illumination)),
            p,
        ))
}

fn tile(glyph: &'static str, background: Rgba, foreground: Rgba, p: Palette) -> Div {
    div()
        .size(px(36.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(design::RADIUS))
        .border_1()
        .border_color(p.border)
        .bg(background)
        .child(design::icon(glyph, foreground, 23.))
}

fn paint_link(
    bounds: Bounds<Pixels>,
    p: Palette,
    phase: Phase,
    progress: Option<f32>,
    window: &mut Window,
) {
    let center = bounds.center();
    let width = bounds.size.width - px(12.);
    let fraction = progress.unwrap_or(1.);
    let color = match phase {
        Phase::Idle | Phase::Failed | Phase::Interrupted => p.border,
        Phase::Pairing | Phase::Connecting => p.border.blend(alpha(p.accent, 0.44)),
        Phase::Connected => p.border.blend(alpha(p.accent, fraction * 0.65)),
        Phase::Disconnecting => p.border.blend(alpha(p.accent, (1. - fraction) * 0.65)),
    };

    if phase == Phase::Idle {
        for offset in [-8., 0., 8.] {
            paint_dot(point(center.x + px(offset), center.y), 2., color, window);
        }
    } else {
        let track = Bounds::centered_at(center, size(width, px(1.5)));
        window.paint_quad(fill(track, color).corner_radii(px(0.75)));
    }

    match phase {
        Phase::Pairing | Phase::Connecting => {
            if let Some(fraction) = progress {
                let travel = fraction * 2. - 1.;
                let x = center.x + width * (travel * 0.5);
                let intensity = (1. - travel.abs()).sqrt();
                paint_dot(
                    point(x, center.y),
                    8.,
                    alpha(p.accent, intensity * 0.19),
                    window,
                );
                paint_dot(point(x, center.y), 3., alpha(p.accent, intensity), window);
            } else {
                paint_dot(center, 3., p.accent, window);
            }
        }
        Phase::Connected | Phase::Failed => {
            let connected = phase == Phase::Connected;
            let color = alpha(if connected { p.success } else { p.error }, fraction);
            paint_dot(center, 14., alpha(p.surface, fraction), window);
            let mut mark = PathBuilder::stroke(px(1.45));
            let at = |x, y| point(center.x + px(x), center.y + px(y));
            if connected {
                mark.move_to(at(-3.5, 0.));
                mark.line_to(at(-1., 2.5));
                mark.line_to(at(3.6, -2.4));
            } else {
                mark.move_to(at(-2.7, -2.7));
                mark.line_to(at(2.7, 2.7));
                mark.move_to(at(2.7, -2.7));
                mark.line_to(at(-2.7, 2.7));
            }
            if let Ok(path) = mark.build() {
                window.paint_path(path, color);
            }
        }
        Phase::Idle | Phase::Interrupted | Phase::Disconnecting => {}
    }
}

fn paint_dot(center: Point<Pixels>, diameter: f32, color: Rgba, window: &mut Window) {
    let side = px(diameter);
    window.paint_quad(
        fill(Bounds::centered_at(center, size(side, side)), color).corner_radii(side / 2.),
    );
}

fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba { a, ..color }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_in_progress_link_phases_repeat() {
        assert!(Phase::Idle.animation().is_none());
        assert!(Phase::Interrupted.animation().is_none());
        for phase in [Phase::Pairing, Phase::Connecting] {
            assert!(!phase.animation().unwrap().1.oneshot);
        }
        for phase in [Phase::Connected, Phase::Disconnecting, Phase::Failed] {
            assert!(phase.animation().unwrap().1.oneshot);
        }
    }
}
