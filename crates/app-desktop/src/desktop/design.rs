use display_core::config::Appearance;
use display_discovery::OperatingSystem;
use gpui::{
    AppContext, AssetSource, Context, Div, ElementId, FontWeight, Rgba, Stateful, Window,
    WindowAppearance, div, prelude::*, px, rgb, svg,
};
use std::{borrow::Cow, rc::Rc};

pub(super) const RADIUS: f32 = 7.;
pub(super) const PANEL_RADIUS: f32 = 10.;
pub(super) const SIDEBAR_WIDTH: f32 = 164.;
pub(super) const WINDOW_WIDTH: f32 = 800.;
pub(super) const WINDOW_HEIGHT: f32 = 540.;
pub(super) const MIN_WINDOW_WIDTH: f32 = 640.;
pub(super) const MIN_WINDOW_HEIGHT: f32 = 460.;
pub(super) const PREVIEW_BAR_HEIGHT: f32 = 36.;

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub background: Rgba,
    pub sidebar: Rgba,
    pub surface: Rgba,
    pub elevated: Rgba,
    pub text: Rgba,
    pub secondary: Rgba,
    pub muted: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    pub tint: Rgba,
    pub hover: Rgba,
    pub button_text: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub error: Rgba,
}

impl Palette {
    pub fn new(preference: Appearance, appearance: WindowAppearance) -> Self {
        let dark = match preference {
            Appearance::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Appearance::Dark => true,
            Appearance::Light => false,
        };
        if dark {
            Self {
                background: rgb(0x1a1c20),
                sidebar: rgb(0x15171a),
                surface: rgb(0x222429),
                elevated: rgb(0x2b2d32),
                text: rgb(0xf4f1ec),
                secondary: rgb(0xc5c0b9),
                muted: rgb(0xaaa49c),
                border: rgb(0x3c3d42),
                accent: rgb(0xf2ae89),
                tint: rgb(0x362921),
                hover: rgb(0x323338),
                button_text: rgb(0x281811),
                success: rgb(0x97ceb0),
                warning: rgb(0xe8bd83),
                error: rgb(0xf29792),
            }
        } else {
            Self {
                background: rgb(0xf9f8f5),
                sidebar: rgb(0xefede8),
                surface: rgb(0xffffff),
                elevated: rgb(0xf2efe9),
                text: rgb(0x242421),
                secondary: rgb(0x4f4d48),
                muted: rgb(0x62605b),
                border: rgb(0xdcd8d1),
                accent: rgb(0x8c4328),
                tint: rgb(0xf4e7dd),
                hover: rgb(0xeae6e0),
                button_text: rgb(0xffffff),
                success: rgb(0x2a684c),
                warning: rgb(0x87551e),
                error: rgb(0x9e3737),
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Button {
    Primary,
    Secondary,
    Quiet,
    Selected,
    Danger,
}

pub(super) fn control(id: impl Into<ElementId>, p: Palette, kind: Button) -> Stateful<Div> {
    let (surface, ink, edge) = match kind {
        Button::Primary => (p.accent, p.button_text, p.accent),
        Button::Secondary => (p.surface, p.text, p.border),
        Button::Quiet => (
            gpui::transparent_black().into(),
            p.secondary,
            gpui::transparent_black().into(),
        ),
        Button::Selected => (p.tint, p.accent, p.tint),
        Button::Danger => (p.error, p.button_text, p.error),
    };
    div()
        .id(id)
        .focusable()
        .tab_index(0)
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .cursor_pointer()
        .min_h(px(32.))
        .px(px(10.))
        .py(px(4.))
        .rounded(px(RADIUS))
        .border_1()
        .border_color(edge)
        .bg(surface)
        .text_color(ink)
        .text_size(px(13.))
        .line_height(px(17.))
        .font_weight(FontWeight::MEDIUM)
        .hover(move |s| {
            if matches!(kind, Button::Primary | Button::Danger) {
                s.opacity(0.88)
            } else {
                s.bg(p.hover)
            }
        })
        .active(|s| s.opacity(0.72))
        .focus(move |s| {
            s.border_color(if matches!(kind, Button::Primary | Button::Danger) {
                p.text
            } else {
                p.accent
            })
        })
}

pub(super) fn segments(p: Palette) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(RADIUS))
        .bg(p.elevated)
}

pub(super) fn segment(id: impl Into<ElementId>, p: Palette, selected: bool) -> Stateful<Div> {
    control(
        id,
        p,
        if selected {
            Button::Selected
        } else {
            Button::Quiet
        },
    )
    .min_h(px(27.))
    .px_2()
    .py(px(2.))
    .gap_1()
    .text_size(px(12.))
}

pub(super) fn on_activate<T: 'static>(
    element: Stateful<Div>,
    cx: &Context<T>,
    handler: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    let handler = Rc::new(handler);
    let click = handler.clone();
    element
        .on_click(cx.listener(move |view, _, window, cx| click(view, window, cx)))
        .on_key_down(
            cx.listener(move |view, key: &gpui::KeyDownEvent, window, cx| {
                if matches!(key.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    handler(view, window, cx);
                }
            }),
        )
}

pub(super) fn button<T: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    p: Palette,
    kind: Button,
    cx: &Context<T>,
    handler: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    on_activate(control(id, p, kind).child(label.into()), cx, handler)
}

pub(super) fn tooltip(element: Stateful<Div>, text: &'static str, p: Palette) -> Stateful<Div> {
    element.tooltip(move |_, cx| cx.new(|_| Tooltip { text, palette: p }).into())
}

struct Tooltip {
    text: &'static str,
    palette: Palette,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(self.palette.border)
            .bg(self.palette.surface)
            .text_color(self.palette.text)
            .text_size(px(12.))
            .child(self.text)
    }
}

pub(super) fn title(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(23.))
        .line_height(px(28.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub(super) fn heading(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(18.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub(super) fn detail(text: impl Into<gpui::SharedString>, p: Palette) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(p.muted)
        .child(text.into())
}

pub(super) fn dot(color: Rgba) -> Div {
    div().size(px(6.)).flex_shrink_0().rounded_full().bg(color)
}

pub(super) fn status(text: impl Into<gpui::SharedString>, color: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.))
        .text_size(px(11.))
        .text_color(color)
        .child(dot(color))
        .child(text.into())
}

pub(super) fn settings_row(name: &'static str, description: Option<&str>, p: Palette) -> Div {
    div()
        .min_h(px(38.))
        .py(px(2.))
        .flex()
        .justify_between()
        .items_center()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(13.)).line_height(px(17.)).child(name))
                .when_some(description.map(str::to_owned), |row, text| {
                    row.child(detail(text, p))
                }),
        )
}

pub(super) fn grouped_surface(rows: impl IntoIterator<Item = Div>, p: Palette) -> Div {
    let outline = Rgba {
        a: 0.75,
        ..p.border
    };
    let divider = Rgba {
        a: 0.60,
        ..p.border
    };
    div()
        .flex()
        .flex_col()
        .px_3()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(outline)
        .bg(p.surface)
        .children(
            rows.into_iter().enumerate().map(|(index, row)| {
                row.when(index > 0, |row| row.border_t_1().border_color(divider))
            }),
        )
}

pub(super) fn icon(name: &'static str, color: Rgba, size: f32) -> gpui::Svg {
    svg()
        .path(name)
        .size(px(size))
        .flex_shrink_0()
        .text_color(color)
}

pub(super) fn device_icon(os: Option<OperatingSystem>, p: Palette) -> Div {
    let glyph = if os == Some(OperatingSystem::Mac) {
        "laptop"
    } else {
        "display"
    };
    div()
        .size(px(32.))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, p.secondary, 17.))
}

pub(super) fn empty(
    icon_name: &'static str,
    title: &'static str,
    copy: &'static str,
    p: Palette,
) -> Div {
    div()
        .w_full()
        .min_h(px(56.))
        .py_2()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .size(px(34.))
                .flex_shrink_0()
                .rounded(px(RADIUS))
                .bg(p.tint)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(icon_name, p.accent, 18.)),
        )
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(heading(title))
                .child(detail(copy, p)),
        )
}

pub(super) fn panel(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(PANEL_RADIUS))
        .border_1()
        .border_color(p.border)
        .bg(p.surface)
}

pub(super) fn notification(message: impl Into<gpui::SharedString>, color: Rgba, p: Palette) -> Div {
    div()
        .min_h(px(38.))
        .p_2()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .text_color(p.secondary)
        .text_size(px(13.))
        .child(dot(color))
        .child(message.into())
}

pub(super) struct Assets;

impl AssetSource for Assets {
    fn load(&self, name: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        // Original line drawings, kept at one optical stroke weight.
        let shape = match name {
            "mark" => {
                r#"<rect x="2.5" y="4.5" width="13" height="10" rx="2"/><path d="M7 18h4M17.5 8.5h2a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2h-4a2 2 0 0 1-2-2v-1"/>"#
            }
            "display" => {
                r#"<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M12 17v3m-4 0h8"/>"#
            }
            "arrangement" => {
                r#"<rect x="2.5" y="8" width="9" height="11.5" rx="1.35"/><rect x="13.5" y="4.5" width="8" height="8.5" rx="1.35"/><path d="M5 10.8h4"/>"#
            }
            "laptop" => r#"<path d="M5 16V6a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v10m-16 0h18l1 3H2z"/>"#,
            "extend" => {
                r#"<rect x="2" y="5" width="11" height="10" rx="1.5"/><path d="M8 15v4m-2 0h4m6-12h4a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2h-4m2 0v2m-2 0h4"/>"#
            }
            "mirror" => {
                r#"<rect x="3" y="4" width="13" height="10" rx="1.5"/><path d="M9.5 8h10a1.5 1.5 0 0 1 1.5 1.5v7a1.5 1.5 0 0 1-1.5 1.5H8.5A1.5 1.5 0 0 1 7 16.5V16m7 2v2m-2 0h4"/>"#
            }
            "devices" => {
                r#"<rect x="3" y="4" width="12" height="11" rx="2"/><rect x="12" y="9" width="9" height="11" rx="2"/>"#
            }
            "settings" => r#"<path d="M5 6h14M5 12h14M5 18h14"/><path d="M9 4v4m6 2v4m-5 2v4"/>"#,
            "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
            "chevron" => r#"<path d="m9 6 6 6-6 6"/>"#,
            "down" => r#"<path d="m6 9 6 6 6-6"/>"#,
            "back" => r#"<path d="m14 6-6 6 6 6"/>"#,
            "close" => r#"<path d="m6 6 12 12M18 6 6 18"/>"#,
            "more" => r#"<path d="M5 12h.1m6.9 0h.1m6.9 0h.1" stroke-width="2.8"/>"#,
            "lock" => {
                r#"<rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3m-4 5v2"/>"#
            }
            _ => return Ok(super::motion::computer_asset(name).map(Cow::Owned)),
        };
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="black" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">{shape}</g></svg>"#
        );
        Ok(Some(Cow::Owned(svg.into_bytes())))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}
