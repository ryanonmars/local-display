use super::{DISPLAY_PORT, SessionResult, runtime};
use display_transport::{
    Identity, TrustedPeer,
    media_listener::{MediaListener, MediaPolicy, MediaReceiver},
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};
use tokio::sync::oneshot;

static HOST: Mutex<Option<HostListener>> = Mutex::new(None);

struct HostListener {
    media: Arc<MediaListener>,
    identity: Arc<Identity>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    _port_lock: std::fs::File,
}

impl HostListener {
    fn start(identity: Arc<Identity>, peer: &TrustedPeer) -> SessionResult<Self> {
        #[cfg(target_os = "macos")]
        let port_lock = crate::app_profile::lock_host()?;
        let runtime = runtime()?;
        let media = {
            let _enter = runtime.enter();
            Arc::new(MediaListener::bind(
                (Ipv4Addr::UNSPECIFIED, DISPLAY_PORT).into(),
                identity.clone(),
                peer,
            )?)
        };
        let (stop, stopped) = oneshot::channel();
        let service = media.clone();
        let thread = thread::Builder::new()
            .name("local-display-media-listener".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {
                        _ = stopped => {}
                        _ = service.serve() => {}
                    }
                });
            })?;
        Ok(Self {
            media,
            identity,
            stop: Some(stop),
            thread: Some(thread),
            #[cfg(target_os = "macos")]
            _port_lock: port_lock,
        })
    }
}

impl Drop for HostListener {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Hold the listener until this peer's native cleanup has finished. The
/// final reservation releases the fixed port and cross-process host lock.
pub(super) struct Reservation(Option<MediaReceiver>);

impl Reservation {
    pub(super) fn register(
        identity: Arc<Identity>,
        peer: &TrustedPeer,
        addresses: &[SocketAddr],
        policy: MediaPolicy,
    ) -> SessionResult<Self> {
        let mut host = HOST.lock().unwrap();
        if host.is_none() {
            *host = Some(HostListener::start(identity.clone(), peer)?);
        }
        let listener = host.as_ref().expect("listener started");
        if listener.identity.certificate_der() != identity.certificate_der() {
            return Err(
                "This computer’s identity changed. Disconnect its existing displays first.".into(),
            );
        }
        match listener.media.register(peer.clone(), addresses, policy) {
            Ok(receiver) => Ok(Self(Some(receiver))),
            Err(error) => {
                if listener.media.is_idle() {
                    *host = None;
                }
                Err(error.into())
            }
        }
    }

    pub(super) fn receiver(&mut self) -> &mut MediaReceiver {
        self.0.as_mut().expect("live reservation")
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut host = HOST.lock().unwrap();
        self.0.take();
        if host
            .as_ref()
            .is_some_and(|listener| listener.media.is_idle())
        {
            *host = None;
        }
    }
}
