use super::*;
use display_protocol::{Control, read_control, write_control};

fn endpoint(local: &Identity, peer: &Identity) -> PairedEndpoint {
    let cert = peer.certificate_der();
    PairedEndpoint::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        local,
        &TrustedPeer::verify(cert, fingerprint(cert)).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn exchanges_control_in_both_directions_and_reconnects() {
    let host_identity = Identity::generate().unwrap();
    let receiver_identity = Identity::generate().unwrap();
    let host = endpoint(&host_identity, &receiver_identity);
    let receiver = endpoint(&receiver_identity, &host_identity);
    let host_addr = host.local_addr().unwrap();

    for _ in 0..2 {
        let (server, client) = tokio::join!(host.accept(), receiver.connect(host_addr));
        let (server, client) = (server.unwrap(), client.unwrap());
        let (mut send, mut recv) = client.open_control().await.unwrap();
        write_control(&mut send, &Control::QueryCapabilities {})
            .await
            .unwrap();

        let (mut reply, mut query) = server.accept_control().await.unwrap();
        assert_eq!(
            read_control(&mut query).await.unwrap(),
            Control::QueryCapabilities {}
        );
        write_control(&mut reply, &Control::Stopped {})
            .await
            .unwrap();
        assert_eq!(read_control(&mut recv).await.unwrap(), Control::Stopped {});
        client.close();
        assert!(matches!(
            server.accept_control().await,
            Err(TransportError::Handshake(_))
        ));
    }
}

#[tokio::test]
async fn rejects_unpaired_client_and_wrong_server() {
    let host = Identity::generate().unwrap();
    let paired = Identity::generate().unwrap();
    let unknown = Identity::generate().unwrap();
    let host_endpoint = endpoint(&host, &paired);
    let address = host_endpoint.local_addr().unwrap();

    for client in [endpoint(&unknown, &host), endpoint(&paired, &unknown)] {
        let (server_result, _) = tokio::join!(host_endpoint.accept(), client.connect(address));
        assert!(matches!(server_result, Err(TransportError::Handshake(_))));
    }
}

#[test]
fn requires_exact_confirmed_fingerprint() {
    let intended = Identity::generate().unwrap();
    let impostor = Identity::generate().unwrap();
    assert!(matches!(
        TrustedPeer::verify(
            impostor.certificate_der(),
            fingerprint(intended.certificate_der())
        ),
        Err(TransportError::FingerprintMismatch)
    ));
}

#[tokio::test]
async fn transmits_bounded_video_on_a_separate_authenticated_stream() {
    use crate::video::{MAX_FRAME_BYTES, VideoFrame, read_frame, write_frame};

    let host_identity = Identity::generate().unwrap();
    let receiver_identity = Identity::generate().unwrap();
    let host = endpoint(&host_identity, &receiver_identity);
    let receiver = endpoint(&receiver_identity, &host_identity);
    let (host, receiver) =
        tokio::join!(host.accept(), receiver.connect(host.local_addr().unwrap()));
    let (host, receiver) = (host.unwrap(), receiver.unwrap());
    let mut sender = host.open_video().await.unwrap();
    let frame = VideoFrame {
        keyframe: true,
        captured_ns: 42,
        capture_delay_ns: 17,
        encode_ns: 21,
        bytes: vec![0x5a; MAX_FRAME_BYTES],
    };

    let (sent, received) = tokio::join!(write_frame(&mut sender, &frame), async {
        let mut stream = receiver.accept_video().await.unwrap();
        read_frame(&mut stream).await
    });
    sent.unwrap();
    assert_eq!(received.unwrap(), frame);
}

#[test]
fn local_route_filter_accepts_local_and_mapped_addresses() {
    for address in [
        "127.0.0.1",
        "192.168.1.3",
        "169.254.1.2",
        "::1",
        "::ffff:10.2.3.4",
        "fd00::1234",
        "fe80::1",
    ] {
        assert!(is_local_route(address.parse().unwrap()), "{address}");
    }
    for address in ["0.0.0.0", "8.8.8.8", "::", "2001:4860::1"] {
        assert!(!is_local_route(address.parse().unwrap()), "{address}");
    }
}
