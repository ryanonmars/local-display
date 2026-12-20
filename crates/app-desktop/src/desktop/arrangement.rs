mod placement;

use super::{
    Desktop,
    design::{self, Button, Palette, control, detail, heading, icon, on_activate, title},
    motion,
};
use display_protocol::DisplayMode;
use gpui::{
    Context, Div, FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Stateful, Window, canvas, div, fill, point, prelude::*, px, size,
};
use placement::{Edge, Rect, Seam, nearest_snap};
use std::time::{Duration, Instant};

const CANVAS_MARGIN: f32 = 26.;
const SETTLE: Duration = Duration::from_millis(150);
const PREVIEW_REMOTE: u32 = 2;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Screen {
    pub id: u32,
    /// Distinguishes successive extensions even when the OS reuses an ID.
    pub lease_id: Option<u64>,
    #[cfg(windows)]
    dpi: Option<u32>,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub refresh_millihertz: Option<u32>,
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

    fn logical_size(&self) -> String {
        #[cfg(windows)]
        if let Some(dpi) = self.dpi {
            return format!("{}% scale", (dpi * 100 + 48) / 96);
        }
        format!("{} × {} pt", self.width, self.height)
    }

    fn mode_label(&self) -> String {
        let mut label = self.resolution();
        if self.pixel_width != 0 && self.pixel_height != 0 {
            label.push_str(" px");
        }
        if let Some(rate) = self.refresh() {
            label.push_str(" · ");
            label.push_str(&rate);
        }
        label
    }

    fn refresh(&self) -> Option<String> {
        let rate = self.refresh_millihertz?;
        let hz = rate / 1000;
        Some(if rate.is_multiple_of(1000) {
            format!("{hz} Hz")
        } else {
            format!("{:.2} Hz", f64::from(rate) / 1000.).replace(".00 Hz", " Hz")
        })
    }

    fn rect(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }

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
    // In production only a native snapshot may change these positions.
    screens: Vec<Screen>,
    selected: Option<u32>,
    fixture: Option<PreviewLayout>,
    pending: bool,
    live_mirror: bool,
    drag: Option<Drag>,
    proposal: Option<Proposal>,
    applying: bool,
    error: Option<String>,
    settle: Option<Settle>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PreviewLayout {
    Left,
    Right,
    Above,
    Below,
    Multiple,
    DifferentSizes,
    Mirror,
    SystemMirror,
    Offline,
    Offset,
    HiDpi,
    TwoRemotes,
}

/// One transform for the whole logical desktop keeps shared edges coincident.
/// Backing pixels are display details, never canvas coordinates.
#[derive(Clone, Copy)]
struct Fit {
    scale: f32,
    offset_x: f32,
    offset_y: f32,
}

impl Fit {
    fn point(self, (x, y): (f32, f32)) -> (f32, f32) {
        (
            x * self.scale + self.offset_x,
            y * self.scale + self.offset_y,
        )
    }

    fn project(self, rect: Rect) -> Rect {
        let (x, y) = self.point((rect.x, rect.y));
        Rect {
            x,
            y,
            width: rect.width * self.scale,
            height: rect.height * self.scale,
        }
    }

    fn desktop_delta(self, dx: f32, dy: f32) -> (f32, f32) {
        (dx / self.scale, dy / self.scale)
    }

    fn interpolate(self, target: Self, t: f32) -> Self {
        Self {
            scale: lerp(self.scale, target.scale, t),
            offset_x: lerp(self.offset_x, target.offset_x, t),
            offset_y: lerp(self.offset_y, target.offset_y, t),
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    index: usize,
    pointer: (f32, f32),
    source: Rect,
    fit: Fit,
}

#[derive(Clone, Copy, PartialEq)]
struct Proposal {
    index: usize,
    snap: placement::Snap,
}

struct Settle {
    start: Instant,
    from_fit: Fit,
    from_screen: Option<(u32, Rect)>,
    guide: Option<Seam>,
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

impl Arrangement {
    pub(super) fn preview_remote_resolution(&self) -> Option<(u16, u16)> {
        self.fixture?;
        let screen = self.screens.iter().find(|screen| screen.remote)?;
        Some((
            screen.pixel_width.try_into().ok()?,
            screen.pixel_height.try_into().ok()?,
        ))
    }

    pub(super) fn ensure_preview(
        &mut self,
        layout: PreviewLayout,
        session: Option<(&str, DisplayMode)>,
    ) {
        if self.fixture != Some(layout) {
            *self = Self::preview(layout);
            let main_height = self.screens[0].height;
            if let Some((name, mode)) = session
                && let Some(remote) = self.screens.iter_mut().find(|screen| screen.remote)
            {
                remote.name = name.to_owned();
                remote.pixel_width = mode.width.into();
                remote.pixel_height = mode.height.into();
                remote.refresh_millihertz = Some(mode.refresh_millihertz);
                let scale = if matches!(mode.width, 2732 | 3840) {
                    2.
                } else {
                    1.
                };
                remote.width = f32::from(mode.width) / scale;
                remote.height = f32::from(mode.height) / scale;
                remote.y = (main_height - remote.height) * 0.5;
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn mark_pending(&mut self) {
        // A cached snapshot can belong to a previous session.
        self.pending = true;
    }

    fn production(mut screens: Vec<Screen>, live_mirror: bool) -> Self {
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

    pub(super) fn update_production(&mut self, screens: Vec<Screen>, live_mirror: bool) -> bool {
        let mut next = Self::production(screens, live_mirror);
        if self.screens == next.screens && self.live_mirror == next.live_mirror && !self.pending {
            return false;
        }
        if let Some(selected) = self
            .selected
            .filter(|id| next.screens.iter().any(|screen| screen.id == *id))
        {
            next.selected = Some(selected);
        }
        // Discard any in-progress drag when geometry changes, even if the OS
        // reused a display ID. Never submit stale coordinates on mouse-up.
        next.applying = self.applying;
        next.error = self.error.take();
        *self = next;
        true
    }

    pub(super) fn finish_apply(&mut self, error: Option<String>) {
        self.applying = false;
        self.proposal = None;
        self.error = error;
    }

    pub(super) fn preview(layout: PreviewLayout) -> Self {
        let mut screens = vec![Screen {
            id: 1,
            lease_id: None,
            #[cfg(windows)]
            dpi: None,
            name: "Built-in Display".into(),
            x: 0.,
            y: 0.,
            width: 1512.,
            height: 982.,
            pixel_width: 3024,
            pixel_height: 1964,
            refresh_millihertz: Some(120_000),
            main: true,
            remote: false,
            mirrors: None,
        }];
        let mut remote = Screen {
            id: PREVIEW_REMOTE,
            lease_id: None,
            #[cfg(windows)]
            dpi: None,
            name: "Studio PC".into(),
            x: 1512.,
            y: 131.,
            width: 1280.,
            height: 720.,
            pixel_width: 1920,
            pixel_height: 1080,
            refresh_millihertz: Some(60_000),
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
                    lease_id: None,
                    #[cfg(windows)]
                    dpi: None,
                    name: "Studio Monitor".into(),
                    x: -1920.,
                    y: -98.,
                    width: 1920.,
                    height: 1080.,
                    pixel_width: 3840,
                    pixel_height: 2160,
                    refresh_millihertz: Some(59_940),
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
            PreviewLayout::Offset => remote.y = 610.,
            PreviewLayout::HiDpi => {
                remote.width = 1920.;
                remote.height = 1080.;
                remote.pixel_width = 3840;
                remote.pixel_height = 2160;
                remote.y = -49.;
            }
            PreviewLayout::TwoRemotes => screens.push(Screen {
                id: 4,
                lease_id: None,
                #[cfg(windows)]
                dpi: None,
                name: "Office Mac".into(),
                x: 300.,
                y: -900.,
                width: 1440.,
                height: 900.,
                pixel_width: 2880,
                pixel_height: 1800,
                refresh_millihertz: None,
                main: false,
                remote: true,
                mirrors: None,
            }),
            PreviewLayout::SystemMirror => {
                remote.id = 3;
                remote.name = "Studio Monitor".into();
                (remote.x, remote.y, remote.width, remote.height) = (0., 0., 1512., 982.);
                (remote.pixel_width, remote.pixel_height) = (3840, 2160);
                remote.remote = false;
                remote.mirrors = Some(1);
            }
            PreviewLayout::Offline | PreviewLayout::Mirror => {
                return Self {
                    screens,
                    selected: Some(1),
                    fixture: Some(layout),
                    live_mirror: layout == PreviewLayout::Mirror,
                    ..Self::default()
                };
            }
        }
        screens.push(remote);
        Self {
            screens,
            selected: Some(if layout == PreviewLayout::SystemMirror {
                1
            } else {
                PREVIEW_REMOTE
            }),
            fixture: Some(layout),
            ..Self::default()
        }
    }

    fn visible_rect(&self, index: usize) -> Rect {
        self.proposal
            .filter(|proposal| proposal.index == index)
            .map_or_else(|| self.screens[index].rect(), |proposal| proposal.snap.rect)
    }

    fn fit(&self, (width, height): (f32, f32)) -> Option<Fit> {
        if let Some(drag) = self.drag {
            return Some(drag.fit);
        }
        self.screens.first()?;
        let first = self.visible_rect(0);
        let (mut left, mut top, mut right, mut bottom) = (
            first.x,
            first.y,
            first.x + first.width,
            first.y + first.height,
        );
        for index in 1..self.screens.len() {
            let screen = self.visible_rect(index);
            left = left.min(screen.x);
            top = top.min(screen.y);
            right = right.max(screen.x + screen.width);
            bottom = bottom.max(screen.y + screen.height);
        }
        let scale = ((width - CANVAS_MARGIN * 2.) / (right - left))
            .min((height - CANVAS_MARGIN * 2.) / (bottom - top));
        Some(Fit {
            scale,
            offset_x: (width - (left + right) * scale) * 0.5,
            offset_y: (height - (top + bottom) * scale) * 0.5,
        })
    }

    fn can_move(&self, screen: &Screen) -> bool {
        if self.pending || self.applying || self.screens.len() < 2 {
            return false;
        }
        if self.fixture.is_some() {
            return screen.mirrors.is_none()
                && !self
                    .screens
                    .iter()
                    .any(|other| other.mirrors == Some(screen.id));
        }
        // Move only independently leased extensions.
        // Retain the main display as the origin of the desktop coordinate space.
        screen.remote
            && !screen.main
            && screen.lease_id.is_some()
            && self.screens.iter().any(|other| other.main)
            && self.screens.iter().all(|other| {
                other.mirrors.is_none()
                    && [other.x, other.y, other.width, other.height]
                        .into_iter()
                        .all(|n| n.fract() == 0.)
            })
    }

    fn coincident_mirror_source(&self, screen: &Screen) -> Option<u32> {
        screen.mirrors.filter(|source| {
            self.screens
                .iter()
                .any(|candidate| candidate.id == *source && candidate.rect() == screen.rect())
        })
    }

    // Exercise the same GPUI model as a mouse gesture without posting
    // synthetic input to another application or moving the user's pointer.
    #[cfg(all(debug_assertions, target_os = "macos"))]
    pub(super) fn probe_drag(&mut self, id: u32, x: f32, y: f32) -> Option<(i32, i32)> {
        let index = self.screens.iter().position(|s| s.id == id)?;
        let fit = self.fit((410., 280.))?;
        let start = self.screens[index].rect();
        self.begin_drag(index, (0., 0.), fit);
        let from = fit.project(start);
        let to = fit.project(Rect { x, y, ..start });
        self.drag_to((to.x - from.x, to.y - from.y));
        self.end_drag();
        let target = self.proposal?.snap.rect;
        self.applying.then_some((target.x as i32, target.y as i32))
    }

    fn begin_drag(&mut self, index: usize, pointer: (f32, f32), fit: Fit) {
        if let Some(screen) = self.screens.get(index)
            && self.drag.is_none()
            && self.can_move(screen)
        {
            self.selected = Some(screen.id);
            self.settle = None;
            self.drag = Some(Drag {
                index,
                pointer,
                source: screen.rect(),
                fit,
            });
        }
    }

    fn snap(
        &self,
        index: usize,
        desired: (f32, f32),
        preferred: Option<Edge>,
    ) -> Option<placement::Snap> {
        let rects: Vec<_> = self.screens.iter().map(Screen::rect).collect();
        nearest_snap(&rects, index, desired, preferred)
    }

    fn drag_to(&mut self, pointer: (f32, f32)) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        let (dx, dy) = drag
            .fit
            .desktop_delta(pointer.0 - drag.pointer.0, pointer.1 - drag.pointer.1);
        let desired = (drag.source.x + dx, drag.source.y + dy);
        if self.proposal.is_none()
            && (pointer.0 - drag.pointer.0).hypot(pointer.1 - drag.pointer.1) < 3.
        {
            return false;
        }
        let Some(snap) = self.snap(drag.index, desired, None) else {
            return false;
        };
        let proposal = Proposal {
            index: drag.index,
            snap,
        };
        self.proposal.replace(proposal) != Some(proposal)
    }

    fn commit_proposal(&mut self, fit: Fit, keyboard: bool) -> bool {
        let Some(proposal) = self.proposal.take() else {
            return false;
        };
        let screen = &mut self.screens[proposal.index];
        let target = proposal.snap.rect;
        if screen.rect() == target {
            return false;
        }
        self.error = None;
        self.selected = Some(screen.id);
        self.settle = Some(Settle {
            start: Instant::now(),
            from_fit: fit,
            from_screen: keyboard.then_some((screen.id, screen.rect())),
            guide: (!keyboard).then_some(proposal.snap.seam),
        });
        if self.fixture.is_some() {
            (screen.x, screen.y) = (target.x, target.y);
        } else {
            self.applying = true;
            self.proposal = Some(proposal);
        }
        true
    }

    fn end_drag(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.commit_proposal(drag.fit, false);
        true
    }

    pub(super) fn cancel_interaction(&mut self) -> bool {
        if self.drag.take().is_some() {
            self.proposal = None;
            return true;
        }
        self.settle.take().is_some()
    }

    fn move_with_key(&mut self, index: usize, edge: Edge, nudge: bool, fit: Fit) -> bool {
        let Some(screen) = self.screens.get(index) else {
            return false;
        };
        if self.drag.is_some() || !self.can_move(screen) {
            return false;
        }
        let (dx, dy) = fit.desktop_delta(6., 6.);
        let offset = if nudge {
            match edge {
                Edge::Left => (-dx, 0.),
                Edge::Right => (dx, 0.),
                Edge::Top => (0., -dy),
                Edge::Bottom => (0., dy),
            }
        } else {
            (0., 0.)
        };
        let Some(snap) = self.snap(
            index,
            (screen.x + offset.0, screen.y + offset.1),
            (!nudge).then_some(edge),
        ) else {
            return false;
        };
        self.proposal = Some(Proposal { index, snap });
        self.commit_proposal(fit, true)
    }
}

impl Desktop {
    #[cfg(windows)]
    pub(super) fn sync_displays(&mut self, cx: &mut Context<Self>) {
        if self.page != super::Page::Arrangement || self.preview.is_some() {
            return;
        }
        let host = self.hosting();
        let active: std::collections::BTreeMap<_, _> = host
            .as_ref()
            .into_iter()
            .flat_map(|host| host.read(cx).active_extensions())
            .filter_map(|(id, pin)| {
                self.trusted
                    .get(&pin)
                    .map(|device| (id, device.name.clone()))
            })
            .collect();
        let screens = display_platform_windows::topology::displays()
            .into_iter()
            .map(|display| Screen {
                id: display.id,
                lease_id: display.lease_id,
                dpi: Some(display.dpi),
                name: active.get(&display.id).cloned().unwrap_or(display.name),
                x: display.x as f32,
                y: display.y as f32,
                width: display.width as f32,
                height: display.height as f32,
                pixel_width: display.width,
                pixel_height: display.height,
                refresh_millihertz: display.refresh_millihertz,
                main: display.main,
                remote: display.lease_id.is_some(),
                mirrors: None,
            })
            .collect();
        if self.arrangement.update_production(screens, false) {
            cx.notify();
        }
    }

    fn submit_arrangement(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.preview.is_none()
            && self.arrangement.applying
            && let Some(proposal) = self.arrangement.proposal
        {
            let id = self.arrangement.screens[proposal.index].id;
            let target = proposal.snap.rect;
            self.apply_arrangement(id, target.x as i32, target.y as i32, cx);
        }
        #[cfg(windows)]
        if self.preview.is_none()
            && self.arrangement.applying
            && let Some(proposal) = self.arrangement.proposal
        {
            let screen = &self.arrangement.screens[proposal.index];
            let target = proposal.snap.rect;
            let result = screen
                .lease_id
                .ok_or_else(|| "Display disconnected.".to_owned())
                .and_then(|generation| {
                    display_platform_windows::topology::move_display(
                        screen.id,
                        generation,
                        target.x as i32,
                        target.y as i32,
                    )
                });
            self.arrangement.finish_apply(result.err());
            self.sync_displays(cx);
        }
        cx.notify();
    }

    pub(super) fn current_workspace(
        &self,
        pin: super::Pin,
        cx: &Context<Self>,
    ) -> Option<(u32, u32)> {
        let id = if self.preview.is_some() {
            PREVIEW_REMOTE
        } else {
            let host = self.hosting()?;
            host.read(cx)
                .active_extensions()
                .find_map(|(id, peer)| (peer == pin).then_some(id))?
        };
        self.arrangement
            .screens
            .iter()
            .find(|screen| screen.id == id && screen.remote)
            .map(|screen| (screen.width as u32, screen.height as u32))
    }

    pub(super) fn arrangement_page(
        &self,
        p: Palette,
        motion_enabled: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let layout = &self.arrangement;
        let selected = layout
            .screens
            .iter()
            .find(|screen| Some(screen.id) == layout.selected);
        let preview = self.preview.is_some();
        let subtitle = if layout.applying {
            "Applying display arrangement…"
        } else if layout.pending {
            "Reading display arrangement…"
        } else if layout.screens.iter().any(|screen| layout.can_move(screen)) {
            if preview {
                "Drag a display to arrange your workspace."
            } else {
                "Drag an extension to arrange your workspace."
            }
        } else if layout.live_mirror
            || (cfg!(windows)
                && self
                    .hosting()
                    .is_some_and(|host| host.read(cx).active_mirror().is_some()))
        {
            "The receiver mirrors a host display."
        } else if preview {
            "Select a display to see its details."
        } else if layout
            .screens
            .iter()
            .any(|screen| screen.remote && screen.main)
        {
            "Choose a different main display to move this one."
        } else if layout.screens.iter().any(|screen| screen.mirrors.is_some()) {
            "Turn off mirroring to arrange displays."
        } else if layout.screens.iter().any(|screen| screen.remote) {
            "This arrangement cannot be moved safely."
        } else if cfg!(target_os = "macos") {
            "Extend your desktop to arrange a display."
        } else if layout.screens.is_empty() {
            "Display geometry is unavailable."
        } else {
            "Arrange your displays in Windows Settings."
        };
        let message = if layout.applying || layout.pending {
            detail(subtitle, p)
        } else if let Some(error) = &layout.error {
            detail(error.clone(), p).text_color(p.error)
        } else {
            detail(
                self.notice
                    .as_ref()
                    .map_or(subtitle, |(message, _)| message)
                    .to_owned(),
                p,
            )
            .truncate()
        };
        let header = div()
            .h(px(46.))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(title("Arrangement"))
                    .child(message),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_shrink_0()
                    .when(preview, |header| {
                        header.child(
                            detail("Design preview", p)
                                .px_2()
                                .py_1()
                                .rounded(px(design::RADIUS))
                                .bg(p.elevated),
                        )
                    })
                    .when(!preview && !layout.applying && !layout.pending, |header| {
                        #[cfg(windows)]
                        let header = header.child(design::button(
                            "windows-display-settings",
                            "Windows display settings…",
                            p,
                            Button::Quiet,
                            cx,
                            |_, _, cx| cx.open_url("ms-settings:display"),
                        ));
                        if let Some(host) = self.hosting() {
                            let host = host.read(cx);
                            let pin = selected
                                .and_then(|screen| {
                                    host.active_extensions()
                                        .find_map(|(id, pin)| (id == screen.id).then_some(pin))
                                })
                                .or_else(|| host.active_mirror());
                            if let Some(pin) = pin {
                                return header.child(design::button(
                                    "display-settings",
                                    "Display settings…",
                                    p,
                                    Button::Quiet,
                                    cx,
                                    move |view, _, cx| view.open_display_settings(pin, cx),
                                ));
                            }
                        }
                        header
                    }),
            );
        let viewport = window.viewport_size();
        let toolbar = if self
            .preview
            .as_ref()
            .is_some_and(|preview| !preview.toolbar_hidden)
        {
            design::PREVIEW_BAR_HEIGHT
        } else {
            0.
        };
        let chrome = if cfg!(target_os = "macos") { 30. } else { 0. };
        let workspace_padding = if cfg!(target_os = "macos") { 14. } else { 20. } + 18.;
        let details_height = if selected.is_some() { 64. } else { 0. };
        let canvas_size = (
            (f32::from(viewport.width) - design::SIDEBAR_WIDTH - 44.).max(100.),
            (f32::from(viewport.height)
                - chrome
                - toolbar
                - workspace_padding
                - 58.
                - details_height)
                .max(100.),
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(self.arrangement_canvas(canvas_size, p, motion_enabled, window, cx))
            .when_some(selected, |page, screen| {
                page.child(design::grouped_surface(
                    [div()
                        .h(px(50.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon("display", p.accent, 18.).flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(heading(screen.name.clone()).truncate())
                                .child(detail(screen.role(), p)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_right()
                                .child(detail(screen.logical_size(), p).text_color(p.text))
                                .child(detail(screen.mode_label(), p)),
                        )],
                    p,
                ))
            })
    }

    fn arrangement_canvas(
        &self,
        dimensions: (f32, f32),
        p: Palette,
        motion_enabled: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let layout = &self.arrangement;
        // A large extension may need to travel farther than the canvas width
        // to dock on the opposite side. Track that gesture until mouse-up,
        // even if the pointer crosses the canvas edge.
        let drag = layout.drag.map(|_| {
            cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                let changed = if event.dragging() && window.is_window_active() {
                    view.arrangement
                        .drag_to((event.position.x.into(), event.position.y.into()))
                } else {
                    // An interrupted gesture may never send a mouse-up.
                    view.arrangement.drag.is_some() && view.arrangement.cancel_interaction()
                };
                if changed {
                    cx.notify();
                }
            })
        });
        let grid = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                if let Some(drag) = drag {
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase.capture() {
                            drag(event, window, cx);
                        }
                    });
                }
                let grid = gpui::Rgba {
                    a: 0.55,
                    ..p.border
                };
                for x in (22..f32::from(bounds.size.width) as u32).step_by(22) {
                    for y in (22..f32::from(bounds.size.height) as u32).step_by(22) {
                        let center = point(
                            bounds.origin.x + px(x as f32),
                            bounds.origin.y + px(y as f32),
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
            .w_full()
            .h(px(dimensions.1))
            .rounded(px(design::PANEL_RADIUS))
            .overflow_hidden()
            .bg(p.elevated)
            .child(grid)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(design::PANEL_RADIUS))
                    .border_1()
                    .border_color(p.border),
            );
        let Some(fit) = layout.fit(dimensions) else {
            return canvas.flex().items_center().justify_center().child(detail(
                if layout.pending {
                    "Reading display arrangement…"
                } else {
                    "Display geometry is unavailable."
                },
                p,
            ));
        };
        let transition = layout.settle.as_ref().and_then(|settle| {
            let elapsed = settle.start.elapsed();
            (motion_enabled && elapsed < SETTLE).then(|| {
                window.request_animation_frame();
                (
                    settle,
                    motion::ease_out(elapsed.as_secs_f32() / SETTLE.as_secs_f32()),
                )
            })
        });
        let drawing_fit = transition.map_or(fit, |(settle, t)| settle.from_fit.interpolate(fit, t));
        let guide = layout
            .proposal
            .filter(|_| layout.drag.is_some())
            .map(|proposal| (proposal.snap.seam, 0.86))
            .or_else(|| {
                transition.and_then(|(settle, t)| settle.guide.map(|seam| (seam, 0.86 * (1. - t))))
            });
        canvas
            .children(
                layout
                    .screens
                    .iter()
                    .enumerate()
                    .filter(|(_, screen)| layout.coincident_mirror_source(screen).is_none())
                    .map(|(index, screen)| {
                        let target = layout.visible_rect(index);
                        let mut rect = drawing_fit.project(target);
                        if let Some((settle, t)) = transition
                            && let Some((id, from)) = settle.from_screen
                            && id == screen.id
                        {
                            let from = drawing_fit.project(from);
                            rect.x = lerp(from.x, rect.x, t);
                            rect.y = lerp(from.y, rect.y, t);
                        }
                        self.arrangement_tile(index, rect, drawing_fit, p, cx)
                    }),
            )
            .when_some(guide, |canvas, ((a, b), opacity)| {
                canvas.child(alignment_guide(
                    (drawing_fit.point(a), drawing_fit.point(b)),
                    p,
                    opacity,
                ))
            })
            .when(
                layout.screens.iter().any(|screen| layout.can_move(screen)),
                |canvas| {
                    let end = |view: &mut Self,
                               event: &MouseUpEvent,
                               window: &mut Window,
                               cx: &mut Context<Self>| {
                        if !window.is_window_active() {
                            if view.arrangement.cancel_interaction() {
                                cx.notify();
                            }
                            return;
                        }
                        view.arrangement
                            .drag_to((event.position.x.into(), event.position.y.into()));
                        if view.arrangement.end_drag() {
                            view.submit_arrangement(cx);
                        }
                    };
                    canvas
                        .on_mouse_up(MouseButton::Left, cx.listener(end))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(end))
                },
            )
    }

    fn arrangement_tile(
        &self,
        index: usize,
        rect: Rect,
        fit: Fit,
        p: Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let screen = &self.arrangement.screens[index];
        let id = screen.id;
        let lease = screen.lease_id;
        let current = move |view: &Desktop| {
            view.arrangement
                .screens
                .get(index)
                .is_some_and(|screen| screen.id == id && screen.lease_id == lease)
        };
        let mirrors =
            self.arrangement.screens.iter().filter(|candidate| {
                self.arrangement.coincident_mirror_source(candidate) == Some(id)
            });
        let selected = self.arrangement.selected == Some(id)
            || mirrors
                .clone()
                .any(|mirror| self.arrangement.selected == Some(mirror.id));
        let can_drag = self.arrangement.can_move(screen);
        on_activate(
            control(("arrangement-screen", u64::from(id)), p, Button::Secondary)
                .absolute()
                .left(px(rect.x))
                .top(px(rect.y))
                .w(px(rect.width))
                .min_h(px(0.))
                .h(px(rect.height))
                .overflow_hidden()
                .flex_col()
                .gap(px(2.))
                .px_2()
                .py_0()
                .rounded(px(6.))
                .border_color(if selected { p.accent } else { p.border })
                .bg(if selected { p.tint } else { p.surface })
                .when(screen.main && rect.height > 24., |tile| {
                    tile.child(
                        div()
                            .absolute()
                            .top(px(5.))
                            .left(px(6.))
                            .right(px(6.))
                            .h(px(2.))
                            .rounded(px(1.))
                            .bg(if selected { p.accent } else { p.muted }),
                    )
                })
                .when(rect.width >= 45. && rect.height >= 24., |tile| {
                    tile.child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if selected { p.accent } else { p.text })
                            .child(screen.name.clone()),
                    )
                })
                .children(mirrors.map(|mirror| {
                    let id = mirror.id;
                    design::button(
                        ("arrangement-mirror", u64::from(id)),
                        format!("{} · Mirror", mirror.name),
                        p,
                        if self.arrangement.selected == Some(id) {
                            Button::Selected
                        } else {
                            Button::Quiet
                        },
                        cx,
                        move |view: &mut Desktop, _, cx| {
                            cx.stop_propagation();
                            view.arrangement.selected = Some(id);
                            cx.notify();
                        },
                    )
                })),
            cx,
            move |view, _, cx| {
                if current(view) {
                    view.arrangement.selected = Some(id);
                    cx.notify();
                }
            },
        )
        .when(can_drag, |tile| {
            tile.cursor_grab()
                .when(
                    self.arrangement
                        .drag
                        .is_some_and(|drag| drag.index == index),
                    |tile| tile.cursor_grabbing(),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                        if !current(view) {
                            return;
                        }
                        view.arrangement.begin_drag(
                            index,
                            (event.position.x.into(), event.position.y.into()),
                            fit,
                        );
                        cx.notify();
                    }),
                )
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    let edge = match event.keystroke.key.as_str() {
                        "left" => Edge::Left,
                        "right" => Edge::Right,
                        "up" => Edge::Top,
                        "down" => Edge::Bottom,
                        _ => return,
                    };
                    cx.stop_propagation();
                    if current(view)
                        && view.arrangement.move_with_key(
                            index,
                            edge,
                            event.keystroke.modifiers.shift,
                            fit,
                        )
                    {
                        view.submit_arrangement(cx);
                    }
                }))
        })
    }
}

fn alignment_guide((a, b): Seam, p: Palette, opacity: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let vertical = (a.0 - b.0).abs() < 0.1;
            let line = if vertical {
                size(px(1.5), px((a.1 - b.1).abs()))
            } else {
                size(px((a.0 - b.0).abs()), px(1.5))
            };
            let center = bounds.origin + point(px((a.0 + b.0) * 0.5), px((a.1 + b.1) * 0.5));
            window.paint_quad(fill(
                gpui::Bounds::centered_at(center, line),
                gpui::Rgba {
                    a: opacity,
                    ..p.accent
                },
            ));
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANVAS: (f32, f32) = (590., 365.);

    fn leased(layout: PreviewLayout) -> Vec<Screen> {
        let mut screens = Arrangement::preview(layout).screens;
        for screen in screens.iter_mut().filter(|screen| screen.remote) {
            screen.lease_id = Some(1);
        }
        screens
    }

    #[test]
    fn fitting_preserves_negative_positions_and_aspect_ratios() {
        let arrangement = Arrangement::preview(PreviewLayout::Left);
        let fit = arrangement.fit(CANVAS).unwrap();
        let main = fit.project(arrangement.screens[0].rect());
        let remote = fit.project(arrangement.screens[1].rect());

        assert!((remote.x + remote.width - main.x).abs() < 0.01);
        assert!((main.width / main.height - 1512. / 982.).abs() < 0.01);
        assert!(remote.x >= 0. && main.x + main.width <= CANVAS.0);
        assert!(arrangement.fit((410., 280.)).unwrap().scale < fit.scale);
    }

    #[test]
    fn preview_drag_snaps_with_a_partial_offset_and_freezes_fit() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        let initial_main = arrangement.screens[0].rect();
        let fit = arrangement.fit(CANVAS).unwrap();
        arrangement.begin_drag(1, (0., 0.), fit);
        assert!(arrangement.drag_to((0., 40.)));
        assert!(arrangement.proposal.is_some());
        assert_eq!(arrangement.fit((410., 280.)).unwrap().scale, fit.scale);
        assert_eq!(arrangement.screens[0].rect(), initial_main);
        assert_eq!(arrangement.visible_rect(1).x, initial_main.width);
        assert!(arrangement.visible_rect(1).y > 131.);
        assert!(arrangement.end_drag());
        assert!(arrangement.settle.is_some());
        assert!(!arrangement.applying);
        assert!(arrangement.screens[1].y > 131.);
    }

    #[test]
    fn escape_and_click_without_drag_never_submit_a_change() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        let initial = arrangement.screens[1].rect();
        let fit = arrangement.fit(CANVAS).unwrap();
        arrangement.begin_drag(1, (0., 0.), fit);
        assert!(arrangement.drag_to((0., 40.)));
        assert!(arrangement.cancel_interaction());
        assert_eq!(arrangement.screens[1].rect(), initial);

        let mut live = Arrangement::production(leased(PreviewLayout::Right), false);
        live.begin_drag(1, (0., 0.), fit);
        assert!(!live.drag_to((2., 1.)));
        assert!(live.end_drag());
        assert!(!live.applying);
        live.begin_drag(1, (0., 0.), fit);
        assert!(live.drag_to((0., 50.)));
        assert!(live.cancel_interaction());
        assert!(!live.end_drag());
        assert!(!live.applying);
        assert_eq!(live.visible_rect(1), initial);
    }

    #[test]
    fn physical_and_mirrored_displays_cannot_be_moved() {
        let screens = leased(PreviewLayout::Multiple);
        let mut live = Arrangement::production(screens.clone(), false);
        let fit = live.fit(CANVAS).unwrap();
        assert!(!live.move_with_key(0, Edge::Bottom, false, fit));
        assert!(!live.move_with_key(1, Edge::Bottom, false, fit));
        live.selected = Some(screens[0].id);
        live.begin_drag(2, (0., 0.), fit);
        assert_eq!(live.selected, Some(screens[2].id));
        assert!(live.drag_to((0., 30.)));
        assert!(live.end_drag());
        assert!(live.applying);
        assert_eq!(live.screens, screens);
        assert_eq!(live.visible_rect(2).x, screens[0].width);
        assert!(live.visible_rect(2).y > screens[2].y);
        assert!(!live.move_with_key(2, Edge::Top, false, fit));
        assert!(!live.end_drag());

        for layout in [PreviewLayout::SystemMirror, PreviewLayout::Offline] {
            let blocked = Arrangement::production(leased(layout), false);
            assert!(
                blocked
                    .screens
                    .iter()
                    .all(|screen| !blocked.can_move(screen))
            );
        }
        let mut blocked = Arrangement::production(screens, true);
        assert!(blocked.can_move(&blocked.screens[2]));
        blocked.screens[0].main = false;
        blocked.screens[2].main = true;
        assert!(!blocked.can_move(&blocked.screens[2]));
    }

    #[test]
    fn each_extension_can_move_and_a_surviving_extension_keeps_its_geometry() {
        let mut screens = leased(PreviewLayout::TwoRemotes);
        let stationary = screens.clone();
        let mut live = Arrangement::production(screens.clone(), false);
        for index in [1, 2] {
            assert!(live.can_move(&screens[index]));
            let fit = live.fit(CANVAS).unwrap();
            live.begin_drag(index, (0., 0.), fit);
            assert!(live.drag_to((32., 20.)));
            assert!(live.end_drag());
            let proposal = live.proposal.unwrap();
            assert_eq!(proposal.index, index);
            assert_ne!(proposal.snap.rect, screens[index].rect());
            assert_eq!(live.screens, stationary);
            live.finish_apply(None);
        }
        screens.remove(1);
        assert!(live.update_production(screens.clone(), false));
        assert_eq!(live.screens, screens);
        assert!(live.can_move(&screens[1]));
    }

    #[test]
    fn unchanged_poll_retains_drag_but_external_changes_cancel_it() {
        let mut screens = leased(PreviewLayout::Right);
        let mut live = Arrangement::production(screens.clone(), false);
        let fit = live.fit(CANVAS).unwrap();
        live.begin_drag(1, (0., 0.), fit);
        assert!(live.drag_to((0., 40.)));
        assert!(!live.update_production(screens.clone(), false));
        assert!(live.drag.is_some());
        assert!(live.proposal.is_some());
        screens[1].y = -300.;
        assert!(live.update_production(screens.clone(), false));
        assert!(live.proposal.is_none());
        assert!(!live.end_drag());
        assert!(!live.applying);
        assert_eq!(live.visible_rect(1), screens[1].rect());
        live.begin_drag(1, (0., 0.), fit);
        assert!(live.drag_to((0., 20.)));
        screens[1].lease_id = Some(2);
        assert!(live.update_production(screens.clone(), false));
        assert!(!live.end_drag());
        assert!(!live.applying);
        live.begin_drag(1, (0., 0.), fit);
        assert!(live.drag_to((0., 20.)));
        screens.pop();
        assert!(live.update_production(screens, false));
        assert!(!live.end_drag());
        assert!(!live.applying);
    }

    #[test]
    fn verified_snapshot_controls_real_placement_and_errors_survive_polling() {
        let mut screens = leased(PreviewLayout::Right);
        let mut live = Arrangement::production(screens.clone(), false);
        let fit = live.fit(CANVAS).unwrap();
        let initial = screens[1].rect();
        assert!(live.move_with_key(1, Edge::Left, false, fit));
        assert_eq!(live.screens[1].rect(), initial);
        assert!(live.applying);
        assert!(!live.update_production(screens.clone(), false));
        assert_eq!(live.visible_rect(1).x, -initial.width);
        live.finish_apply(Some("macOS rejected this layout.".into()));
        assert_eq!(live.visible_rect(1), initial);
        assert!(!live.update_production(screens.clone(), false));
        assert!(live.error.is_some());
        assert!(live.move_with_key(1, Edge::Top, false, fit));
        assert!(live.error.is_none());
        let target = live.visible_rect(1);
        assert_eq!(target.y, -initial.height);
        (screens[1].x, screens[1].y) = (target.x, target.y);
        assert!(live.update_production(screens, false));
        assert!(!live.can_move(&live.screens[1]));
        live.finish_apply(None);
        assert!(live.can_move(&live.screens[1]));
        assert_eq!(live.visible_rect(1), target);
    }

    #[test]
    fn unrelated_or_retired_displays_keep_their_identity_but_cannot_move() {
        let mut live =
            Arrangement::production(Arrangement::preview(PreviewLayout::Right).screens, false);
        let fit = live.fit(CANVAS).unwrap();
        assert!(live.screens[1].remote);
        live.begin_drag(1, (0., 0.), fit);
        assert!(!live.drag_to((-250., 10.)));
        assert!(!live.move_with_key(1, Edge::Left, false, fit));
        assert!(!live.applying);
        live.screens[1].lease_id = Some(1);
        live.screens[0].width = 1512.25;
        assert!(!live.can_move(&live.screens[1]));
    }

    #[test]
    fn compact_canvas_reaches_all_edges_with_large_extension_and_partial_offsets() {
        let mut screens = leased(PreviewLayout::Right);
        screens[1].width = 2732.;
        screens[1].height = 2048.;
        let mut live = Arrangement::production(screens, false);
        for (x, y) in [
            (-2732., -210.),
            (117., -2048.),
            (1512., 382.),
            (-300., 982.),
        ] {
            let fit = live.fit((410., 280.)).unwrap();
            let start = live.screens[1].rect();
            live.begin_drag(1, (0., 0.), fit);
            let a = fit.project(start);
            let b = fit.project(Rect { x, y, ..start });
            assert!(live.drag_to((b.x - a.x, b.y - a.y)));
            assert!(live.end_drag());
            let proposal = live.visible_rect(1);
            assert_eq!((proposal.x, proposal.y), (x, y));
            let mut snapshot = live.screens.clone();
            snapshot[1].x = x;
            snapshot[1].y = y;
            live.finish_apply(None);
            assert!(live.update_production(snapshot, false));
        }
    }

    #[test]
    fn native_ipad_uses_os_bounds_even_when_backing_pixels_change() {
        let mut screens = leased(PreviewLayout::Left);
        let remote = &mut screens[1];
        (remote.x, remote.y) = (-1366., 0.);
        (remote.width, remote.height) = (1366., 1024.);
        (remote.pixel_width, remote.pixel_height) = (2732, 2048);
        let mut live = Arrangement::production(screens, false);
        let fit = live.fit(CANVAS).unwrap();
        let main = fit.project(live.screens[0].rect());
        let ipad = fit.project(live.screens[1].rect());
        assert_eq!(live.screens[0].logical_size(), "1512 × 982 pt");
        assert_eq!(live.screens[0].mode_label(), "3024 × 1964 px · 120 Hz");
        assert_eq!(live.screens[1].logical_size(), "1366 × 1024 pt");
        assert_eq!(live.screens[1].mode_label(), "2732 × 2048 px · 60 Hz");
        assert!((ipad.width / main.width - 1366. / 1512.).abs() < 0.001);
        assert!((ipad.height / main.height - 1024. / 982.).abs() < 0.001);
        assert!((ipad.x + ipad.width - main.x).abs() < 0.001);
        assert_eq!(ipad.y, main.y);

        let mut snapshot = live.screens.clone();
        snapshot[1].pixel_width = 1366;
        snapshot[1].pixel_height = 1024;
        assert!(live.update_production(snapshot, false));
        let updated = live.fit(CANVAS).unwrap();
        assert_eq!(live.screens[1].resolution(), "1366 × 1024");
        assert_eq!(updated.project(live.screens[0].rect()), main);
        assert_eq!(updated.project(live.screens[1].rect()), ipad);
    }

    #[test]
    fn preview_matches_virtual_display_points_at_all_mobile_modes() {
        for (width, height, scale) in [
            (1280, 720, 1.),
            (1920, 1080, 1.),
            (2560, 1440, 1.),
            (2732, 2048, 2.),
        ] {
            let mut layout = Arrangement::default();
            let mode = DisplayMode {
                width,
                height,
                refresh_millihertz: 60_000,
            };
            layout.ensure_preview(PreviewLayout::Right, Some(("Tablet", mode)));
            let remote = &layout.screens[1];
            assert_eq!(remote.width, f32::from(width) / scale);
            assert_eq!(remote.height, f32::from(height) / scale);
            assert_eq!(layout.preview_remote_resolution(), Some((width, height)));
            for bounds in [CANVAS, (410., 280.)] {
                let fit = layout.fit(bounds).unwrap();
                let a = fit.project(layout.screens[0].rect());
                let b = fit.project(remote.rect());
                assert!((b.width / a.width - remote.width / 1512.).abs() < 0.001);
                assert!((b.height / a.height - remote.height / 982.).abs() < 0.001);
                assert!(a.x >= CANVAS_MARGIN - 0.01);
                assert!(b.x + b.width <= bounds.0 - CANVAS_MARGIN + 0.01);
                assert!((b.width / b.height - remote.width / remote.height).abs() < 0.001);
                assert!((a.x + a.width - b.x).abs() < 0.01);
                assert!((a.y + a.height / 2. - b.y - b.height / 2.).abs() < 0.01);
            }
        }
    }

    #[test]
    fn dragging_in_canvas_points_preserves_desktop_offsets_and_crossing_ranges() {
        let mut screens = leased(PreviewLayout::Right);
        screens[1].width = 2560.;
        screens[1].height = 1440.;
        screens[1].y = (982. - 1440.) / 2.;
        screens.reverse();
        let mut layout = Arrangement::production(screens, false);
        let fit = layout.fit(CANVAS).unwrap();
        let host = layout.visible_rect(1);
        let main = fit.project(host);
        let remote = fit.project(layout.visible_rect(0));
        // Use the host scale to drag a differently sized extension 606 desktop points.
        layout.begin_drag(0, (0., 0.), fit);
        assert!(layout.drag_to((0., main.height * 606. / host.height)));
        let target = layout.visible_rect(0);
        assert_eq!((target.x, target.y), (1512., 377.));
        let (start, end) = layout.proposal.unwrap().snap.seam;
        let (x, y) = fit.point(start);
        let (right, bottom) = fit.point(end);
        assert!((x - remote.x).abs() < 0.001);
        assert!((right - main.x - main.width).abs() < 0.001);
        assert!((y - fit.project(target).y).abs() < 0.001);
        assert!((bottom - main.y - main.height).abs() < 0.001);
        assert!(((bottom - y) / main.height - 605. / 982.).abs() < 0.001);
        assert!(((bottom - y) / remote.height - 605. / 1440.).abs() < 0.001);
        assert_eq!(layout.screens[0].y, -229.);
    }

    #[test]
    fn complex_topologies_preserve_origins_and_sizes_relative_to_the_main_display() {
        for fixture in [
            PreviewLayout::Multiple,
            PreviewLayout::TwoRemotes,
            PreviewLayout::SystemMirror,
        ] {
            let layout = Arrangement::preview(fixture);
            let fit = layout.fit(CANVAS).unwrap();
            let main = fit.project(layout.screens[0].rect());
            let scale = main.width / layout.screens[0].width;
            for screen in &layout.screens[1..] {
                let tile = fit.project(screen.rect());
                assert!((tile.x - main.x - screen.x * scale).abs() < 0.001);
                assert!((tile.y - main.y - screen.y * scale).abs() < 0.001);
                assert!((tile.width - screen.width * scale).abs() < 0.001);
                assert!((tile.height - screen.height * scale).abs() < 0.001);
            }
        }
    }

    #[test]
    fn keyboard_docks_and_nudges_without_changing_other_screens() {
        let mut arrangement = Arrangement::preview(PreviewLayout::Right);
        let main = arrangement.screens[0].rect();
        let fit = arrangement.fit(CANVAS).unwrap();
        assert!(arrangement.move_with_key(1, Edge::Top, false, fit));
        let remote = arrangement.screens[1].rect();
        assert_eq!(remote.y + remote.height, main.y);
        assert!(arrangement.move_with_key(1, Edge::Left, true, fit));
        assert!(arrangement.screens[1].x < remote.x);
        assert_eq!(arrangement.screens[0].rect(), main);
    }

    #[test]
    fn mirror_and_offline_have_no_independent_remote_and_use_actual_pixel_labels() {
        for fixture in [PreviewLayout::Mirror, PreviewLayout::Offline] {
            let arrangement = Arrangement::preview(fixture);
            assert_eq!(arrangement.screens.len(), 1);
            assert!(arrangement.preview_remote_resolution().is_none());
            let main = &arrangement.screens[0];
            assert!(!arrangement.can_move(main));
            assert_eq!(main.resolution(), "3024 × 1964");
            assert_eq!(main.refresh().as_deref(), Some("120 Hz"));
        }
    }

    #[test]
    fn coincident_mirrors_share_a_canvas_slot_and_keep_separate_details() {
        let arrangement = Arrangement::preview(PreviewLayout::SystemMirror);
        let (main, mirror) = (&arrangement.screens[0], &arrangement.screens[1]);
        assert_eq!(arrangement.coincident_mirror_source(mirror), Some(main.id));
        assert_ne!(main.resolution(), mirror.resolution());
        assert_eq!(mirror.role(), "Mirrored display");
        assert!(!arrangement.can_move(main));
        assert!(!arrangement.can_move(mirror));
    }

    #[test]
    fn session_preview_uses_the_connected_device_and_preserves_its_placement() {
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 30_000,
        };
        let mut arrangement = Arrangement::default();
        arrangement.ensure_preview(PreviewLayout::Right, Some(("Office Mac", mode)));
        let remote = &arrangement.screens[1];
        assert_eq!(remote.name, "Office Mac");
        assert_eq!(remote.resolution(), "1280 × 720");
        assert_eq!(remote.refresh().as_deref(), Some("30 Hz"));
        let fit = arrangement.fit(CANVAS).unwrap();
        assert!(arrangement.move_with_key(1, Edge::Left, false, fit));
        let moved = arrangement.screens[1].rect();
        arrangement.ensure_preview(PreviewLayout::Right, Some(("Office Mac", mode)));
        assert_eq!(arrangement.screens[1].rect(), moved);
    }
}
