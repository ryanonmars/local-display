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
    pub defaults: Choice,
    pub receiver: Receiver,
    pub draft: Choice,
    pub active: Option<Choice>,
}

fn supported_choice(mut choice: Choice, live: bool) -> Choice {
    if live && cfg!(windows) {
        choice.kind = display_protocol::SessionKind::Mirror;
    }
    choice
}

impl Editor {
    pub fn new(config: &Config, live: bool) -> Self {
        let defaults = if live {
            path(None)
                .ok()
                .and_then(|p| Choice::load(&p).ok().flatten())
        } else {
            None
        }
        .unwrap_or(Choice {
            kind: config.default_kind,
            resolution: None,
            refresh_millihertz: config.default_mode.refresh_millihertz,
            scaling: Scaling::Automatic,
        });
        let defaults = supported_choice(defaults, live);
        Self {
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
        self.draft =
            supported_choice(saved.unwrap_or(self.defaults), live).for_receiver(self.receiver);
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
        assert_eq!(supported_choice(saved, false), saved);
        #[cfg(target_os = "macos")]
        assert_eq!(supported_choice(saved, true), saved);
        #[cfg(windows)]
        {
            let live = supported_choice(saved, true);
            assert_eq!(
                live,
                Choice {
                    kind: SessionKind::Mirror,
                    ..saved
                }
            );
            let desktop = Receiver {
                target: Target::Desktop,
                panel: None,
            };
            assert!(desktop.resolve(live).workspace.is_none());
        }
    }
}
