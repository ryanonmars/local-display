//! The macOS API reports usable access, so a false result alone cannot tell a
//! first request from denial. Only local onboarding history changes that copy.

use display_protocol::SessionKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Access {
    Explain,
    Settings,
    Relaunch,
    Ready,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Preferences {
    requested: bool,
    had_access: bool,
    pub(crate) pending: Option<SessionKind>,
    pub(crate) pending_remote: bool,
}

impl Preferences {
    pub(crate) fn from_bits(bits: u32) -> Self {
        Self {
            requested: bits & 1 != 0,
            had_access: bits & 2 != 0,
            pending: match (bits >> 2) & 3 {
                1 => Some(SessionKind::Extend),
                2 => Some(SessionKind::Mirror),
                _ => None,
            },
            pending_remote: bits & 16 != 0,
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn had_access(self) -> bool {
        self.had_access
    }

    pub(crate) fn bits(self) -> u32 {
        let session = match self.pending {
            Some(SessionKind::Extend) => 1,
            Some(SessionKind::Mirror) => 2,
            None => 0,
        };
        u32::from(self.requested)
            | (u32::from(self.had_access) << 1)
            | (session << 2)
            | (u32::from(self.pending.is_some() && self.pending_remote) << 4)
    }
}

pub(crate) struct Onboarding {
    pub(crate) prefs: Preferences,
    available: bool,
    needs_relaunch: bool,
}

impl Onboarding {
    pub(crate) fn new(mut prefs: Preferences, available: bool) -> Self {
        prefs.had_access |= available;
        Self {
            prefs,
            available,
            needs_relaunch: false,
        }
    }

    pub(crate) fn check(&mut self, available: bool) {
        // A newly observed grant is not evidence that ScreenCaptureKit can use
        // it in this process. Apple requires relaunch after the initial grant.
        self.needs_relaunch |= available != self.available;
        self.available = available;
        self.prefs.had_access |= available;
    }

    pub(crate) fn access(&self) -> Access {
        if self.available {
            if self.needs_relaunch {
                Access::Relaunch
            } else {
                Access::Ready
            }
        } else if self.prefs.requested || self.prefs.had_access {
            Access::Settings
        } else {
            Access::Explain
        }
    }

    /// Permit at most one native request, always for an explicit host intent.
    pub(crate) fn begin_request(&mut self) -> bool {
        if self.prefs.pending.is_none() || self.access() != Access::Explain {
            return false;
        }
        self.prefs.requested = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_request_requires_host_intent_and_is_not_repeated() {
        let mut state = Onboarding::new(Preferences::default(), false);
        assert!(!state.begin_request());
        state.prefs.pending = Some(SessionKind::Extend);
        assert_eq!(state.access(), Access::Explain);
        assert!(state.begin_request());
        state.check(false);
        assert_eq!(state.access(), Access::Settings);
        assert!(!state.begin_request());
        let mut relaunched = Onboarding::new(Preferences::from_bits(state.prefs.bits()), false);
        assert!(!relaunched.begin_request());
    }

    #[test]
    fn new_grant_requires_relaunch_and_retains_host_mode() {
        let mut state = Onboarding::new(Preferences::default(), false);
        state.prefs.pending = Some(SessionKind::Mirror);
        state.prefs.pending_remote = true;
        assert!(state.begin_request());
        state.check(true);
        assert_eq!(state.access(), Access::Relaunch);
        let relaunched = Onboarding::new(Preferences::from_bits(state.prefs.bits()), true);
        assert_eq!(relaunched.access(), Access::Ready);
        assert_eq!(relaunched.prefs.pending, Some(SessionKind::Mirror));
        assert!(relaunched.prefs.pending_remote);
    }

    #[test]
    fn previously_granted_or_revoked_access_does_not_prompt_again() {
        let mut state = Onboarding::new(Preferences::default(), true);
        state.prefs.pending = Some(SessionKind::Extend);
        assert_eq!(state.access(), Access::Ready);
        assert!(!state.begin_request());
        state.check(false);
        assert_eq!(state.access(), Access::Settings);
        state.check(true);
        assert_eq!(state.access(), Access::Relaunch);
        let mut revoked_at_launch = Onboarding::new(state.prefs, false);
        assert_eq!(revoked_at_launch.access(), Access::Settings);
        assert!(!revoked_at_launch.begin_request());
    }
}

/// A browser becoming ready isn't proof of permission for other sockets.
#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum NetworkAccess {
    #[default]
    Unknown,
    Blocked,
    Browsing,
}

impl NetworkAccess {
    pub(super) fn blocked(self) -> bool {
        self == Self::Blocked
    }

    /// The raw discovery queries back off exponentially. Restart them once
    /// after consent or a first result that missed the initial queries.
    pub(super) fn observe(&mut self, blocked: bool, missed_start: bool) -> bool {
        let restart = !blocked && (self.blocked() || (*self == Self::Unknown && missed_start));
        *self = if blocked {
            Self::Blocked
        } else {
            Self::Browsing
        };
        restart
    }
}

#[cfg(test)]
mod browse_tests {
    use super::*;

    #[test]
    fn only_a_policy_block_or_a_slow_first_start_restarts_routing() {
        let mut browser = NetworkAccess::default();
        assert!(!browser.blocked());
        assert!(!browser.observe(false, false));
        assert!(!browser.observe(false, true));
        assert!(!browser.blocked());
        assert!(!browser.observe(true, false));
        assert!(browser.blocked());
        assert!(!browser.observe(true, false));
        assert!(browser.observe(false, false));
        assert!(!browser.blocked());
        assert!(!browser.observe(false, false));

        let mut delayed = NetworkAccess::default();
        assert!(delayed.observe(false, true));
        assert!(!delayed.observe(false, true));
    }
}
