use display_platform_windows::receiver::{FrameResult, Receiver};
use display_protocol::Presentation;
use display_receiver::{
    Activity, ReceiverProgress, Report, Request, SessionResult, Sink, SinkReport, run_with,
};
use display_transport::{
    PairedEndpoint,
    cursor::{Event, Shape},
    video::VideoFrame,
};
use std::{cell::RefCell, net::SocketAddr, rc::Rc, time::Duration};
use tokio::sync::watch;

pub async fn run(
    endpoint: PairedEndpoint,
    remote: &[SocketAddr],
    request: Request,
    stop: watch::Receiver<bool>,
    status: impl FnMut(ReceiverProgress),
) -> SessionResult {
    run_with(endpoint, remote, request, stop, status, |mode| {
        let receiver = Receiver::new(
            u32::from(mode.width),
            u32::from(mode.height),
            mode.refresh_millihertz / 1000,
        )?;
        tracing::info!(
            gpu = receiver.gpu_name(),
            decoder = receiver.decoder_name(),
            asynchronous = receiver.decoder_is_asynchronous(),
            low_latency_attribute_set = receiver.decoder_low_latency_requested(),
            codec_low_latency = ?receiver.codec_low_latency(),
            "Windows hardware receiver initialized"
        );
        Ok(WindowsSink {
            receiver,
            cursor: Rc::default(),
            presented: 0,
            dropped: 0,
            render_ns: 0,
            hardware_decoder: None,
            batches: OutputBatches::default(),
        })
    })
    .await
}

// The transport filters stale revisions and expires a lost hide. Keep only
// the newest state between native event polls, even when video is idle.
#[derive(Default)]
struct CursorUpdates {
    shape: Option<Shape>,
    position: Option<(u16, u16)>,
}

struct WindowsSink {
    cursor: Rc<RefCell<CursorUpdates>>,
    receiver: Receiver,
    presented: u64,
    dropped: u64,
    render_ns: u64,
    hardware_decoder: Option<bool>,
    batches: OutputBatches,
}

#[derive(Default)]
struct OutputBatches {
    keyframe_inputs: u32,
    bursts: u32,
    keyframe_call_bursts: u32,
    peak: u32,
}

impl OutputBatches {
    fn note(&mut self, decoded: u32, keyframe_input: bool) {
        self.keyframe_inputs += u32::from(keyframe_input);
        self.bursts += u32::from(decoded > 1);
        self.keyframe_call_bursts += u32::from(decoded > 1 && keyframe_input);
        self.peak = self.peak.max(decoded);
    }
}

impl WindowsSink {
    fn record(&mut self, result: FrameResult, keyframe_input: bool) -> Activity {
        self.batches.note(result.decoded, keyframe_input);
        if result.decoded != 0 {
            // The native receiver only produces frames through a hardware MFT or DXVA.
            self.hardware_decoder = Some(true);
        }
        self.presented += u64::from(result.presented);
        self.dropped += u64::from(result.dropped);
        self.render_ns += result.render_ns;
        if let Some(trace) = result.presentation {
            tracing::trace!(
                frame_id = trace.captured_ns,
                decoder_elapsed_us = trace
                    .decode_elapsed
                    .map(|elapsed| elapsed.as_micros() as u64),
                decode_to_submit_us = trace.decode_to_submit.as_micros() as u64,
                render_calls_us = result.render_ns / 1000,
                "Windows frame accepted by DXGI"
            );
        }
        Activity {
            decoded: result.decoded,
            decode_ns: result.decode_ns,
            decode_samples: result.decode_samples,
        }
    }
}

impl Sink for WindowsSink {
    const EVENT_INTERVAL: Option<Duration> = Some(Duration::from_millis(8));

    fn cursor_listener(&self) -> Option<Box<dyn FnMut(Event)>> {
        let updates = self.cursor.clone();
        Some(Box::new(move |event| {
            let mut cursor = updates.borrow_mut();
            match event {
                Event::Shape(shape) => {
                    cursor.shape = Some(shape);
                    cursor.position = None;
                }
                Event::Position(p) => cursor.position = p.visible.then_some((p.x, p.y)),
            }
        }))
    }

    fn decode(&mut self, mut frame: VideoFrame, _: std::time::Duration) -> SessionResult<Activity> {
        let result = self.receiver.decode_and_present(
            &mut frame.bytes,
            frame.keyframe,
            frame.captured_ns,
        )?;
        Ok(self.record(result, frame.keyframe))
    }

    fn poll(&mut self) -> SessionResult<Option<Activity>> {
        if !self.receiver.pump_events() {
            return Ok(None);
        }
        let result = self.receiver.poll_frames()?;
        let mut cursor = self.cursor.borrow_mut();
        if let Some(shape) = cursor.shape.take() {
            self.receiver.set_cursor_shape(
                (shape.width, shape.height),
                shape.geometry,
                shape.rgba,
            )?;
        }
        self.receiver.place_cursor(cursor.position)?;
        drop(cursor);
        Ok(Some(self.record(result, false)))
    }

    fn report(&mut self, _: &Report) -> SinkReport {
        let (decoder, output, process) = self.receiver.take_diagnostics();
        let batches = std::mem::take(&mut self.batches);
        tracing::info!(
            submitted = decoder.submitted,
            pending_peak = decoder.pending_high_water,
            in_flight_peak = decoder.inflight_high_water,
            unmatched_frames = decoder.unmatched,
            keyframe_inputs = batches.keyframe_inputs,
            multi_output_polls = batches.bursts,
            multi_output_on_keyframe_call = batches.keyframe_call_bursts,
            max_outputs_per_poll = batches.peak,
            prepare_ms = ?decoder.preparation,
            pending_ms = ?decoder.pending_wait,
            process_input_ms = ?decoder.process_input,
            input_accept_to_output_ms = ?decoder.decoder_wait,
            process_output_ms = ?decoder.process_output,
            "Windows decoder stage distributions"
        );
        tracing::info!(
            blit_call_ms = ?output.gpu_blt_call,
            present_call_ms = ?output.present_call,
            decoded_to_dxgi_submit_ms = ?output.decode_to_present_submit,
            busy_retries = output.busy,
            occluded_retries = output.occluded,
            observed_dxgi_display_updates = output.observed_updates,
            dxgi_display_update_id_gaps = output.presentation_id_gaps,
            cpu_one_core_millipercent = process.cpu_one_core_millipercent,
            resident_bytes = process.resident_bytes,
            "Windows presentation stage distributions"
        );
        let present = SinkReport {
            frames: self.presented,
            observed_dxgi_updates: output.observed_updates,
            dropped: self.dropped,
            decode_to_scene_ms: None,
            render_ms: (self.presented != 0)
                .then(|| self.render_ns as f64 / (self.presented as f64 * 1e6)),
            loopback_capture_to_scene_ms: None,
            decoder_input: Some(decoder.submitted),
            decoder_queue_high_water: Some(decoder.queue_high_water),
            presentation: Presentation::DxgiAccepted,
            hardware_decoder: self.hardware_decoder,
            cpu_one_core_millipercent: process.cpu_one_core_millipercent,
            resident_bytes: process.resident_bytes,
        };
        self.presented = 0;
        self.dropped = 0;
        self.render_ns = 0;
        present
    }
}
