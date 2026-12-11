use super::SessionResult;
use display_platform_macos::{cursor as native, stream::main_display_id};
use display_transport::{
    Identity, PairedEndpoint, PeerConnection, SendStream, TrustedPeer,
    cursor::{self, Position, Shape},
};
use std::{
    cell::Cell,
    net::SocketAddr,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

pub(super) fn endpoint(
    address: SocketAddr,
    identity: &Identity,
    trusted: &TrustedPeer,
) -> SessionResult<PairedEndpoint> {
    let bind = if std::env::var("LOCAL_DISPLAY_INDEPENDENT_CURSOR").as_deref() == Ok("1") {
        PairedEndpoint::bind_cursor_capable
    } else {
        PairedEndpoint::bind
    };
    Ok(bind(address, identity, trusted)?)
}

async fn sample_shape(display: u32, require_inside: bool) -> Option<native::Image> {
    let rx = native::request_shape(display, require_inside);
    loop {
        match rx.try_recv() {
            Ok(snapshot) => return snapshot,
            Err(TryRecvError::Disconnected) => return None,
            Err(TryRecvError::Empty) => sleep(Duration::from_millis(4)).await,
        }
    }
}

/// CLI hosts can lack a running AppKit main queue. Check for an actual
/// system image before removing the embedded cursor.
pub(super) async fn available() -> bool {
    timeout(
        Duration::from_millis(300),
        sample_shape(main_display_id(), false),
    )
    .await
    .ok()
    .flatten()
    .is_some()
}

pub(super) async fn send(
    peer: &PeerConnection,
    display: u32,
    stream: Option<&mut SendStream>,
) -> SessionResult {
    let Some(stream) = stream else {
        return std::future::pending().await;
    };
    let revision = Cell::new(0_u32);
    let entry = Cell::new(0_u64);
    let shape_entry = Cell::new(None);
    let inside = Cell::new(false);
    let positions = async {
        let mut ticks = interval(Duration::from_millis(8));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last = None;
        let mut sent_at = Instant::now();
        let mut sequence = 0;
        let mut visible_moves = 0_u64;
        loop {
            ticks.tick().await;
            let location = native::location(display);
            if location.is_some() && !inside.get() {
                entry.set(entry.get() + 1);
            }
            inside.set(location.is_some());
            let visible = location.is_some() && shape_entry.get() == Some(entry.get());
            let (x, y) = location.unwrap_or_default();
            let state = (revision.get(), visible, x, y);
            if last != Some(state) || (visible && sent_at.elapsed() >= cursor::HEARTBEAT) {
                sequence += 1;
                if let Err(error) = cursor::send_position(
                    peer,
                    Position {
                        sequence,
                        revision: state.0,
                        visible,
                        x,
                        y,
                    },
                ) {
                    return Err(error.into());
                }
                if visible && last != Some(state) {
                    visible_moves += 1;
                    tracing::trace!(
                        sequence,
                        enqueued_ns = display_platform_macos::stream::monotonic_ns(),
                        "host enqueued changed cursor"
                    );
                }
                if last.is_none_or(|previous: (u32, bool, u16, u16)| previous.1 != visible) {
                    tracing::debug!(
                        visible,
                        sequence,
                        visible_moves,
                        "host cursor visibility changed"
                    );
                }
                last = Some(state);
                sent_at = Instant::now();
            }
        }
    };
    let shapes = async {
        let mut previous = None;
        let mut ticks = interval(Duration::from_millis(40));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            if !inside.get() {
                continue;
            }
            let generation = entry.get();
            let Some(image) = sample_shape(display, true).await else {
                shape_entry.set(None);
                continue;
            };
            if !inside.get() || entry.get() != generation {
                continue;
            }
            if previous.as_ref() != Some(&image) {
                let next = revision
                    .get()
                    .checked_add(1)
                    .ok_or("cursor revision overflow")?;
                let shape = Shape {
                    revision: next,
                    width: image.width,
                    height: image.height,
                    geometry: image.geometry,
                    rgba: image.rgba,
                };
                if !shape.valid() {
                    shape_entry.set(None);
                    continue;
                }
                if let Err(error) = cursor::write_shape(stream, &shape).await {
                    return Err(error.into());
                }
                previous = Some(native::Image {
                    width: shape.width,
                    height: shape.height,
                    geometry: shape.geometry,
                    rgba: shape.rgba,
                });
                revision.set(next);
            }
            shape_entry.set(Some(generation));
        }
    };
    tokio::select! {result=positions=>result, result=shapes=>result}
}
