//! A reachability exchange separate from streaming and first-time pairing.

use super::{Identity, TLS_NAME, TransportError, TrustedPeer, fingerprint, is_local_route};
use quinn::{Connection, Endpoint, Incoming, TransportConfig, VarInt};
use rustls::{RootCertStore, pki_types::CertificateDer, server::WebPkiClientVerifier};
use std::{collections::BTreeMap, future::Future, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::timeout;

const ALPN: &[u8] = b"local-display-presence/1";
const REQUEST: &[u8; 4] = b"LDP?";
const DEADLINE: Duration = Duration::from_secs(2);
type Pins = BTreeMap<[u8; 32], TrustedPeer>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MachinePlatform {
    Mac,
    Windows,
}

/// The reply is read only after both sides prove possession of their pinned keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Availability {
    pub platform: MachinePlatform,
    pub protocol_version: u16,
    pub can_host: bool,
    pub can_receive: bool,
}

impl Availability {
    fn encode(self) -> [u8; 4] {
        let [high, low] = self.protocol_version.to_be_bytes();
        let platform = match self.platform {
            MachinePlatform::Mac => 1,
            MachinePlatform::Windows => 2,
        };
        let capabilities = u8::from(self.can_host) | (u8::from(self.can_receive) << 1);
        [high, low, platform, capabilities]
    }

    fn decode(bytes: &[u8]) -> Result<Self, TransportError> {
        let &[high, low, platform, flags] = bytes else {
            return Err(TransportError::PresenceProtocol);
        };
        let platform = match platform {
            1 => MachinePlatform::Mac,
            2 => MachinePlatform::Windows,
            _ => return Err(TransportError::PresenceProtocol),
        };
        if flags & !3 != 0 || flags == 0 {
            return Err(TransportError::PresenceProtocol);
        }
        Ok(Self {
            platform,
            protocol_version: u16::from_be_bytes([high, low]),
            can_host: flags & 1 != 0,
            can_receive: flags & 2 != 0,
        })
    }
}

pub struct PresenceEndpoint {
    endpoint: Endpoint,
    identity: Arc<Identity>,
    pins: Arc<Pins>,
    availability: Availability,
    transport: Arc<TransportConfig>,
}

impl PresenceEndpoint {
    /// Bind inside a Tokio runtime. Initially the endpoint cannot accept inbound requests.
    pub fn bind(
        local: SocketAddr,
        identity: &Identity,
        availability: Availability,
    ) -> Result<Self, TransportError> {
        let mut transport = TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(1_u8.into())
            .max_concurrent_uni_streams(0_u8.into())
            .stream_receive_window(64_u8.into())
            .receive_window(64_u8.into())
            .send_window(256)
            .datagram_receive_buffer_size(None);
        Ok(Self {
            endpoint: Endpoint::client(local)?,
            identity: Arc::new(Identity {
                certificate: identity.certificate.clone(),
                key: identity.key.clone_key(),
            }),
            pins: Arc::default(),
            availability,
            transport: Arc::new(transport),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Replace the inbound roots and exact certificate pins together.
    pub fn set_trusted(&mut self, peers: Vec<TrustedPeer>) -> Result<(), TransportError> {
        let mut roots = RootCertStore::empty();
        let pins: Pins = peers
            .into_iter()
            .filter(|peer| roots.add(peer.0.clone()).is_ok())
            .map(|peer| (peer.fingerprint(), peer))
            .collect();
        if pins.is_empty() {
            self.endpoint.set_server_config(None);
            self.pins = Arc::default();
            return Ok(());
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| TransportError::Config)?;
        let mut tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![self.identity.certificate.clone()],
                self.identity.key.clone_key(),
            )?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        tls.send_tls13_tickets = 0;
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
            .map_err(|_| TransportError::Config)?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        server
            .migration(false)
            .transport_config(self.transport.clone())
            .max_incoming(8)
            .incoming_buffer_size(8 * 1024)
            .incoming_buffer_size_total(64 * 1024);
        self.endpoint.set_server_config(Some(server));
        self.pins = Arc::new(pins);
        Ok(())
    }

    pub async fn next_request(&self) -> Option<PresenceRequest> {
        loop {
            let incoming = self.endpoint.accept().await?;
            if !is_local_route(incoming.remote_address().ip()) {
                incoming.ignore();
                continue;
            }
            if !incoming.remote_address_validated() {
                let _ = incoming.retry();
                continue;
            }
            return Some(PresenceRequest {
                incoming,
                pins: self.pins.clone(),
                availability: self.availability,
            });
        }
    }

    pub fn probe(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
    ) -> impl Future<Output = Result<Availability, TransportError>> + use<> {
        let endpoint = self.endpoint.clone();
        let identity = self.identity.clone();
        let transport = self.transport.clone();
        let expected = peer.0.clone();
        async move {
            if !is_local_route(address.ip()) {
                return Err(TransportError::NonLocalAddress);
            }
            let mut roots = RootCertStore::empty();
            roots.add(expected.clone())?;
            let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![identity.certificate.clone()], identity.key.clone_key())?;
            tls.alpn_protocols = vec![ALPN.to_vec()];
            tls.resumption = rustls::client::Resumption::disabled();
            let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
                .map_err(|_| TransportError::Config)?;
            let mut client = quinn::ClientConfig::new(Arc::new(crypto));
            client.transport_config(transport);
            timeout(DEADLINE, async {
                let connection = endpoint.connect_with(client, address, TLS_NAME)?.await?;
                if exact_certificate(&connection) != Some(expected) {
                    return Err(TransportError::PeerIdentity);
                }
                let (mut send, mut receive) = connection.open_bi().await?;
                send.write_all(REQUEST).await.map_err(protocol_error)?;
                send.finish().map_err(protocol_error)?;
                let reply = receive.read_to_end(4).await.map_err(protocol_error)?;
                let availability = Availability::decode(&reply)?;
                connection.close(VarInt::from_u32(0), b"done");
                Ok(availability)
            })
            .await?
        }
    }
}

pub struct PresenceRequest {
    incoming: Incoming,
    pins: Arc<Pins>,
    availability: Availability,
}

impl PresenceRequest {
    pub async fn reply(self) -> Result<(), TransportError> {
        timeout(DEADLINE, async {
            let connection = self.incoming.await?;
            let certificate = exact_certificate(&connection).ok_or(TransportError::PeerIdentity)?;
            if !self
                .pins
                .get(&fingerprint(certificate.as_ref()))
                .is_some_and(|peer| peer.0 == certificate)
            {
                return Err(TransportError::PeerIdentity);
            }
            let (mut send, mut receive) = connection.accept_bi().await?;
            let request = receive
                .read_to_end(REQUEST.len())
                .await
                .map_err(protocol_error)?;
            if request.as_slice() != REQUEST {
                return Err(TransportError::PresenceProtocol);
            }
            send.write_all(&self.availability.encode())
                .await
                .map_err(protocol_error)?;
            send.finish().map_err(protocol_error)?;
            // Keep the connection alive until QUIC acknowledges the response or its
            // deadline expires. The receiver closes it as soon as the reply arrives.
            let _ = send.stopped().await;
            Ok(())
        })
        .await?
    }
}

fn exact_certificate(connection: &Connection) -> Option<CertificateDer<'static>> {
    let mut chain = connection
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?;
    (chain.len() == 1).then(|| chain.pop()).flatten()
}

fn protocol_error<T>(_: T) -> TransportError {
    TransportError::PresenceProtocol
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    const MAC: Availability = Availability {
        platform: MachinePlatform::Mac,
        protocol_version: 1,
        can_host: true,
        can_receive: true,
    };
    const WINDOWS: Availability = Availability {
        platform: MachinePlatform::Windows,
        protocol_version: 1,
        can_host: false,
        can_receive: true,
    };

    fn pin(identity: &Identity) -> TrustedPeer {
        let cert = identity.certificate_der();
        TrustedPeer::verify(cert, crate::fingerprint(cert)).unwrap()
    }

    fn local_endpoint(identity: &Identity, availability: Availability) -> PresenceEndpoint {
        PresenceEndpoint::bind((Ipv4Addr::LOCALHOST, 0).into(), identity, availability).unwrap()
    }

    async fn exchange(
        server: &PresenceEndpoint,
        probe: &PresenceEndpoint,
        expected_peer: &TrustedPeer,
    ) -> Result<Availability, TransportError> {
        let (_, result) = tokio::join!(
            async {
                if let Ok(Some(reply)) =
                    timeout(Duration::from_secs(2), server.next_request()).await
                {
                    let _ = reply.reply().await;
                }
            },
            probe.probe(server.local_addr().unwrap(), expected_peer),
        );
        result
    }

    #[tokio::test]
    async fn authenticated_reachability_rejects_another_certificate_and_revocation() {
        let known = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        let requester = Identity::generate().unwrap();
        let requester_pin = pin(&requester);
        let known_pin = pin(&known);
        let mut server = local_endpoint(&known, WINDOWS);
        let malformed = b"invalid legacy certificate";
        server
            .set_trusted(vec![
                pin(&other),
                pin(&requester),
                TrustedPeer::verify(malformed, fingerprint(malformed)).unwrap(),
            ])
            .unwrap();
        let mut imposter = local_endpoint(&other, WINDOWS);
        imposter.set_trusted(vec![pin(&requester)]).unwrap();
        let probe = local_endpoint(&requester, MAC);

        assert_eq!(
            exchange(&server, &probe, &known_pin).await.unwrap(),
            WINDOWS
        );
        assert!(exchange(&imposter, &probe, &known_pin).await.is_err());

        server.set_trusted(vec![pin(&other)]).unwrap();
        assert!(exchange(&server, &probe, &known_pin).await.is_err());
        server.set_trusted(vec![requester_pin]).unwrap();
        assert_eq!(
            exchange(&server, &probe, &known_pin).await.unwrap(),
            WINDOWS
        );
    }
}
