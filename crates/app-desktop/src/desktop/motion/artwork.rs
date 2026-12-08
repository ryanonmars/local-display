use super::super::design::{self, Palette};
use gpui::{Div, ImageSource, Resource, div, img, prelude::*, px};

#[derive(Clone, Copy)]
pub(in crate::desktop) enum Computer {
    Laptop,
    Monitor,
    Display,
}

impl Computer {
    fn asset(self, lit: bool) -> &'static str {
        match (self, lit) {
            (Self::Laptop, false) => "computers/laptop-idle.svg",
            (Self::Laptop, true) => "computers/laptop-lit.svg",
            (Self::Monitor, false) => "computers/monitor-idle.svg",
            (Self::Monitor, true) => "computers/monitor-lit.svg",
            (Self::Display, false) => "computers/display-idle.svg",
            (Self::Display, true) => "computers/display-lit.svg",
        }
    }
}

/// Original vector artwork, loaded through GPUI's embedded asset source.
/// Each body's screen mask is independent of its chassis and wallpaper.
pub(in crate::desktop) fn computer_asset(name: &str) -> Option<Vec<u8>> {
    let (kind, state) = name
        .strip_prefix("computers/")?
        .strip_suffix(".svg")?
        .split_once('-')?;
    let kind = match kind {
        "laptop" => Computer::Laptop,
        "monitor" => Computer::Monitor,
        "display" => Computer::Display,
        _ => return None,
    };
    let illuminated = match state {
        "idle" => false,
        "lit" => true,
        _ => return None,
    };
    let (screen, chassis) = match kind {
        Computer::Laptop => (
            r#"<rect x="23" y="16" width="114" height="63" rx="3"/>"#,
            r##"
                <ellipse cx="80" cy="97" rx="68" ry="4" fill="#120e0b" opacity=".16"/>
                <rect x="16.5" y="9.5" width="127" height="78" rx="7" fill="url(#frame)" stroke="#181a1d"/>
                <rect x="18" y="11" width="124" height="75" rx="6" fill="none" stroke="#f9efe6" stroke-opacity=".18"/>
                <path d="M17 85H143L155 92Q153 96 146 97H14Q7 96 5 92Z" fill="url(#metal)" stroke="#434449" stroke-width=".75"/>
                <path d="M5 92H155M17 86H143" fill="none" stroke="#f2eae2" stroke-opacity=".7" stroke-width=".85"/>
                <path d="M67 86H93L90 89.5H70Z" fill="#33353b" opacity=".8"/>
                <circle cx="80" cy="13.4" r="1" fill="#8b8c93"/>
            "##,
        ),
        Computer::Monitor => (
            r#"<rect x="14" y="15" width="132" height="60" rx="2"/>"#,
            r##"
                <ellipse cx="80" cy="101" rx="42" ry="3.5" fill="#120e0b" opacity=".16"/>
                <path d="M73 77H87L88 93Q88 95 95 96H65Q72 95 72 93Z" fill="url(#metal)" stroke="#55565b" stroke-width=".75"/>
                <path d="M60 96H100Q103 96 104 100H56Q57 96 60 96Z" fill="url(#metal)" stroke="#55565b" stroke-width=".75"/>
                <rect x="8.5" y="9.5" width="143" height="73" rx="6" fill="url(#frame)" stroke="#181a1d"/>
                <rect x="10" y="11" width="140" height="70" rx="5" fill="none" stroke="#f9efe6" stroke-opacity=".20"/>
                <circle cx="80" cy="78.5" r=".95" fill="#aa9c95"/>
            "##,
        ),
        Computer::Display => (
            r#"<rect x="15" y="18" width="130" height="64" rx="4"/>"#,
            r##"
                <ellipse cx="80" cy="94" rx="65" ry="3.5" fill="#120e0b" opacity=".15"/>
                <rect x="10.5" y="13.5" width="139" height="73" rx="7" fill="url(#frame)" stroke="#181a1d"/>
                <rect x="12" y="15" width="136" height="70" rx="6" fill="none" stroke="#f9efe6" stroke-opacity=".24"/>
                <path d="M26 89H134" fill="none" stroke="#777377" stroke-linecap="round" stroke-width="1.5"/>
                <path d="M146 84h-3" fill="none" stroke="#aa9c95" stroke-linecap="round"/>
            "##,
        ),
    };
    let wallpaper = if illuminated {
        let transform = match kind {
            Computer::Laptop => "",
            Computer::Monitor | Computer::Display => r#" transform="matrix(-1,0,0,1,160,0)""#,
        };
        format!(
            r##"<g{transform}>
                 <rect width="160" height="106" fill="url(#wallpaper)"/>
                 <path d="M0 57C28 45 58 52 77 38S114 8 160 17V106H0Z" fill="#de9573" opacity=".62"/>
                 <path d="M0 71C32 75 48 61 73 57S122 69 160 37V106H0Z" fill="#8e4836"/>
                 <path d="M0 75C41 85 70 64 102 72S136 74 160 61V106H0Z" fill="#4d2d31"/>
                 <path d="M0 57C28 45 58 52 77 38S114 8 160 17" fill="none" stroke="#fff0d9" stroke-opacity=".48" stroke-width=".8"/>
                 </g>"##
        )
    } else {
        r##"<rect width="160" height="106" fill="url(#glass)"/>
             <path d="M0 79 97 0h47L37 106H0Z" fill="#ece9e5" opacity=".045"/>"##
            .to_owned()
    };
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="106" viewBox="0 0 160 106">
            <defs>
              <linearGradient id="frame" x2="0" y2="1"><stop stop-color="#55565c"/><stop offset="1" stop-color="#282a2f"/></linearGradient>
              <linearGradient id="metal" x2="0" y2="1"><stop stop-color="#d2cdce"/><stop offset=".46" stop-color="#a3a1a6"/><stop offset="1" stop-color="#6b6b74"/></linearGradient>
              <linearGradient id="glass" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#34323a"/><stop offset="1" stop-color="#202127"/></linearGradient>
              <linearGradient id="wallpaper" x1="0" y1="0" x2="1" y2="1"><stop stop-color="#966059"/><stop offset=".45" stop-color="#c7846c"/><stop offset="1" stop-color="#f4c1a2"/></linearGradient>
              <clipPath id="screen">{screen}</clipPath>
            </defs>
            {chassis}
            <g clip-path="url(#screen)">{wallpaper}</g>
        </svg>"##
    ).into_bytes())
}

pub(in crate::desktop) fn computer(
    p: Palette,
    kind: Computer,
    illuminated: bool,
    width: f32,
) -> Div {
    computer_art(kind, p, width, if illuminated { 1. } else { 0. })
}

pub(super) fn computer_art(kind: Computer, p: Palette, width: f32, illumination: f32) -> Div {
    let layer = |lit| {
        img(ImageSource::Resource(Resource::Embedded(
            kind.asset(lit).into(),
        )))
        .absolute()
        .inset_0()
        .size_full()
        .with_fallback(move || {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(design::icon(
                    match kind {
                        Computer::Laptop => "laptop",
                        Computer::Monitor | Computer::Display => "display",
                    },
                    p.secondary,
                    32.,
                ))
                .into_any_element()
        })
    };
    div()
        .relative()
        .flex_shrink_0()
        .w(px(width))
        .h(px(width * 106. / 160.))
        .when(illumination < 1., |art| art.child(layer(false)))
        .when(illumination > 0., |art| {
            art.child(layer(true).opacity(illumination))
        })
}
