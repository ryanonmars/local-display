//! A reachability exchange separate from streaming and first-time pairing.

use super::{Identity, TLS_NAME, TransportError, TrustedPeer, fingerprint, is_local_route};
use display_protocol::{DisplayMode, SessionKind};
use quinn::{Connection, Endpoint, Incoming, TransportConfig, VarInt};
use rustls::{RootCertStore, pki_types::CertificateDer, server::WebPkiClientVerifier};
use std::{collections::BTreeMap, future::Future, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::timeout;

const ALPN: &[u8] = b"local-display-presence/1";
// The original requester rejects more than four reply bytes. Only send
// a screen extension when both peers explicitly negotiate presence/2.
const SCREEN_ALPN: &[u8] = b"local-display-presence/2";
const SCREEN_REPLY_BYTES: usize = 9;
const REQUEST: &[u8; 4] = b"LDP?";
const DEADLINE: Duration = Duration::from_secs(2);
const OFFER_PREFIX: &[u8; 4] = b"LDO?";
const OFFER_BYTES: usize = 13;
pub const OFFER_TIMEOUT: Duration = Duration::from_secs(25);
type Pins = BTreeMap<[u8; 32], TrustedPeer>;

/// An invitation from a mutually authenticated host. The source is the address
/// of the QUIC peer, and never taken from an advertised or user-supplied field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayOffer {
    pub pin: [u8; 32],
    pub source: SocketAddr,
    pub kind: SessionKind,
    pub mode: DisplayMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum OfferReply {
    Accepted = 1,
    Declined = 2,
    Busy = 3,
    Unsupported = 4,
    Expired = 5,
}

impl OfferReply {
    fn decode(bytes: &[u8]) -> Result<Self, TransportError> {
        match bytes {
            [1] => Ok(Self::Accepted),
            [2] => Ok(Self::Declined),
            [3] => Ok(Self::Busy),
            [4] => Ok(Self::Unsupported),
            [5] => Ok(Self::Expired),
            _ => Err(TransportError::PresenceProtocol),
        }
    }
}

fn encode_offer(kind: SessionKind, mode: DisplayMode) -> Result<[u8; OFFER_BYTES], TransportError> {
    mode.validate().map_err(protocol_error)?;
    let mut message = [0; OFFER_BYTES];
    message[..4].copy_from_slice(OFFER_PREFIX);
    message[4] = match kind {
        SessionKind::Extend => 1,
        SessionKind::Mirror => 2,
    };
    message[5..7].copy_from_slice(&mode.width.to_be_bytes());
    message[7..9].copy_from_slice(&mode.height.to_be_bytes());
    message[9..].copy_from_slice(&mode.refresh_millihertz.to_be_bytes());
    Ok(message)
}

fn decode_offer(message: &[u8]) -> Result<(SessionKind, DisplayMode), TransportError> {
    let [b'L', b'D', b'O', b'?', kind, w0, w1, h0, h1, f0, f1, f2, f3] = *message else {
        return Err(TransportError::PresenceProtocol);
    };
    let kind = match kind {
        1 => SessionKind::Extend,
        2 => SessionKind::Mirror,
        _ => return Err(TransportError::PresenceProtocol),
    };
    let mode = DisplayMode {
        width: u16::from_be_bytes([w0, w1]),
        height: u16::from_be_bytes([h0, h1]),
        refresh_millihertz: u32::from_be_bytes([f0, f1, f2, f3]),
    };
    mode.validate().map_err(protocol_error)?;
    Ok((kind, mode))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MachinePlatform {
    Mac,
    Windows,
    Ios,
    IpadOs,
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
            MachinePlatform::Ios => 3,
            MachinePlatform::IpadOs => 4,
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
            3 => MachinePlatform::Ios,
            4 => MachinePlatform::IpadOs,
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

/// Physical panel pixels (long edge first) and interface orientation at the
/// last authenticated probe. Neither the viewport nor the encoded video size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReceiverScreen {
    pub width: u16,
    pub height: u16,
    pub portrait: bool,
    /// Additional 4:3 modes for an extension, never for a mirror.
    pub tablet_extensions: bool,
}

impl ReceiverScreen {
    fn valid(self, receiver: Availability) -> bool {
        self.width >= self.height
            && self.height != 0
            && receiver.can_receive
            && (!self.tablet_extensions || receiver.platform == MachinePlatform::IpadOs)
    }

    fn append(self, response: &mut Vec<u8>) {
        response.extend(self.width.to_be_bytes());
        response.extend(self.height.to_be_bytes());
        response.push(u8::from(self.portrait) | (u8::from(self.tablet_extensions) << 1));
    }
}

pub type PresenceReport = (Availability, Option<ReceiverScreen>);

fn decode_report(bytes: &[u8]) -> Result<PresenceReport, TransportError> {
    let Some((base, extra)) = bytes.split_at_checked(4) else {
        return Err(TransportError::PresenceProtocol);
    };
    let receiver = Availability::decode(base)?;
    match *extra {
        [] => Ok((receiver, None)),
        [w0, w1, h0, h1, flags] if flags & !3 == 0 => {
            let screen = ReceiverScreen {
                width: u16::from_be_bytes([w0, w1]),
                height: u16::from_be_bytes([h0, h1]),
                portrait: flags & 1 != 0,
                tablet_extensions: flags & 2 != 0,
            };
            if !screen.valid(receiver) {
                return Err(TransportError::PresenceProtocol);
            }
            Ok((receiver, Some(screen)))
        }
        _ => Err(TransportError::PresenceProtocol),
    }
}

fn reports_screen(connection: &Connection) -> bool {
    connection
        .handshake_data()
        .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .is_some_and(|data| data.protocol.as_deref() == Some(SCREEN_ALPN))
}

enum Query {
    Availability,
    Screen,
    Offer([u8; OFFER_BYTES]),
}

pub struct PresenceEndpoint {
    endpoint: Endpoint,
    identity: Arc<Identity>,
    pins: Arc<Pins>,
    availability: Availability,
    screen: Option<ReceiverScreen>,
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
            screen: None,
            transport: Arc::new(transport),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    /// Update the next authenticated probe. No new socket, multicast
    /// advertisement, or change to a running stream is required on rotation.
    pub fn set_screen(&mut self, screen: ReceiverScreen) {
        self.screen = screen.valid(self.availability).then_some(screen);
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
        if matches!(
            self.availability.platform,
            MachinePlatform::Ios | MachinePlatform::IpadOs
        ) {
            tls.alpn_protocols.insert(0, SCREEN_ALPN.to_vec());
        }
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
                screen: self.screen,
            });
        }
    }

    pub fn probe(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
    ) -> impl Future<Output = Result<Availability, TransportError>> + use<> {
        let exchange = self.exchange(address, peer, Query::Availability);
        async move { Availability::decode(&exchange.await?) }
    }

    pub fn probe_with_screen(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
    ) -> impl Future<Output = Result<PresenceReport, TransportError>> + use<> {
        let exchange = self.exchange(address, peer, Query::Screen);
        async move { decode_report(&exchange.await?) }
    }

    pub fn offer(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
        kind: SessionKind,
        mode: DisplayMode,
    ) -> impl Future<Output = Result<OfferReply, TransportError>> + use<> {
        let exchange = encode_offer(kind, mode)
            .map(|message| self.exchange(address, peer, Query::Offer(message)));
        async move { OfferReply::decode(&exchange?.await?) }
    }

    fn exchange(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
        query: Query,
    ) -> impl Future<Output = Result<Vec<u8>, TransportError>> + use<> {
        self.exchange_reporting(address, peer, query, DEADLINE, |_| {})
    }

    /// Report invitation progress without exposing peer addresses or credentials.
    pub async fn offer_extend(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
        mode: DisplayMode,
        mut progress: impl FnMut(&'static str),
    ) -> Result<OfferReply, TransportError> {
        progress("validating display mode");
        let query = Query::Offer(encode_offer(SessionKind::Extend, mode)?);
        // A user-initiated connection can outlast the short discovery probe.
        // Allow one longer handshake, never resend a pending invitation.
        let reply = self
            .exchange_reporting(address, peer, query, Duration::from_secs(5), &mut progress)
            .await?;
        progress("decoding invitation reply");
        OfferReply::decode(&reply)
    }

    fn exchange_reporting<F: FnMut(&'static str)>(
        &self,
        address: SocketAddr,
        peer: &TrustedPeer,
        query: Query,
        connect_budget: Duration,
        mut progress: F,
    ) -> impl Future<Output = Result<Vec<u8>, TransportError>> + use<F> {
        let endpoint = self.endpoint.clone();
        let identity = self.identity.clone();
        let transport = self.transport.clone();
        let expected = peer.0.clone();
        async move {
            progress("preparing invitation");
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
            if matches!(query, Query::Screen) {
                tls.alpn_protocols.insert(0, SCREEN_ALPN.to_vec());
            }
            tls.resumption = rustls::client::Resumption::disabled();
            let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
                .map_err(|_| TransportError::Config)?;
            let mut client = quinn::ClientConfig::new(Arc::new(crypto));
            client.transport_config(transport);
            progress("opening invitation connection");
            let connection = timeout(
                connect_budget,
                endpoint.connect_with(client, address, TLS_NAME)?,
            )
            .await??;
            progress("checking invitation identity");
            if exact_certificate(&connection) != Some(expected) {
                return Err(TransportError::PeerIdentity);
            }
            let (message, max_reply_bytes, reply_deadline): (&[u8], _, _) = match &query {
                Query::Offer(message) => (message, 1, OFFER_TIMEOUT + DEADLINE),
                Query::Screen if reports_screen(&connection) => {
                    (REQUEST, SCREEN_REPLY_BYTES, DEADLINE)
                }
                _ => (REQUEST, 4, DEADLINE),
            };
            progress("sending display invitation");
            let mut receive = timeout(DEADLINE, async {
                let (mut send, receive) = connection.open_bi().await?;
                send.write_all(message).await.map_err(protocol_error)?;
                send.finish().map_err(protocol_error)?;
                Ok::<_, TransportError>(receive)
            })
            .await??;
            progress("waiting for invitation reply");
            let reply = timeout(reply_deadline, receive.read_to_end(max_reply_bytes))
                .await?
                .map_err(protocol_error)?;
            connection.close(VarInt::from_u32(0), b"done");
            Ok(reply)
        }
    }
}

pub struct PresenceRequest {
    incoming: Incoming,
    pins: Arc<Pins>,
    availability: Availability,
    screen: Option<ReceiverScreen>,
}

impl PresenceRequest {
    pub async fn reply(self) -> Result<(), TransportError> {
        self.reply_with_offers(|_| async { OfferReply::Unsupported })
            .await
    }

    pub async fn reply_with_offers<Fut: Future<Output = OfferReply>>(
        self,
        decide: impl FnOnce(DisplayOffer) -> Fut,
    ) -> Result<(), TransportError> {
        let availability = self.availability;
        let (connection, mut send, request, pin) = timeout(DEADLINE, async {
            let connection = self.incoming.await?;
            let certificate = exact_certificate(&connection).ok_or(TransportError::PeerIdentity)?;
            let pin = fingerprint(certificate.as_ref());
            if !self
                .pins
                .get(&pin)
                .is_some_and(|peer| peer.0 == certificate)
            {
                return Err(TransportError::PeerIdentity);
            }
            let (send, mut receive) = connection.accept_bi().await?;
            let request = receive
                .read_to_end(OFFER_BYTES)
                .await
                .map_err(protocol_error)?;
            Ok((connection, send, request, pin))
        })
        .await??;
        let response = if request.as_slice() == REQUEST {
            let mut response = availability.encode().to_vec();
            if let Some(screen) = self.screen
                && reports_screen(&connection)
            {
                screen.append(&mut response);
            }
            response
        } else {
            let (kind, mode) = decode_offer(&request)?;
            let result = if availability.can_receive {
                let source = connection.remote_address();
                if !is_local_route(source.ip()) {
                    return Err(TransportError::NonLocalAddress);
                }
                tokio::select! {
                    biased;
                    _ = connection.closed() => return Ok(()),
                    answer = timeout(OFFER_TIMEOUT, decide(DisplayOffer { pin, source, kind, mode })) => {
                        answer.unwrap_or(OfferReply::Expired)
                    }
                }
            } else {
                OfferReply::Unsupported
            };
            vec![result as u8]
        };
        timeout(DEADLINE, async {
            send.write_all(&response).await.map_err(protocol_error)?;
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
    const MODE: DisplayMode = DisplayMode {
        width: 2560,
        height: 1440,
        refresh_millihertz: 60_000,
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

    const TABLET: Availability = Availability {
        platform: MachinePlatform::IpadOs,
        ..WINDOWS
    };
    const PANEL: ReceiverScreen = ReceiverScreen {
        width: 2732,
        height: 2048,
        portrait: false,
        tablet_extensions: true,
    };

    #[test]
    fn invalid_panel_reports_are_not_mode_authorizations() {
        let mut reply = TABLET.encode().to_vec();
        PANEL.append(&mut reply);
        assert_eq!(reply.len(), SCREEN_REPLY_BYTES);
        assert_eq!(decode_report(&reply).unwrap(), (TABLET, Some(PANEL)));
        assert!(decode_report(&reply[..8]).is_err());
        for index in [0, 1, 2, 3] {
            let mut bad = reply.clone();
            match index {
                0 => bad[4..6].copy_from_slice(&1_u16.to_be_bytes()),
                1 => bad[6..8].fill(0),
                2 => bad[8] |= 4,
                _ => bad[2] = 3, // iPhone cannot authorize tablet-only modes.
            }
            assert!(decode_report(&bad).is_err());
        }
    }

    #[tokio::test]
    async fn presence_reports_orientation_only_with_negotiated_screen_support() {
        let host = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let receiver_pin = pin(&receiver);
        let client = local_endpoint(&host, MAC);
        let mut tablet = local_endpoint(&receiver, TABLET);
        tablet.set_trusted(vec![pin(&host)]).unwrap();
        let address = tablet.local_addr().unwrap();
        for portrait in [false, true] {
            let panel = ReceiverScreen { portrait, ..PANEL };
            tablet.set_screen(panel);
            let ((), result) = tokio::join!(
                async { tablet.next_request().await.unwrap().reply().await.unwrap() },
                client.probe_with_screen(address, &receiver_pin),
            );
            assert_eq!(result.unwrap(), (TABLET, Some(panel)));
        }
        // The v1 client requires exactly four bytes, even from a v2 server.
        assert_eq!(
            exchange(&tablet, &client, &receiver_pin).await.unwrap(),
            TABLET
        );
        let mut legacy = local_endpoint(&receiver, WINDOWS);
        legacy.set_trusted(vec![pin(&host)]).unwrap();
        let ((), result) = tokio::join!(
            async { legacy.next_request().await.unwrap().reply().await.unwrap() },
            client.probe_with_screen(legacy.local_addr().unwrap(), &receiver_pin),
        );
        assert_eq!(result.unwrap(), (WINDOWS, None));
    }

    #[test]
    fn retired_receiver_code_is_rejected_without_reassigning_active_codes() {
        for platform in [MAC, WINDOWS, TABLET] {
            assert_eq!(Availability::decode(&platform.encode()).unwrap(), platform);
        }
        let mut advertisement = TABLET.encode();
        advertisement[2] = 5;
        assert!(matches!(
            Availability::decode(&advertisement),
            Err(TransportError::PresenceProtocol)
        ));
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

    #[tokio::test]
    async fn only_a_pinned_host_can_offer_the_exact_mode_and_receive_the_decision() {
        let host = Identity::generate().unwrap();
        let unauthorized = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let receiver_pin = pin(&receiver);
        let mut server = local_endpoint(&receiver, WINDOWS);
        server.set_trusted(vec![pin(&host)]).unwrap();
        let receiver_address = server.local_addr().unwrap();
        let untrusted = local_endpoint(&unauthorized, MAC);
        let (server_result, client_result) = tokio::join!(
            async {
                server
                    .next_request()
                    .await
                    .unwrap()
                    .reply_with_offers(|_| async {
                        panic!("an untrusted certificate surfaced a display request")
                    })
                    .await
            },
            untrusted.offer(receiver_address, &receiver_pin, SessionKind::Extend, MODE),
        );
        assert!(server_result.is_err());
        assert!(client_result.is_err());

        let client = local_endpoint(&host, MAC);
        for decision in [OfferReply::Accepted, OfferReply::Declined, OfferReply::Busy] {
            let mut stages = Vec::new();
            let (server_result, client_result) = tokio::join!(
                async {
                    server
                        .next_request()
                        .await
                        .unwrap()
                        .reply_with_offers(|offer| {
                            assert_eq!(offer.pin, pin(&host).fingerprint());
                            assert_eq!(offer.source, client.local_addr().unwrap());
                            assert_eq!(offer.kind, SessionKind::Extend);
                            assert_eq!(offer.mode, MODE);
                            std::future::ready(decision)
                        })
                        .await
                },
                client.offer_extend(receiver_address, &receiver_pin, MODE, |stage| stages
                    .push(stage)),
            );
            server_result.unwrap();
            assert_eq!(client_result.unwrap(), decision);
            assert_eq!(stages.last(), Some(&"decoding invitation reply"));
            assert_eq!(
                stages
                    .iter()
                    .filter(|s| **s == "sending display invitation")
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn closing_the_request_cancels_pending_consent() {
        let host = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let receiver_pin = pin(&receiver);
        let client = local_endpoint(&host, MAC);
        let mut server = local_endpoint(&receiver, WINDOWS);
        server.set_trusted(vec![pin(&host)]).unwrap();
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let ((), server) = tokio::join!(
            async {
                tokio::select! {
                    waiting = waiting => waiting.unwrap(),
                    _ = client.offer(server.local_addr().unwrap(), &receiver_pin, SessionKind::Mirror, MODE) => {
                        panic!("received an answer before consent")
                    }
                }
            },
            async {
                timeout(
                    Duration::from_secs(3),
                    server
                        .next_request()
                        .await
                        .unwrap()
                        .reply_with_offers(|_| async {
                            entered.send(()).unwrap();
                            std::future::pending().await
                        }),
                )
                .await
            }
        );
        server
            .expect("cancelling the client must release pending consent")
            .unwrap();
    }
}
