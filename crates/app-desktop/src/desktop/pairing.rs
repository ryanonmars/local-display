use display_discovery::{Advertisement, NearbyDevice, OperatingSystem};
use display_transport::{
    Identity, fingerprint, is_local_route,
    pairing::{self, APPROVAL_TIME, IncomingPairing},
};
use std::{
    error::Error,
    net::{Ipv4Addr, SocketAddr},
    thread,
};
use tokio::{
    net::TcpListener,
    runtime::Builder,
    sync::{mpsc, watch},
    time::timeout,
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Clone)]
pub(super) enum Status {
    Ready,
    Waiting,
    Prompt {
        name: String,
        code: Option<String>,
        answer: watch::Sender<Option<bool>>,
    },
    Confirming,
    Paired(String),
    Failed(String),
    Unavailable(String),
}

impl Status {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Waiting | Self::Prompt { .. } | Self::Confirming)
    }
}

pub(super) struct Service {
    pub requests: mpsc::Sender<NearbyDevice>,
    stop: watch::Sender<bool>,
    pub states: watch::Receiver<Status>,
    pub local_fingerprint: [u8; 32],
}

impl Service {
    pub fn start(name: String, os: OperatingSystem) -> Result<Self> {
        let identity = display_pairing::load_identity()?;
        let local_fingerprint = fingerprint(identity.certificate_der());
        let (requests, request_rx) = mpsc::channel(1);
        let (status, states) = watch::channel(Status::Ready);
        let (stop, mut shutdown) = watch::channel(false);
        thread::Builder::new()
            .name("local-display-pairing".into())
            .spawn(move || {
                let result: Result = Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(Into::into)
                    .and_then(|runtime| {
                        runtime.block_on(async {
                            tokio::select! {
                                biased;
                                _ = shutdown.wait_for(|closed| *closed) => Ok(()),
                                result = serve(&name, os, &identity, &status, request_rx) => result,
                            }
                        })
                    });
                if let Err(error) = result {
                    status.send_replace(Status::Unavailable(error.to_string()));
                }
            })?;
        Ok(Self {
            requests,
            stop,
            states,
            local_fingerprint,
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

enum Attempt {
    Closed,
    Ignored,
    Paired(String),
}

async fn serve(
    name: &str,
    os: OperatingSystem,
    identity: &Identity,
    status: &watch::Sender<Status>,
    mut requests: mpsc::Receiver<NearbyDevice>,
) -> Result {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let _advertisement = Advertisement::pairing(
        name,
        os,
        listener.local_addr()?.port(),
        fingerprint(identity.certificate_der()),
    )?;
    let mut next_incoming = tokio::time::Instant::now();
    loop {
        let result = tokio::select! {
            _ = status.closed() => return Ok(()),
            result = pair_once(&listener, name, identity, status, &mut requests, &mut next_incoming) => result,
        };
        match result {
            Ok(Attempt::Closed) => return Ok(()),
            Ok(Attempt::Paired(name)) => status.send_replace(Status::Paired(name)),
            Ok(Attempt::Ignored) => continue,
            Err(error) => status.send_replace(Status::Failed(error.to_string())),
        };
    }
}

async fn pair_once(
    listener: &TcpListener,
    name: &str,
    identity: &Identity,
    status: &watch::Sender<Status>,
    requests: &mut mpsc::Receiver<NearbyDevice>,
    next_incoming: &mut tokio::time::Instant,
) -> Result<Attempt> {
    let pending = tokio::select! {
        request = requests.recv() => {
            let Some(peer) = request else { return Ok(Attempt::Closed) };
            status.send_replace(Status::Waiting);
            pairing::connect(pairing_routes(&peer), identity, name, peer.fingerprint).await?
        }
        incoming = listener.accept() => {
            let (stream, address) = incoming?;
            let now = tokio::time::Instant::now();
            if !is_local_route(address.ip()) || now < *next_incoming {
                return Ok(Attempt::Ignored);
            }
            *next_incoming = now + std::time::Duration::from_secs(2);
            let request = IncomingPairing::read(stream).await?;
            if !ask(status, request.name(), None).await {
                return Err("Pairing request declined or expired.".into());
            }
            request.accept(identity, name).await?
        }
    };
    let remote_name = pending.name().to_owned();
    let approved = ask(status, &remote_name, Some(pending.code())).await;
    if approved {
        status.send_replace(Status::Confirming);
    }
    let peer = pending.confirm(approved).await?;
    display_pairing::save_confirmed(&peer)?;
    Ok(Attempt::Paired(remote_name))
}

async fn ask(status: &watch::Sender<Status>, name: &str, code: Option<&str>) -> bool {
    let (answer, mut decision) = watch::channel(None);
    status.send_replace(Status::Prompt {
        name: name.to_owned(),
        code: code.map(str::to_owned),
        answer,
    });
    match timeout(APPROVAL_TIME, decision.wait_for(Option::is_some)).await {
        Ok(Ok(decision)) => *decision == Some(true),
        _ => false,
    }
}

pub(super) fn pairing_routes(peer: &NearbyDevice) -> impl Iterator<Item = SocketAddr> + '_ {
    peer.addresses
        .iter()
        .copied()
        .filter(|route| route.is_ipv4() && is_local_route(route.ip()) && !route.ip().is_loopback())
}
