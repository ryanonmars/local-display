/// Local storage namespaces for desktop builds sharing the same Mac account.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopProfile {
    Normal,
    #[cfg(target_os = "macos")]
    Development,
    #[cfg(target_os = "macos")]
    UpdateTest,
}

impl DesktopProfile {
    pub fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            use core_foundation::{
                base::TCFType,
                bundle::{CFBundle, CFBundleGetIdentifier},
                string::CFString,
            };
            use std::sync::OnceLock;

            static PROFILE: OnceLock<DesktopProfile> = OnceLock::new();
            *PROFILE.get_or_init(|| {
                let bundle = CFBundle::main_bundle();
                // SAFETY: The main bundle is live and owns its identifier, if present.
                let id = unsafe {
                    let value = CFBundleGetIdentifier(bundle.as_concrete_TypeRef());
                    (!value.is_null()).then(|| CFString::wrap_under_get_rule(value).to_string())
                };
                Self::for_bundle(id.as_deref(), cfg!(debug_assertions))
            })
        }
        #[cfg(not(target_os = "macos"))]
        Self::Normal
    }

    #[cfg(target_os = "macos")]
    fn for_bundle(identifier: Option<&str>, debug: bool) -> Self {
        match (identifier, debug) {
            // Keep the original signed Mac identity and its existing trust.
            (Some("local.localdisplay.development"), false) => Self::Normal,
            (Some("local.localdisplay.updatetest"), false) => Self::UpdateTest,
            _ => Self::Development,
        }
    }

    pub fn application_name(self) -> &'static str {
        match self {
            Self::Normal => "Local Display",
            #[cfg(target_os = "macos")]
            Self::Development => "Local Display Dev",
            #[cfg(target_os = "macos")]
            Self::UpdateTest => "Local Display Update Test",
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn keychain_account(self) -> &'static str {
        match self {
            Self::Normal => "v1",
            Self::Development => "desktop-dev-v1",
            Self::UpdateTest => "desktop-update-test-v1",
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::DesktopProfile;

    #[test]
    fn legacy_release_state_is_exclusive_to_the_optimized_release_bundle() {
        let normal_id = Some("local.localdisplay.development");
        let test_id = Some("local.localdisplay.updatetest");
        let dev_id = Some("local.localdisplay.dev");
        let normal = DesktopProfile::for_bundle(normal_id, false);
        let test = DesktopProfile::for_bundle(test_id, false);
        let dev = DesktopProfile::for_bundle(dev_id, true);
        assert_eq!(normal.application_name(), "Local Display");
        assert_eq!(normal.keychain_account(), "v1");
        assert_eq!(test, DesktopProfile::UpdateTest);
        assert_eq!(dev, DesktopProfile::Development);
        assert_eq!(DesktopProfile::for_bundle(normal_id, true), dev);
        assert_eq!(DesktopProfile::for_bundle(None, false), dev);
        assert_ne!(dev.keychain_account(), test.keychain_account());
        assert_ne!(dev.application_name(), test.application_name());
    }
}
