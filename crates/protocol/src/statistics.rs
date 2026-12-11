//! Numeric, bounded telemetry sampled independently by each session endpoint.
//! Durations are local measurements. No machine clocks or identifying strings
//! are exchanged.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStatistics {
    pub host: Option<HostStatistics>,
    pub receiver: Option<ReceiverStatistics>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostStatistics {
    pub elapsed_secs: u64,
    pub capture_millifps: Option<u32>,
    pub encoder_input_millifps: Option<u32>,
    pub encoder_output_millifps: Option<u32>,
    pub transmitted_millifps: u32,
    /// Mean positive callback-minus-display offset among encoded frames pulled by the host.
    /// Ahead-of-callback, equal, and unavailable timestamps are excluded.
    pub capture_delivery_us: Option<u32>,
    pub encode_us: Option<u32>,
    pub send_write_us: Option<u32>,
    /// Pending VideoToolbox submissions when sampled.
    pub encoder_queue_depth: Option<u32>,
    /// Complete encoded samples waiting to be written to QUIC.
    pub transport_queue_depth: Option<u32>,
    /// Drops are cumulative for the native capture session.
    pub capture_dropped: Option<u64>,
    pub encoder_dropped: Option<u64>,
    pub encoded_queue_dropped: Option<u64>,
    pub transport_dropped: Option<u64>,
    pub video_bps: u64,
    pub hardware_encoder: Option<bool>,
    /// Process CPU utilization where one logical core at full use is 100,000.
    pub cpu_one_core_millipercent: Option<u32>,
    pub resident_bytes: Option<u64>,
    pub path: PathStatistics,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Presentation {
    /// DXGI accepted a present. This excludes physical scan-out.
    DxgiAccepted,
    /// The receiver submitted the frame to its renderer. This excludes physical scan-out.
    SceneSubmitted,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiverStatistics {
    pub elapsed_secs: u64,
    pub presentation: Presentation,
    pub presented_millifps: u32,
    /// Lower bound from consecutive DXGI display updates where supported.
    pub observed_dxgi_millifps: Option<u32>,
    pub received_millifps: u32,
    pub decoder_input_millifps: Option<u32>,
    pub decoded_millifps: u32,
    pub decode_us: Option<u32>,
    pub render_submit_us: Option<u32>,
    pub decode_to_scene_us: Option<u32>,
    pub decoder_queue_high_water: Option<u32>,
    /// Paint/present drops during the reporting interval.
    pub dropped: u64,
    pub video_bps: u64,
    pub rtt_us: u32,
    pub hardware_decoder: Option<bool>,
    /// Process CPU utilization where one logical core at full use is 100,000.
    pub cpu_one_core_millipercent: Option<u32>,
    pub resident_bytes: Option<u64>,
    pub path: PathStatistics,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PathStatistics {
    pub rtt_us: u32,
    /// Difference between smoothed RTT samples. This is not packet jitter.
    pub rtt_sample_delta_us: u32,
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub congestion_events: u64,
    pub congestion_window_bytes: u64,
}

impl SessionStatistics {
    pub fn summary(&self) -> Option<String> {
        if let Some(receiver) = self.receiver {
            let label = match receiver.presentation {
                Presentation::DxgiAccepted => "DXGI present",
                Presentation::SceneSubmitted => "Scene",
            };
            Some(format!(
                "{:.1} FPS {label} · {:.1} Mbps · {:.0} ms RTT",
                f64::from(receiver.presented_millifps) / 1e3,
                receiver.video_bps as f64 / 1e6,
                f64::from(receiver.rtt_us) / 1e3,
            ))
        } else {
            self.host.map(|host| {
                format!(
                    "{:.1} FPS sent · {:.1} Mbps · {:.0} ms RTT",
                    f64::from(host.transmitted_millifps) / 1e3,
                    host.video_bps as f64 / 1e6,
                    f64::from(host.path.rtt_us) / 1e3,
                )
            })
        }
    }
}
