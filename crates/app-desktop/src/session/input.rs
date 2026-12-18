//! Only a pinned, explicitly accepted display offer can construct a target.
use display_platform_macos::input::{self, Pointer};
use display_protocol::{DisplayMode, input::Event};
use display_transport::{
    PeerConnection,
    input::{Target, Timing, Worker},
};
use tokio::sync::watch;

pub(super) struct Authorization {
    pub label: String,
    pub pin: [u8; 32],
    pub enabled: watch::Receiver<bool>,
}

impl Authorization {
    pub fn start(&self, peer: &PeerConnection, display: u32, mode: DisplayMode) -> Option<Worker> {
        let label = self.label.clone();
        let pin = self.pin;
        let width = u32::from(mode.width);
        let height = u32::from(mode.height);
        Worker::host(peer, self.enabled.clone(), move || MacTarget {
            display,
            width,
            height,
            label,
            pin,
            pointer: Pointer::new(display, width, height),
            timing: Timing::default(),
        })
    }
}

struct MacTarget {
    display: u32,
    width: u32,
    height: u32,
    label: String,
    pin: [u8; 32],
    pointer: Pointer,
    timing: Timing,
}

impl Target for MacTarget {
    fn content(&self) -> Option<[f32; 4]> {
        // Also catch revocation from another process (e.g. the pairing CLI).
        if !input::available() || !display_pairing::remote_input_allowed(&self.label, self.pin) {
            return None;
        }
        input::content_rect(self.display, self.width, self.height)
    }
    fn apply(&mut self, event: Event) -> bool {
        let start = std::time::Instant::now();
        let result = self.pointer.apply(event);
        let elapsed = start.elapsed();
        self.timing.samples += 1;
        self.timing.total += elapsed;
        self.timing.maximum = self.timing.maximum.max(elapsed);
        result
    }
    fn release(&mut self) {
        self.pointer.release();
        let timing = std::mem::take(&mut self.timing);
        if cfg!(debug_assertions) && timing.samples > 0 {
            tracing::debug!(
                samples = timing.samples,
                mean_us = timing.total.as_micros() as u64 / timing.samples,
                max_us = timing.maximum.as_micros() as u64,
                "host pointer adapter duration"
            );
        }
    }
}
