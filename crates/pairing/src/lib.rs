//! Explicit trust pins and protected local identities.

mod cli;
mod desktop_profile;
mod storage;

use directories::ProjectDirs;
use display_transport::{
    Identity, TransportError, TrustedPeer, fingerprint, pairing::ConfirmedPairing,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;
use zeroize::Zeroizing;

pub use cli::run_cli;
pub use desktop_profile::DesktopProfile;

const IDENTITY_VERSION: &[u8; 4] = b"LDI1";
const PIN_VERSION: &[u8; 4] = b"LDP1";
const NAMED_PIN_VERSION: &[u8; 4] = b"LDP2";
const MAX_PEER_NAME: usize = 63;
const MAX_CERTIFICATE_BYTES: usize = 4096;
const MAX_KEY_BYTES: usize = 4096;
const MAX_IDENTITY_BYTES: usize =
    IDENTITY_VERSION.len() + 2 + MAX_CERTIFICATE_BYTES + MAX_KEY_BYTES;
const RECORD_PREFIX_LEN: usize = PIN_VERSION.len() + 32;
const MAX_PIN_BYTES: u64 = (RECORD_PREFIX_LEN + 1 + MAX_PEER_NAME + MAX_CERTIFICATE_BYTES) as u64;
const MAX_METADATA_BYTES: u64 = 1024;

#[derive(Debug, Error)]
pub enum PairingError {
    #[error("no per-user local data directory is available")]
    NoLocalDirectory,
    #[error("secure identity storage is unavailable on this operating system")]
    Unsupported,
    #[error(
        "peer label must contain 1–32 ASCII lowercase letters, numbers, underscores or hyphens"
    )]
    InvalidLabel,
    #[error("enter the full 64 hexadecimal digit fingerprint displayed on the peer")]
    InvalidFingerprint,
    #[error("device nickname must be 1–63 UTF-8 bytes with no control characters")]
    InvalidNickname,
    #[error("the stored identity or trust record is invalid")]
    InvalidRecord,
    #[error("pairing data exceeds the size limit")]
    TooLarge,
    #[error("there is already a file or peer with that name")]
    AlreadyExists,
    #[error("this device is not trusted")]
    UnknownPeer,
    #[error("the identity became unavailable while opening the secure store")]
    IdentityUnavailable,
    #[error("Apple Keychain operation failed with status {0}")]
    Keychain(i32),
    #[error("Windows DPAPI operation failed: {0}")]
    Dpapi(io::Error),
    #[error("pairing data could not be read or written: {0}")]
    Io(#[from] io::Error),
    #[error("invalid device metadata")]
    Metadata(#[from] serde_json::Error),
    #[error(transparent)]
    Transport(#[from] TransportError),
}

/// Load the device identity, creating it in the operating system's secure store on first use.
pub fn load_identity() -> Result<Identity, PairingError> {
    if let Some(record) = storage::load()? {
        return decode_identity(&record);
    }
    let identity = Identity::generate()?;
    let record = encode_identity(&identity);
    if storage::create(&record)? {
        return Ok(identity);
    }
    // Another process could have initialized the store after our first read.
    let stored = storage::load()?.ok_or(PairingError::IdentityUnavailable)?;
    decode_identity(&stored)
}

/// Load the certificate previously confirmed and stored for this label.
pub fn load_trusted_peer(label: &str) -> Result<TrustedPeer, PairingError> {
    TrustStore::user()?.get(label)
}

/// Read local trust labels created by explicit pairing.
pub fn trusted_labels() -> Result<Vec<String>, PairingError> {
    TrustStore::user()?.labels()
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    Mac,
    Windows,
    Ios,
    IpadOs,
    // Recognize existing pins' metadata without making this platform active.
    #[serde(rename = "tvos")]
    Retired,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairedDevice {
    pub label: String,
    pub name: String,
    pub platform: Option<DevicePlatform>,
    pub remote_input: bool,
}

pub fn trusted_fingerprints() -> Result<BTreeMap<[u8; 32], PairedDevice>, PairingError> {
    TrustStore::user()?.fingerprints()
}

/// Local host opt-in, separate from accepting a display invitation.
pub fn set_remote_input(pin: [u8; 32], allowed: bool) -> Result<(), PairingError> {
    TrustStore::user()?.set_remote_input(pin, allowed)
}

/// Recheck both the session's exact pin and its grant. A label can be reused
/// after revocation. Missing, malformed or unreadable records never grant input.
pub fn remote_input_allowed(label: &str, pin: [u8; 32]) -> bool {
    TrustStore::user().is_ok_and(|store| store.remote_input_allowed(label, pin))
}

/// Give a trusted identity a local nickname without changing its certificate or CLI label.
pub fn rename_trusted_device(pin: [u8; 32], name: &str) -> Result<(), PairingError> {
    TrustStore::user()?.rename_fingerprint(pin, name)
}

/// Record the platform reported by a mutually authenticated presence connection.
pub fn record_trusted_device_platform(
    pin: [u8; 32],
    platform: DevicePlatform,
) -> Result<(), PairingError> {
    TrustStore::user()?.record_platform(pin, platform)
}

/// Remove every local alias for this exact peer certificate.
pub fn forget_trusted_device(pin: [u8; 32]) -> Result<(), PairingError> {
    TrustStore::user()?.forget_fingerprint(pin)
}

pub fn save_confirmed(peer: &ConfirmedPairing) -> Result<(), PairingError> {
    let store = TrustStore::user()?;
    store.save_confirmed(peer)
}

fn data_dir() -> Result<PathBuf, PairingError> {
    let project = ProjectDirs::from("local", "", DesktopProfile::current().application_name())
        .ok_or(PairingError::NoLocalDirectory)?;
    Ok(project.data_local_dir().to_owned())
}

fn encode_identity(identity: &Identity) -> Zeroizing<Vec<u8>> {
    let cert = identity.certificate_der();
    let key = identity.private_key_pkcs8_der();
    let mut record = Zeroizing::new(Vec::with_capacity(
        IDENTITY_VERSION.len() + 2 + cert.len() + key.len(),
    ));
    record.extend_from_slice(IDENTITY_VERSION);
    record.extend_from_slice(&(cert.len() as u16).to_be_bytes());
    record.extend_from_slice(cert);
    record.extend_from_slice(key);
    record
}

fn decode_identity(record: &[u8]) -> Result<Identity, PairingError> {
    if record.len() > MAX_IDENTITY_BYTES {
        return Err(PairingError::TooLarge);
    }
    let Some(body) = record.strip_prefix(IDENTITY_VERSION) else {
        return Err(PairingError::InvalidRecord);
    };
    let Some((length, material)) = body.split_first_chunk::<2>() else {
        return Err(PairingError::InvalidRecord);
    };
    let certificate_len = u16::from_be_bytes(*length) as usize;
    let Some((certificate, key)) = material.split_at_checked(certificate_len) else {
        return Err(PairingError::InvalidRecord);
    };
    if !(1..=MAX_CERTIFICATE_BYTES).contains(&certificate_len)
        || !(1..=MAX_KEY_BYTES).contains(&key.len())
    {
        return Err(PairingError::InvalidRecord);
    }
    Ok(Identity::from_pkcs8_der(certificate, key)?)
}

/// Confirmed certificate pins and metadata in a per-installation data directory.
pub struct TrustStore {
    directory: PathBuf,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct DeviceMetadata {
    name: Option<String>,
    platform: Option<DevicePlatform>,
    #[serde(default)]
    remote_input: bool,
}

impl TrustStore {
    fn user() -> Result<Self, PairingError> {
        Ok(Self::new(data_dir()?.join("pairings")))
    }

    /// Open trust records in the application’s private data directory.
    pub fn at_data_dir(directory: &Path) -> Self {
        Self::new(directory.join("pairings"))
    }

    pub fn save_confirmed(&self, peer: &ConfirmedPairing) -> Result<(), PairingError> {
        let der = peer.certificate_der();
        let pin = fingerprint(der);
        if self.fingerprints()?.contains_key(&pin) {
            return Ok(());
        }
        let encoded = hex::encode(pin);
        let label = format!("pair-{}", &encoded[..27]);
        match self.add_record(&label, der, pin, Some(peer.name())) {
            Err(PairingError::AlreadyExists) if self.get(&label)?.fingerprint() == pin => Ok(()),
            result => result,
        }
    }

    fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn path(&self, label: &str) -> Result<PathBuf, PairingError> {
        if !valid_label(label) {
            return Err(PairingError::InvalidLabel);
        }
        Ok(self.directory.join(format!("peer-{label}.pin")))
    }

    fn lock_for_write(&self) -> Result<File, PairingError> {
        fs::create_dir_all(&self.directory)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join(".trust.lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    fn add(&self, label: &str, cert: &[u8], expected: [u8; 32]) -> Result<(), PairingError> {
        self.add_record(label, cert, expected, None)
    }

    fn add_record(
        &self,
        label: &str,
        cert: &[u8],
        expected: [u8; 32],
        name: Option<&str>,
    ) -> Result<(), PairingError> {
        let path = self.path(label)?;
        TrustedPeer::verify(cert, expected)?;
        if name.is_some_and(|name| !valid_peer_name(name)) {
            return Err(PairingError::InvalidRecord);
        }
        let mut record = Vec::new();
        record.extend_from_slice(if name.is_some() {
            NAMED_PIN_VERSION
        } else {
            PIN_VERSION
        });
        record.extend_from_slice(&expected);
        if let Some(name) = name {
            record.push(name.len() as u8);
            record.extend_from_slice(name.as_bytes());
        }
        record.extend_from_slice(cert);
        let _lock = self.lock_for_write()?;
        // A crash between removing the last pin and deleting its metadata
        // must not let a future pairing inherit a previous input grant.
        if self.labels_for_pin(expected)?.is_empty() {
            self.remove_metadata(expected)?;
        }
        write_new(&path, &record)
    }

    fn read(&self, label: &str) -> Result<Vec<u8>, PairingError> {
        read_limited(&self.path(label)?, MAX_PIN_BYTES)?.ok_or(PairingError::UnknownPeer)
    }

    pub fn get(&self, label: &str) -> Result<TrustedPeer, PairingError> {
        self.get_record(label).map(|(peer, _)| peer)
    }

    fn get_record(&self, label: &str) -> Result<(TrustedPeer, String), PairingError> {
        let record = self.read(label)?;
        let (version, body) = record
            .split_first_chunk::<4>()
            .ok_or(PairingError::InvalidRecord)?;
        let (expected, payload) = body
            .split_first_chunk::<32>()
            .ok_or(PairingError::InvalidRecord)?;
        let (name, der) = match version {
            PIN_VERSION => (label, payload),
            NAMED_PIN_VERSION => {
                let (length, rest) = payload.split_first().ok_or(PairingError::InvalidRecord)?;
                let (name, der) = rest
                    .split_at_checked(usize::from(*length))
                    .ok_or(PairingError::InvalidRecord)?;
                let name = std::str::from_utf8(name)
                    .ok()
                    .filter(|name| valid_peer_name(name))
                    .ok_or(PairingError::InvalidRecord)?;
                (name, der)
            }
            _ => return Err(PairingError::InvalidRecord),
        };
        Ok((TrustedPeer::verify(der, *expected)?, name.to_owned()))
    }

    fn forget(&self, label: &str) -> Result<(), PairingError> {
        let path = self.path(label)?;
        let _lock = self.lock_for_write()?;
        let old_pin = self.get(label).ok().map(|peer| peer.fingerprint());
        self.remove_pin(&path)?;
        if let Some(pin) = old_pin
            && self.labels_for_pin(pin)?.is_empty()
        {
            self.remove_metadata(pin)?;
        }
        Ok(())
    }

    fn remove_pin(&self, path: &Path) -> Result<(), PairingError> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(PairingError::UnknownPeer),
            Err(error) => Err(error.into()),
        }
    }

    pub fn forget_fingerprint(&self, pin: [u8; 32]) -> Result<(), PairingError> {
        let _lock = self.lock_for_write()?;
        let labels = self.labels_for_pin(pin)?;
        if labels.is_empty() {
            return Err(PairingError::UnknownPeer);
        }
        for label in labels {
            self.remove_pin(&self.path(&label)?)?;
        }
        self.remove_metadata(pin)
    }

    fn labels_for_pin(&self, pin: [u8; 32]) -> Result<Vec<String>, PairingError> {
        Ok(self
            .labels()?
            .into_iter()
            .filter(|label| self.get(label).is_ok_and(|peer| peer.fingerprint() == pin))
            .collect())
    }

    fn metadata_path(&self, pin: [u8; 32]) -> PathBuf {
        self.directory
            .join(format!("device-{}.json", hex::encode(pin)))
    }

    fn metadata(&self, pin: [u8; 32]) -> Result<DeviceMetadata, PairingError> {
        let Some(bytes) = read_limited(&self.metadata_path(pin), MAX_METADATA_BYTES)? else {
            return Ok(DeviceMetadata::default());
        };
        let metadata: DeviceMetadata = serde_json::from_slice(&bytes)?;
        if metadata
            .name
            .as_deref()
            .is_some_and(|name| !valid_peer_name(name))
        {
            return Err(PairingError::InvalidRecord);
        }
        Ok(metadata)
    }

    fn remove_metadata(&self, pin: [u8; 32]) -> Result<(), PairingError> {
        match fs::remove_file(self.metadata_path(pin)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn rename_fingerprint(&self, pin: [u8; 32], name: &str) -> Result<(), PairingError> {
        let name = name.trim();
        if !valid_peer_name(name) {
            return Err(PairingError::InvalidNickname);
        }
        self.update_metadata(pin, |metadata| metadata.name = Some(name.to_owned()))
    }

    fn record_platform(&self, pin: [u8; 32], platform: DevicePlatform) -> Result<(), PairingError> {
        self.update_metadata(pin, |metadata| metadata.platform = Some(platform))
    }

    fn set_remote_input(&self, pin: [u8; 32], allowed: bool) -> Result<(), PairingError> {
        self.update_metadata(pin, |metadata| metadata.remote_input = allowed)
    }

    fn remote_input_allowed(&self, label: &str, pin: [u8; 32]) -> bool {
        self.get(label).is_ok_and(|peer| peer.fingerprint() == pin)
            && self.metadata(pin).is_ok_and(|metadata| {
                metadata.remote_input && metadata.platform != Some(DevicePlatform::Retired)
            })
    }

    fn update_metadata(
        &self,
        pin: [u8; 32],
        edit: impl FnOnce(&mut DeviceMetadata),
    ) -> Result<(), PairingError> {
        let _lock = self.lock_for_write()?;
        if self.labels_for_pin(pin)?.is_empty() {
            return Err(PairingError::UnknownPeer);
        }
        // An unreadable file may still contain valid preferences. Repair
        // malformed records on explicit edits, but propagate storage errors.
        let previous = match self.metadata(pin) {
            Ok(metadata) => Some(metadata),
            Err(error @ PairingError::Io(_)) => return Err(error),
            Err(_) => None,
        };
        let mut metadata = previous.clone().unwrap_or_default();
        edit(&mut metadata);
        if Some(&metadata) != previous.as_ref() {
            let mut staged = tempfile::NamedTempFile::new_in(&self.directory)?;
            serde_json::to_writer(staged.as_file_mut(), &metadata)?;
            staged.as_file().sync_all()?;
            staged
                .persist(self.metadata_path(pin))
                .map_err(|error| error.error)?;
        }
        Ok(())
    }

    fn labels(&self) -> Result<Vec<String>, PairingError> {
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut labels = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(label) = name
                .to_str()
                .and_then(|name| name.strip_prefix("peer-"))
                .and_then(|name| name.strip_suffix(".pin"))
                .filter(|label| valid_label(label))
                && entry.file_type()?.is_file()
            {
                labels.push(label.to_owned());
            }
        }
        labels.sort_unstable();
        Ok(labels)
    }

    pub fn fingerprints(&self) -> Result<BTreeMap<[u8; 32], PairedDevice>, PairingError> {
        Ok(self
            .labels()?
            .into_iter()
            .filter_map(|label| {
                let (peer, name) = self.get_record(&label).ok()?;
                let pin = peer.fingerprint();
                // Metadata is optional and never participates in certificate trust.
                let metadata = self.metadata(pin).unwrap_or_default();
                if metadata.platform == Some(DevicePlatform::Retired) {
                    return None;
                }
                Some((
                    pin,
                    PairedDevice {
                        label,
                        name: metadata.name.unwrap_or(name),
                        platform: metadata.platform,
                        remote_input: metadata.remote_input,
                    },
                ))
            })
            .collect())
    }
}

fn valid_peer_name(name: &str) -> bool {
    (1..=MAX_PEER_NAME).contains(&name.len())
        && !name.trim().is_empty()
        && !name.chars().any(char::is_control)
}

fn valid_label(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label.bytes().all(|part| {
            part.is_ascii_lowercase() || part.is_ascii_digit() || matches!(part, b'-' | b'_')
        })
}

fn read_limited(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>, PairingError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(maximum + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(PairingError::TooLarge);
    }
    Ok(Some(bytes))
}

fn write_new(path: &Path, content: &[u8]) -> Result<(), PairingError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(content)?;
    staged.as_file().sync_all()?;
    match staged.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            Err(PairingError::AlreadyExists)
        }
        Err(error) => Err(error.error.into()),
    }
}

#[cfg(test)]
mod tests;
