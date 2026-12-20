//! Outbound display preferences. Incoming offers never consult this editor.
use super::{AvailableDevice, Config, Desktop, OperatingSystem, Pin};
use display_core::display::{Choice, Receiver, Scaling, Target};
use gpui::Context;
use std::{io, path::PathBuf};

pub(super) fn profile(peer: &AvailableDevice) -> Receiver {
    let target = match peer.os {
        OperatingSystem::IpadOs => Target::Tablet {
            extra_modes: peer.screen.is_some_and(|s| s.tablet_extensions),
        },
        OperatingSystem::Ios => Target::Phone,
        _ => Target::Desktop,
    };
    Receiver {
        target,
        panel: peer.screen.map(|s| (s.width, s.height)),
    }
}

fn path(pin: Option<Pin>) -> io::Result<PathBuf> {
    let config = crate::app_profile::settings_path().map_err(io::Error::other)?;
    Ok(Choice::path(
        config.parent().ok_or(io::ErrorKind::NotFound)?,
        pin.as_ref(),
    ))
}

pub(super) fn save(pin: Option<Pin>, choice: Choice) -> io::Result<()> {
    let path = path(pin)?;
    if Choice::load(&path).ok().flatten() == Some(choice) {
        return Ok(());
    }
    choice.save(&path)
}

pub(super) fn forget(pin: Pin) -> io::Result<()> {
    Choice::forget(&path(Some(pin))?)
}

pub(super) struct Editor {
    pub extension_setup: Option<&'static str>,
    pub defaults: Choice,
    pub receiver: Receiver,
    pub draft: Choice,
    pub active: Option<Choice>,
}

fn initial_choice(mut choice: Choice, needs_setup: bool) -> Choice {
    if needs_setup {
        choice.kind = display_protocol::SessionKind::Mirror;
    }
    choice
}

impl Editor {
    pub fn new(config: &Config, live: bool) -> Self {
        // Installation replaces the portable app with a protected copy.
        // Probe once when it starts, never while GPUI paints a frame.
        #[cfg(windows)]
        let extension_setup = (live && !display_platform_windows::virtual_display::available())
            .then(display_platform_windows::virtual_display::installation_hint);
        #[cfg(target_os = "macos")]
        let extension_setup = None;
        let defaults = if live {
            path(None)
                .ok()
                .and_then(|p| Choice::load(&p).ok().flatten())
        } else {
            None
        }
        .unwrap_or_else(|| {
            initial_choice(
                Choice {
                    kind: config.default_kind,
                    resolution: None,
                    refresh_millihertz: config.default_mode.refresh_millihertz,
                    scaling: Scaling::Automatic,
                },
                extension_setup.is_some(),
            )
        });
        Self {
            extension_setup,
            defaults,
            draft: defaults,
            receiver: Receiver {
                target: Target::Desktop,
                panel: None,
            },
            active: None,
        }
    }

    pub fn open(&mut self, peer: &AvailableDevice, pin: Pin, live: bool) {
        self.active = None;
        self.receiver = profile(peer);
        let saved = if live {
            path(Some(pin))
                .ok()
                .and_then(|p| Choice::load(&p).ok().flatten())
        } else {
            None
        };
        self.draft = saved.unwrap_or(self.defaults).for_receiver(self.receiver);
    }
}

impl Desktop {
    pub(super) fn edit_choice(
        &mut self,
        global: bool,
        change: impl FnOnce(&mut Choice),
        cx: &mut Context<Self>,
    ) {
        if global {
            let mut next = self.modes.defaults;
            change(&mut next);
            if self.live.is_some() && save(None, next).is_err() {
                self.notice = Some(("Display defaults could not be saved.".into(), true));
            } else {
                self.modes.defaults = next;
            }
        } else {
            change(&mut self.modes.draft);
            self.modes.draft = self.modes.draft.for_receiver(self.modes.receiver);
        }
        cx.notify();
    }

    pub(super) fn open_display_settings(&mut self, pin: Pin, cx: &mut Context<Self>) {
        let Some(host) = self.hosting() else { return };
        let Some(peer) = host.read(cx).displayed(pin) else {
            return;
        };
        self.modes.receiver = peer.profile;
        self.modes.draft = peer.choice;
        self.modes.active = Some(peer.choice);
        self.dialog = Some(super::Dialog::Connect(peer.pin));
        cx.notify();
    }

    pub(super) fn display_settings_active(&self, pin: Pin, cx: &Context<Self>) -> bool {
        if let Some(peer) = self.hosting().and_then(|host| host.read(cx).displayed(pin)) {
            return Some(peer.choice) == self.modes.active;
        }
        false
    }

    pub(super) fn apply_choice(&mut self, pin: Pin, cx: &mut Context<Self>) {
        let choice = self.modes.draft;
        let plan = self.modes.receiver.resolve(choice);
        // Never tear down a working mirror to attempt an unavailable extension.
        if choice.kind == display_protocol::SessionKind::Extend
            && self.modes.extension_setup.is_some()
        {
            return;
        }
        self.kind = choice.kind;
        self.mode = plan.encoded;
        if self.modes.active.is_some() {
            if !self.display_settings_active(pin, cx) {
                return;
            }
            if let Some(host) = self.hosting() {
                host.update(cx, |host, cx| {
                    host.reconfigure(pin, choice, self.modes.defaults, cx)
                });
            }
            self.dialog = None;
            cx.notify();
        } else {
            self.connect(pin, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_protocol::SessionKind;

    #[test]
    fn outbound_preferences_preserve_video_settings_and_respect_host_capabilities() {
        let saved = Choice {
            kind: SessionKind::Extend,
            resolution: Some((1920, 1080)),
            refresh_millihertz: 60_000,
            scaling: Scaling::Automatic,
        };
        assert_eq!(initial_choice(saved, false), saved);
        assert_eq!(
            initial_choice(saved, true),
            Choice {
                kind: SessionKind::Mirror,
                ..saved
            }
        );
    }
}
