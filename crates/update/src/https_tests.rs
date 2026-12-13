use super::*;
use crate::tests::{ARTIFACT, installed, manifest, release, signing_key};
use ring::signature::KeyPair;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer},
};

#[tokio::test]
async fn saves_only_complete_authenticated_updates_from_an_isolated_https_feed() {
    let signing_key = signing_key();
    let host = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base: Url = format!("https://{}/", host.local_addr().unwrap())
        .parse()
        .unwrap();

    let mut next = release("0.1.1", "stable", "windows", "x86_64");
    next["url"] = json!(base.join("artifact").unwrap().as_str());
    let mut document = manifest(vec![next]);
    let now = unix_seconds(SystemTime::now()).unwrap();
    document["generated_at"] = json!(now - 60);
    document["expires_at"] = json!(now + 3600);
    let document = serde_json::to_vec(&document).unwrap();
    let signature = signing_key.sign(&document).as_ref().to_vec();

    let rcgen::CertifiedKey {
        cert,
        signing_key: tls_key,
    } = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(tls_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let response_mode = Arc::new(AtomicU8::new(0));
    let server_mode = response_mode.clone();
    let server = tokio::spawn(async move {
        let document = Arc::new(document);
        let signature = Arc::new(signature);
        while let Ok((stream, _)) = host.accept().await {
            let acceptor = acceptor.clone();
            let document = document.clone();
            let signature = signature.clone();
            let mode = server_mode.load(Ordering::Acquire);
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                if reader.read_line(&mut request).await.is_err() {
                    return;
                }
                let mut buffer = String::new();
                loop {
                    buffer.clear();
                    match reader.read_line(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) if buffer == "\r\n" => break,
                        Ok(_) => {}
                    }
                }
                let request_target = request.split_ascii_whitespace().nth(1).unwrap_or("");
                let tampered = vec![0; ARTIFACT.len()];
                let (body, size): (&[u8], usize) = match request_target {
                    "/manifest" => (&document, document.len()),
                    "/signature" => (&signature, signature.len()),
                    "/artifact" => match mode {
                        1 => (&tampered, ARTIFACT.len()),
                        2 => (&ARTIFACT[..3], ARTIFACT.len()),
                        _ => (ARTIFACT, ARTIFACT.len()),
                    },
                    _ => return,
                };
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
                );
                let mut stream = reader.into_inner();
                let _ = stream.write_all(headers.as_bytes()).await;
                let _ = stream.write_all(body).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let mut client = ReleaseClient::new(
        base.join("manifest").unwrap(),
        base.join("signature").unwrap(),
        *<&[u8; 32]>::try_from(signing_key.public_key().as_ref()).unwrap(),
    )
    .unwrap();
    client.http = Client::builder()
        .https_only(true)
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_der(cert.der()).unwrap())
        .build()
        .unwrap();

    let release = client.check(&installed(), None).await.unwrap().unwrap();
    let output = tempfile::tempdir().unwrap();
    let target = output.path().join("verified.zip");
    assert_eq!(client.download(&release, &target).await.unwrap(), target);
    assert_eq!(std::fs::read(&target).unwrap(), ARTIFACT);
    #[cfg(windows)]
    {
        let mut zone = target.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        assert!(std::fs::read_to_string(zone).unwrap().contains("ZoneId=3"));
    }

    std::fs::write(&target, b"existing file").unwrap();
    assert!(matches!(
        client.download(&release, &target).await,
        Err(Error::Save(_))
    ));
    assert_eq!(std::fs::read(&target).unwrap(), b"existing file");

    response_mode.store(1, Ordering::Release);
    let tampered = output.path().join("tampered.zip");
    assert!(matches!(
        client.download(&release, &tampered).await,
        Err(Error::ArtifactDigest)
    ));
    assert!(!tampered.exists());

    response_mode.store(2, Ordering::Release);
    let interrupted = output.path().join("interrupted.zip");
    assert!(matches!(
        client.download(&release, &interrupted).await,
        Err(Error::Network | Error::ArtifactLength)
    ));
    assert!(!interrupted.exists());
    assert_eq!(output.path().read_dir().unwrap().count(), 1);
    server.abort();
}
