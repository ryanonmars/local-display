#[path = "phone-network-bench/runner.rs"]
mod runner;
use display_transport::media_probe::ProbeResult;
use runner::run;
use std::path::Path;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ProbeResult {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [dir, addr, suite] = args.as_slice() else {
        return Err(
            "usage: phone-network-bench RUN_DIR MAC_WIFI_IP:PORT rates|bursts|cursor".into(),
        );
    };
    run(Path::new(dir), addr.parse()?, false, suite).await
}
