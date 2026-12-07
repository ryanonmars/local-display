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
    pub states: watch::Receiver<Status>,
    pub local_fingerprint: [u8; 32],
}

impl Service {
    pub fn start(name: String, os: OperatingSystem) -> Result<Self> {
        let identity = display_pairing::load_identity()?;
        let local_fingerprint = fingerprint(identity.certificate_der());
        let (requests, request_rx) = mpsc::channel(1);
        let (status, states) = watch::channel(Status::Ready);
        thread::Builder::new()
            .name("local-display-pairing".into())
            .spawn(move || {
                let result: Result = Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(Into::into)
                    .and_then(|runtime| {
                        runtime.block_on(serve(&name, os, &identity, &status, request_rx))
                    });
                if let Err(error) = result {
                    status.send_replace(Status::Unavailable(error.to_string()));
                }
            })?;
        Ok(Self {
            requests,
            states,
            local_fingerprint,
        })
    }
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
    loop {
        let result = tokio::select! {
            _ = status.closed() => return Ok(()),
            result = pair_once(&listener, name, identity, status, &mut requests) => result,
        };
        match result {
            Ok(None) => return Ok(()),
            Ok(Some(name)) => status.send_replace(Status::Paired(name)),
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
) -> Result<Option<String>> {
    let pending = tokio::select! {
        request = requests.recv() => {
            let Some(peer) = request else { return Ok(None) };
            status.send_replace(Status::Waiting);
            pairing::connect(pairing_routes(&peer), identity, name, peer.fingerprint).await?
        }
        incoming = listener.accept() => {
            let (stream, _) = incoming?;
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
    Ok(Some(remote_name))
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
