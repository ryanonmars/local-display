#[cfg(target_os = "macos")]
mod hosting;
#[cfg(target_os = "macos")]
mod permission;
#[cfg(all(windows, target_arch = "x86_64"))]
mod receiver;

use display_core::config::Config;
use display_discovery::NearbyDevice;
use gpui::{
    App, Application, Bounds, Context, Rgba, TitlebarOptions, Window, WindowAppearance,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use raw_window_handle::HasWindowHandle;
use std::{cell::Cell, error::Error, rc::Rc, time::Duration};
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

struct Desktop {
    name: String,
    scan: Scan,
    #[cfg(target_os = "macos")]
    hosting: gpui::Entity<hosting::Hosting>,
    #[cfg(all(windows, target_arch = "x86_64"))]
    receiver: gpui::Entity<receiver::ReceiverControl>,
}

enum Scan {
    Idle,
    Running,
    Done(Vec<NearbyDevice>),
    Failed,
}

impl Desktop {
    fn browse(&mut self, cx: &mut Context<Self>) {
        if matches!(self.scan, Scan::Running) {
            return;
        }
        self.scan = Scan::Running;
        cx.notify();

        let (send, receive) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("local-display-discovery".into())
            .spawn(move || {
                let result = display_discovery::scan().inspect_err(|error| {
                    tracing::warn!(%error, "local discovery failed");
                });
                let _ = send.send(result);
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "could not start discovery worker");
            self.scan = Scan::Failed;
            return;
        }

        cx.spawn(async move |this, cx| {
            let result = receive.await;
            let _ = this.update(cx, |this, cx| {
                this.scan = match result {
                    Ok(Ok(peers)) => Scan::Done(peers),
                    _ => Scan::Failed,
                };
                cx.notify();
            });
        })
        .detach();
    }
}

struct Palette {
    background: Rgba,
    text: Rgba,
    muted: Rgba,
    border: Rgba,
    accent: Rgba,
    button_text: Rgba,
}

impl Palette {
    fn system(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                background: rgb(0x15191e),
                text: rgb(0xf2f5f8),
                muted: rgb(0xa5b1bd),
                border: rgb(0x39434e),
                accent: rgb(0x9ecafa),
                button_text: rgb(0x10233a),
            },
            _ => Self {
                background: rgb(0xf7f9fc),
                text: rgb(0x142132),
                muted: rgb(0x4c5b6e),
                border: rgb(0xd2dae4),
                accent: rgb(0x174c82),
                button_text: rgb(0xffffff),
            },
        }
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::system(window.appearance());
        let scanning = matches!(self.scan, Scan::Running);
        let status = match &self.scan {
            Scan::Idle => "Scan this network for compatible devices.",
            Scan::Running => "Looking for devices on this network…",
            Scan::Done(peers) if peers.is_empty() => "No compatible devices found.",
            Scan::Done(_) => "Devices found through local discovery are unverified.",
            Scan::Failed => "Local discovery failed. Try scanning again.",
        };
        let os = if cfg!(target_os = "macos") {
            "macOS"
        } else {
            "Windows"
        };
        let mut content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child("This computer"),
            )
            .child(
                div()
                    .text_2xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(self.name.clone()),
            )
            .child(div().text_sm().text_color(palette.muted).child(os))
            .map(|content| {
                #[cfg(target_os = "macos")]
                let content = content
                    .child(div().my_4().border_t_1().border_color(palette.border))
                    .child(self.hosting.clone());
                content
            })
            .child(div().my_4().border_t_1().border_color(palette.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Nearby devices"),
                    )
                    .when(scanning, |row| {
                        row.child(div().text_sm().text_color(palette.muted).child("Scanning…"))
                    })
                    .when(!scanning, |row| {
                        row.child(
                            div()
                                .id("scan")
                                .cursor_pointer()
                                .rounded_md()
                                .px_3()
                                .py_2()
                                .bg(palette.accent)
                                .text_color(palette.button_text)
                                .text_sm()
                                .hover(|button| button.opacity(0.86))
                                .on_click(cx.listener(|this, _, _, cx| this.browse(cx)))
                                .child("Scan network"),
                        )
                    }),
            )
            .child(div().text_sm().text_color(palette.muted).child(status));
        if let Scan::Done(peers) = &self.scan {
            for (index, peer) in peers.iter().enumerate() {
                let row = div()
                    .id(("nearby-device", index))
                    .flex()
                    .justify_between()
                    .gap_3()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(div().truncate().child(peer.name.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(peer.os.label()),
                    );
                #[cfg(all(windows, target_arch = "x86_64"))]
                let row = if let Some(address) = peer.addresses.iter().copied().find(|route| {
                    display_transport::is_local_route(route.ip()) && !route.ip().is_loopback()
                }) {
                    let receiver = self.receiver.clone();
                    row.cursor_pointer()
                        .hover(|row| row.bg(palette.border))
                        .on_click(move |_, _, cx| {
                            receiver.update(cx, |receiver, cx| receiver.set_address(address, cx));
                        })
                } else {
                    row
                };
                content = content.child(row);
            }
        }
        let body = div()
            .id("desktop")
            .size_full()
            .overflow_y_scroll()
            .bg(palette.background)
            .text_color(palette.text)
            .p_6()
            .child(content);
        #[cfg(all(windows, target_arch = "x86_64"))]
        let body = body.child(
            div()
                .mt_6()
                .border_t_1()
                .border_color(palette.border)
                .pt_4()
                .child(self.receiver.clone()),
        );
        body
    }
}

fn system_name() -> String {
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|result| result.status.success())
        .and_then(|result| String::from_utf8(result.stdout).ok());
    #[cfg(target_os = "windows")]
    let name = std::env::var("COMPUTERNAME").ok();

    name.and_then(|name| Config::new(&name).ok())
        .map(|config| config.device_name().to_owned())
        .unwrap_or_else(|| "Local computer".into())
}

pub(crate) fn device_name() -> String {
    let prefs = Config::path().and_then(|path| Config::load(&path));
    match prefs {
        Ok(Some(config)) => config.device_name().to_owned(),
        Ok(None) => system_name(),
        Err(error) => {
            tracing::warn!(%error, "could not load saved preferences");
            system_name()
        }
    }
}

pub fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,display_desktop=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
}

pub fn run() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let (smoke, preview) = match arguments.as_slice() {
        [] => (false, false),
        [flag] if flag == "--smoke-test" => (true, false),
        #[cfg(target_os = "macos")]
        [flag] if flag == "--video-preview" => (false, true),
        #[cfg(target_os = "macos")]
        [preview, smoke] if preview == "--video-preview" && smoke == "--smoke-test" => (true, true),
        [flag, name] if flag == "--set-name" => {
            Config::new(name.to_str().ok_or("Device name must be valid UTF-8")?)?
                .save(&Config::path()?)?;
            return Ok(());
        }
        _ => return Err(if cfg!(target_os = "macos") {
                "Usage: display-desktop [--smoke-test | --set-name NAME | --video-preview [--smoke-test]]"
            } else {
                "Usage: display-desktop [--smoke-test | --set-name NAME]"
            }.into()),
    };
    let name = device_name();

    let opened = Rc::new(Cell::new(false));
    let result = opened.clone();
    let drawn = Rc::new(Cell::new(!preview));
    let presented = drawn.clone();
    Application::new().run(move |cx: &mut App| {
        let height = if cfg!(windows) { 560. } else { 390. };
        let bounds = Bounds::centered(None, size(px(540.), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Local Display".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, |window, cx| {
            #[cfg(target_os = "macos")]
            let hosting = cx.new(|cx| hosting::Hosting::new(window, cx));
            #[cfg(not(target_os = "macos"))]
            let _ = window;
            #[cfg(all(windows, target_arch = "x86_64"))]
            let receiver = cx.new(receiver::ReceiverControl::new);
            cx.new(|_| Desktop {
                name,
                scan: Scan::Idle,
                #[cfg(target_os = "macos")]
                hosting,
                #[cfg(all(windows, target_arch = "x86_64"))]
                receiver,
            })
        });
        match window {
            Ok(window) => {
                let has_handle = window.update(cx, |_, window, _| window.window_handle().is_ok());
                result.set(has_handle.unwrap_or(false));
                #[cfg(target_os = "macos")]
                if preview && let Err(error) = crate::preview::open(cx, presented.clone()) {
                    tracing::error!(%error, "could not open synthetic video preview");
                    cx.quit();
                    return;
                }
                cx.activate(true);
                cx.on_window_closed(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                if smoke {
                    let text = cx.text_system();
                    let font = text.resolve_font(&gpui::font(".SystemUIFont"));
                    let wide = text.advance(font, px(16.), 'M');
                    let narrow = text.advance(font, px(16.), 'i');
                    let native_font_metrics =
                        matches!((wide, narrow), (Ok(wide), Ok(narrow)) if wide.width > narrow.width);
                    cx.spawn(async move |cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        tracing::info!(
                            native_window = result.get(),
                            native_font_metrics,
                            preview_painted = preview && presented.get(),
                            "GPUI smoke test completed"
                        );
                        // AppKit can exit the process when GPUI quits.
                        if !result.get() || !native_font_metrics || !presented.get() {
                            std::process::exit(1);
                        }
                        let _ = cx.update(|cx| cx.quit());
                    })
                    .detach();
                }
            }
            Err(error) => {
                tracing::error!(%error, "could not open desktop window");
                cx.quit();
            }
        }
    });
    if !opened.get() {
        return Err("No native GPUI window opened".into());
    }
    if !drawn.get() {
        return Err("The synthetic video preview did not render".into());
    }
    Ok(())
}
