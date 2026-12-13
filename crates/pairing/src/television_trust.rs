//! tvOS can purge application files. Keep its bounded, confirmed trust records
//! in a device-only Keychain item and replace the whole item on each mutation.
use crate::{MAX_PIN_BYTES, PairingError, valid_label};
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    passwords::{PasswordOptions, get_generic_password, set_generic_password_options},
};
use security_framework_sys::base::errSecItemNotFound;
use std::{collections::BTreeMap, io, sync::Mutex};

const SERVICE: &str = "local.local-display.television-trust";
const ACCOUNT: &str = "v1";
const MAX_RECORDS: usize = 32;
const MAX_BYTES: usize = 512 * 1024;
static WRITE: Mutex<()> = Mutex::new(());
type Records = BTreeMap<String, Vec<u8>>;

fn records() -> Result<Records, PairingError> {
    let bytes = match get_generic_password(SERVICE, ACCOUNT) {
        Ok(bytes) => bytes,
        Err(error) if error.code() == errSecItemNotFound => return Ok(Records::new()),
        Err(error) => return Err(PairingError::Keychain(error.code())),
    };
    if bytes.len() > MAX_BYTES {
        return Err(PairingError::TooLarge);
    }
    let records: Records = serde_json::from_slice(&bytes)?;
    if records.len() > MAX_RECORDS
        || records
            .iter()
            .any(|(label, record)| !valid_label(label) || record.len() as u64 > MAX_PIN_BYTES)
    {
        return Err(PairingError::InvalidRecord);
    }
    Ok(records)
}

fn edit(change: impl FnOnce(&mut Records) -> Result<(), PairingError>) -> Result<(), PairingError> {
    let _write = WRITE
        .lock()
        .map_err(|_| io::Error::other("trust store unavailable"))?;
    let mut records = records()?;
    change(&mut records)?;
    let bytes = serde_json::to_vec(&records)?;
    if bytes.len() > MAX_BYTES {
        return Err(PairingError::TooLarge);
    }
    let mut options = PasswordOptions::new_generic_password(SERVICE, ACCOUNT);
    options.set_access_control(
        SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            0,
        )
        .map_err(|error| PairingError::Keychain(error.code()))?,
    );
    set_generic_password_options(&bytes, options)
        .map_err(|error| PairingError::Keychain(error.code()))
}

pub(crate) fn labels() -> Result<Vec<String>, PairingError> {
    Ok(records()?.into_keys().collect())
}

pub(crate) fn get(label: &str) -> Result<Vec<u8>, PairingError> {
    if !valid_label(label) {
        return Err(PairingError::InvalidLabel);
    }
    records()?.remove(label).ok_or(PairingError::UnknownPeer)
}

pub(crate) fn insert(label: &str, record: Vec<u8>) -> Result<(), PairingError> {
    edit(|records| {
        if records.contains_key(label) {
            return Err(PairingError::AlreadyExists);
        }
        if records.len() >= MAX_RECORDS || record.len() as u64 > MAX_PIN_BYTES {
            return Err(PairingError::TooLarge);
        }
        records.insert(label.to_owned(), record);
        Ok(())
    })
}

pub(crate) fn remove(labels: &[String]) -> Result<(), PairingError> {
    edit(|records| {
        let mut removed = false;
        for label in labels {
            removed |= records.remove(label).is_some();
        }
        if !removed {
            return Err(PairingError::UnknownPeer);
        }
        Ok(())
    })
}
