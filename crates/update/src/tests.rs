use super::*;
use ring::{rand::SystemRandom, signature::Ed25519KeyPair, signature::KeyPair};
use serde_json::{Value, json};
use std::time::Duration;

const NOW: u64 = 2_000_000_000;
pub(super) const ARTIFACT: &[u8] = b"signed artifact content";

pub(super) fn release(version: &str, channel: &str, platform: &str, architecture: &str) -> Value {
    json!({
        "version": version,
        "channel": channel,
        "platform": platform,
        "architecture": architecture,
        "minimum_os": [10, 0, 19045],
        "url": "https://releases.example.invalid/local-display.zip",
        "size": ARTIFACT.len(),
        "sha256": format!("{:x}", Sha256::digest(ARTIFACT)),
        "notes": "Example update.",
    })
}

pub(super) fn manifest(releases: Vec<Value>) -> Value {
    json!({
        "schema": 1,
        "generated_at": NOW - 60,
        "expires_at": NOW + 60,
        "releases": releases,
    })
}

pub(super) fn signing_key() -> Ed25519KeyPair {
    let ephemeral = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(ephemeral.as_ref()).unwrap()
}

fn verify(fixture: &Value) -> Result<VerifiedManifest, Error> {
    let key = signing_key();
    let data = serde_json::to_vec(fixture).unwrap();
    let signature = key.sign(&data);
    VerifiedManifest::verify(
        &data,
        signature.as_ref(),
        key.public_key().as_ref().try_into().unwrap(),
        UNIX_EPOCH + Duration::from_secs(NOW),
    )
}

pub(super) fn installed() -> InstalledVersion {
    InstalledVersion {
        version: Version::new(0, 1, 0),
        platform: Platform::Windows,
        architecture: Architecture::X86_64,
        os_version: [10, 0, 19045],
        channel: Channel::Stable,
        development: false,
    }
}

#[test]
fn verifies_exact_signed_bytes_and_the_pinned_key() {
    let key = signing_key();
    let other_key = signing_key();
    let mut bytes = serde_json::to_vec(&manifest(vec![])).unwrap();
    let signature = key.sign(&bytes);
    let now = UNIX_EPOCH + Duration::from_secs(NOW);
    let public_key = key.public_key().as_ref().try_into().unwrap();
    assert!(VerifiedManifest::verify(&bytes, signature.as_ref(), public_key, now).is_ok());
    let mut forged_signature = signature.as_ref().to_vec();
    forged_signature[0] ^= 1;
    assert!(matches!(
        VerifiedManifest::verify(&bytes, &forged_signature, public_key, now),
        Err(Error::BadSignature)
    ));
    assert!(matches!(
        VerifiedManifest::verify(
            &bytes,
            signature.as_ref(),
            other_key.public_key().as_ref().try_into().unwrap(),
            now,
        ),
        Err(Error::BadSignature)
    ));
    bytes.push(b' ');
    assert!(matches!(
        VerifiedManifest::verify(&bytes, signature.as_ref(), public_key, now),
        Err(Error::BadSignature)
    ));
    assert!(matches!(
        VerifiedManifest::verify(&[0; MAX_MANIFEST_BYTES + 1], &[], public_key, now),
        Err(Error::ManifestTooLarge)
    ));
}

#[test]
fn rejects_expired_future_and_long_lived_manifests() {
    let mut fixture = manifest(vec![]);
    fixture["expires_at"] = json!(NOW);
    assert!(matches!(verify(&fixture), Err(Error::InvalidTime)));
    fixture["expires_at"] = json!(NOW + MAX_MANIFEST_LIFETIME + 1);
    assert!(matches!(verify(&fixture), Err(Error::InvalidTime)));
    fixture["generated_at"] = json!(NOW + MAX_CLOCK_SKEW + 1);
    fixture["expires_at"] = json!(NOW + MAX_CLOCK_SKEW + 60);
    assert!(matches!(verify(&fixture), Err(Error::InvalidTime)));
}

#[test]
fn rejects_insecure_urls_and_invalid_release_assumptions() {
    let valid = release("0.1.1", "stable", "windows", "x86_64");
    for url in [
        "http://example.invalid/app.zip",
        "https://private:secret@example.invalid/app.zip",
        "https://example.invalid/app.zip?token=private",
        "https://example.invalid/app.zip#metadata",
    ] {
        let mut fixture = valid.clone();
        fixture["url"] = json!(url);
        assert!(matches!(
            verify(&manifest(vec![fixture])),
            Err(Error::BadUrl)
        ));
    }
    assert!(matches!(
        verify(&manifest(vec![valid.clone(), valid])),
        Err(Error::BadManifest)
    ));
    assert!(matches!(
        verify(&manifest(vec![release(
            "0.1.1-beta.1",
            "stable",
            "windows",
            "x86_64"
        )])),
        Err(Error::BadManifest)
    ));
}

#[test]
fn chooses_only_newer_compatible_releases_in_the_selected_channel() {
    let mut os_incompatible = release("3.0.0", "stable", "windows", "x86_64");
    os_incompatible["minimum_os"] = json!([10, 0, 22000]);
    let fixture = manifest(vec![
        release("0.1.1", "stable", "windows", "x86_64"),
        release("0.1.10", "stable", "windows", "x86_64"),
        release("0.2.0-preview.1", "preview", "windows", "x86_64"),
        release("0.2.0-preview.2", "preview", "windows", "x86_64"),
        release("2.0.0", "stable", "linux", "x86_64"),
        release("2.0.0", "stable", "windows", "aarch64"),
        os_incompatible,
    ]);
    let verified = verify(&fixture).unwrap();
    let mut local = installed();
    assert_eq!(
        verified.update_for(&local, None).unwrap().version(),
        &Version::new(0, 1, 10)
    );
    assert!(
        verified
            .update_for(&local, Some(&Version::new(0, 1, 10)))
            .is_none()
    );
    local.channel = Channel::Preview;
    assert_eq!(
        verified.update_for(&local, None).unwrap().version(),
        &Version::parse("0.2.0-preview.2").unwrap()
    );
    local.version = Version::parse("0.2.0-preview.2+different-build").unwrap();
    assert!(verified.update_for(&local, None).is_none());
    local.version = Version::new(0, 1, 0);
    local.development = true;
    assert!(verified.update_for(&local, None).is_none());
}

#[test]
fn verifies_streamed_artifacts_and_rejects_tampering_and_incomplete_downloads() {
    let manifest = verify(&manifest(vec![release(
        "0.1.1", "stable", "windows", "x86_64",
    )]))
    .unwrap();
    let release = manifest.update_for(&installed(), None).unwrap();
    let mut good = release.artifact_verifier();
    for chunk in ARTIFACT.chunks(3) {
        good.consume(chunk).unwrap();
    }
    assert!(good.finish().is_ok());

    let mut truncated = release.artifact_verifier();
    truncated.consume(&ARTIFACT[..3]).unwrap();
    assert!(matches!(truncated.finish(), Err(Error::ArtifactLength)));

    let mut oversized = release.artifact_verifier();
    oversized.consume(ARTIFACT).unwrap();
    assert!(matches!(
        oversized.consume(b"extra"),
        Err(Error::ArtifactLength)
    ));
    assert!(matches!(oversized.finish(), Err(Error::ArtifactLength)));

    let mut tampered = release.artifact_verifier();
    tampered.consume(&[0; ARTIFACT.len()]).unwrap();
    assert!(matches!(tampered.finish(), Err(Error::ArtifactDigest)));
}

#[cfg(feature = "https")]
#[tokio::test]
async fn development_skips_https_and_offline_errors_are_recoverable() {
    // Reserve a loopback port and close connections before the TLS handshake.
    let loopback = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Url::parse(&format!(
        "https://{}/manifest",
        loopback.local_addr().unwrap()
    ))
    .unwrap();
    let key = signing_key();
    let app = https::ReleaseClient::new(
        endpoint.clone(),
        endpoint,
        *<&[u8; 32]>::try_from(key.public_key().as_ref()).unwrap(),
    )
    .unwrap();
    let mut local = installed();
    local.development = true;
    assert!(app.check(&local, None).await.unwrap().is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(25), loopback.accept())
            .await
            .is_err()
    );

    let close_connection = tokio::spawn(async move {
        while let Ok((stream, _)) = loopback.accept().await {
            drop(stream);
        }
    });
    local.development = false;
    assert!(matches!(app.check(&local, None).await, Err(Error::Network)));
    close_connection.abort();
}
