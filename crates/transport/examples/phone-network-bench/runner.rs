//! Development-only iPhone Wi-Fi transport experiment. See tests/performance/apple-network/run.sh.
//! Each process keeps a fresh private key in memory for the entire suite. Only its public
//! certificate crosses the paired development-device channel.
use display_transport::{
    Identity, PairedEndpoint, TrustedPeer, fingerprint, is_local_route,
    media_probe::{
        FRAME_COUNT, PayloadPattern, ProbeResult, frame_size, receive_pattern, send_pattern,
    },
};
use std::{fs, net::SocketAddr, path::Path, time::Duration};
use tokio::time::{sleep, timeout};

fn trials(suite: &str) -> ProbeResult<&'static [(u32, PayloadPattern)]> {
    use PayloadPattern::{Flat, LargeKeyframes as Burst};
    match suite {
        "rates" => Ok(&[
            (8, Flat),
            (24, Flat),
            (44, Flat),
            (44, Flat),
            (24, Flat),
            (8, Flat),
        ]),
        "cursor" => Ok(&[(44, PayloadPattern::LargeKeyframesWithCursorProbe); 2]),
        "bursts" => Ok(&[(44, Flat), (44, Burst), (44, Burst), (44, Flat)]),
        _ => Err("expected rates, bursts or cursor suite".into()),
    }
}

async fn wait_for_file(path: &Path) -> ProbeResult<Vec<u8>> {
    timeout(Duration::from_secs(150), async {
        loop {
            match fs::read(path) {
                Ok(bytes) => return Ok(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    sleep(Duration::from_millis(200)).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await?
}

pub(super) async fn run(
    dir: &Path,
    address: SocketAddr,
    receiver: bool,
    suite: &str,
) -> ProbeResult {
    if !is_local_route(address.ip()) || address.ip().is_loopback() || address.port() == 0 {
        return Err("expected a private Wi-Fi address and a port".into());
    }
    let identity = Identity::generate()?;
    let (local_file, peer_file) = if receiver {
        ("phone.der", "host.der")
    } else {
        ("host.der", "phone.der")
    };
    fs::write(dir.join("local.tmp"), identity.certificate_der())?;
    fs::rename(dir.join("local.tmp"), dir.join(local_file))?;
    let public_peer = wait_for_file(&dir.join(peer_file)).await?;
    let pin = TrustedPeer::verify(&public_peer, fingerprint(&public_peer))?;
    let bind = if receiver {
        "0.0.0.0:0".parse()?
    } else {
        address
    };
    let endpoint = if suite == "cursor" {
        PairedEndpoint::bind_cursor_benchmark(bind, &identity, &pin)?
    } else {
        PairedEndpoint::bind(bind, &identity, &pin)?
    };
    if receiver {
        wait_for_file(&dir.join("ready")).await?;
    } else {
        fs::write(dir.join("ready"), b"ready")?;
    }
    let trials = trials(suite)?;
    for (trial, &(rate, pattern)) in trials.iter().enumerate() {
        println!(
            "Trial {} of {} · {rate} Mbps · {pattern:?}",
            trial + 1,
            trials.len()
        );
        if receiver {
            // Trigger native local network authorization. Only initial availability can
            // be retried; never silently replace failed measurements during a trial.
            let connection = timeout(Duration::from_secs(100), async {
                loop {
                    match endpoint.connect(address).await {
                        Ok(connection) => return Ok(connection),
                        Err(display_transport::TransportError::Timeout(_)) if trial == 0 => {
                            sleep(Duration::from_secs(1)).await;
                        }
                        Err(error) => return Err(error),
                    }
                }
            })
            .await??;
            timeout(
                Duration::from_secs(40),
                receive_pattern(&connection, pattern),
            )
            .await??;
            timeout(Duration::from_secs(8), connection.closed()).await?;
        } else {
            let connection = timeout(Duration::from_secs(120), async {
                loop {
                    match endpoint.accept().await {
                        Err(display_transport::TransportError::Timeout(_)) => continue,
                        result => return result,
                    }
                }
            })
            .await??;
            println!(
                "Authenticated benchmark peer {}",
                connection.benchmark_peer_address()
            );
            timeout(
                Duration::from_secs(40),
                send_pattern(&connection, frame_size(rate)?, FRAME_COUNT, pattern),
            )
            .await??;
            connection.close();
        }
    }
    timeout(Duration::from_secs(8), endpoint.wait_probe_idle()).await?;
    Ok(())
}
