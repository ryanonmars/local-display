//! Verify detached signatures before trusting portable release metadata or artifacts.

use ring::signature::{ED25519, UnparsedPublicKey};
pub use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use url::Url;

#[cfg(feature = "https")]
pub mod https;
#[cfg(test)]
mod tests;

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const SIGNATURE_BYTES: usize = 64;
const MAX_MANIFEST_LIFETIME: u64 = 30 * 24 * 60 * 60;
const MAX_CLOCK_SKEW: u64 = 5 * 60;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Preview,
}

#[derive(Debug)]
pub struct InstalledVersion {
    pub version: Version,
    pub platform: Platform,
    pub architecture: Architecture,
    /// Windows NT version and build, or Linux kernel version.
    pub os_version: [u32; 3],
    pub channel: Channel,
    pub development: bool,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("release metadata exceeded the maximum supported length")]
    ManifestTooLarge,
    #[error("release metadata has an invalid signature")]
    BadSignature,
    #[error("release metadata has an unsupported structure")]
    BadManifest,
    #[error("release metadata has expired or the system clock is incorrect")]
    InvalidTime,
    #[error("release download location must be a plain HTTPS URL")]
    BadUrl,
    #[error("update service could not be reached")]
    Network,
    #[error("update service returned HTTP {0}")]
    HttpStatus(u16),
    #[error("release download was incomplete or exceeded its signed length")]
    ArtifactLength,
    #[error("release download failed SHA-256 verification")]
    ArtifactDigest,
    #[error("release download could not be saved")]
    Save(#[source] std::io::Error),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    generated_at: u64,
    expires_at: u64,
    releases: Vec<ReleaseMetadata>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseMetadata {
    version: Version,
    channel: Channel,
    platform: Platform,
    architecture: Architecture,
    minimum_os: [u32; 3],
    url: Url,
    size: u64,
    sha256: String,
    notes: String,
}

#[derive(Clone, Debug)]
pub struct Release {
    metadata: ReleaseMetadata,
    #[cfg(feature = "https")]
    signer: [u8; 32],
    #[cfg(feature = "https")]
    expires_at: u64,
}

impl Release {
    pub fn version(&self) -> &Version {
        &self.metadata.version
    }

    pub fn notes(&self) -> &str {
        &self.metadata.notes
    }

    pub fn url(&self) -> &Url {
        &self.metadata.url
    }

    pub fn size(&self) -> u64 {
        self.metadata.size
    }

    pub fn artifact_verifier(&self) -> ArtifactVerifier {
        ArtifactVerifier {
            bytes_remaining: Some(self.metadata.size),
            digest: Sha256::new(),
            expected: self.metadata.sha256.clone(),
        }
    }
}

#[derive(Debug)]
pub struct VerifiedManifest {
    releases: Vec<Release>,
}

impl VerifiedManifest {
    /// Verify the signature over the exact bytes supplied by the release publisher.
    ///
    /// `key` is a pinned raw Ed25519 public key bundled with the application.
    /// The detached signature is exactly 64 raw bytes.
    pub fn verify(
        bytes: &[u8],
        signature: &[u8],
        key: &[u8; 32],
        now: SystemTime,
    ) -> Result<Self, Error> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(Error::ManifestTooLarge);
        }
        if signature.len() != SIGNATURE_BYTES {
            return Err(Error::BadSignature);
        }
        UnparsedPublicKey::new(&ED25519, key)
            .verify(bytes, signature)
            .map_err(|_| Error::BadSignature)?;

        let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| Error::BadManifest)?;
        if manifest.schema != 1 {
            return Err(Error::BadManifest);
        }
        let now = unix_seconds(now)?;
        let lifetime = manifest
            .expires_at
            .checked_sub(manifest.generated_at)
            .ok_or(Error::InvalidTime)?;
        if lifetime == 0
            || lifetime > MAX_MANIFEST_LIFETIME
            || manifest.generated_at > now.saturating_add(MAX_CLOCK_SKEW)
            || manifest.expires_at <= now
        {
            return Err(Error::InvalidTime);
        }

        let mut seen = HashSet::new();
        let mut releases = Vec::with_capacity(manifest.releases.len());
        for metadata in manifest.releases {
            if (metadata.channel == Channel::Stable) != metadata.version.pre.is_empty()
                || !metadata.version.build.is_empty()
                || metadata.minimum_os[0] == 0
                || metadata.size == 0
                || metadata.notes.len() > 16 * 1024
                || !valid_digest(&metadata.sha256)
                || !seen.insert((
                    metadata.platform,
                    metadata.architecture,
                    metadata.version.clone(),
                ))
            {
                return Err(Error::BadManifest);
            }
            validate_url(&metadata.url, false)?;
            releases.push(Release {
                metadata,
                #[cfg(feature = "https")]
                signer: *key,
                #[cfg(feature = "https")]
                expires_at: manifest.expires_at,
            });
        }
        Ok(Self { releases })
    }

    /// Find the newest compatible version newer than the installed version.
    ///
    /// Preview participation includes stable versions and development builds never qualify.
    /// A skipped version remains suppressed until a newer eligible candidate is available.
    pub fn update_for(
        &self,
        installed: &InstalledVersion,
        skipped_version: Option<&Version>,
    ) -> Option<&Release> {
        if installed.development {
            return None;
        }
        let candidate = self
            .releases
            .iter()
            .filter(|release| {
                let metadata = &release.metadata;
                metadata.platform == installed.platform
                    && metadata.architecture == installed.architecture
                    && metadata.minimum_os <= installed.os_version
                    && (metadata.channel == Channel::Stable
                        || installed.channel == Channel::Preview)
                    && metadata.version.cmp_precedence(&installed.version).is_gt()
            })
            .max_by(|left, right| left.version().cmp_precedence(right.version()))?;
        if skipped_version
            .is_some_and(|skipped| skipped.cmp_precedence(candidate.version()).is_ge())
        {
            return None;
        }
        Some(candidate)
    }
}

pub struct ArtifactVerifier {
    bytes_remaining: Option<u64>,
    digest: Sha256,
    expected: String,
}

impl ArtifactVerifier {
    pub fn consume(&mut self, piece: &[u8]) -> Result<(), Error> {
        self.bytes_remaining = self
            .bytes_remaining
            .and_then(|remaining| remaining.checked_sub(piece.len() as u64));
        if self.bytes_remaining.is_none() {
            return Err(Error::ArtifactLength);
        }
        self.digest.update(piece);
        Ok(())
    }

    pub fn finish(self) -> Result<(), Error> {
        if self.bytes_remaining != Some(0) {
            return Err(Error::ArtifactLength);
        }
        let actual = format!("{:x}", self.digest.finalize());
        if actual != self.expected {
            return Err(Error::ArtifactDigest);
        }
        Ok(())
    }
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn unix_seconds(now: SystemTime) -> Result<u64, Error> {
    now.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| Error::InvalidTime)
}

fn validate_url(url: &Url, allow_query: bool) -> Result<(), Error> {
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || (!allow_query && url.query().is_some())
    {
        return Err(Error::BadUrl);
    }
    Ok(())
}
