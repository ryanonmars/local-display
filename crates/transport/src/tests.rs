use super::*;
use display_protocol::{Control, read_control, write_control};

mod recovery;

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
async fn negotiates_session_statistics_with_legacy_fallback_in_each_direction() {
    let host = Identity::generate().unwrap();
    let receiver = Identity::generate().unwrap();
    let legacy = |local: &Identity, peer: &Identity| {
        let certificate = peer.certificate_der();
        PairedEndpoint::bind_protocol(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            local,
            &TrustedPeer::verify(certificate, fingerprint(certificate)).unwrap(),
            ALPN,
        )
        .unwrap()
    };
    for (server, client, negotiated) in [
        (endpoint(&host, &receiver), endpoint(&receiver, &host), true),
        (legacy(&host, &receiver), endpoint(&receiver, &host), false),
        (endpoint(&host, &receiver), legacy(&receiver, &host), false),
    ] {
        let (server_conn, client_conn) = tokio::join!(
            server.accept(),
            client.connect(server.local_addr().unwrap())
        );
        assert_eq!(
            server_conn.unwrap().supports_session_statistics(),
            negotiated
        );
        assert_eq!(
            client_conn.unwrap().supports_session_statistics(),
            negotiated
        );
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
#[tokio::test]
async fn interactive_pairing_requires_both_confirmations_and_returns_exact_pins() {
    use crate::pairing::{IncomingPairing, connect};
    use tokio::net::TcpListener;

    for accept in [false, true] {
        let alice = Identity::generate().unwrap();
        let bob = Identity::generate().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (outgoing, incoming) = tokio::join!(connect([address], &alice, "Alice", None), async {
            let (stream, _) = listener.accept().await.unwrap();
            let request = IncomingPairing::read(stream).await.unwrap();
            assert_eq!(request.name(), "Alice");
            request.accept(&bob, "Bob").await
        });
        let outgoing = outgoing.unwrap();
        let incoming = incoming.unwrap();
        assert_eq!(outgoing.name(), "Bob");
        assert_eq!(outgoing.code(), incoming.code());
        assert_eq!(outgoing.code().len(), 8);
        let (left, right) = tokio::join!(outgoing.confirm(true), incoming.confirm(accept));
        if accept {
            assert_eq!(left.unwrap().certificate_der(), bob.certificate_der());
            assert_eq!(right.unwrap().certificate_der(), alice.certificate_der());
        } else {
            assert!(left.is_err());
            assert!(right.is_err());
        }
    }
}

#[tokio::test]
async fn normal_streaming_connection_keeps_datagrams_disabled() {
    let host = Identity::generate().unwrap();
    let receiver = Identity::generate().unwrap();
    let tx = endpoint(&host, &receiver);
    let rx = endpoint(&receiver, &host);
    let (server, client) =
        tokio::try_join!(tx.accept(), rx.connect(tx.local_addr().unwrap())).unwrap();
    assert!(server.0.max_datagram_size().is_none());
    assert!(client.0.max_datagram_size().is_none());
}

fn with_cursor(local: &Identity, peer: &Identity) -> PairedEndpoint {
    let certificate = peer.certificate_der();
    PairedEndpoint::bind_cursor_capable(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        local,
        &TrustedPeer::verify(certificate, fingerprint(certificate)).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn cursor_requires_bilateral_capability_and_preserves_statistics() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    for (server, client, expected) in [
        (with_cursor(&a, &b), with_cursor(&b, &a), true),
        (endpoint(&a, &b), with_cursor(&b, &a), false),
        (with_cursor(&a, &b), endpoint(&b, &a), false),
    ] {
        let (server, client) = tokio::join!(
            server.accept(),
            client.connect(server.local_addr().unwrap())
        );
        for peer in [server.unwrap(), client.unwrap()] {
            assert_eq!(peer.supports_cursor(), expected);
            assert!(peer.supports_session_statistics());
        }
    }
}

#[tokio::test]
async fn desktop_cursor_never_grants_input_or_decoder_receipts() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let pin = |identity: &Identity| {
        let cert = identity.certificate_der();
        TrustedPeer::verify(cert, fingerprint(cert)).unwrap()
    };
    for (host, cursor) in [
        (
            PairedEndpoint::bind_with_input(local, &a, &pin(&b), true, false).unwrap(),
            true,
        ),
        (
            PairedEndpoint::bind_with_input(local, &a, &pin(&b), false, false).unwrap(),
            true,
        ),
        (with_cursor(&a, &b), false),
        (endpoint(&a, &b), false),
    ] {
        let receiver = PairedEndpoint::bind_desktop_cursor(local, &b, &pin(&a)).unwrap();
        let (server, client) =
            tokio::try_join!(host.accept(), receiver.connect(host.local_addr().unwrap())).unwrap();
        for peer in [server, client] {
            assert_eq!(peer.supports_desktop_cursor(), cursor);
            assert_eq!(peer.supports_cursor(), cursor);
            assert!(peer.supports_session_statistics());
            assert!(!peer.supports_input());
            assert!(!peer.supports_receipts());
        }
    }
}

#[tokio::test]
async fn cursor_filters_reordered_positions_and_expires_a_lost_hide() {
    use cursor::{Event, Position, Shape};
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let server = with_cursor(&a, &b);
    let client = with_cursor(&b, &a);
    let (server, client) = tokio::join!(
        server.accept(),
        client.connect(server.local_addr().unwrap())
    );
    let (server, client) = (server.unwrap(), client.unwrap());
    let expected = Position {
        revision: 1,
        sequence: 4,
        visible: true,
        x: 123,
        y: 456,
    };
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::spawn(async move {
        let _ = cursor::receive(&client, |event| {
            let _ = events.send(event);
        })
        .await;
    });
    let mut stream = server.open_video().await.unwrap();
    let shape = Shape {
        revision: 1,
        width: 2,
        height: 3,
        geometry: [0.03, 0.04, 0.01, 0.02],
        rgba: vec![127; 24],
    };
    cursor::write_shape(&mut stream, &shape).await.unwrap();
    assert!(
        matches!(timeout(TIMEOUT,received.recv()).await.unwrap(),Some(Event::Shape(s)) if s==shape)
    );
    cursor::send_position(&server, expected).unwrap();
    assert!(
        matches!(timeout(TIMEOUT,received.recv()).await.unwrap(),Some(Event::Position(p)) if p==expected)
    );
    cursor::send_position(
        &server,
        Position {
            sequence: 2,
            x: 300,
            ..expected
        },
    )
    .unwrap();
    let hidden = Position {
        visible: false,
        ..expected
    };
    assert!(
        matches!(timeout(TIMEOUT,received.recv()).await.unwrap(),Some(Event::Position(p)) if p==hidden)
    );
    // A missing shape can't display an old glyph. Matching geometry on the
    // ordered stream can restore the leased latest location.
    let pending = Position {
        revision: 2,
        sequence: 5,
        ..expected
    };
    cursor::send_position(&server, pending).unwrap();
    assert!(
        matches!(timeout(TIMEOUT,received.recv()).await.unwrap(),Some(Event::Position(p)) if p.sequence==5 && !p.visible)
    );
    cursor::write_shape(
        &mut stream,
        &Shape {
            revision: 2,
            ..shape
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        timeout(TIMEOUT, received.recv()).await.unwrap(),
        Some(Event::Shape(_))
    ));
    assert!(
        matches!(timeout(TIMEOUT,received.recv()).await.unwrap(),Some(Event::Position(p)) if p==pending)
    );
    server.close();
    timeout(TIMEOUT, listener).await.unwrap().unwrap();
}

#[tokio::test]
async fn receipt_endpoint_falls_back_to_stats_only_or_base_in_either_role() {
    let newer = Identity::generate().unwrap();
    let older = Identity::generate().unwrap();
    let pin = |peer: &Identity| {
        let cert = peer.certificate_der();
        TrustedPeer::verify(cert, fingerprint(cert)).unwrap()
    };
    let bind = SocketAddr::from(([127, 0, 0, 1], 0));
    for statistics in [true, false] {
        for newer_hosts in [true, false] {
            let current =
                PairedEndpoint::bind_with_receipts(bind, &newer, &pin(&older), false).unwrap();
            let legacy = if statistics {
                endpoint(&older, &newer)
            } else {
                PairedEndpoint::bind_protocol(bind, &older, &pin(&newer), ALPN).unwrap()
            };
            let (host, receiver) = if newer_hosts {
                (current, legacy)
            } else {
                (legacy, current)
            };
            let (server, client) =
                tokio::join!(host.accept(), receiver.connect(host.local_addr().unwrap()));
            for peer in [server.unwrap(), client.unwrap()] {
                assert!(!peer.supports_receipts());
                assert!(!peer.supports_cursor());
                assert_eq!(peer.supports_session_statistics(), statistics);
            }
        }
    }
}

#[tokio::test]
async fn receipts_require_both_peers_and_preserve_older_media_sessions() {
    use feedback::{Outcome, Sequence};
    let host = Identity::generate().unwrap();
    let receiver = Identity::generate().unwrap();
    let bind = |own: &Identity, peer: &Identity, enable| {
        let cert = peer.certificate_der();
        PairedEndpoint::bind_media(
            ([127, 0, 0, 1], 0).into(),
            own,
            &TrustedPeer::verify(cert, fingerprint(cert)).unwrap(),
            true,
            enable,
        )
        .unwrap()
    };
    for (h, r) in [(true, false), (false, true), (true, true)] {
        let a = bind(&host, &receiver, h);
        let b = bind(&receiver, &host, r);
        let (server, client) = tokio::join!(a.accept(), b.connect(a.local_addr().unwrap()));
        let (server, client) = (server.unwrap(), client.unwrap());
        for peer in [&server, &client] {
            assert_eq!(peer.supports_receipts(), h && r);
            assert!(peer.supports_cursor() && peer.supports_session_statistics());
        }
        if h && r {
            let mut out = client.open_video().await.unwrap();
            let mut sending = Sequence::default();
            let cases = [
                Outcome::Decoded,
                Outcome::RequestSync,
                Outcome::WaitingForSync,
                Outcome::Decoded,
            ];
            for outcome in cases {
                sending.write(&mut out, outcome).await.unwrap();
            }
            let mut input = server.accept_video().await.unwrap();
            let mut reading = Sequence::default();
            for expected in cases {
                assert_eq!(reading.read(&mut input).await.unwrap(), expected);
            }
        }
    }
}
