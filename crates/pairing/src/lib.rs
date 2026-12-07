//! Offline public-certificate exchange, explicit trust pins and protected local identities.

mod cli;
mod storage;

use directories::ProjectDirs;
use display_transport::{Identity, TransportError, TrustedPeer, fingerprint};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;
use zeroize::Zeroizing;

pub use cli::run_cli;

const IDENTITY_VERSION: &[u8; 4] = b"LDI1";
const PIN_VERSION: &[u8; 4] = b"LDP1";
const MAX_CERTIFICATE_BYTES: usize = 4096;
const MAX_KEY_BYTES: usize = 4096;
const MAX_IDENTITY_BYTES: usize =
    IDENTITY_VERSION.len() + 2 + MAX_CERTIFICATE_BYTES + MAX_KEY_BYTES;
const RECORD_PREFIX_LEN: usize = PIN_VERSION.len() + 32;
const MAX_PIN_BYTES: u64 = (RECORD_PREFIX_LEN + MAX_CERTIFICATE_BYTES) as u64;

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
    #[error("the stored identity or trust record is invalid")]
    InvalidRecord,
    #[error("pairing data exceeds the size limit")]
    TooLarge,
    #[error("there is already a file or peer with that name")]
    AlreadyExists,
    #[error("no peer was paired under that label")]
    UnknownPeer,
    #[error("the identity became unavailable while opening the secure store")]
    IdentityUnavailable,
    #[error("macOS Keychain operation failed with status {0}")]
    Keychain(i32),
    #[error("Windows DPAPI operation failed: {0}")]
    Dpapi(io::Error),
    #[error("pairing data could not be read or written: {0}")]
    Io(#[from] io::Error),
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

fn data_dir() -> Result<PathBuf, PairingError> {
    let project =
        ProjectDirs::from("local", "", "Local Display").ok_or(PairingError::NoLocalDirectory)?;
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

struct TrustStore {
    directory: PathBuf,
}

impl TrustStore {
    fn user() -> Result<Self, PairingError> {
        Ok(Self::new(data_dir()?.join("pairings")))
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

    fn add(&self, label: &str, cert: &[u8], expected: [u8; 32]) -> Result<(), PairingError> {
        let path = self.path(label)?;
        TrustedPeer::verify(cert, expected)?;
        let mut record = Vec::with_capacity(RECORD_PREFIX_LEN + cert.len());
        record.extend_from_slice(PIN_VERSION);
        record.extend_from_slice(&expected);
        record.extend_from_slice(cert);
        fs::create_dir_all(&self.directory)?;
        write_new(&path, &record)
    }

    fn read(&self, label: &str) -> Result<Vec<u8>, PairingError> {
        read_limited(&self.path(label)?, MAX_PIN_BYTES)?.ok_or(PairingError::UnknownPeer)
    }

    fn get(&self, label: &str) -> Result<TrustedPeer, PairingError> {
        let record = self.read(label)?;
        let (expected, der) = record
            .strip_prefix(PIN_VERSION)
            .and_then(<[u8]>::split_first_chunk::<32>)
            .ok_or(PairingError::InvalidRecord)?;
        Ok(TrustedPeer::verify(der, *expected)?)
    }

    fn forget(&self, label: &str) -> Result<(), PairingError> {
        match fs::remove_file(self.path(label)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(PairingError::UnknownPeer),
            Err(error) => Err(error.into()),
        }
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
