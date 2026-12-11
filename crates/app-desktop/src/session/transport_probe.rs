//! Opt-in LAN diagnostic using the same pinned QUIC endpoints and media framing
//! as a display session. No capture, codecs or display windows are involved.

use super::{SessionResult, checked_text, parse_address, runtime};
use display_transport::{
    Identity, PairedEndpoint, TrustedPeer, fingerprint,
    media_probe::{FRAME_COUNT, frame_size, receive, send},
};
use std::{ffi::OsString, net::SocketAddr, time::Duration};
use tokio::time::timeout;

const TEST_TIMEOUT: Duration = Duration::from_secs(40);

pub(super) fn command(args: &[OsString]) -> SessionResult {
    match args {
        [action, rate] if action == "loopback" => {
            let size = frame_size(checked_text(rate)?.parse()?)?;
            runtime()?.block_on(async { timeout(TEST_TIMEOUT, loopback(size, FRAME_COUNT)).await })??;
        }
        [action, addr, label, rate] if action == "listen" => {
            let size = frame_size(checked_text(rate)?.parse()?)?;
            let address = parse_address(addr)?;
            let identity = display_pairing::load_identity()?;
            let peer = display_pairing::load_trusted_peer(checked_text(label)?)?;
            runtime()?.block_on(async {
                let endpoint = PairedEndpoint::bind(address, &identity, &peer)?;
                println!("Ready for trusted transport probe on {}", endpoint.local_addr()?);
                // Keep the diagnostic listener short lived, even if nobody connects.
                let connection = timeout(Duration::from_secs(60), async {
                    loop {
                        match endpoint.accept().await {
                            Err(display_transport::TransportError::Timeout(_)) => continue,
                            result => return result,
                        }
                    }
                }).await??;
                timeout(TEST_TIMEOUT, send(&connection, size, FRAME_COUNT)).await?
            })?;
        }
        [action, addr, label] if action == "receive" => {
            let address = parse_address(addr)?;
            let identity = display_pairing::load_identity()?;
            let peer = display_pairing::load_trusted_peer(checked_text(label)?)?;
            runtime()?.block_on(async {
                let bind: SocketAddr = if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse()?;
                let endpoint = PairedEndpoint::bind(bind, &identity, &peer)?;
                let connection = endpoint.connect(address).await?;
                timeout(TEST_TIMEOUT, receive(&connection)).await?
            })?;
        }
        _ => return Err(
            "usage: --bench-transport listen LOCAL_IP:PORT PAIRED_LABEL MBPS | receive HOST_IP:PORT PAIRED_LABEL | loopback MBPS".into()
        ),
    }
    Ok(())
}

fn probe_pin(identity: &Identity) -> SessionResult<TrustedPeer> {
    let der = identity.certificate_der();
    Ok(TrustedPeer::verify(der, fingerprint(der))?)
}

async fn loopback(size: usize, frames: u32) -> SessionResult {
    let mac = Identity::generate()?;
    let receiver = Identity::generate()?;
    let bind = "127.0.0.1:0".parse()?;
    let tx = PairedEndpoint::bind(bind, &mac, &probe_pin(&receiver)?)?;
    let rx = PairedEndpoint::bind(bind, &receiver, &probe_pin(&mac)?)?;
    let address = tx.local_addr()?;
    tokio::try_join!(
        async {
            let connection = tx.accept().await?;
            send(&connection, size, frames).await
        },
        async {
            let connection = rx.connect(address).await?;
            receive(&connection).await
        }
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transfers_and_acknowledges_ordered_frames_over_pinned_quic() {
        timeout(Duration::from_secs(8), loopback(2048, 4))
            .await
            .unwrap()
            .unwrap();
    }
}
