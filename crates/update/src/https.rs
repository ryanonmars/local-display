//! HTTPS transport for signed release data. The caller owns scheduling and preferences.

use super::{
    ArtifactVerifier, Error, InstalledVersion, MAX_MANIFEST_BYTES, Release, SIGNATURE_BYTES,
    VerifiedManifest, unix_seconds, validate_url,
};
use reqwest::{Client, Response, StatusCode, redirect::Policy};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::Builder;
use tokio::io::AsyncWriteExt;
use url::Url;

#[cfg(test)]
#[path = "https_tests.rs"]
mod tests;

const METADATA_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub struct ReleaseClient {
    http: Client,
    manifest_url: Url,
    signature_url: Url,
    key: [u8; 32],
}

impl ReleaseClient {
    pub fn new(manifest_url: Url, signature_url: Url, key: [u8; 32]) -> Result<Self, Error> {
        validate_url(&manifest_url, false)?;
        validate_url(&signature_url, false)?;
        let http = Client::builder()
            .https_only(true)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(METADATA_TIMEOUT)
            .redirect_policy(Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 || validate_url(attempt.url(), true).is_err() {
                    return attempt.error("invalid release redirect");
                }
                attempt.follow()
            }))
            .build()
            .map_err(|_| Error::Network)?;
        Ok(Self {
            http,
            manifest_url,
            signature_url,
            key,
        })
    }

    pub async fn check(
        &self,
        installed: &InstalledVersion,
        skipped_version: Option<&semver::Version>,
    ) -> Result<Option<Release>, Error> {
        if installed.development {
            return Ok(None);
        }
        let (metadata, signature) = tokio::try_join!(
            self.fetch_metadata(self.manifest_url.clone(), MAX_MANIFEST_BYTES),
            self.fetch_metadata(self.signature_url.clone(), SIGNATURE_BYTES),
        )?;
        let manifest =
            VerifiedManifest::verify(&metadata, &signature, &self.key, SystemTime::now())?;
        Ok(manifest.update_for(installed, skipped_version).cloned())
    }

    /// Download into a private temporary file and publish it only after verification.
    /// An existing output path always remains untouched.
    pub async fn download(&self, release: &Release, destination: &Path) -> Result<PathBuf, Error> {
        if release.signer != self.key {
            return Err(Error::BadSignature);
        }
        if unix_seconds(SystemTime::now())? >= release.expires_at {
            return Err(Error::InvalidTime);
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut response = self.get(release.url().clone(), DOWNLOAD_TIMEOUT).await?;
        if response
            .content_length()
            .is_some_and(|size| size != release.size())
        {
            return Err(Error::ArtifactLength);
        }
        let temporary = Builder::new()
            .prefix(".local-display-update-")
            .suffix(".partial")
            .tempfile_in(parent)
            .map_err(Error::Save)?;
        let mut file = tokio::fs::File::from_std(temporary.reopen().map_err(Error::Save)?);

        let mut verifier: ArtifactVerifier = release.artifact_verifier();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
            verifier.consume(&chunk)?;
            file.write_all(&chunk).await.map_err(Error::Save)?;
        }
        verifier.finish()?;
        file.sync_all().await.map_err(Error::Save)?;
        drop(file);
        #[cfg(windows)]
        {
            // Keep the Internet zone marking Windows normally attaches to downloads.
            let mut zone = temporary.path().as_os_str().to_owned();
            zone.push(":Zone.Identifier");
            tokio::fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")
                .await
                .map_err(Error::Save)?;
        }
        temporary
            .persist_noclobber(destination)
            .map_err(|error| Error::Save(error.error))?;
        Ok(destination.to_owned())
    }

    async fn fetch_metadata(&self, url: Url, limit: usize) -> Result<Vec<u8>, Error> {
        let mut response = self.get(url, METADATA_TIMEOUT).await?;
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(Error::ManifestTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Network)? {
            if chunk.len() > limit - body.len() {
                return Err(Error::ManifestTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn get(&self, url: Url, timeout: Duration) -> Result<Response, Error> {
        let response = self
            .http
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .map_err(|_| Error::Network)?;
        if response.status() != StatusCode::OK {
            return Err(Error::HttpStatus(response.status().as_u16()));
        }
        Ok(response)
    }
}
