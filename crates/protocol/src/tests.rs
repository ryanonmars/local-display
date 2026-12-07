use super::*;
use std::io::Cursor;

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
