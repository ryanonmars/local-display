//! The TCP introduction supplies candidate certificates. Dedicated QUIC pairing
//! proves possession of their keys. Only a comparison and two approvals authorize
//! a pin for subsequent display sessions.

use crate::{Identity, PairedEndpoint, PeerConnection, TransportError, TrustedPeer, fingerprint};
use sha2::{Digest, Sha256};
use std::{io, net::SocketAddr, time::Duration};
use thiserror::Error;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const ALPN: &[u8] = b"local-display-pairing/1";
const MAGIC: &[u8; 4] = b"LDP1";
const IO_TIME: Duration = Duration::from_secs(5);
pub const APPROVAL_TIME: Duration = Duration::from_secs(45);
const MAX_CERTIFICATE: usize = 4096;
const MAX_NAME: usize = 63;

#[derive(Debug, Error)]
pub enum Error {
    #[error("pairing requires another device on the local network")]
    Route,
    #[error("the device sent an invalid pairing message")]
    Message,
    #[error("the device selected for pairing changed")]
    Identity,
    #[error("the pairing request expired")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("both devices must confirm the pairing code")]
    Declined,
    #[error("could not generate a secure pairing code")]
    Randomness,
    #[error("the pairing connection ended")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Transport(#[from] TransportError),
}

struct Introduction {
    name: String,
    certificate: Vec<u8>,
    port: u16,
}

impl Introduction {
    fn new(identity: &Identity, name: &str, port: u16) -> Result<Self, Error> {
        if !valid_name(name) {
            return Err(Error::Message);
        }
        Ok(Self {
            name: name.to_owned(),
            certificate: identity.certificate_der().to_vec(),
            port,
        })
    }

    async fn read(stream: &mut TcpStream) -> Result<Self, Error> {
        let mut magic = [0; 4];
        stream.read_exact(&mut magic).await?;
        let port = stream.read_u16().await?;
        let name_len = usize::from(stream.read_u8().await?);
        let cert_len = usize::from(stream.read_u16().await?);
        if &magic != MAGIC
            || !(1..=MAX_NAME).contains(&name_len)
            || !(1..=MAX_CERTIFICATE).contains(&cert_len)
        {
            return Err(Error::Message);
        }
        let mut name = vec![0; name_len];
        let mut certificate = vec![0; cert_len];
        stream.read_exact(&mut name).await?;
        stream.read_exact(&mut certificate).await?;
        let name = String::from_utf8(name).map_err(|_| Error::Message)?;
        if !valid_name(&name) {
            return Err(Error::Message);
        }
        Ok(Self {
            name,
            certificate,
            port,
        })
    }

    async fn write(&self, stream: &mut TcpStream) -> Result<(), Error> {
        stream.write_all(MAGIC).await?;
        stream.write_u16(self.port).await?;
        stream.write_u8(self.name.len() as u8).await?;
        stream.write_u16(self.certificate.len() as u16).await?;
        stream.write_all(self.name.as_bytes()).await?;
        stream.write_all(&self.certificate).await?;
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && !name.trim().is_empty()
        && !name.chars().any(char::is_control)
}

fn candidate(identity: &Identity, remote: &Introduction) -> Result<TrustedPeer, Error> {
    if identity.certificate_der() == remote.certificate {
        return Err(Error::Identity);
    }
    Ok(TrustedPeer::verify(
        &remote.certificate,
        fingerprint(&remote.certificate),
    )?)
}

pub struct IncomingPairing {
    stream: TcpStream,
    remote: Introduction,
}

impl IncomingPairing {
    pub async fn read(mut stream: TcpStream) -> Result<Self, Error> {
        if !crate::is_local_route(stream.peer_addr()?.ip()) {
            return Err(Error::Route);
        }
        let remote = timeout(IO_TIME, Introduction::read(&mut stream)).await??;
        if remote.port != 0 {
            return Err(Error::Message);
        }
        Ok(Self { stream, remote })
    }

    pub fn name(&self) -> &str {
        &self.remote.name
    }

    /// Call only after the local user accepts the incoming request.
    pub async fn accept(
        mut self,
        identity: &Identity,
        name: &str,
    ) -> Result<PendingPairing, Error> {
        let mut local = self.stream.local_addr()?;
        local.set_port(0);
        let endpoint = PairedEndpoint::bind_protocol(
            local,
            identity,
            &candidate(identity, &self.remote)?,
            ALPN,
        )?;
        let introduction = Introduction::new(identity, name, endpoint.local_addr()?.port())?;
        timeout(IO_TIME, introduction.write(&mut self.stream)).await??;
        let connection = endpoint.accept().await?;
        establish(endpoint, connection, introduction, self.remote, false).await
    }
}

/// The optional discovery fingerprint detects changed routes. It supplies no trust.
pub async fn connect(
    addresses: impl IntoIterator<Item = SocketAddr>,
    identity: &Identity,
    name: &str,
    expected: Option<[u8; 32]>,
) -> Result<PendingPairing, Error> {
    let mut result = Err(Error::Route);
    for address in addresses
        .into_iter()
        .filter(|address| crate::is_local_route(address.ip()))
    {
        result = match timeout(IO_TIME, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => Ok((stream, address)),
            Ok(Err(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        };
        if result.is_ok() {
            break;
        }
    }
    let (mut stream, mut address) = result?;
    let introduction = Introduction::new(identity, name, 0)?;
    timeout(IO_TIME, introduction.write(&mut stream)).await??;
    let remote = timeout(APPROVAL_TIME, Introduction::read(&mut stream)).await??;
    if remote.port == 0 {
        return Err(Error::Message);
    }
    if expected.is_some_and(|pin| pin != fingerprint(&remote.certificate)) {
        return Err(Error::Identity);
    }
    let mut local = stream.local_addr()?;
    local.set_port(0);
    address.set_port(remote.port);
    let endpoint =
        PairedEndpoint::bind_protocol(local, identity, &candidate(identity, &remote)?, ALPN)?;
    let connection = endpoint.connect(address).await?;
    establish(endpoint, connection, introduction, remote, true).await
}

pub struct PendingPairing {
    remote: Introduction,
    code: String,
    send: quinn::SendStream,
    receive: quinn::RecvStream,
    _endpoint: PairedEndpoint,
}

impl PendingPairing {
    pub fn name(&self) -> &str {
        &self.remote.name
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// The application must only pass true after an explicit local comparison.
    pub async fn confirm(mut self, approved: bool) -> Result<ConfirmedPairing, Error> {
        timeout(
            IO_TIME,
            AsyncWriteExt::write_u8(&mut self.send, u8::from(approved)),
        )
        .await??;
        self.send.finish().map_err(io::Error::other)?;
        if !approved {
            let _ = timeout(IO_TIME, self.send.stopped()).await;
            return Err(Error::Declined);
        }
        let decision = timeout(APPROVAL_TIME, AsyncReadExt::read_u8(&mut self.receive)).await??;
        if decision != 1 {
            return Err(Error::Declined);
        }
        timeout(IO_TIME, self.send.stopped())
            .await?
            .map_err(io::Error::other)?
            .map_or(Ok(()), |_| Err(Error::Declined))?;
        Ok(ConfirmedPairing {
            certificate: self.remote.certificate,
            name: self.remote.name,
        })
    }
}

pub struct ConfirmedPairing {
    certificate: Vec<u8>,
    name: String,
}

impl ConfirmedPairing {
    pub fn certificate_der(&self) -> &[u8] {
        &self.certificate
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

async fn establish(
    endpoint: PairedEndpoint,
    connection: PeerConnection,
    local: Introduction,
    remote: Introduction,
    initiator: bool,
) -> Result<PendingPairing, Error> {
    let (mut send, mut receive) = if initiator {
        connection.open_control().await?
    } else {
        connection.accept_control().await?
    };
    let mut binding = [0; 32];
    connection
        .0
        .export_keying_material(&mut binding, b"EXPORTER-Channel-Binding", b"")
        .map_err(|_| Error::Message)?;
    let mut local_nonce = [0; 32];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut local_nonce)
        .map_err(|_| Error::Randomness)?;
    let (client, server) = if initiator {
        (&local, &remote)
    } else {
        (&remote, &local)
    };
    let transcript = transcript(binding, client, server);
    let local_commit = commitment(&transcript, initiator, &local_nonce);
    let mut remote_commit = [0; 32];
    let mut remote_nonce = [0; 32];
    timeout(IO_TIME, async {
        // Each side commits before disclosing its random contribution.
        AsyncWriteExt::write_all(&mut send, &local_commit).await?;
        AsyncReadExt::read_exact(&mut receive, &mut remote_commit).await?;
        AsyncWriteExt::write_all(&mut send, &local_nonce).await?;
        AsyncReadExt::read_exact(&mut receive, &mut remote_nonce).await?;
        Ok::<(), io::Error>(())
    })
    .await??;
    if remote_commit != commitment(&transcript, !initiator, &remote_nonce) {
        return Err(Error::Message);
    }
    let (first, second) = if initiator {
        (local_nonce, remote_nonce)
    } else {
        (remote_nonce, local_nonce)
    };
    let mut digest = Sha256::new();
    digest.update(b"Local Display pairing code v1");
    digest.update(transcript);
    digest.update(first);
    digest.update(second);
    let value = u64::from_be_bytes(
        digest.finalize()[..8]
            .try_into()
            .expect("fixed digest length"),
    );
    Ok(PendingPairing {
        remote,
        code: format!("{:08}", value % 100_000_000),
        send,
        receive,
        _endpoint: endpoint,
    })
}

fn transcript(binding: [u8; 32], client: &Introduction, server: &Introduction) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"Local Display pairing transcript v1");
    digest.update(binding);
    for peer in [client, server] {
        digest.update(fingerprint(&peer.certificate));
        digest.update([peer.name.len() as u8]);
        digest.update(peer.name.as_bytes());
    }
    digest.finalize().into()
}

fn commitment(transcript: &[u8; 32], initiator: bool, nonce: &[u8; 32]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"Local Display pairing commitment v1");
    digest.update(transcript);
    digest.update([u8::from(initiator)]);
    digest.update(nonce);
    digest.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn rejects_a_modified_introduction_on_an_otherwise_valid_tls_connection() {
        let client = Identity::generate().unwrap();
        let server = Identity::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_address = listener.local_addr().unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let relay = async {
            let (mut from_client, _) = proxy.accept().await.unwrap();
            let mut to_server = TcpStream::connect(server_address).await.unwrap();
            let mut introduction = Introduction::read(&mut from_client).await.unwrap();
            introduction.name = "Changed name".into();
            introduction.write(&mut to_server).await.unwrap();
            Introduction::read(&mut to_server)
                .await
                .unwrap()
                .write(&mut from_client)
                .await
                .unwrap();
        };
        let (client, server, ()) = tokio::join!(
            connect(
                [proxy_address],
                &client,
                "Client",
                Some(fingerprint(server.certificate_der()))
            ),
            async {
                let (stream, _) = listener.accept().await.unwrap();
                IncomingPairing::read(stream)
                    .await
                    .unwrap()
                    .accept(&server, "Server")
                    .await
            },
            relay,
        );
        assert!(client.is_err() && server.is_err());
        assert!(matches!(client, Err(Error::Message)) || matches!(server, Err(Error::Message)));
    }

    #[test]
    fn channel_and_role_changes_invalidate_commitments() {
        let client = Introduction::new(&Identity::generate().unwrap(), "Client", 0).unwrap();
        let server = Introduction::new(&Identity::generate().unwrap(), "Server", 1).unwrap();
        let binding = transcript([1; 32], &client, &server);
        let substituted = transcript([2; 32], &client, &server);
        let nonce = [3; 32];
        assert_ne!(
            commitment(&binding, true, &nonce),
            commitment(&substituted, true, &nonce)
        );
        assert_ne!(
            commitment(&binding, true, &nonce),
            commitment(&binding, false, &nonce)
        );
    }
}
