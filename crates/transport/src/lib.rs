//! A direct-IP QUIC control channel for one explicitly trusted peer.
//!
//! Identity storage and the out-of-band exchange belong to the application. mDNS
//! names and IP addresses are routing hints and never add peers to this trust set.

pub mod cursor;
pub mod feedback;
pub mod input;
pub mod media_listener;
#[cfg(feature = "media-probe")]
pub mod media_probe;
pub mod pairing;
pub mod presence;
pub mod video;

use quinn::{Connection, Endpoint, TransportConfig, VarInt};
pub use quinn::{RecvStream, SendStream};
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use thiserror::Error;
use tokio::time::timeout;
use zeroize::Zeroize;

const TLS_NAME: &str = "local-display.invalid";
const ALPN: &[u8] = b"local-display/1";
const STATISTICS_ALPN: &[u8] = b"local-display/1+stats";
const DESKTOP_CURSOR_ALPN: &[u8] = b"local-display/1+stats+cursor1+desktop1";
const CURSOR_ALPN: &[u8] = b"local-display/1+stats+cursor1";
const RECEIPT_ALPN: &[u8] = b"local-display/1+stats+cursor1+decode1";
const INPUT_ALPN: &[u8] = b"local-display/1+stats+cursor1+input1";
const FEEDBACK_INPUT_ALPN: &[u8] = b"local-display/1+stats+cursor1+decode1+input1";
const TIMEOUT: Duration = Duration::from_secs(5);

const LEGACY_PROTOCOLS: &[&[u8]] = &[STATISTICS_ALPN, ALPN];
const CURSOR_PROTOCOLS: &[&[u8]] = &[CURSOR_ALPN, STATISTICS_ALPN, ALPN];
const RECEIPT_PROTOCOLS: &[&[u8]] = &[RECEIPT_ALPN, CURSOR_ALPN, STATISTICS_ALPN, ALPN];
const INPUT_PROTOCOLS: &[&[u8]] = &[INPUT_ALPN, DESKTOP_CURSOR_ALPN, STATISTICS_ALPN, ALPN];
const FEEDBACK_INPUT_PROTOCOLS: &[&[u8]] = &[
    FEEDBACK_INPUT_ALPN,
    RECEIPT_ALPN,
    CURSOR_ALPN,
    INPUT_ALPN,
    DESKTOP_CURSOR_ALPN,
    STATISTICS_ALPN,
    ALPN,
];

pub struct Identity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn generate() -> Result<Self, TransportError> {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![TLS_NAME.into()])?;
        Ok(Self {
            certificate: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        })
    }

    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    /// Reconstruct a previously stored identity and verify that the key and certificate match.
    pub fn from_pkcs8_der(certificate_der: &[u8], key_der: &[u8]) -> Result<Self, TransportError> {
        if certificate_der.is_empty() || certificate_der.len() > 4096 {
            return Err(TransportError::CertificateSize);
        }
        let identity = Self {
            certificate: CertificateDer::from(certificate_der.to_vec()),
            key: PrivatePkcs8KeyDer::from(key_der.to_vec()).into(),
        };
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let key = provider
            .key_provider
            .load_private_key(identity.key.clone_key())?;
        let certified = rustls::sign::CertifiedKey::new(vec![identity.certificate.clone()], key);
        certified.keys_match()?;
        Ok(identity)
    }

    /// Access the private key for a platform-protected identity store only.
    pub fn private_key_pkcs8_der(&self) -> &[u8] {
        self.key.secret_der()
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// Supported addresses for the current direct local-only mode.
pub fn is_local_route(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
    }
}

pub fn fingerprint(certificate_der: &[u8]) -> [u8; 32] {
    Sha256::digest(certificate_der).into()
}

#[derive(Clone)]
pub struct TrustedPeer(CertificateDer<'static>);

impl TrustedPeer {
    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint(self.0.as_ref())
    }

    /// Use an expected hash the user verified outside the unauthenticated network.
    pub fn verify(der: &[u8], confirmed_fingerprint: [u8; 32]) -> Result<Self, TransportError> {
        if der.is_empty() || der.len() > 4096 {
            return Err(TransportError::CertificateSize);
        }
        if fingerprint(der) != confirmed_fingerprint {
            return Err(TransportError::FingerprintMismatch);
        }
        Ok(Self(CertificateDer::from(der.to_vec())))
    }
}

pub struct PairedEndpoint {
    endpoint: Endpoint,
    trusted: CertificateDer<'static>,
}

impl PairedEndpoint {
    /// Construct inside a Tokio runtime. Bind only to the intended local interface.
    pub fn bind(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
    ) -> Result<Self, TransportError> {
        Self::bind_protocols(local, identity, peer, LEGACY_PROTOCOLS)
    }

    pub fn bind_cursor_capable(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
    ) -> Result<Self, TransportError> {
        Self::bind_cursor_with_credit(local, identity, peer, false)
    }

    /// Diagnostic comparison of single-stream credit. Both policies keep
    /// the same connection receive limit and the same sender queue bounds.
    pub fn bind_cursor_with_credit(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        full_credit: bool,
    ) -> Result<Self, TransportError> {
        Self::bind_media(local, identity, peer, full_credit, false)
    }

    /// Both peers must opt in. A receiver must provide one synchronous
    /// decode result per complete access unit. Old clients keep their ALPN.
    pub fn bind_with_receipts(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        full_credit: bool,
    ) -> Result<Self, TransportError> {
        Self::bind_media(local, identity, peer, full_credit, true)
    }

    /// Async desktop receivers can compose a cursor without synchronous
    /// decode receipts or permission to send input. Older hosts embed it.
    pub fn bind_desktop_cursor(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
    ) -> Result<Self, TransportError> {
        Self::media_protocols(
            local,
            identity,
            peer,
            false,
            &[DESKTOP_CURSOR_ALPN, STATISTICS_ALPN, ALPN],
        )
    }

    /// Offer pointer input separately for each media policy. A mirror or
    /// legacy encoder must never acquire decoder feedback as a side effect.
    pub fn bind_with_input(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        receipts: bool,
        full_credit: bool,
    ) -> Result<Self, TransportError> {
        let protocols = if receipts {
            FEEDBACK_INPUT_PROTOCOLS
        } else {
            INPUT_PROTOCOLS
        };
        Self::media_protocols(local, identity, peer, full_credit, protocols)
    }

    fn bind_media(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        full_credit: bool,
        receipts: bool,
    ) -> Result<Self, TransportError> {
        let protocols = if receipts {
            RECEIPT_PROTOCOLS
        } else {
            CURSOR_PROTOCOLS
        };
        Self::media_protocols(local, identity, peer, full_credit, protocols)
    }

    fn media_protocols(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        full_credit: bool,
        protocols: &[&[u8]],
    ) -> Result<Self, TransportError> {
        Self::bind_with_transport(local, identity, peer, protocols, |config| {
            configure_media(config, full_credit);
        })
    }

    fn bind_protocol(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        alpn: &[u8],
    ) -> Result<Self, TransportError> {
        Self::bind_protocols(local, identity, peer, &[alpn])
    }

    fn bind_protocols(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        protocols: &[&[u8]],
    ) -> Result<Self, TransportError> {
        Self::bind_with_transport(local, identity, peer, protocols, |_| {})
    }

    fn bind_with_transport(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
        protocols: &[&[u8]],
        configure: impl FnOnce(&mut TransportConfig),
    ) -> Result<Self, TransportError> {
        let mut roots = RootCertStore::empty();
        roots.add(peer.0.clone())?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut client_tls = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots.clone())
            .with_client_auth_cert(vec![identity.certificate.clone()], identity.key.clone_key())?;
        client_tls.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        client_tls.resumption = rustls::client::Resumption::disabled();

        let mut transport = base_transport(protocols);
        configure(&mut transport);
        let transport = Arc::new(transport);
        let server = server_configuration(identity, roots, protocols, transport.clone())?;
        let client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls)
            .map_err(|_| TransportError::Config)?;
        let mut client = quinn::ClientConfig::new(Arc::new(client_crypto));
        client.transport_config(transport);

        let mut endpoint = Endpoint::server(server, local)?;
        endpoint.set_default_client_config(client);
        Ok(Self {
            endpoint,
            trusted: peer.0.clone(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    pub async fn connect(&self, address: SocketAddr) -> Result<PeerConnection, TransportError> {
        if !is_local_route(address.ip()) {
            return Err(TransportError::NonLocalAddress);
        }
        let pending = self.endpoint.connect(address, TLS_NAME)?;
        self.check_peer(timeout(TIMEOUT, pending).await??)
    }

    pub async fn accept(&self) -> Result<PeerConnection, TransportError> {
        timeout(TIMEOUT, async {
            loop {
                let incoming = self.endpoint.accept().await.ok_or(TransportError::Closed)?;
                if !is_local_route(incoming.remote_address().ip()) {
                    incoming.ignore();
                    continue;
                }
                if !incoming.remote_address_validated() {
                    incoming.retry().map_err(|_| TransportError::Retry)?;
                    continue;
                }
                return self.check_peer(incoming.await?);
            }
        })
        .await?
    }

    fn check_peer(&self, connection: Connection) -> Result<PeerConnection, TransportError> {
        if exact_certificate(&connection).as_ref() != Some(&self.trusted) {
            connection.close(VarInt::from_u32(1), b"untrusted identity");
            return Err(TransportError::PeerIdentity);
        }
        Ok(PeerConnection(connection))
    }
}

fn exact_certificate(connection: &Connection) -> Option<CertificateDer<'static>> {
    let mut certificates = *connection
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?;
    if certificates.len() == 1 {
        certificates.pop()
    } else {
        None
    }
}

fn base_transport(protocols: &[&[u8]]) -> TransportConfig {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(1_u8.into())
        .max_concurrent_uni_streams(u8::from(protocols.contains(&ALPN)).into())
        .stream_receive_window(VarInt::from_u32(512 * 1024))
        .receive_window(VarInt::from_u32(1024 * 1024))
        .send_window(1024 * 1024)
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .datagram_receive_buffer_size(None);
    transport
}

fn configure_media(transport: &mut TransportConfig, full_credit: bool) {
    if full_credit {
        transport.stream_receive_window(VarInt::from_u32(1024 * 1024));
    }
    transport
        .max_concurrent_uni_streams(2_u8.into())
        .datagram_receive_buffer_size(Some(64))
        .datagram_send_buffer_size(64);
}

fn server_configuration(
    identity: &Identity,
    roots: RootCertStore,
    protocols: &[&[u8]],
    transport: Arc<TransportConfig>,
) -> Result<quinn::ServerConfig, TransportError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|_| TransportError::Config)?;
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate.clone()], identity.key.clone_key())?;
    tls.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
    tls.send_tls13_tickets = 0;
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
        .map_err(|_| TransportError::Config)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    server
        .migration(false)
        .transport_config(transport)
        .max_incoming(8)
        .incoming_buffer_size(8 * 1024)
        .incoming_buffer_size_total(64 * 1024);
    Ok(server)
}

pub struct PeerConnection(Connection);

#[derive(Clone, Copy, Debug)]
pub struct PathMetrics {
    pub rtt: Duration,
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub congestion_window: u64,
    pub congestion_events: u64,
}

impl PeerConnection {
    pub fn local_ip(&self) -> Option<IpAddr> {
        self.0.local_ip()
    }

    fn negotiated(&self, protocol: &[u8]) -> bool {
        self.0
            .handshake_data()
            .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
            .is_some_and(|data| data.protocol.as_deref() == Some(protocol))
    }

    pub fn supports_session_statistics(&self) -> bool {
        self.negotiated(INPUT_ALPN)
            || self.supports_desktop_cursor()
            || self.negotiated(STATISTICS_ALPN)
            || self.negotiated(CURSOR_ALPN)
            || self.supports_receipts()
    }

    pub fn supports_receipts(&self) -> bool {
        self.negotiated(RECEIPT_ALPN) || self.negotiated(FEEDBACK_INPUT_ALPN)
    }

    pub fn supports_input(&self) -> bool {
        self.negotiated(INPUT_ALPN) || self.negotiated(FEEDBACK_INPUT_ALPN)
    }

    pub fn supports_desktop_cursor(&self) -> bool {
        self.negotiated(DESKTOP_CURSOR_ALPN)
    }

    pub fn supports_cursor(&self) -> bool {
        (self.supports_desktop_cursor()
            || self.negotiated(CURSOR_ALPN)
            || self.negotiated(INPUT_ALPN)
            || self.supports_receipts())
            && self.0.max_datagram_size().is_some_and(|size| size >= 17)
    }

    pub async fn open_control(&self) -> Result<(SendStream, RecvStream), TransportError> {
        Ok(timeout(TIMEOUT, self.0.open_bi()).await??)
    }

    pub async fn accept_control(&self) -> Result<(SendStream, RecvStream), TransportError> {
        Ok(timeout(TIMEOUT, self.0.accept_bi()).await??)
    }

    pub async fn open_video(&self) -> Result<SendStream, TransportError> {
        Ok(timeout(TIMEOUT, self.0.open_uni()).await??)
    }

    pub async fn accept_video(&self) -> Result<RecvStream, TransportError> {
        Ok(timeout(TIMEOUT, self.0.accept_uni()).await??)
    }

    pub fn rtt(&self) -> Duration {
        self.0.rtt()
    }

    /// Connection-wide cumulative counters for diagnostic keyframe traces.
    pub fn flow_control_counts(&self) -> (u64, u64, u64) {
        let stats = self.0.stats();
        (
            stats.frame_tx.stream_data_blocked,
            stats.frame_tx.data_blocked,
            stats.frame_rx.max_stream_data,
        )
    }

    /// Connection-wide number of stream credit updates sent by this endpoint.
    pub fn stream_credit_updates_sent(&self) -> u64 {
        self.0.stats().frame_tx.max_stream_data
    }

    pub fn path_metrics(&self) -> PathMetrics {
        let path = self.0.stats().path;
        PathMetrics {
            rtt: path.rtt,
            sent_packets: path.sent_packets,
            lost_packets: path.lost_packets,
            congestion_window: path.cwnd,
            congestion_events: path.congestion_events,
        }
    }

    pub async fn closed(&self) {
        self.0.closed().await;
    }

    pub fn close(&self) {
        self.0.close(0_u8.into(), b"closed");
    }
}

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("peer certificate size is invalid")]
    CertificateSize,
    #[error("peer certificate differs from the confirmed fingerprint")]
    FingerprintMismatch,
    #[error("peer certificate does not match the trust pin")]
    PeerIdentity,
    #[error("could not construct TLS configuration")]
    Config,
    #[error("could not create identity")]
    Identity(#[from] rcgen::Error),
    #[error("TLS configuration rejected the certificate or key")]
    Tls(#[from] rustls::Error),
    #[error("could not open local UDP endpoint")]
    Io(#[from] io::Error),
    #[error("address is outside supported local network ranges")]
    NonLocalAddress,
    #[error("could not start direct IP connection")]
    Connect(#[from] quinn::ConnectError),
    #[error("QUIC connection failed")]
    Handshake(#[from] quinn::ConnectionError),
    #[error("QUIC operation timed out")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("could not issue QUIC address validation retry")]
    Retry,
    #[error("local endpoint is closed")]
    Closed,
    #[error("invalid authenticated presence exchange")]
    PresenceProtocol,
}

#[cfg(test)]
mod tests;
