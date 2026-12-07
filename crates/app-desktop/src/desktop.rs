#[cfg(target_os = "macos")]
mod hosting;
mod pairing;
#[cfg(any(target_os = "macos", test))]
mod permission;
#[cfg(all(windows, target_arch = "x86_64"))]
mod receiver;

use display_core::config::Config;
use display_discovery::{NearbyDevice, OperatingSystem};
use display_pairing::PairedDevice;
use gpui::{
    App, Application, Bounds, Context, Rgba, TitlebarOptions, Window, WindowAppearance,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use raw_window_handle::HasWindowHandle;
use std::{cell::Cell, collections::BTreeMap, error::Error, rc::Rc, time::Duration};
use tokio::sync::{mpsc, oneshot};
use tracing_subscriber::EnvFilter;

struct Desktop {
    name: String,
    scan: Scan,
    scanning: bool,
    pairing_status: pairing::Status,
    pairing_requests: Option<mpsc::Sender<NearbyDevice>>,
    local_fingerprint: Option<[u8; 32]>,
    trusted: BTreeMap<[u8; 32], PairedDevice>,
    #[cfg(target_os = "macos")]
    hosting: gpui::Entity<hosting::Hosting>,
    #[cfg(all(windows, target_arch = "x86_64"))]
    receiver: gpui::Entity<receiver::ReceiverControl>,
}

enum Scan {
    Idle,
    Done(Vec<NearbyDevice>),
    Failed,
}

impl Desktop {
    fn open_network(&mut self, cx: &mut Context<Self>) {
        self.trusted = display_pairing::trusted_fingerprints().unwrap_or_default();
        match pairing::Service::start(self.name.clone(), desktop_os()) {
            Ok(service) => {
                self.pairing_requests = Some(service.requests);
                self.local_fingerprint = Some(service.local_fingerprint);
                let mut states = service.states;
                cx.spawn(async move |view, cx| {
                    while states.changed().await.is_ok() {
                        let state = states.borrow_and_update().clone();
                        if view
                            .update(cx, |view, cx| {
                                if matches!(state, pairing::Status::Paired(_)) {
                                    view.trusted =
                                        display_pairing::trusted_fingerprints().unwrap_or_default();
                                    #[cfg(all(windows, target_arch = "x86_64"))]
                                    view.receiver
                                        .update(cx, |receiver, cx| receiver.reload_trust(cx));
                                }
                                view.pairing_status = state;
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => self.pairing_status = pairing::Status::Unavailable(error.to_string()),
        }
        self.browse(cx);
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(8)).await;
                if view.update(cx, |view, cx| view.browse(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        cx.notify();

        let (send, receive) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("local-display-discovery".into())
            .spawn(move || {
                let result = display_discovery::scan_pairing().inspect_err(|error| {
                    tracing::warn!(%error, "local discovery failed");
                });
                let _ = send.send(result);
            });
        if let Err(error) = worker {
            tracing::warn!(%error, "could not start discovery worker");
            self.scan = Scan::Failed;
            self.scanning = false;
            return;
        }

        cx.spawn(async move |this, cx| {
            let result = receive.await;
            let _ = this.update(cx, |this, cx| {
                this.scanning = false;
                this.scan = match result {
                    Ok(Ok(mut peers)) => {
                        peers.retain(|peer| {
                            peer.fingerprint != this.local_fingerprint
                                && pairing::pairing_routes(peer).next().is_some()
                        });
                        Scan::Done(peers)
                    }
                    _ => Scan::Failed,
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn select_device(&mut self, peer: NearbyDevice, cx: &mut Context<Self>) {
        if self.pairing_status.busy() {
            return;
        }
        if let Some(device) = peer.fingerprint.and_then(|pin| self.trusted.get(&pin)) {
            #[cfg(all(windows, target_arch = "x86_64"))]
            if peer.os == OperatingSystem::Mac {
                let routes = pairing::pairing_routes(&peer)
                    .map(|mut route| {
                        route.set_port(crate::session::DISPLAY_PORT);
                        route
                    })
                    .collect();
                self.receiver.update(cx, |receiver, cx| {
                    receiver.set_target(routes, &device.label, &device.name, cx)
                });
            }
            #[cfg(target_os = "macos")]
            self.hosting.update(cx, |hosting, cx| {
                hosting.set_receiver(&device.label, &device.name, cx)
            });
        } else if let Some(requests) = &self.pairing_requests
            && requests.try_send(peer).is_ok()
        {
            self.pairing_status = pairing::Status::Waiting;
            cx.notify();
        }
    }
}

fn desktop_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else {
        OperatingSystem::Windows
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
        let scanning = self.scanning;
        let status = match &self.scan {
            Scan::Idle => "Looking for devices on this network…",
            Scan::Done(peers) if peers.is_empty() => "No nearby devices found.",
            Scan::Done(_) => "Select a device to pair or use it.",
            Scan::Failed => "Local discovery failed. Try scanning again.",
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
            .child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(desktop_os().label()),
            )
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
        let message = match &self.pairing_status {
            pairing::Status::Ready => None,
            pairing::Status::Waiting => Some("Waiting for the other device…".into()),
            pairing::Status::Confirming => Some("Waiting for the other device to confirm…".into()),
            pairing::Status::Paired(name) => Some(format!("Paired with {name}.")),
            pairing::Status::Unavailable(error) | pairing::Status::Failed(error) => {
                Some(error.clone())
            }
            pairing::Status::Prompt { name, code, answer } => {
                let message = if code.is_some() {
                    format!("Confirm that {name} displays the same pairing code.")
                } else {
                    format!("{name} wants to pair with this computer.")
                };
                let yes = answer.clone();
                let no = answer.clone();
                content = content
                    .child(div().text_sm().child(message))
                    .when_some(code.clone(), |content, code| {
                        let (first, last) = code.split_at(4);
                        content.child(
                            div()
                                .text_2xl()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format!("{first} {last}")),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                action(
                                    "pair-yes",
                                    if code.is_some() {
                                        "Codes match"
                                    } else {
                                        "Continue"
                                    },
                                    &palette,
                                )
                                .on_click(move |_, _, _| {
                                    yes.send_if_modified(|value| choose(value, true));
                                }),
                            )
                            .child(action("pair-no", "Decline", &palette).on_click(
                                move |_, _, _| {
                                    no.send_if_modified(|value| choose(value, false));
                                },
                            )),
                    );
                None
            }
        };
        if let Some(message) = message {
            content = content.child(div().text_sm().child(message));
        }
        if let Scan::Done(peers) = &self.scan {
            for (index, peer) in peers.iter().enumerate() {
                let known = peer.fingerprint.and_then(|pin| self.trusted.get(&pin));
                let paired = known.is_some();
                let actionable = !paired
                    || desktop_os() == OperatingSystem::Mac
                    || peer.os == OperatingSystem::Mac;
                let selected = peer.clone();
                let row = div()
                    .id(("nearby-device", index))
                    .flex()
                    .justify_between()
                    .gap_3()
                    .py_3()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div()
                            .truncate()
                            .child(known.map_or(&peer.name, |device| &device.name).clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child(peer.os.label()),
                    );
                content =
                    content.child(row.when(!self.pairing_status.busy() && actionable, |row| {
                        row.child(
                            action(
                                ("select-peer", index),
                                if paired { "Use" } else { "Pair" },
                                &palette,
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| view.select_device(selected.clone(), cx),
                            )),
                        )
                    }));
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

fn choose(value: &mut Option<bool>, decision: bool) -> bool {
    if value.is_some() {
        return false;
    }
    *value = Some(decision);
    true
}

fn action(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    palette: &Palette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .rounded_md()
        .px_3()
        .py_2()
        .text_sm()
        .bg(palette.accent)
        .text_color(palette.button_text)
        .hover(|button| button.opacity(0.86))
        .child(label)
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
        let height = if smoke && cfg!(target_os = "macos") { 390. } else { 560. };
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
            cx.new(|cx| {
                let mut desktop = Desktop {
                name,
                scan: Scan::Idle,
                scanning: false,
                pairing_status: pairing::Status::Ready,
                pairing_requests: None,
                local_fingerprint: None,
                trusted: BTreeMap::new(),
                #[cfg(target_os = "macos")]
                hosting,
                #[cfg(all(windows, target_arch = "x86_64"))]
                receiver,
                };
                if !smoke {
                    desktop.open_network(cx);
                }
                desktop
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
