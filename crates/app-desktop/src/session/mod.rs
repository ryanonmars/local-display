mod host;
mod receive;
mod window;

use display_platform_macos::stream::capture_access_available;
use display_protocol::{DisplayMode, SessionKind};
use display_transport::{Identity, PairedEndpoint, TrustedPeer, fingerprint, is_local_route};
use std::{
    error::Error,
    ffi::{OsStr, OsString},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};
use tokio::{runtime::Builder, sync::watch};

use self::receive::{PaintMetrics, ViewSender};
use std::sync::Arc;

type SessionResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;
const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const CAPTURE_ACCESS_ERROR: &str = "Screen Recording is unavailable. Open the Local Display app and choose Extend or Mirror to set up hosting.";

#[derive(Clone, Copy)]
struct Request {
    kind: SessionKind,
    mode: DisplayMode,
}

pub fn command(command: &OsStr, rest: &[OsString]) -> Option<SessionResult> {
    Some(match command.to_str()? {
        "--capture-access" => capture_access(rest),
        "--loopback" => loopback(rest),
        "--host" => paired_host(rest),
        "--receive" => paired_receiver(rest),
        _ => return None,
    })
}

fn capture_access(rest: &[OsString]) -> SessionResult {
    if !rest.is_empty() {
        return Err("capture access command does not take arguments".into());
    }
    if capture_access_available() {
        tracing::info!("Screen Recording access is available");
        Ok(())
    } else {
        Err(CAPTURE_ACCESS_ERROR.into())
    }
}

fn loopback(args: &[OsString]) -> SessionResult {
    let request = parse_request(args)?;
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    window::run(request, true, loopback_worker(request))
}

pub(crate) fn open_local_host(
    cx: &mut gpui::App,
    kind: SessionKind,
) -> SessionResult<(window::Completion, watch::Sender<bool>)> {
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    let request = Request {
        kind,
        mode: DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        },
    };
    window::open(cx, request, true, loopback_worker(request))
}

fn loopback_worker(
    request: Request,
) -> impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult + Send {
    move |stop, state, paint| {
        runtime()?.block_on(async move {
            let host_identity = Identity::generate()?;
            let receiver_identity = Identity::generate()?;
            let host = PairedEndpoint::bind(LOOPBACK, &host_identity, &pin(&receiver_identity)?)?;
            let receiver =
                PairedEndpoint::bind(LOOPBACK, &receiver_identity, &pin(&host_identity)?)?;
            let address = host.local_addr()?;
            let (host_stop_tx, host_stop) = watch::channel(false);
            let receiving = async {
                let result =
                    receive::run(receiver, address, request, stop, state, paint, true).await;
                host_stop_tx.send_replace(true);
                result
            };
            let (host_result, receiver_result) =
                tokio::join!(host::serve(host, host_stop, request.kind, true), receiving);
            host_result?;
            receiver_result
        })
    }
}

fn paired_host(args: &[OsString]) -> SessionResult {
    let [bind, label, kind] = args else {
        return Err("usage: --host LOCAL_IP:PORT PAIRED_LABEL extend|mirror".into());
    };
    let kind = parse_kind(kind)?;
    let bind = parse_address(bind)?;
    let label = checked_text(label)?;
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    let identity = display_pairing::load_identity()?;
    let trusted = display_pairing::load_trusted_peer(label)?;
    runtime()?.block_on(async {
        let endpoint = PairedEndpoint::bind(bind, &identity, &trusted)?;
        let (stop_tx, stop) = watch::channel(false);
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let signal = tokio::spawn(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            stop_tx.send_replace(true);
        });
        let result = host::serve(endpoint, stop, kind, false).await;
        signal.abort();
        result
    })
}

fn paired_receiver(args: &[OsString]) -> SessionResult {
    let [address, label, rest @ ..] = args else {
        return Err(
            "usage: --receive HOST_IP:PORT PAIRED_LABEL extend|mirror [WIDTH HEIGHT HZ]".into(),
        );
    };
    let address = parse_address(address)?;
    let request = parse_request(rest)?;
    let identity = display_pairing::load_identity()?;
    let trusted = display_pairing::load_trusted_peer(checked_text(label)?)?;
    window::run(request, false, move |stop, state, paint| {
        runtime()?.block_on(async move {
            let local = match address {
                SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
            };
            let endpoint = PairedEndpoint::bind(local, &identity, &trusted)?;
            receive::run(endpoint, address, request, stop, state, paint, false).await
        })
    })
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    Builder::new_current_thread().enable_all().build()
}

fn pin(identity: &Identity) -> SessionResult<TrustedPeer> {
    let certificate = identity.certificate_der();
    Ok(TrustedPeer::verify(certificate, fingerprint(certificate))?)
}

fn checked_text(arg: &OsStr) -> SessionResult<&str> {
    arg.to_str()
        .ok_or_else(|| "arguments must be valid Unicode".into())
}

fn parse_address(arg: &OsStr) -> SessionResult<SocketAddr> {
    let address: SocketAddr = checked_text(arg)?.parse()?;
    if !is_local_route(address.ip()) || address.port() == 0 {
        return Err("use a private, link-local, or loopback IP and a nonzero port".into());
    }
    Ok(address)
}

fn parse_request(args: &[OsString]) -> SessionResult<Request> {
    let (kind, mode) = match args {
        [kind] => (
            kind,
            DisplayMode {
                width: 1280,
                height: 720,
                refresh_millihertz: 60_000,
            },
        ),
        [kind, width, height, hz] => {
            let hz = checked_text(hz)?.parse::<u32>()?;
            if !matches!(hz, 30 | 60) {
                return Err("refresh must be 30 or 60 Hz".into());
            }
            (
                kind,
                DisplayMode {
                    width: checked_text(width)?.parse()?,
                    height: checked_text(height)?.parse()?,
                    refresh_millihertz: hz * 1000,
                },
            )
        }
        _ => return Err("provide extend|mirror followed by optional WIDTH HEIGHT HZ".into()),
    };
    mode.validate()?;
    Ok(Request {
        kind: parse_kind(kind)?,
        mode,
    })
}

fn parse_kind(kind: &OsStr) -> SessionResult<SessionKind> {
    match checked_text(kind)? {
        "extend" => Ok(SessionKind::Extend),
        "mirror" => Ok(SessionKind::Mirror),
        _ => Err("session must use extend or mirror".into()),
    }
}

async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_protocol::{Control, RejectReason, read_control, write_control};
    use std::{sync::Arc, time::Duration};
    use tokio::time::timeout;

    fn endpoints() -> (PairedEndpoint, PairedEndpoint) {
        let host = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        (
            PairedEndpoint::bind(LOOPBACK, &host, &pin(&receiver).unwrap()).unwrap(),
            PairedEndpoint::bind(LOOPBACK, &receiver, &pin(&host).unwrap()).unwrap(),
        )
    }

    #[tokio::test]
    async fn host_rejects_an_out_of_order_message_and_terminates_on_shutdown() {
        let (host, receiver) = endpoints();
        let address = host.local_addr().unwrap();
        let (stop_tx, stop) = watch::channel(false);
        let receiving = async {
            let connection = receiver.connect(address).await.unwrap();
            let (mut send, mut recv) = connection.open_control().await.unwrap();
            write_control(&mut send, &Control::Stop {}).await.unwrap();
            assert_eq!(
                read_control(&mut recv).await.unwrap(),
                Control::Rejected {
                    reason: RejectReason::Unsupported
                }
            );
            stop_tx.send_replace(true);
        };
        let (host, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                host::serve(host, stop, SessionKind::Extend, true),
                receiving
            )
        })
        .await
        .unwrap();
        host.unwrap();
    }

    #[tokio::test]
    async fn receiver_reconnects_then_surfaces_the_hosts_definitive_rejection() {
        let (host, receiver) = endpoints();
        let address = host.local_addr().unwrap();
        let request = parse_request(&[OsString::from("extend")]).unwrap();
        let (_stop_tx, stop) = watch::channel(false);
        let (state, _view) = watch::channel(receive::ViewState::Message(String::new()));
        let serving = async {
            for attempt in 0..2 {
                let connection = host.accept().await.unwrap();
                let (mut send, mut recv) = connection.accept_control().await.unwrap();
                assert!(matches!(
                    read_control(&mut recv).await.unwrap(),
                    Control::Start {
                        kind: SessionKind::Extend,
                        ..
                    }
                ));
                if attempt == 1 {
                    write_control(
                        &mut send,
                        &Control::Rejected {
                            reason: RejectReason::CaptureUnavailable,
                        },
                    )
                    .await
                    .unwrap();
                    send.finish().unwrap();
                    let _ = send.stopped().await;
                }
                connection.close();
            }
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(
                receive::run(
                    receiver,
                    address,
                    request,
                    stop,
                    state,
                    Arc::new(receive::PaintMetrics::default()),
                    true
                ),
                serving
            )
        })
        .await
        .unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("CaptureUnavailable")
        );
    }
}
