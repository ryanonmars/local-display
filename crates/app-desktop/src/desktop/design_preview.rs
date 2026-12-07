use super::{AvailableDevice, Desktop, Dialog, OperatingSystem, Page, PairedDevice, Pin};
use display_pairing::DevicePlatform;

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
];

#[derive(Clone, Copy, Default)]
pub(super) enum Pair {
    #[default]
    Empty,
    Nearby,
    Incoming,
    Code,
    Paired,
    Failed,
}

#[derive(Clone, Copy)]
pub(super) enum Session {
    Connecting,
    Extend,
    Mirror,
    Interrupted,
    Failed,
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
}

pub(super) fn select(view: &mut Desktop, index: usize) {
    let Some(preview) = &mut view.preview else {
        return;
    };
    preview.index = index;
    preview.menu = false;
    preview.overlay = None;
    preview.session = None;
    view.dialog = None;
    view.page = Page::Displays;
    view.advanced = false;
    view.receive_session = false;
    view.kind = view.config.default_kind;
    view.mode = view.config.default_mode;
    view.destination = None;
    view.notice = None;
    view.trusted.clear();
    view.available.clear();
    if matches!(index, 1 | 3 | 4 | 11..=16 | 21 | 22) {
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
        _ => {}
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
            },
        );
    }
}
