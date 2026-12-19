//! Share the fixed media port between concurrent, independently pinned offers.

use crate::{
    CURSOR_PROTOCOLS, FEEDBACK_INPUT_PROTOCOLS, INPUT_PROTOCOLS, Identity, LEGACY_PROTOCOLS,
    PeerConnection, RECEIPT_PROTOCOLS, TIMEOUT, TransportError, TrustedPeer, base_transport,
    configure_media, exact_certificate, fingerprint, is_local_route, server_configuration,
};
use quinn::{Connection, Endpoint, ServerConfig};
use rustls::RootCertStore;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};

type Pin = [u8; 32];
type Protocols = Vec<&'static [u8]>;
const CONCURRENT_HANDSHAKES: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MediaPolicy {
    Legacy,
    Cursor,
    CursorWithReceipts,
    Input,
    InputWithReceipts,
}

impl MediaPolicy {
    fn protocols(self) -> &'static [&'static [u8]] {
        match self {
            Self::Legacy => LEGACY_PROTOCOLS,
            Self::Cursor => CURSOR_PROTOCOLS,
            Self::CursorWithReceipts => RECEIPT_PROTOCOLS,
            Self::Input => INPUT_PROTOCOLS,
            Self::InputWithReceipts => FEEDBACK_INPUT_PROTOCOLS,
        }
    }
}

struct Invitation {
    peer: TrustedPeer,
    hints: BTreeSet<IpAddr>,
    policy: MediaPolicy,
    incoming: mpsc::Sender<PeerConnection>,
    generation: u64,
}

#[derive(Default)]
struct Invitations {
    by_pin: BTreeMap<Pin, Invitation>,
    configs: BTreeMap<Protocols, Arc<ServerConfig>>,
    generation: u64,
}

impl Invitations {
    fn configuration(
        &mut self,
        remote: IpAddr,
        identity: &Identity,
    ) -> Result<Arc<ServerConfig>, TransportError> {
        // TLS chooses ALPN before revealing the client certificate. Address hints
        // select the media policy only. If hints overlap or are unavailable,
        // negotiate the intersection shared by the possible receivers.
        let remote = remote.to_canonical();
        let matches = |invite: &&Invitation| invite.hints.contains(&remote);
        let mut candidates: Vec<_> = self.by_pin.values().filter(matches).collect();
        if candidates.is_empty() {
            candidates.extend(self.by_pin.values());
        }
        let Some(first) = candidates.first() else {
            return Err(TransportError::PeerIdentity);
        };
        let protocols: Protocols = first
            .policy
            .protocols()
            .iter()
            .copied()
            .filter(|protocol| {
                candidates
                    .iter()
                    .all(|invite| invite.policy.protocols().contains(protocol))
            })
            .collect();
        if let Some(config) = self.configs.get(&protocols) {
            return Ok(config.clone());
        }
        let mut roots = RootCertStore::empty();
        for invite in self.by_pin.values() {
            roots.add(invite.peer.0.clone())?;
        }
        let mut transport = base_transport(&protocols);
        if protocols.as_slice() != LEGACY_PROTOCOLS {
            configure_media(&mut transport, false);
        }
        let config = Arc::new(server_configuration(
            identity,
            roots,
            &protocols,
            Arc::new(transport),
        )?);
        self.configs.insert(protocols, config.clone());
        Ok(config)
    }

    fn dispatch(&mut self, connection: Connection, generation: u64) {
        let certificate = exact_certificate(&connection);
        let mut invitation = certificate.as_ref().and_then(|certificate| {
            self.by_pin
                .get_mut(&fingerprint(certificate.as_ref()))
                .filter(|invite| invite.generation <= generation && &invite.peer.0 == certificate)
        });
        if let Some(invitation) = &mut invitation {
            // A receiver may reconnect from a different interface. Learn the
            // source only after confirming the exact certificate, so another
            // handshake with this address can choose a compatible protocol.
            invitation
                .hints
                .insert(connection.remote_address().ip().to_canonical());
        }
        let peer = PeerConnection(connection);
        if let Some(invitation) = invitation
            && invitation
                .policy
                .protocols()
                .iter()
                .any(|protocol| peer.negotiated(protocol))
        {
            if let Err(error) = invitation.incoming.try_send(peer) {
                error.into_inner().close();
            }
        } else {
            peer.close();
        }
    }
}

/// Accepts connections on the same UDP port throughout all active invitations.
pub struct MediaListener {
    endpoint: Endpoint,
    identity: Arc<Identity>,
    invitations: Arc<Mutex<Invitations>>,
}

impl MediaListener {
    /// Bind inside the runtime that will drive the listener. The default
    /// configuration enables incoming packets. Every connection uses a
    /// current per-invitation configuration for its actual TLS handshake.
    pub fn bind(
        address: SocketAddr,
        identity: Arc<Identity>,
        first_peer: &TrustedPeer,
    ) -> Result<Self, TransportError> {
        let mut roots = RootCertStore::empty();
        roots.add(first_peer.0.clone())?;
        let default = server_configuration(
            &identity,
            roots,
            LEGACY_PROTOCOLS,
            Arc::new(base_transport(LEGACY_PROTOCOLS)),
        )?;
        Ok(Self {
            endpoint: Endpoint::server(default, address)?,
            identity,
            invitations: Arc::default(),
        })
    }

    pub fn register(
        &self,
        peer: TrustedPeer,
        addresses: &[SocketAddr],
        policy: MediaPolicy,
    ) -> Result<MediaReceiver, TransportError> {
        let pin = peer.fingerprint();
        let mut invitations = self.invitations.lock().unwrap();
        if invitations.by_pin.contains_key(&pin) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "device already has a display invitation",
            )
            .into());
        }
        let address = self.endpoint.local_addr()?;
        let (send, incoming) = mpsc::channel(1);
        let generation = invitations.generation;
        invitations.generation += 1;
        invitations.by_pin.insert(
            pin,
            Invitation {
                peer,
                hints: addresses
                    .iter()
                    .map(|address| address.ip().to_canonical())
                    .collect(),
                policy,
                incoming: send,
                generation,
            },
        );
        invitations.configs.clear();
        Ok(MediaReceiver {
            invitations: self.invitations.clone(),
            pin,
            address,
            incoming,
        })
    }

    pub fn is_idle(&self) -> bool {
        self.invitations.lock().unwrap().by_pin.is_empty()
    }

    pub async fn serve(&self) {
        let mut handshakes = JoinSet::new();
        loop {
            let incoming = tokio::select! {
                incoming = self.endpoint.accept() => incoming,
                Some(result) = handshakes.join_next(), if !handshakes.is_empty() => {
                    if let Ok((Ok(Ok(connection)), generation)) = result {
                        self.invitations.lock().unwrap().dispatch(connection, generation);
                    }
                    continue;
                }
            };
            let Some(incoming) = incoming else { return };
            if !is_local_route(incoming.remote_address().ip()) {
                incoming.ignore();
                continue;
            }
            if !incoming.remote_address_validated() {
                let _ = incoming.retry();
                continue;
            }
            if handshakes.len() >= CONCURRENT_HANDSHAKES {
                incoming.refuse();
                continue;
            }
            let (config, generation) = {
                let mut invitations = self.invitations.lock().unwrap();
                let config =
                    invitations.configuration(incoming.remote_address().ip(), &self.identity);
                (config, invitations.generation.saturating_sub(1))
            };
            let Ok(config) = config else {
                incoming.refuse();
                continue;
            };
            if let Ok(connecting) = incoming.accept_with(config) {
                handshakes.spawn(async move { (timeout(TIMEOUT, connecting).await, generation) });
            }
        }
    }
}

/// A receiver's pending and reconnecting connections. Dropping it withdraws
/// only this pin from the shared listener.
pub struct MediaReceiver {
    invitations: Arc<Mutex<Invitations>>,
    pin: Pin,
    address: SocketAddr,
    incoming: mpsc::Receiver<PeerConnection>,
}

impl MediaReceiver {
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    pub async fn accept(&mut self) -> Result<PeerConnection, TransportError> {
        self.incoming.recv().await.ok_or(TransportError::Closed)
    }
}

impl Drop for MediaReceiver {
    fn drop(&mut self) {
        let mut invitations = self.invitations.lock().unwrap();
        invitations.by_pin.remove(&self.pin);
        invitations.configs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PairedEndpoint;
    use display_protocol::{Control, read_control, write_control};

    fn trust(identity: &Identity) -> TrustedPeer {
        let certificate = identity.certificate_der();
        TrustedPeer::verify(certificate, fingerprint(certificate)).unwrap()
    }

    async fn exchange(server: &PeerConnection, client: &PeerConnection, request: Control) {
        let (mut output, _) = client.open_control().await.unwrap();
        write_control(&mut output, &request).await.unwrap();
        let (_, mut input) = server.accept_control().await.unwrap();
        assert_eq!(read_control(&mut input).await.unwrap(), request);
        output.finish().unwrap();
    }

    #[tokio::test]
    async fn shared_port_authenticates_each_peer_and_removing_one_leaves_the_other_live() {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let host = Arc::new(Identity::generate().unwrap());
        let first = Identity::generate().unwrap();
        let second = Identity::generate().unwrap();
        let uninvited = Identity::generate().unwrap();
        let media_runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let listener = {
            let _enter = media_runtime.enter();
            Arc::new(MediaListener::bind(local, host.clone(), &trust(&first)).unwrap())
        };
        let mut first_session = listener
            .register(trust(&first), &[local], MediaPolicy::Input)
            .unwrap();
        let mut second_session = listener
            .register(trust(&second), &[local], MediaPolicy::InputWithReceipts)
            .unwrap();
        assert!(
            listener
                .register(trust(&first), &[local], MediaPolicy::Input)
                .is_err()
        );
        let address = first_session.local_addr();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let service = std::thread::spawn({
            let listener = listener.clone();
            move || {
                media_runtime.block_on(async {
                    tokio::select! {
                        _ = stopped => {}
                        _ = listener.serve() => {}
                    }
                });
            }
        });

        let client_first =
            PairedEndpoint::bind_with_input(local, &first, &trust(&host), true, false).unwrap();
        let client_second =
            PairedEndpoint::bind_with_input(local, &second, &trust(&host), true, false).unwrap();
        let bad_client = PairedEndpoint::bind(local, &uninvited, &trust(&host)).unwrap();
        if let Ok(bad_client) = bad_client.connect(address).await {
            timeout(TIMEOUT, bad_client.closed()).await.unwrap();
        }

        let (first_client, second_client) = tokio::join!(
            client_first.connect(address),
            client_second.connect(address)
        );
        let first_client = first_client.unwrap();
        let second_client = second_client.unwrap();
        let first_link = timeout(TIMEOUT, first_session.accept())
            .await
            .unwrap()
            .unwrap();
        let second_link = timeout(TIMEOUT, second_session.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(first_link.supports_input());
        assert!(second_link.supports_input());
        // Both peers use the same loopback hint. Their common protocol
        // preserves input without adding receipts to the first session.
        assert!(!first_link.supports_receipts());
        assert!(!second_link.supports_receipts());
        exchange(&first_link, &first_client, Control::QueryCapabilities {}).await;

        first_link.close();
        drop(first_session);
        assert!(!listener.is_idle());
        exchange(&second_link, &second_client, Control::Stop {}).await;

        if let Ok(removed) = client_first.connect(address).await {
            timeout(TIMEOUT, removed.closed()).await.unwrap();
        }
        second_link.close();
        let reconnected_client = client_second.connect(address).await.unwrap();
        let reconnected_link = timeout(TIMEOUT, second_session.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(reconnected_link.supports_receipts());
        exchange(
            &reconnected_link,
            &reconnected_client,
            Control::QueryCapabilities {},
        )
        .await;

        drop(second_session);
        assert!(listener.is_idle());
        stop.send(()).unwrap();
        service.join().unwrap();
    }
}
