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
        if cfg!(debug_assertions)
            && std::env::var("LOCAL_DISPLAY_TRIAL_RECEIPTS").as_deref() == Ok("1")
        {
            return Ok(PairedEndpoint::bind_with_receipts(
                address, identity, trusted, false,
            )?);
        }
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

/// A missing exit datagram would leave the last position visible until the
/// receiver's lease expired. Repeat only while still hidden, on two further
/// sample ticks. Each send gets a fresh sequence number.
#[derive(Default)]
struct HideRetries {
    was_visible: bool,
    remaining: u8,
}

impl HideRetries {
    fn sample(&mut self, visible: bool) -> bool {
        let retry = !visible && self.remaining > 0;
        if visible {
            self.remaining = 0;
        } else if self.was_visible {
            self.remaining = 2;
        } else if retry {
            self.remaining -= 1;
        }
        self.was_visible = visible;
        retry
    }
}

// Cursor v1 uses fractions of the whole image. Mirror may have padding
// inside that image, in addition to the receiver's outer letterboxing.
#[derive(Clone, Copy)]
struct CursorRect([f32; 4]);

impl CursorRect {
    const FULL: Self = Self([0., 0., 1., 1.]);

    fn position(self, (x, y): (u16, u16)) -> (u16, u16) {
        let [left, top, w, h] = self.0;
        let axis = |start: f32, span: f32, value: u16| {
            (start * f32::from(u16::MAX) + span * f32::from(value)).round() as u16
        };
        (axis(left, w, x), axis(top, h, y))
    }

    fn geometry(self, [width, height, x, y]: [f32; 4]) -> [f32; 4] {
        let [_, _, w, h] = self.0;
        [width * w, height * h, x * w, y * h]
    }
}

pub(super) async fn send(
    peer: &PeerConnection,
    display: u32,
    stream: Option<&mut SendStream>,
    mirror: Option<display_protocol::DisplayMode>,
) -> SessionResult {
    let Some(stream) = stream else {
        return std::future::pending().await;
    };
    let rect = Cell::new(CursorRect::FULL);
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
        let mut hide_retries = HideRetries::default();
        loop {
            let _deadline = ticks.tick().await;
            #[cfg(debug_assertions)]
            let timer_late = _deadline.elapsed();
            #[cfg(debug_assertions)]
            let poll = Instant::now();
            let location = native::location(display);
            // This synchronous query shares a task with video writes.
            // Record timing only. No cursor coordinates or image data.
            #[cfg(debug_assertions)]
            {
                let duration = poll.elapsed();
                if duration.max(timer_late) >= Duration::from_millis(8) {
                    tracing::trace!(
                        target: "display_desktop::session::host",
                        timer_late_us = timer_late.as_micros() as u64,
                        location_us = duration.as_micros() as u64,
                        "host slow cursor tick"
                    );
                }
            }
            if location.is_some() && !inside.get() {
                entry.set(entry.get() + 1);
            }
            inside.set(location.is_some());
            let visible = location.is_some() && shape_entry.get() == Some(entry.get());
            let (x, y) = rect.get().position(location.unwrap_or_default());
            let state = (revision.get(), visible, x, y);
            if hide_retries.sample(visible)
                || last != Some(state)
                || (visible && sent_at.elapsed() >= cursor::HEARTBEAT)
            {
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
            let Some(mut image) = sample_shape(display, true).await else {
                shape_entry.set(None);
                continue;
            };
            if !inside.get() || entry.get() != generation {
                continue;
            }
            if let Some(mode) = mirror {
                let Some(content) = display_platform_macos::input::content_rect(
                    display,
                    mode.width.into(),
                    mode.height.into(),
                ) else {
                    shape_entry.set(None);
                    continue;
                };
                rect.set(CursorRect(content));
                image.geometry = rect.get().geometry(image.geometry);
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

#[cfg(test)]
mod tests {
    use super::{CursorRect, HideRetries};

    #[test]
    fn mirror_padding_aligns_position_shape_and_hotspot() {
        let rect = CursorRect([0.125, 0., 0.75, 1.]);
        assert_eq!(rect.position((0, 0)), (8192, 0));
        assert_eq!(rect.position((65535, 65535)), (57343, 65535));
        assert_eq!(
            rect.geometry([0.25, 0.25, 0.125, 0.125]),
            [0.1875, 0.25, 0.09375, 0.125]
        );
        assert_eq!(CursorRect::FULL.position((33, 65000)), (33, 65000));
    }

    #[test]
    fn exit_retries_are_bounded_and_cancelled_by_reentry() {
        let mut retries = HideRetries::default();
        let ticks = [
            false, true, false, false, false, false, true, false, true, true,
        ];
        assert_eq!(
            ticks.map(|visible| retries.sample(visible)),
            [
                false, false, false, true, true, false, false, false, false, false
            ]
        );
    }
}
