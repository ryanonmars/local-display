#[cfg(all(target_os = "macos", debug_assertions))]
mod burst_trial;
#[cfg(target_os = "macos")]
mod cursor;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod lifecycle_check;
mod listener;
mod receive;
#[cfg(target_os = "macos")]
mod statistics;
mod transport_probe;
#[cfg(all(target_os = "macos", debug_assertions))]
mod trial_trace;
#[cfg(target_os = "macos")]
mod window;
#[cfg(any(windows, test))]
mod windows_host;
#[cfg(windows)]
mod windows_input;
#[cfg(target_os = "macos")]
pub(crate) use window::receiver_overlay_preview;

#[cfg(target_os = "macos")]
use display_platform_macos::stream::capture_access_available;
use display_protocol::SessionStatistics;
use display_protocol::{DisplayMode, SessionKind};
use display_receiver::wait_for_stop;
pub(crate) use display_receiver::{ReceiverProgress, Request, SessionResult};
#[cfg(target_os = "macos")]
use display_transport::{Identity, fingerprint};
use display_transport::{PairedEndpoint, TrustedPeer, is_local_route};
use std::{
    ffi::{OsStr, OsString},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};
use tokio::{runtime::Builder, sync::watch};

#[cfg(target_os = "macos")]
use self::receive::{PaintMetrics, ViewSender};
use std::sync::Arc;

pub(crate) use display_protocol::DISPLAY_PORT;
#[cfg(target_os = "macos")]
const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
#[cfg(target_os = "macos")]
const CAPTURE_ACCESS_ERROR: &str = "Screen Recording is unavailable. Open the Local Display app and choose Extend or Mirror to set up hosting.";
const DEFAULT_MODE: DisplayMode = DisplayMode {
    width: 1280,
    height: 720,
    refresh_millihertz: 60_000,
};

pub fn command(command: &OsStr, rest: &[OsString]) -> Option<SessionResult> {
    Some(match command.to_str()? {
        #[cfg(target_os = "macos")]
        "--capture-access" => capture_access(rest),
        #[cfg(target_os = "macos")]
        "--loopback" => loopback(rest),
        #[cfg(target_os = "macos")]
        "--verify-receiver-lifecycle" => verify_receiver_lifecycle(rest),
        #[cfg(target_os = "macos")]
        "--host" => paired_host(rest),
        #[cfg(all(target_os = "macos", debug_assertions))]
        "--trial-offer" => trial_offer(rest),
        "--receive" => paired_receiver(rest),
        "--bench-transport" => transport_probe::command(rest),
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
fn verify_receiver_lifecycle(args: &[OsString]) -> SessionResult {
    let (count, request) = match args {
        [count] => (
            count,
            Request {
                kind: SessionKind::Extend,
                mode: DEFAULT_MODE,
            },
        ),
        #[cfg(debug_assertions)]
        [count, mode @ ..] => (count, parse_request(mode)?),
        _ => return Err("usage: --verify-receiver-lifecycle CYCLES".into()),
    };
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    lifecycle_check::run(checked_text(count)?.parse()?, request)
}

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
fn loopback(args: &[OsString]) -> SessionResult {
    let request = parse_request(args)?;
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    window::run(request, true, loopback_worker(request))
}

#[derive(Clone)]
pub(crate) enum HostProgress {
    Waiting,
    Starting,
    Active {
        kind: SessionKind,
        mode: DisplayMode,
        display_id: u32,
        link: &'static str,
        statistics: Arc<SessionStatistics>,
    },
    Interrupted,
}

#[cfg(target_os = "macos")]
pub(crate) fn open_local_host(
    cx: &mut gpui::App,
    request: Request,
    progress: watch::Sender<HostProgress>,
) -> SessionResult<(window::Completion, watch::Sender<bool>)> {
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    window::open(
        cx,
        request,
        true,
        loopback_worker_with_progress(request, Some(progress)),
    )
}

pub(crate) fn open_paired_host(
    label: &str,
    expected: [u8; 32],
    addresses: &[SocketAddr],
    request: Request,
    scale: Option<u32>,
    progress: watch::Sender<HostProgress>,
    authorization: watch::Receiver<bool>,
) -> SessionResult<(
    tokio::sync::oneshot::Receiver<SessionResult>,
    watch::Sender<bool>,
)> {
    #[cfg(windows)]
    if request.kind == SessionKind::Extend {
        crate::local_diagnostics::extend_log(&format!(
            "Begin Extend {} {:?}, {} candidate(s)",
            crate::local_diagnostics::version(),
            request.mode,
            addresses.len()
        ));
    }
    if scale.is_some() && (request.kind != SessionKind::Extend || !matches!(scale, Some(1 | 2))) {
        return Err("Only extended displays support a desktop scale of 1× or 2×.".into());
    }
    #[cfg(target_os = "macos")]
    if !capture_access_available() {
        return Err(CAPTURE_ACCESS_ERROR.into());
    }
    #[cfg(windows)]
    if !windows_host::supported(request) || scale.is_some() {
        return Err("Choose a supported Windows display mode.".into());
    }
    #[cfg(windows)]
    if request.kind == SessionKind::Extend
        && !display_platform_windows::virtual_display::available()
    {
        let error =
            "Extend preflight failed. Windows could not identify the virtual display adapter.";
        crate::local_diagnostics::extend_log(error);
        return Err(error.into());
    }
    let identity = Arc::new(display_pairing::load_identity()?);
    let trusted = display_pairing::load_trusted_peer(label)?;
    if trusted.fingerprint() != expected {
        return Err(
            "This device’s trusted identity changed. Select it again before sharing.".into(),
        );
    }
    let route = *addresses
        .first()
        .ok_or("This display is no longer available.")?;
    #[cfg(windows)]
    let input = windows_host::Authorization {
        label: label.to_owned(),
        pin: expected,
        enabled: authorization,
    };
    #[cfg(target_os = "macos")]
    let input = input::Authorization {
        label: label.to_owned(),
        pin: expected,
        enabled: authorization,
    };
    use display_transport::media_listener::MediaPolicy;
    use display_transport::presence::{
        Availability, MachinePlatform, OfferReply, PresenceEndpoint,
    };

    // Preserve the media capabilities of the existing mode-specific listeners.
    #[cfg(windows)]
    let policy = if request.kind == SessionKind::Extend {
        MediaPolicy::Input
    } else {
        MediaPolicy::Legacy
    };
    #[cfg(target_os = "macos")]
    let policy = match std::env::var("LOCAL_DISPLAY_INDEPENDENT_CURSOR").as_deref() {
        Err(std::env::VarError::NotPresent)
            if request.kind == SessionKind::Extend
                && display_platform_macos::stream::measured_extended_encoder(request.mode) =>
        {
            MediaPolicy::InputWithReceipts
        }
        Err(std::env::VarError::NotPresent) => MediaPolicy::Input,
        Ok("1")
            if cfg!(debug_assertions)
                && std::env::var("LOCAL_DISPLAY_TRIAL_RECEIPTS").as_deref() == Ok("1") =>
        {
            MediaPolicy::CursorWithReceipts
        }
        Ok("1") => MediaPolicy::Cursor,
        _ => MediaPolicy::Legacy,
    };
    let registration =
        listener::Reservation::register(identity.clone(), &trusted, addresses, policy);
    #[cfg(windows)]
    if request.kind == SessionKind::Extend
        && let Err(error) = &registration
    {
        let message = format!("Extend media listener setup failed: {error}");
        crate::local_diagnostics::extend_log(&message);
        return Err(message.into());
    }
    let mut reservation = registration?;
    let (stop, mut cancel) = watch::channel(false);
    let (finished, completion) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("local-display-host".into())
        .spawn(move || {
            let result = runtime().map_err(Into::into).and_then(|runtime| {
                runtime.block_on(async {
                    let presence = PresenceEndpoint::bind(
                        (Ipv4Addr::UNSPECIFIED, 0).into(),
                        &identity,
                        Availability {
                            #[cfg(target_os = "macos")]
                            platform: MachinePlatform::Mac,
                            #[cfg(windows)]
                            platform: MachinePlatform::Windows,
                            protocol_version: display_protocol::VERSION,
                            can_host: true,
                            can_receive: true,
                        },
                    )?;
                    let invitation = async {
                        #[cfg(windows)]
                        if request.kind == SessionKind::Extend {
                            let mut stage = "creating invitation";
                            let start = std::time::Instant::now();
                            let result = presence.offer_extend(route, &trusted, request.mode, |next| {
                                stage = next;
                                crate::local_diagnostics::extend_log(&format!("Invitation +{} ms: {next}", start.elapsed().as_millis()));
                            }).await;
                            return result.map_err(|error| format!("Extend failed while {stage}: {error}. No monitor was allocated."));
                        }
                        presence.offer(route, &trusted, request.kind, request.mode).await
                            .map_err(|error| {
                                tracing::info!(%error, "display request could not be delivered");
                                "Could not reach the display receiver. Make sure both computers are running this version of Local Display.".to_owned()
                            })
                    };
                    let reply = tokio::select! {
                        _ = wait_for_stop(&mut cancel) => return Ok(()),
                        reply = invitation => reply?,
                    };
                    #[cfg(windows)]
                    if request.kind == SessionKind::Extend {
                        crate::local_diagnostics::extend_log(&format!("Invitation reply: {reply:?}"));
                    }
                    match reply {
                        OfferReply::Accepted => {
                            progress.send_replace(HostProgress::Starting);
                            #[cfg(target_os = "macos")]
                            let result = host::serve_with_mode(reservation.receiver(), cancel, request.kind, request.mode, scale, &progress, &input).await;
                            #[cfg(windows)]
                            let result = windows_host::serve(reservation.receiver(), cancel, request, &progress, &input).await;
                            result
                        }
                        OfferReply::Declined => Err("The other computer declined this display request.".into()),
                        OfferReply::Busy => Err("The other computer is busy. Finish its current activity and try again.".into()),
                        OfferReply::Unsupported => Err("The other computer could not open a display window with these settings.".into()),
                        OfferReply::Expired => Err("The display request expired before it was accepted.".into()),
                    }
                })
            });
            drop(reservation);
            #[cfg(windows)]
            if request.kind == SessionKind::Extend {
                crate::local_diagnostics::extend_log(&match &result {
                    Ok(()) => "Extend ended. Listener reservation released.".to_owned(),
                    Err(error) => format!("Extend failed: {error}. Listener reservation released."),
                });
            }
            let _ = finished.send(result);
        })?;
    Ok((completion, stop))
}

#[cfg(target_os = "macos")]
fn loopback_worker(
    request: Request,
) -> impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult + Send {
    loopback_worker_with_progress(request, None)
}

#[cfg(target_os = "macos")]
fn loopback_worker_with_progress(
    request: Request,
    progress: Option<watch::Sender<HostProgress>>,
) -> impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult + Send {
    move |stop, state, paint| {
        let _host_lease = crate::app_profile::lock_host()?;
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
            let (host_result, receiver_result) = tokio::join!(
                host::serve_with_progress(host, host_stop, request.kind, true, progress.as_ref()),
                receiving
            );
            host_result?;
            receiver_result
        })
    }
}

// A tethered receiver may advertise a link-local address before its LAN
// address. A private IPv4 hint alone doesn't prove Wi-Fi. The harness
// independently checks the interface carrying the authenticated stream.
#[cfg(all(target_os = "macos", debug_assertions))]
fn trial_route(addr: SocketAddr, lan_only: bool) -> bool {
    addr.port() != 0
        && is_local_route(addr.ip())
        && (!lan_only || matches!(addr, SocketAddr::V4(v4) if v4.ip().is_private()))
}

/// Drive the normal pinned offer/accept path from a signed diagnostic bundle.
#[cfg(all(target_os = "macos", debug_assertions))]
fn trial_offer(args: &[OsString]) -> SessionResult {
    let trace = trial_trace::init();
    let [route, label, rest @ ..] = args else {
        return Err("usage: --trial-offer auto|auto-lan:INTERFACE|PEER_IP:PRESENCE_PORT TRUSTED_LABEL extend|mirror WIDTH HEIGHT HZ [SCALE]".into());
    };
    let label = checked_text(label)?;
    let (rest, scale) = match rest {
        [mode @ .., scale] if mode.len() == 4 => (mode, Some(checked_text(scale)?.parse()?)),
        _ => (rest, None),
    };
    let request = parse_request(rest)?;
    let expected = display_pairing::load_trusted_peer(label)?.fingerprint();
    let (progress, status) = watch::channel(HostProgress::Waiting);
    let rt = runtime()?;
    // DNS-SD supplies hints only. open_paired_host reloads the pin and runs
    // the normal mutually authenticated offer and receiver approval flow.
    let interface = route.to_str().and_then(|s| s.strip_prefix("auto-lan:"));
    let lan_only = interface.is_some();
    let routes = if route == "auto" || lan_only {
        let mut browser = match interface {
            Some(name) => display_discovery::NearbyBrowser::presence_on_interface(name)?,
            None => display_discovery::NearbyBrowser::presence()?,
        };
        rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let routes: Vec<_> = browser
                        .changed()
                        .await?
                        .into_iter()
                        .filter(|peer| peer.fingerprint == Some(expected))
                        .flat_map(|peer| peer.addresses)
                        .filter(|addr| trial_route(*addr, lan_only))
                        .take(8)
                        .collect();
                    if !routes.is_empty() {
                        return Ok::<_, display_discovery::DiscoveryError>(routes);
                    }
                }
            })
            .await
        })
        .map_err(|_| {
            let reason = display_platform_macos::permissions::presence_diagnostic();
            format!("trusted trial receiver not discovered. {reason}")
        })??
    } else {
        vec![parse_address(route)?]
    };
    let (mut done, stop) = open_paired_host(
        label,
        expected,
        &routes,
        request,
        scale,
        progress,
        watch::channel(false).1,
    )?;
    if let Some(store) = std::env::var_os("LOCAL_DISPLAY_TRIAL_LAYOUT") {
        std::thread::Builder::new()
            .name("placement-trial".into())
            .spawn(move || {
                if let Err(reason) = crate::desktop::probe_placement(status, expected, store) {
                    tracing::error!(reason, "placement trial failed");
                }
            })?;
    }
    let (result, mut received) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("local-display-trial-control".into())
        .spawn(move || {
            rt.block_on(async move {
                let run: SessionResult = async {
                    let mut terminate =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
                    tokio::select! {
                        completed = &mut done => return completed?,
                        _ = tokio::signal::ctrl_c() => {},
                        _ = terminate.recv() => {},
                    }
                    stop.send_replace(true);
                    done.await?
                }
                .await;
                // macOS may exit directly from cx.quit(), bypassing main’s destructors.
                drop(trace);
                let _ = result.send(run);
            })
        })?;
    // Keep AppKit's main queue available for cursor shape sampling just like the GUI host.
    let outcome = std::rc::Rc::new(std::cell::RefCell::new(None));
    let output = outcome.clone();
    gpui::Application::new().run(move |cx: &mut gpui::App| {
        cx.spawn(async move |cx| {
            output.replace(Some((&mut received).await));
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
    outcome
        .take()
        .ok_or("Host event loop ended before the trial finished")??
}

#[cfg(target_os = "macos")]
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
    let name = crate::desktop::device_name();
    let _host_lease = crate::app_profile::lock_host()?;
    runtime()?.block_on(async {
        let endpoint = cursor::endpoint(bind, &identity, &trusted)?;
        let address = endpoint.local_addr()?;
        let _advertisement = if address.ip().is_loopback() {
            None
        } else {
            display_discovery::Advertisement::start(
                &name,
                display_discovery::OperatingSystem::Mac,
                address,
            )
            .inspect_err(|error| tracing::warn!(%error, "host discovery is unavailable"))
            .ok()
        };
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
    let label = checked_text(label)?;
    #[cfg(target_os = "macos")]
    {
        let label = label.to_owned();
        window::run(request, false, move |stop, state, paint| {
            runtime()?.block_on(async move {
                let endpoint = receiver_endpoint(address, &label)?;
                receive::run(endpoint, address, request, stop, state, paint, false).await
            })
        })
    }
    #[cfg(target_os = "windows")]
    {
        let (stop_tx, stop) = watch::channel(false);
        runtime()?.block_on(async move {
            let signal = tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    stop_tx.send_replace(true);
                }
            });
            let result = receive_windows(
                &[address],
                &display_pairing::load_trusted_peer(label)?,
                request,
                stop,
                |status| {
                    tracing::info!("{status}");
                },
            )
            .await;
            signal.abort();
            result
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_paired_receiver(
    cx: &mut gpui::App,
    routes: Vec<SocketAddr>,
    peer: TrustedPeer,
    request: Request,
    status: impl FnMut(ReceiverProgress) + Send + 'static,
) -> SessionResult<(window::Completion, watch::Sender<bool>)> {
    let address = *routes.first().ok_or("No receiver route is available.")?;
    window::open(cx, request, false, move |stop, state, paint| {
        runtime()?.block_on(async move {
            let endpoint = receiver_endpoint_for(address, &peer)?;
            receive::run_with_status(
                endpoint,
                &routes,
                request,
                stop,
                (state, paint),
                false,
                status,
            )
            .await
        })
    })
}

#[cfg(target_os = "macos")]
fn receiver_endpoint(address: SocketAddr, label: &str) -> SessionResult<PairedEndpoint> {
    receiver_endpoint_for(address, &display_pairing::load_trusted_peer(label)?)
}

fn receiver_endpoint_for(
    address: SocketAddr,
    trusted: &TrustedPeer,
) -> SessionResult<PairedEndpoint> {
    let identity = display_pairing::load_identity()?;
    let local = match address {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    #[cfg(windows)]
    let endpoint = PairedEndpoint::bind_desktop_cursor(local, &identity, trusted)?;
    #[cfg(target_os = "macos")]
    let endpoint = PairedEndpoint::bind(local, &identity, trusted)?;
    Ok(endpoint)
}

#[cfg(target_os = "windows")]
async fn receive_windows(
    addresses: &[SocketAddr],
    peer: &TrustedPeer,
    request: Request,
    stop: watch::Receiver<bool>,
    status: impl FnMut(ReceiverProgress),
) -> SessionResult {
    let address = *addresses.first().ok_or("No receiver route is available.")?;
    let endpoint = receiver_endpoint_for(address, peer)?;
    receive::windows::run(endpoint, addresses, request, stop, status).await
}

#[cfg(target_os = "windows")]
pub(crate) fn run_windows_receiver(
    addresses: &[SocketAddr],
    peer: &TrustedPeer,
    request: Request,
    stop: watch::Receiver<bool>,
    status: impl FnMut(ReceiverProgress),
) -> SessionResult {
    runtime()?.block_on(receive_windows(addresses, peer, request, stop, status))
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    Builder::new_current_thread().enable_all().build()
}

#[cfg(target_os = "macos")]
fn pin(identity: &Identity) -> SessionResult<TrustedPeer> {
    let certificate = identity.certificate_der();
    Ok(TrustedPeer::verify(certificate, fingerprint(certificate))?)
}

fn checked_text(arg: &OsStr) -> SessionResult<&str> {
    arg.to_str()
        .ok_or_else(|| "arguments must be valid Unicode".into())
}

pub(crate) fn parse_address(arg: &OsStr) -> SessionResult<SocketAddr> {
    let address: SocketAddr = checked_text(arg)?.parse()?;
    if !is_local_route(address.ip()) || address.port() == 0 {
        return Err("use a private, link-local, or loopback IP and a nonzero port".into());
    }
    Ok(address)
}

fn parse_request(args: &[OsString]) -> SessionResult<Request> {
    let (kind, mode) = match args {
        [kind] => (kind, DEFAULT_MODE),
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use display_protocol::{Control, RejectReason, read_control, write_control};
    use std::{sync::Arc, time::Duration};
    use tokio::time::timeout;

    #[cfg(debug_assertions)]
    #[test]
    fn lan_trial_excludes_usb_link_local_even_if_it_arrives_first() {
        let usb = ([169, 254, 4, 5], 43).into();
        assert!(trial_route(usb, false));
        assert!(!trial_route(usb, true));
        assert!(trial_route(([192, 168, 5, 9], 45).into(), true));
        assert!(!trial_route(([127, 0, 0, 1], 45).into(), true));
        for lan in [false, true] {
            assert!(!trial_route(([8, 8, 8, 8], 45).into(), lan));
            assert!(!trial_route(([10, 1, 2, 3], 0).into(), lan));
        }
    }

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

async fn finish_control(
    stream: &mut display_transport::SendStream,
    final_message: &display_protocol::Control,
) -> SessionResult {
    use display_protocol::write_control;
    use display_receiver::statistics::CONTROL_TIMEOUT;
    use tokio::time::timeout;
    timeout(CONTROL_TIMEOUT, write_control(stream, final_message)).await??;
    stream.finish()?;
    let _ = timeout(CONTROL_TIMEOUT, stream.stopped()).await;
    Ok(())
}
