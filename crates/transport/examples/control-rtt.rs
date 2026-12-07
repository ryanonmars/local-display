//! Measures authenticated control-message round trips on IPv4 loopback.

use display_protocol::{Control, read_control, write_control};
use display_transport::{Identity, PairedEndpoint, TrustedPeer, fingerprint};
use std::{
    error::Error,
    net::SocketAddr,
    time::{Duration, Instant},
};

const WARMUP: usize = 50;
const SAMPLES: usize = 500;

fn endpoint(local: &Identity, peer: &Identity) -> Result<PairedEndpoint, Box<dyn Error>> {
    let cert = peer.certificate_der();
    let peer = TrustedPeer::verify(cert, fingerprint(cert))?;
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    Ok(PairedEndpoint::bind(loopback, local, &peer)?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let left_identity = Identity::generate()?;
    let right_identity = Identity::generate()?;
    let left = endpoint(&left_identity, &right_identity)?;
    let right = endpoint(&right_identity, &left_identity)?;
    let (server, client) = tokio::try_join!(left.accept(), right.connect(left.local_addr()?))?;
    let query = Control::QueryCapabilities {};

    let echo = async {
        let (mut send, mut receive) = server.accept_control().await?;
        for _ in 0..WARMUP + SAMPLES {
            let request = read_control(&mut receive).await?;
            write_control(&mut send, &request).await?;
        }
        Ok::<(), Box<dyn Error>>(())
    };
    let measure = async {
        let (mut send, mut receive) = client.open_control().await?;
        let mut durations = Vec::with_capacity(SAMPLES);
        for index in 0..WARMUP + SAMPLES {
            let start = Instant::now();
            write_control(&mut send, &query).await?;
            if read_control(&mut receive).await? != query {
                return Err("control reply did not match the request".into());
            }
            if index >= WARMUP {
                durations.push(start.elapsed());
            }
        }
        Ok::<Vec<Duration>, Box<dyn Error>>(durations)
    };
    let (_, mut durations) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(echo, measure)
    })
    .await??;
    durations.sort_unstable();
    println!("IPv4 loopback, {SAMPLES} control round trips after {WARMUP} warmup:");
    for percentile in [50, 95, 99] {
        let index = (SAMPLES * percentile).div_ceil(100) - 1;
        println!(
            "p{percentile}: {:.3} ms",
            durations[index].as_secs_f64() * 1000.
        );
    }
    Ok(())
}
