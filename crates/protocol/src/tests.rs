use super::*;
use std::io::Cursor;

#[test]
fn tablet_modes_are_restricted_to_ipad_extension_offers() {
    for (width, height) in [(1600, 1200), (2048, 1536), (2732, 2048)] {
        for refresh_millihertz in [30_000, 60_000] {
            let mode = DisplayMode {
                width,
                height,
                refresh_millihertz,
            };
            mode.validate().unwrap();
            assert!(mode.supported_mobile_offer(true, SessionKind::Extend));
            assert!(!mode.supported_mobile_offer(false, SessionKind::Extend));
            assert!(!mode.supported_mobile_offer(true, SessionKind::Mirror));
            let unsupported = DisplayMode {
                refresh_millihertz: 50_000,
                ..mode
            };
            assert!(!unsupported.supported_mobile_offer(true, SessionKind::Extend));
        }
    }
}

const VALID: &[u8] = br#"{"version":1,"message":{"type":"start","kind":"extend","mode":{"width":1920,"height":1080,"refresh_millihertz":60000},"codec":"h264"}}"#;

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut bytes = (payload.len() as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(payload);
    bytes
}

#[tokio::test]
async fn v1_golden_start_round_trip() {
    let message = Control::Start {
        kind: SessionKind::Extend,
        mode: DisplayMode {
            width: 1920,
            height: 1080,
            refresh_millihertz: 60_000,
        },
        codec: Codec::H264,
    };
    let mut bytes = Vec::new();
    write_control(&mut bytes, &message).await.unwrap();
    assert_eq!(bytes, framed(VALID));
    assert_eq!(
        read_control(&mut Cursor::new(bytes)).await.unwrap(),
        message
    );
}

#[tokio::test]
async fn rejects_length_before_payload_read() {
    for length in [0, (MAX_CONTROL_BYTES + 1) as u32, u32::MAX] {
        let result = read_control(&mut Cursor::new(length.to_be_bytes())).await;
        assert!(matches!(result, Err(ProtocolError::Length(size)) if size == length as usize));
    }
}

#[tokio::test]
async fn rejects_future_version_before_decoding_unknown_type() {
    let input = framed(br#"{"version":2,"message":{"type":"next_version_only"}}"#);
    assert!(matches!(
        read_control(&mut Cursor::new(input)).await,
        Err(ProtocolError::Version(2))
    ));
}

#[tokio::test]
async fn rejects_invalid_mode_and_unsupported_codec() {
    let invalid = Control::Start {
        kind: SessionKind::Mirror,
        mode: DisplayMode {
            width: 1920,
            height: 1080,
            refresh_millihertz: 0,
        },
        codec: Codec::H264,
    };
    assert!(matches!(
        write_control(&mut Vec::new(), &invalid).await,
        Err(ProtocolError::Mode(_))
    ));
    let unknown = String::from_utf8(VALID.to_vec())
        .unwrap()
        .replace("h264", "unknown");
    assert!(matches!(
        read_control(&mut Cursor::new(framed(unknown.as_bytes()))).await,
        Err(ProtocolError::Json(_))
    ));
    let invalid_mode = String::from_utf8(VALID.to_vec())
        .unwrap()
        .replace("1920", "1921");
    assert!(matches!(
        read_control(&mut Cursor::new(framed(invalid_mode.as_bytes()))).await,
        Err(ProtocolError::Mode(_))
    ));
}

#[tokio::test]
async fn rejects_truncated_and_malformed_messages() {
    assert!(matches!(
        read_control(&mut Cursor::new(&framed(VALID)[..12])).await,
        Err(ProtocolError::Io(_))
    ));
    assert!(matches!(
        read_control(&mut Cursor::new(framed(b"{bad payload}"))).await,
        Err(ProtocolError::Json(_))
    ));
}

#[tokio::test]
async fn rejects_spurious_fields_on_empty_control_messages() {
    for kind in ["query_capabilities", "request_keyframe", "stop", "stopped"] {
        let input = format!(r#"{{"version":1,"message":{{"type":"{kind}","extra":0}}}}"#);
        assert!(matches!(
            read_control(&mut Cursor::new(framed(input.as_bytes()))).await,
            Err(ProtocolError::Json(_))
        ));
    }
}

#[tokio::test]
async fn session_statistics_round_trip_nullable_measurements_and_presentation_kind() {
    let path = PathStatistics {
        rtt_us: 8100,
        lost_packets: 3,
        ..PathStatistics::default()
    };
    let host = Control::HostStatistics {
        statistics: HostStatistics {
            capture_millifps: Some(59_950),
            transmitted_millifps: 57_800,
            encode_us: Some(4900),
            path,
            ..HostStatistics::default()
        },
    };
    let receiver = Control::ReceiverStatistics {
        statistics: ReceiverStatistics {
            elapsed_secs: 5,
            presentation: Presentation::DxgiAccepted,
            observed_dxgi_millifps: None,
            presented_millifps: 26_100,
            received_millifps: 28_300,
            decoder_input_millifps: Some(28_300),
            decoded_millifps: 27_700,
            decode_us: Some(323_100),
            render_submit_us: None,
            decode_to_scene_us: None,
            decoder_queue_high_water: None,
            dropped: 8,
            video_bps: 12_100_000,
            rtt_us: path.rtt_us,
            hardware_decoder: Some(true),
            cpu_one_core_millipercent: None,
            resident_bytes: None,
            path,
        },
    };
    let mut wire = Vec::new();
    write_control(&mut wire, &host).await.unwrap();
    write_control(&mut wire, &receiver).await.unwrap();
    let mut stream = Cursor::new(wire);
    assert_eq!(read_control(&mut stream).await.unwrap(), host);
    assert_eq!(read_control(&mut stream).await.unwrap(), receiver);

    let mut raw = serde_json::to_value(Outgoing {
        version: VERSION,
        message: &host,
    })
    .unwrap();
    raw["message"]["statistics"]["unknown"] = serde_json::json!(0);
    let wire = framed(&serde_json::to_vec(&raw).unwrap());
    assert!(matches!(
        read_control(&mut Cursor::new(wire)).await,
        Err(ProtocolError::Json(_))
    ));
}
