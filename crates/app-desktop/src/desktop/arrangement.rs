use super::{
    Desktop,
    design::{
        self, Button, Palette, button, control, detail, heading, icon, on_activate, panel, title,
    },
};
use gpui::{
    Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Stateful, Window, canvas, div, fill, point, prelude::*, px, size,
};

const CANVAS_WIDTH: f32 = 414.;
const CANVAS_HEIGHT: f32 = 206.;
const CANVAS_MARGIN: f32 = 14.;
const PREVIEW_REMOTE: u32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Screen {
    pub id: u32,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub main: bool,
    pub remote: bool,
    pub mirrors: Option<u32>,
}

impl Screen {
    fn role(&self) -> &'static str {
        if self.mirrors.is_some() {
            "Mirrored display"
        } else if self.remote && self.main {
            "Main extended display"
        } else if self.main {
            "Main display"
        } else if self.remote {
            "Extended display"
        } else {
            "Host display"
        }
    }

    fn resolution(&self) -> String {
        if self.pixel_width == 0 || self.pixel_height == 0 {
            "Resolution unavailable".into()
        } else {
            format!("{} × {}", self.pixel_width, self.pixel_height)
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn has_geometry(&self) -> bool {
        [
            self.x,
            self.y,
            self.width,
            self.height,
            self.x + self.width,
            self.y + self.height,
        ]
        .iter()
        .all(|value| value.is_finite())
            && self.width > 0.
            && self.height > 0.
    }
}

#[derive(Default)]
pub(super) struct Arrangement {
    screens: Vec<Screen>,
    selected: Option<u32>,
    preview: bool,
    pending: bool,
    live_mirror: bool,
    drag: Option<Drag>,
}

#[derive(Clone, Copy)]
pub(super) enum PreviewLayout {
    Left,
    Right,
    Above,
    Below,
    Multiple,
    DifferentSizes,
    Mirror,
}

#[derive(Clone, Copy)]
struct Fit {
    scale: f32,
    offset_x: f32,
    offset_y: f32,
}

impl Fit {
    fn project(self, screen: &Screen) -> (f32, f32, f32, f32) {
        (
            screen.x * self.scale + self.offset_x,
            screen.y * self.scale + self.offset_y,
            screen.width * self.scale,
            screen.height * self.scale,
        )
    }
}

#[derive(Clone, Copy)]
struct Drag {
    id: u32,
    start: (f32, f32),
    source: (f32, f32),
    fit: Fit,
}

impl Arrangement {
    pub(super) fn preview_remote_resolution(&self) -> Option<(u16, u16)> {
        let screen = self
            .screens
            .iter()
            .find(|screen| self.preview && screen.remote)?;
        Some((
            screen.pixel_width.try_into().ok()?,
            screen.pixel_height.try_into().ok()?,
        ))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn loading() -> Self {
        Self {
            pending: true,
            ..Self::default()
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn production(mut screens: Vec<Screen>, live_mirror: bool) -> Self {
        screens.retain(Screen::has_geometry);
        Self {
            selected: screens
                .iter()
                .find(|screen| screen.remote)
                .or_else(|| screens.iter().find(|screen| screen.main))
                .or_else(|| screens.first())
                .map(|screen| screen.id),
            screens,
            live_mirror,
            ..Self::default()
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn update_production(&mut self, screens: Vec<Screen>, live_mirror: bool) -> bool {
        let mut next = Self::production(screens, live_mirror);
        if self.screens == next.screens
            && self.live_mirror == next.live_mirror
            && !self.preview
            && !self.pending
        {
            return false;
        }
        if let Some(selected) = self
            .selected
            .filter(|id| next.screens.iter().any(|screen| screen.id == *id))
        {
            next.selected = Some(selected);
        }
        *self = next;
        true
    }

    pub(super) fn preview(layout: PreviewLayout) -> Self {
        let mut screens = vec![Screen {
            id: 1,
            name: "Built-in Display".into(),
            x: 0.,
            y: 0.,
            width: 1512.,
            height: 982.,
            pixel_width: 3024,
            pixel_height: 1964,
            main: true,
            remote: false,
            mirrors: None,
        }];
        let mut remote = Screen {
            id: PREVIEW_REMOTE,
            name: "Studio PC".into(),
            x: 1512.,
            y: 131.,
            width: 1280.,
            height: 720.,
            pixel_width: 1920,
            pixel_height: 1080,
            main: false,
            remote: true,
            mirrors: None,
        };
        match layout {
            PreviewLayout::Left => remote.x = -remote.width,
            PreviewLayout::Right => {}
            PreviewLayout::Above | PreviewLayout::Below => {
                remote.x = 116.;
                remote.y = if matches!(layout, PreviewLayout::Above) {
                    -remote.height
                } else {
                    982.
                };
            }
            PreviewLayout::Multiple => {
                screens.push(Screen {
                    id: 3,
                    name: "Studio Monitor".into(),
                    x: -1920.,
                    y: -98.,
                    width: 1920.,
                    height: 1080.,
                    pixel_width: 3840,
                    pixel_height: 2160,
                    main: false,
                    remote: false,
                    mirrors: None,
                });
            }
            PreviewLayout::DifferentSizes => {
                remote.width = 720.;
                remote.height = 1280.;
                remote.pixel_width = 1080;
                remote.pixel_height = 1920;
                remote.y = -149.;
            }
            PreviewLayout::Mirror => {
                return Self {
                    screens,
                    selected: Some(1),
                    preview: true,
                    live_mirror: true,
                    ..Self::default()
                };
            }
        }
        screens.push(remote);
        Self {
            screens,
            selected: Some(PREVIEW_REMOTE),
            preview: true,
            ..Self::default()
        }
    }

    fn fit(&self) -> Option<Fit> {
        if let Some(drag) = self.drag {
            return Some(drag.fit);
        }
        let first = self.screens.first()?;
        let (mut left, mut top, mut right, mut bottom) = (
            first.x,
            first.y,
            first.x + first.width,
            first.y + first.height,
        );
        for screen in &self.screens[1..] {
            left = left.min(screen.x);
            top = top.min(screen.y);
            right = right.max(screen.x + screen.width);
            bottom = bottom.max(screen.y + screen.height);
        }
        let scale = ((CANVAS_WIDTH - CANVAS_MARGIN * 2.) / (right - left))
            .min((CANVAS_HEIGHT - CANVAS_MARGIN * 2.) / (bottom - top))
            .min(0.16);
        Some(Fit {
            scale,
            offset_x: (CANVAS_WIDTH - (left + right) * scale) * 0.5,
            offset_y: (CANVAS_HEIGHT - (top + bottom) * scale) * 0.5,
        })
    }

    fn begin_drag(&mut self, id: u32, x: f32, y: f32, fit: Fit) {
        if let Some(screen) = self
            .screens
            .iter()
            .find(|screen| screen.id == id && screen.remote)
            && self.preview
            && !self.live_mirror
        {
            self.selected = Some(id);
            self.drag = Some(Drag {
                id,
                start: (x, y),
                source: (screen.x, screen.y),
                fit,
            });
        }
    }

    fn drag_to(&mut self, x: f32, y: f32) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        let Some(screen) = self.screens.iter_mut().find(|screen| screen.id == drag.id) else {
            return false;
        };
        let moved_x = drag.source.0 + (x - drag.start.0) / drag.fit.scale;
        let moved_y = drag.source.1 + (y - drag.start.1) / drag.fit.scale;
        let left = (CANVAS_MARGIN - drag.fit.offset_x) / drag.fit.scale;
        let top = (CANVAS_MARGIN - drag.fit.offset_y) / drag.fit.scale;
        let right = ((CANVAS_WIDTH - CANVAS_MARGIN - drag.fit.offset_x) / drag.fit.scale
            - screen.width)
            .max(left);
        let bottom = ((CANVAS_HEIGHT - CANVAS_MARGIN - drag.fit.offset_y) / drag.fit.scale
            - screen.height)
            .max(top);
        let position = (moved_x.clamp(left, right), moved_y.clamp(top, bottom));
        if (screen.x, screen.y) == position {
            return false;
        }
        (screen.x, screen.y) = position;
        true
    }

    fn end_drag(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if self
            .screens
            .iter()
            .any(|screen| screen.id == drag.id && (screen.x, screen.y) != drag.source)
        {
            self.dock(drag.id, None);
        }
        true
    }

    fn dock(&mut self, id: u32, direction: Option<(f32, f32)>) -> bool {
        if !self.preview || self.live_mirror {
            return false;
        }
        let Some(remote_index) = self
            .screens
            .iter()
            .position(|screen| screen.id == id && screen.remote)
        else {
            return false;
        };
        let remote = &self.screens[remote_index];
        let relative = |host: &Screen| {
            (
                (remote.x + remote.width * 0.5) - (host.x + host.width * 0.5),
                (remote.y + remote.height * 0.5) - (host.y + host.height * 0.5),
            )
        };
        let distance = |host: &Screen| {
            let (x, y) = relative(host);
            x * x + y * y
        };
        let Some(host) = self
            .screens
            .iter()
            .filter(|screen| !screen.remote)
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        else {
            return false;
        };
        let (relative_x, relative_y) = relative(host);
        let (dx, dy) = direction.unwrap_or((
            relative_x / (host.width + remote.width),
            relative_y / (host.height + remote.height),
        ));
        let x = remote.x.clamp(
            host.x - remote.width * 0.75,
            host.x + host.width - remote.width * 0.25,
        );
        let y = remote.y.clamp(
            host.y - remote.height * 0.75,
            host.y + host.height - remote.height * 0.25,
        );
        let position = if dx.abs() >= dy.abs() {
            let edge = if dx < 0. {
                host.x - remote.width
            } else {
                host.x + host.width
            };
            (edge, y)
        } else {
            let edge = if dy < 0. {
                host.y - remote.height
            } else {
                host.y + host.height
            };
            (x, edge)
        };
        if position == (remote.x, remote.y) {
            return false;
        }
        let remote = &mut self.screens[remote_index];
        (remote.x, remote.y) = position;
        self.selected = Some(id);
        true
    }
}

impl Desktop {
    pub(super) fn arrangement_sheet(&self, p: Palette, cx: &Context<Self>) -> Div {
        let arrangement = &self.arrangement;
        let selected = arrangement
            .screens
            .iter()
            .find(|screen| Some(screen.id) == arrangement.selected);
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(title("Display arrangement"))
            .child(
                detail(
                    if arrangement.preview {
                        "Preview"
                    } else {
                        "Read only"
                    },
                    p,
                )
                .px_2()
                .py_1()
                .rounded(px(design::RADIUS))
                .bg(p.elevated),
            );
        let footnote = match (arrangement.preview, arrangement.live_mirror) {
            (true, true) => "Studio PC mirrors the main display and has no separate position.",
            (true, false) => "Drag Studio PC to an edge or use the arrow keys.",
            (false, true) => "The receiver mirrors a host display and has no separate position.",
            (false, false) => "Positions are shown as reported by macOS.",
        };
        panel(p)
            .child(header)
            .child(self.arrangement_canvas(p, cx))
            .when_some(selected, |body, screen| {
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(px(design::RADIUS))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.background)
                        .child(icon(
                            "display",
                            if screen.remote { p.accent } else { p.muted },
                            18.,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(heading(screen.name.clone()).truncate())
                                .child(detail(screen.role(), p)),
                        )
                        .child(detail(screen.resolution(), p).flex_shrink_0()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(detail(footnote, p).min_w_0())
                    .child(
                        button(
                            "close-arrangement",
                            "Done",
                            p,
                            Button::Secondary,
                            cx,
                            |view, window, cx| {
                                view.close_dialog(window, cx);
                            },
                        )
                        .flex_shrink_0(),
                    ),
            )
    }

    fn arrangement_canvas(&self, p: Palette, cx: &Context<Self>) -> Stateful<Div> {
        let grid = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let grid = gpui::Rgba {
                    a: 0.52,
                    ..p.border
                };
                for x in 1..18 {
                    for y in 1..9 {
                        let center = point(
                            bounds.origin.x + bounds.size.width * (x as f32 / 18.),
                            bounds.origin.y + bounds.size.height * (y as f32 / 9.),
                        );
                        window.paint_quad(
                            fill(
                                gpui::Bounds::centered_at(center, size(px(1.4), px(1.4))),
                                grid,
                            )
                            .corner_radii(px(0.7)),
                        );
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        let canvas = div()
            .id("arrangement-canvas")
            .relative()
            .w(px(CANVAS_WIDTH))
            .h(px(CANVAS_HEIGHT))
            .rounded(px(design::RADIUS))
            .overflow_hidden()
            .bg(p.background)
            .child(grid)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(design::RADIUS))
                    .border_1()
                    .border_color(p.border),
            );
        let Some(fit) = self.arrangement.fit() else {
            return canvas.flex().items_center().justify_center().child(detail(
                if self.arrangement.pending {
                    "Reading display arrangement…"
                } else {
                    "Display geometry is unavailable."
                },
                p,
            ));
        };
        let displays = self
            .arrangement
            .screens
            .iter()
            .filter(|screen| !screen.remote);
        let remote = self
            .arrangement
            .screens
            .iter()
            .filter(|screen| screen.remote);
        canvas
            .children(
                displays
                    .chain(remote)
                    .map(|screen| self.arrangement_tile(screen, fit, p, cx)),
            )
            .when(
                self.arrangement.preview && !self.arrangement.live_mirror,
                |canvas| {
                    let end = |view: &mut Self,
                               _: &MouseUpEvent,
                               _: &mut Window,
                               cx: &mut Context<Self>| {
                        if view.arrangement.end_drag() {
                            cx.notify();
                        }
                    };
                    canvas
                        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                            if event.dragging()
                                && view
                                    .arrangement
                                    .drag_to(event.position.x.into(), event.position.y.into())
                            {
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(end))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(end))
                },
            )
    }

    fn arrangement_tile(
        &self,
        screen: &Screen,
        fit: Fit,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = screen.id;
        let (x, y, width, height) = fit.project(screen);
        let selected = self.arrangement.selected == Some(id);
        let can_drag = self.arrangement.preview && screen.remote && !self.arrangement.live_mirror;
        let border = match (selected, screen.remote) {
            (true, true) => p.accent,
            (true, false) => p.secondary,
            (false, _) => p.border,
        };
        on_activate(
            control(("arrangement-screen", u64::from(id)), p, Button::Secondary)
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(width))
                .min_h(px(0.))
                .h(px(height))
                .overflow_hidden()
                .flex_col()
                .gap(px(1.))
                .px_1()
                .py_0()
                .rounded(px(5.))
                .border_color(border)
                .bg(if screen.remote { p.tint } else { p.elevated })
                .when(screen.main && height > 24., |tile| {
                    tile.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .left(px(5.))
                            .right(px(5.))
                            .h(px(2.))
                            .rounded(px(1.))
                            .bg(p.muted),
                    )
                })
                .when(width >= 45. && height >= 24., |tile| {
                    tile.child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if screen.remote { p.accent } else { p.text })
                            .child(screen.name.clone()),
                    )
                })
                .when(width >= 72. && height >= 55., |tile| {
                    tile.child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(p.muted)
                            .child(screen.role()),
                    )
                }),
            cx,
            move |view, _, cx| {
                view.arrangement.selected = Some(id);
                cx.notify();
            },
        )
        .when(can_drag, |tile| {
            tile.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    view.arrangement.begin_drag(
                        id,
                        event.position.x.into(),
                        event.position.y.into(),
                        fit,
                    );
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                let offset = match event.keystroke.key.as_str() {
                    "left" => (-1., 0.),
                    "right" => (1., 0.),
                    "up" => (0., -1.),
                    "down" => (0., 1.),
                    _ => return,
                };
                cx.stop_propagation();
                if view.arrangement.dock(id, Some(offset)) {
                    cx.notify();
                }
            }))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_negative_positions_at_one_scale() {
        let arrangement = Arrangement::preview(PreviewLayout::Left);
        let main = &arrangement.screens[0];
        let remote = &arrangement.screens[1];
        let fit = arrangement.fit().unwrap();
        let (main_x, _, main_width, _) = fit.project(main);
        let (remote_x, _, remote_width, _) = fit.project(remote);
        assert!((remote_x + remote_width - main_x).abs() < 0.01);
        assert!((remote_width / main_width - remote.width / main.width).abs() < 0.01);
        assert!((main_x + main_width) <= CANVAS_WIDTH);
    }

    #[test]
    fn preview_drag_is_bounded_and_keeps_the_host_still() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        let initial_main = arrangement.screens[0].x;
        let initial_remote = arrangement.screens[1].x;
        let fit = arrangement.fit().unwrap();
        arrangement.begin_drag(PREVIEW_REMOTE, 0., 0., fit);
        assert!(arrangement.drag_to(-5000., 0.));
        assert!(!arrangement.drag_to(-5000., 0.));
        assert_eq!(arrangement.screens[0].x, initial_main);
        assert!(arrangement.screens[1].x < initial_remote);
        assert!(fit.project(&arrangement.screens[1]).0 >= 0.);
        assert!(arrangement.end_drag());
        let (host, remote) = (&arrangement.screens[0], &arrangement.screens[1]);
        assert_eq!(remote.x + remote.width, host.x);
    }

    #[test]
    fn production_and_mirror_views_do_not_accept_drag() {
        let preview = Arrangement::preview(PreviewLayout::Right);
        let mut production = Arrangement::production(preview.screens, false);
        let mut mirror = Arrangement::preview(PreviewLayout::Mirror);
        for view in [&mut production, &mut mirror] {
            let fit = view.fit().unwrap();
            view.begin_drag(PREVIEW_REMOTE, 0., 0., fit);
            assert!(!view.drag_to(50., 60.));
            assert!(!view.end_drag());
        }
        assert!(!mirror.screens.iter().any(|screen| screen.remote));
    }

    #[test]
    fn keyboard_moves_preview_to_an_adjacent_edge() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        assert!(arrangement.dock(PREVIEW_REMOTE, Some((0., -1.))));
        let (host, remote) = (&arrangement.screens[0], &arrangement.screens[1]);
        assert_eq!(remote.y + remote.height, host.y);

        assert!(arrangement.dock(PREVIEW_REMOTE, Some((0., 1.))));
        let (host, remote) = (&arrangement.screens[0], &arrangement.screens[1]);
        assert_eq!(remote.y, host.y + host.height);
    }

    #[test]
    fn unavailable_pixel_resolution_is_reported_separately_from_geometry() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        let remote = &mut arrangement.screens[1];
        assert_eq!(remote.resolution(), "1920 × 1080");
        remote.pixel_height = 0;
        assert!(remote.has_geometry());
        assert_eq!(remote.resolution(), "Resolution unavailable");
    }
}
