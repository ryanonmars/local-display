use super::{Desktop, Pin, receiver::PeerSession};
use display_protocol::{DisplayMode, PathStatistics, Presentation, SessionKind, SessionStatistics};
use gpui::Context;
use std::fmt::Write;

impl Desktop {
    fn peer_report(&self, pin: Pin, cx: &Context<Self>) -> Option<String> {
        let PeerSession::Connected {
            kind,
            mode,
            statistics: Some(statistics),
            local_is_host,
        } = self.peer_session(pin, cx)?
        else {
            return None;
        };
        statistics.summary()?;
        Some(session_report(kind, mode, *statistics, local_is_host))
    }

    pub(super) fn copy_peer_report(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if let Some(report) = self.peer_report(pin, cx) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(report));
            self.notice = Some(("Session report copied.".into(), false));
            cx.notify();
        }
    }

    pub(super) fn record_latest_report(&mut self, cx: &Context<Self>) {
        if self.preview.is_none()
            && let Some(report) = self
                .destination
                .into_iter()
                .chain(self.trusted.keys().copied())
                .find_map(|pin| self.peer_report(pin, cx))
        {
            self.latest_report = Some(report);
        }
    }
}

pub(super) fn session_report(
    kind: SessionKind,
    mode: DisplayMode,
    statistics: SessionStatistics,
    local_is_host: bool,
) -> String {
    let mut report = format!(
        "Local Display {} session report\nLocal role: {}\nMode: {}\nConfigured display: {} × {} at {:.2} Hz\nConnection: Local network (QUIC)\nCodec: H.264\n",
        crate::local_diagnostics::version(),
        if local_is_host { "Host" } else { "Receiver" },
        if kind == SessionKind::Extend {
            "Extend"
        } else {
            "Mirror"
        },
        mode.width,
        mode.height,
        f64::from(mode.refresh_millihertz) / 1e3
    );
    if let Some(seconds) = statistics
        .host
        .map(|sample| sample.elapsed_secs)
        .or_else(|| statistics.receiver.map(|sample| sample.elapsed_secs))
    {
        let _ = writeln!(report, "Session duration: {seconds} s");
    }

    for (title, rows) in metric_groups(statistics) {
        let _ = writeln!(report, "\n{title}");
        for row in rows {
            let _ = writeln!(report, "{row}");
        }
    }
    report
}

pub(super) fn metric_groups(statistics: SessionStatistics) -> Vec<(&'static str, Vec<String>)> {
    let mut groups = Vec::new();
    if let Some(host) = statistics.host {
        let mut rows = Vec::new();
        fps(&mut rows, "Capture", host.capture_millifps);
        fps(&mut rows, "Encoder input", host.encoder_input_millifps);
        fps(&mut rows, "Encoder output", host.encoder_output_millifps);
        fps(&mut rows, "Transmitted", Some(host.transmitted_millifps));
        latency(&mut rows, "Capture delivery", host.capture_delivery_us);
        latency(&mut rows, "Encode", host.encode_us);
        latency(&mut rows, "QUIC frame write", host.send_write_us);
        count(&mut rows, "Encoder queue depth", host.encoder_queue_depth);
        count(
            &mut rows,
            "Transport queue depth",
            host.transport_queue_depth,
        );
        count(&mut rows, "Capture drops", host.capture_dropped);
        count(&mut rows, "Encoder drops", host.encoder_dropped);
        count(&mut rows, "Encoded queue drops", host.encoded_queue_dropped);
        count(&mut rows, "Transport drops", host.transport_dropped);
        hardware(&mut rows, "Encoder", host.hardware_encoder);
        resources(
            &mut rows,
            host.cpu_one_core_millipercent,
            host.resident_bytes,
        );
        groups.push(("Host", rows));
    }

    if let Some(receiver) = statistics.receiver {
        let mut rows = Vec::new();
        fps(&mut rows, "Received", Some(receiver.received_millifps));
        fps(&mut rows, "Decoder input", receiver.decoder_input_millifps);
        fps(&mut rows, "Decoder output", Some(receiver.decoded_millifps));
        fps(
            &mut rows,
            match receiver.presentation {
                Presentation::DxgiAccepted => "DXGI presents accepted",
                Presentation::SceneSubmitted => "Render submissions",
            },
            Some(receiver.presented_millifps),
        );
        fps(
            &mut rows,
            "Observed DXGI updates (minimum)",
            receiver.observed_dxgi_millifps,
        );
        latency(&mut rows, "Decode", receiver.decode_us);
        latency(&mut rows, "Render submission", receiver.render_submit_us);
        latency(&mut rows, "Decode to scene", receiver.decode_to_scene_us);
        count(
            &mut rows,
            "Decoder queue peak",
            receiver.decoder_queue_high_water,
        );
        count(
            &mut rows,
            "Presentation drops in sample",
            Some(receiver.dropped),
        );
        hardware(&mut rows, "Decoder", receiver.hardware_decoder);
        resources(
            &mut rows,
            receiver.cpu_one_core_millipercent,
            receiver.resident_bytes,
        );
        groups.push(("Receiver", rows));
    }

    for (label, path, bps) in statistics
        .host
        .map(|host| ("Host network", host.path, host.video_bps))
        .into_iter()
        .chain(
            statistics
                .receiver
                .map(|receiver| ("Receiver network", receiver.path, receiver.video_bps)),
        )
    {
        groups.push((label, network(path, bps)));
    }
    groups
}

fn fps(rows: &mut Vec<String>, label: &str, value: Option<u32>) {
    if let Some(value) = value {
        rows.push(format!("{label}: {:.1} FPS", f64::from(value) / 1e3));
    }
}

fn latency(rows: &mut Vec<String>, label: &str, value: Option<u32>) {
    if let Some(value) = value {
        rows.push(format!("{label}: {:.2} ms", f64::from(value) / 1e3));
    }
}

fn count(rows: &mut Vec<String>, label: &str, value: Option<impl std::fmt::Display>) {
    if let Some(value) = value {
        rows.push(format!("{label}: {value}"));
    }
}

fn hardware(rows: &mut Vec<String>, label: &str, value: Option<bool>) {
    if let Some(value) = value {
        rows.push(format!(
            "{label}: {}",
            if value { "Hardware" } else { "Software" }
        ));
    }
}

fn resources(rows: &mut Vec<String>, cpu_millipercent: Option<u32>, resident: Option<u64>) {
    if let Some(cpu) = cpu_millipercent {
        rows.push(format!(
            "Process CPU (one logical core = 100%): {:.1}%",
            f64::from(cpu) / 1e3
        ));
    }
    if let Some(resident) = resident {
        rows.push(format!(
            "Resident memory: {:.1} MiB",
            resident as f64 / 1_048_576.
        ));
    }
}

fn network(path: PathStatistics, bps: u64) -> Vec<String> {
    let mut rows = vec![format!("Video bitrate: {:.2} Mbps", bps as f64 / 1e6)];
    latency(&mut rows, "QUIC RTT", Some(path.rtt_us));
    latency(
        &mut rows,
        "Change in sampled RTT",
        Some(path.rtt_sample_delta_us),
    );
    count(&mut rows, "QUIC packets sent", Some(path.sent_packets));
    count(
        &mut rows,
        "QUIC packets declared lost",
        Some(path.lost_packets),
    );
    count(
        &mut rows,
        "QUIC congestion events",
        Some(path.congestion_events),
    );
    count(
        &mut rows,
        "QUIC congestion window (bytes)",
        Some(path.congestion_window_bytes),
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_omits_unsampled_measurements_but_keeps_measured_zero_counts() {
        let report = session_report(
            SessionKind::Extend,
            DisplayMode {
                width: 1280,
                height: 720,
                refresh_millihertz: 60_000,
            },
            SessionStatistics {
                host: Some(display_protocol::HostStatistics {
                    encoder_dropped: Some(0),
                    ..Default::default()
                }),
                receiver: None,
            },
            true,
        );
        assert!(report.contains("Encoder drops: 0"));
        assert!(!report.contains("Encode:"));
        assert!(!report.contains("Receiver\n"));
        assert!(!report.contains("end-to-end"));
    }
}
