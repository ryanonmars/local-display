use super::{
    AvailableDevice, Desktop, Dialog, OperatingSystem, Page, PairedDevice, Pin,
    arrangement::{Arrangement, PreviewLayout},
};
use display_pairing::DevicePlatform;
use gpui::Context;
use std::time::Duration;

pub(super) const STUDIO: Pin = [1; 32];
const MACBOOK: Pin = [2; 32];

pub(super) const SCENARIOS: &[&str] = &[
    "No displays",
    "Windows display",
    "Mac display",
    "Multiple displays",
    "Offline devices",
    "Add Device",
    "Unpaired nearby",
    "Incoming request",
    "Compare codes",
    "Pairing complete",
    "Pairing failed",
    "Connection setup",
    "Connecting",
    "Extended display",
    "Mirrored display",
    "Interrupted",
    "Connection failed",
    "Permission required",
    "Permission granted",
    "Permission denied",
    "Settings",
    "Device details",
    "Forget device",
    "Receiver controls",
    "Receiver stats",
    "Waiting for confirmation",
    "Pairing expired",
    "Disconnecting",
    "Arrangement · left",
    "Arrangement · right",
    "Arrangement · above",
    "Arrangement · below",
    "Multiple host displays",
    "Different display sizes",
    "Arrangement · mirror",
    "Arrangement · no remote",
    "Partially offset displays",
    "HiDPI arrangement",
    "Multiple remote displays",
    "Mirrored host displays",
];

const ARRANGEMENTS: [PreviewLayout; 12] = [
    PreviewLayout::Left,
    PreviewLayout::Right,
    PreviewLayout::Above,
    PreviewLayout::Below,
    PreviewLayout::Multiple,
    PreviewLayout::DifferentSizes,
    PreviewLayout::Mirror,
    PreviewLayout::Offline,
    PreviewLayout::Offset,
    PreviewLayout::HiDpi,
    PreviewLayout::TwoRemotes,
    PreviewLayout::SystemMirror,
];
const FIRST_ARRANGEMENT: usize = 28;

#[derive(Clone, Copy, Default)]
pub(super) enum Pair {
    #[default]
    Empty,
    Nearby,
    Incoming,
    Code,
    Confirming,
    Paired,
    Failed,
    Expired,
}

#[derive(Clone, Copy)]
pub(super) enum Session {
    Connecting,
    Extend,
    Mirror,
    Interrupted,
    Failed,
    Disconnecting,
    Permission,
    Granted,
    Denied,
}

#[derive(Default)]
pub(super) struct Preview {
    pub index: usize,
    pub menu: bool,
    pub toolbar_hidden: bool,
    pub pair: Pair,
    pub session: Option<Session>,
    pub overlay: Option<bool>,
    pub reduce_motion: Option<bool>,
    pub playback: u64,
}

impl Session {
    pub(super) fn busy(self) -> bool {
        matches!(
            self,
            Self::Connecting
                | Self::Extend
                | Self::Mirror
                | Self::Interrupted
                | Self::Disconnecting
        )
    }
}

pub(super) fn select(view: &mut Desktop, index: usize) {
    let Some(preview) = &mut view.preview else {
        return;
    };
    preview.index = index;
    preview.menu = false;
    preview.playback = preview.playback.wrapping_add(1);
    preview.overlay = None;
    preview.session = None;
    view.dialog = None;
    view.arrangement = Arrangement::default();
    view.pair_candidate = None;
    view.page = Page::Displays;
    view.advanced = false;
    view.show_statistics = false;
    view.receive_session = false;
    view.kind = view.config.default_kind;
    view.mode = view.config.default_mode;
    view.destination = None;
    view.illustration_peer = None;
    view.notice = None;
    view.trusted.clear();
    view.available.clear();
    if matches!(index, 1 | 3 | 4 | 11..=16 | 21 | 22 | 27..=34 | 36..=38) {
        fixture(
            view,
            STUDIO,
            "Studio PC",
            OperatingSystem::Windows,
            index != 4,
        );
    }
    if matches!(index, 2..=4) {
        fixture(
            view,
            MACBOOK,
            "Office Mac",
            OperatingSystem::Mac,
            index != 4,
        );
    }
    let Some(preview) = &mut view.preview else {
        return;
    };
    match index {
        4 => view.page = Page::Devices,
        5..=10 => {
            view.dialog = Some(Dialog::Add);
            preview.pair = [
                Pair::Empty,
                Pair::Nearby,
                Pair::Incoming,
                Pair::Code,
                Pair::Paired,
                Pair::Failed,
            ][index - 5];
        }
        11 => view.dialog = Some(Dialog::Connect(STUDIO)),
        12..=19 => {
            preview.session = Some(
                [
                    Session::Connecting,
                    Session::Extend,
                    Session::Mirror,
                    Session::Interrupted,
                    Session::Failed,
                    Session::Permission,
                    Session::Granted,
                    Session::Denied,
                ][index - 12],
            );
            view.destination = Some(STUDIO);
        }
        20 => view.page = Page::Settings,
        21 | 22 => {
            view.page = Page::Devices;
            view.dialog = Some(if index == 21 {
                Dialog::Device(STUDIO)
            } else {
                Dialog::Forget(STUDIO)
            });
        }
        23 | 24 => preview.overlay = Some(index == 24),
        25 | 26 => {
            view.dialog = Some(Dialog::Add);
            preview.pair = if index == 25 {
                Pair::Confirming
            } else {
                Pair::Expired
            };
        }
        27 => {
            preview.session = Some(Session::Disconnecting);
            view.destination = Some(STUDIO);
        }
        index
            if let Some(&layout) = index
                .checked_sub(FIRST_ARRANGEMENT)
                .and_then(|n| ARRANGEMENTS.get(n)) =>
        {
            view.arrangement = Arrangement::preview(layout);
            if let Some((width, height)) = view.arrangement.preview_remote_resolution() {
                view.mode.width = width;
                view.mode.height = height;
            }
            view.page = Page::Arrangement;
            if !matches!(layout, PreviewLayout::Offline | PreviewLayout::SystemMirror) {
                view.destination = Some(STUDIO);
                preview.session = Some(if layout == PreviewLayout::Mirror {
                    Session::Mirror
                } else {
                    Session::Extend
                });
            }
        }
        _ => {}
    }
}

impl Desktop {
    pub(super) fn prepare_preview_arrangement(&mut self) {
        let Some(preview) = &self.preview else {
            return;
        };
        let fixture = preview
            .index
            .checked_sub(FIRST_ARRANGEMENT)
            .and_then(|n| ARRANGEMENTS.get(n))
            .copied();
        let layout = match preview.session {
            Some(Session::Extend) => fixture.unwrap_or(PreviewLayout::Right),
            Some(Session::Mirror) => PreviewLayout::Mirror,
            _ if fixture == Some(PreviewLayout::SystemMirror) => PreviewLayout::SystemMirror,
            _ => PreviewLayout::Offline,
        };
        let session = fixture.is_none().then(|| {
            let name = self
                .destination
                .and_then(|pin| self.trusted.get(&pin))
                .map_or("Remote display", |device| device.name.as_str());
            (name, self.mode)
        });
        self.arrangement.ensure_preview(layout, session);
    }

    pub(super) fn run_preview_steps(
        &mut self,
        steps: &[(Duration, Session)],
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        preview.playback = preview.playback.wrapping_add(1);
        let playback = preview.playback;
        let steps = steps.to_vec();
        cx.spawn(async move |view, cx| {
            for (delay, state) in steps {
                cx.background_executor().timer(delay).await;
                let Ok(true) = view.update(cx, |view, cx| {
                    let Some(preview) = view
                        .preview
                        .as_mut()
                        .filter(|preview| preview.playback == playback)
                    else {
                        return false;
                    };
                    preview.session = Some(state);
                    if view.page == Page::Arrangement {
                        view.prepare_preview_arrangement();
                    }
                    cx.notify();
                    true
                }) else {
                    break;
                };
            }
        })
        .detach();
    }

    pub(super) fn replay_preview(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.preview.as_ref().map(|preview| preview.index) else {
            return;
        };
        select(self, index);
        let Some(preview) = &mut self.preview else {
            return;
        };
        if matches!(index, 5..=11 | 25 | 26) {
            if self.shown_modal.is_some() {
                let playback = preview.playback;
                self.dialog = None;
                cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(235))
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        if view
                            .preview
                            .as_ref()
                            .is_some_and(|preview| preview.playback == playback)
                        {
                            select(view, index);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        } else if let Some(target) = preview
            .session
            .filter(|state| state.busy() || matches!(state, Session::Failed))
        {
            preview.session = Some(if matches!(target, Session::Disconnecting) {
                Session::Extend
            } else {
                Session::Connecting
            });
            self.run_preview_steps(&[(Duration::from_millis(1450), target)], cx);
        }
        cx.notify();
    }
}

fn fixture(view: &mut Desktop, pin: Pin, name: &str, os: OperatingSystem, online: bool) {
    view.trusted.insert(
        pin,
        PairedDevice {
            label: name.to_owned(),
            name: name.to_owned(),
            platform: Some(match os {
                OperatingSystem::Mac => DevicePlatform::Mac,
                OperatingSystem::Windows => DevicePlatform::Windows,
                OperatingSystem::Ios => DevicePlatform::Ios,
                OperatingSystem::IpadOs => DevicePlatform::IpadOs,
                OperatingSystem::Tvos => DevicePlatform::Tvos,
            }),
        },
    );
    if online {
        view.available.insert(
            pin,
            AvailableDevice {
                os,
                can_host: true,
                can_receive: true,
                addresses: Vec::new(),
                screen: None,
            },
        );
    }
}
