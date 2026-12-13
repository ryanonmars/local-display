use crate::PairingError;
use core_foundation::{
    base::{CFType, TCFType},
    data::CFData,
    dictionary::CFDictionary,
    string::CFString,
};
use security_framework::passwords::get_generic_password;
use security_framework_sys::{
    base::{errSecDuplicateItem, errSecItemNotFound},
    item::{kSecAttrAccount, kSecAttrService, kSecClass, kSecClassGenericPassword, kSecValueData},
    keychain_item::SecItemAdd,
};
use zeroize::Zeroizing;

#[cfg(any(target_os = "ios", target_os = "tvos"))]
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrAccessible: core_foundation::string::CFStringRef;
}

const SERVICE: &str = "local.local-display.device-identity";

fn account() -> &'static str {
    #[cfg(target_os = "macos")]
    return crate::DesktopProfile::current().keychain_account();
    #[cfg(any(target_os = "ios", target_os = "tvos"))]
    "v1"
}

pub(crate) fn load() -> Result<Option<Zeroizing<Vec<u8>>>, PairingError> {
    load_item(account())
}

fn load_item(account: &str) -> Result<Option<Zeroizing<Vec<u8>>>, PairingError> {
    match get_generic_password(SERVICE, account) {
        Ok(record) => Ok(Some(Zeroizing::new(record))),
        Err(error) if error.code() == errSecItemNotFound => Ok(None),
        Err(error) => Err(PairingError::Keychain(error.code())),
    }
}

pub(crate) fn create(record: &[u8]) -> Result<bool, PairingError> {
    create_item(account(), record)
}

fn create_item(account: &str, record: &[u8]) -> Result<bool, PairingError> {
    // On iOS and tvOS the identity stays on this
    // device and is available only while unlocked.
    // SAFETY: Security.framework provides these static Core Foundation strings.
    let attributes = unsafe {
        CFDictionary::from_CFType_pairs(&[
            (
                CFString::wrap_under_get_rule(kSecClass),
                CFType::wrap_under_get_rule(kSecClassGenericPassword.cast()),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrService),
                CFString::new(SERVICE).as_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kSecAttrAccount),
                CFString::new(account).as_CFType(),
            ),
            #[cfg(any(target_os = "ios", target_os = "tvos"))]
            (
                CFString::wrap_under_get_rule(kSecAttrAccessible),
                CFType::wrap_under_get_rule(
                    security_framework_sys::access_control::kSecAttrAccessibleWhenUnlockedThisDeviceOnly
                        .cast(),
                ),
            ),
            (
                CFString::wrap_under_get_rule(kSecValueData),
                CFData::from_buffer(record).as_CFType(),
            ),
        ])
    };
    // SAFETY: The dictionary owns valid CF values for the duration of the call.
    match unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), std::ptr::null_mut()) } {
        0 => Ok(true),
        status if status == errSecDuplicateItem => Ok(false),
        status => Err(PairingError::Keychain(status)),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{Identity, decode_identity, encode_identity};
    use security_framework::passwords::delete_generic_password;
    use security_framework_sys::keychain::{
        SecKeychainGetUserInteractionAllowed, SecKeychainSetUserInteractionAllowed,
    };

    struct RestoreInteraction(u8);

    impl Drop for RestoreInteraction {
        fn drop(&mut self) {
            // SAFETY: Restore the previously read setting for this test process.
            unsafe { SecKeychainSetUserInteractionAllowed(self.0) };
        }
    }

    struct RemoveItem<'a>(&'a str);

    impl Drop for RemoveItem<'_> {
        fn drop(&mut self) {
            let _ = delete_generic_password(SERVICE, self.0);
        }
    }

    #[test]
    #[ignore = "uses one temporary item in an unlocked macOS Keychain"]
    fn stores_identity_and_prevents_keychain_overwrite() {
        let mut previous = 0;
        // SAFETY: The out pointer references one writable Boolean. Disable UI
        // for this process so the test fails rather than displaying a prompt.
        assert_eq!(
            unsafe { SecKeychainGetUserInteractionAllowed(&mut previous) },
            0
        );
        let _restore = RestoreInteraction(previous);
        // SAFETY: 0 is the Core Foundation Boolean for false.
        assert_eq!(unsafe { SecKeychainSetUserInteractionAllowed(0) }, 0);

        let unique = tempfile::tempdir().unwrap();
        let account = format!(
            "test-{}",
            unique.path().file_name().unwrap().to_string_lossy()
        );
        let identity = Identity::generate().unwrap();
        assert!(create_item(&account, &encode_identity(&identity)).unwrap());
        let _cleanup = RemoveItem(&account);
        let other = Identity::generate().unwrap();
        assert!(!create_item(&account, &encode_identity(&other)).unwrap());
        let restored = decode_identity(&load_item(&account).unwrap().unwrap()).unwrap();
        assert_eq!(identity.certificate_der(), restored.certificate_der());
        delete_generic_password(SERVICE, &account).unwrap();
        assert!(load_item(&account).unwrap().is_none());
    }
}
