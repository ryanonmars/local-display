//! Display invitations and Accessibility are independent. A device gets a
//! remembered grant only from its own control, never from display defaults.
use super::*;

impl Desktop {
    fn set_remote_input(&mut self, pin: Pin, allowed: bool, cx: &mut Context<Self>) {
        let host = self.hosting();
        let Some(device) = self.trusted.get_mut(&pin) else {
            return;
        };
        if device.remote_input == allowed {
            return;
        }
        if self.live.is_some() {
            // Stop a live pointer before touching disk. Never start a new one
            // unless the store confirms that this exact peer is still trusted.
            if !allowed && let Some(host) = &host {
                host.read(cx).set_remote_input(pin, false);
            }
            if display_pairing::set_remote_input(pin, allowed).is_err() {
                let message = if allowed {
                    "Could not allow remote input. Check this device in My Devices."
                } else {
                    "Remote input stopped for this session. Disabling it for future sessions failed. Try again before reconnecting."
                };
                self.notice = Some((message.into(), true));
                cx.notify();
                return;
            }
            if allowed && let Some(host) = host {
                host.read(cx).set_remote_input(pin, true);
                #[cfg(target_os = "macos")]
                host.update(cx, |host, cx| host.request_input_access(cx));
            }
        }
        device.remote_input = allowed;
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn has_accessibility(&self, cx: &Context<Self>) -> bool {
        self.hosting()
            .is_none_or(|host| host.read(cx).accessibility)
    }

    #[cfg(target_os = "macos")]
    fn accessibility_settings(&mut self, cx: &mut Context<Self>) {
        if self.live.is_some() && !display_platform_macos::input::open_settings() {
            self.notice = Some((
                "Open System Settings → Privacy & Security → Accessibility.".into(),
                true,
            ));
            cx.notify();
        }
    }

    pub(super) fn remote_input_row(&self, pin: Pin, p: Palette, cx: &Context<Self>) -> Option<Div> {
        let device = self.trusted.get(&pin)?;
        let allowed = device.remote_input;
        let os = self
            .available
            .get(&pin)
            .map(|d| d.os)
            .or_else(|| known_platform(device));
        if !allowed
            && self.preview.is_none()
            && !matches!(os, Some(OperatingSystem::Ios | OperatingSystem::IpadOs))
        {
            return None;
        }
        #[cfg(windows)]
        if !allowed
            && (self.modes.extension_setup.is_some()
                || (self.live.is_some() && self.hosting().is_none()))
        {
            return None;
        }
        #[cfg(windows)]
        let description = if allowed {
            "Clicks and scrolling are allowed on this device’s extended display."
        } else {
            "Allow clicks and scrolling on this device’s extended display."
        };
        #[cfg(target_os = "macos")]
        let needs_access = allowed && !self.has_accessibility(cx);
        #[cfg(target_os = "macos")]
        let description = if needs_access {
            "Sharing works without input. Enable Accessibility, then reopen the app if input stays paused."
        } else if allowed {
            "Allowed whenever you share a display with this device."
        } else {
            "Allow clicks and scrolling via Accessibility for all sessions with this device."
        };
        let actions = div().flex().flex_shrink_0().items_center().gap_1();
        #[cfg(target_os = "macos")]
        let actions = actions.when(needs_access, |actions| {
            actions.child(button(
                session_rows::device_id("open-accessibility", pin),
                "Settings…",
                p,
                Button::Secondary,
                cx,
                |view, _, cx| view.accessibility_settings(cx),
            ))
        });
        Some(
            design::settings_row("Remote input", Some(description), p)
                .py_1()
                .child(actions.child(button(
                    session_rows::device_id("remote-input", pin),
                    if allowed { "Disable" } else { "Allow" },
                    p,
                    Button::Secondary,
                    cx,
                    move |view, _, cx| view.set_remote_input(pin, !allowed, cx),
                ))),
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn accessibility_row(&self, p: Palette, cx: &Context<Self>) -> Div {
        let available = self.has_accessibility(cx);
        design::settings_row(
            "Accessibility",
            Some("Optional for remote input. Choose who can control this Mac in My Devices."),
            p,
        )
        .py_1()
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(status(
                    if available { "Granted" } else { "Off" },
                    if available { p.success } else { p.muted },
                ))
                .child(button(
                    "accessibility-settings",
                    "Manage…",
                    p,
                    Button::Secondary,
                    cx,
                    |view, _, cx| view.accessibility_settings(cx),
                )),
        )
    }
}
