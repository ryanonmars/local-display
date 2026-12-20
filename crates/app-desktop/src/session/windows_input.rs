//! Created only for a verified extension. The transport checks the watch grant
//! before each event and drops the worker before its display lease is released.
use display_platform_windows::{
    input::{Pointer, Position},
    topology,
};
use display_protocol::input::{Event, Position as Wire};
use display_transport::{
    PeerConnection,
    input::{Target, Worker},
};
use tokio::sync::watch;

pub(super) fn start(
    peer: &PeerConnection,
    serial: u32,
    monitor: isize,
    label: String,
    pin: [u8; 32],
    enabled: watch::Receiver<bool>,
) -> Option<Worker> {
    Worker::host(peer, enabled, move || WindowsTarget {
        serial,
        monitor,
        label,
        pin,
        pointer: Pointer::new(serial, monitor),
    })
}

struct WindowsTarget {
    serial: u32,
    monitor: isize,
    label: String,
    pin: [u8; 32],
    pointer: Pointer,
}

fn position(p: Wire) -> Position {
    match p {
        Wire::Absolute { x, y } => Position::Absolute(x, y),
        Wire::Relative { x, y } => Position::Relative(x, y),
        Wire::Current => Position::Current,
    }
}

impl Target for WindowsTarget {
    fn content(&self) -> Option<[f32; 4]> {
        // The verified mode exactly matches the encoded surface.
        (display_pairing::remote_input_allowed(&self.label, self.pin)
            && topology::verify(self.serial, self.monitor).is_ok())
        .then_some([0., 0., 1., 1.])
    }

    fn apply(&mut self, event: Event) -> bool {
        match event {
            Event::Reset => {
                self.release();
                true
            }
            Event::Move(p) => self.pointer.move_to(position(p)),
            Event::Button {
                position: p,
                right,
                down,
                ..
            } => self.pointer.button(position(p), right, down),
            Event::Scroll { x, y } => self.pointer.scroll(x, y),
        }
    }

    fn release(&mut self) {
        self.pointer.release();
    }
}
