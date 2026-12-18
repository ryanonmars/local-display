use crate::Callbacks;
use display_protocol::{DisplayMode, Presentation, h264::AccessUnit};
use display_receiver::{Activity, Report, SessionResult, Sink, SinkReport};
use display_transport::video::VideoFrame;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VideoStatistics {
    submitted: u64,
    decoded: u64,
    decode_ns: u64,
    input: u64,
    dropped: u64,
    hardware_decoder: i8,
    resident_bytes: u64,
}

pub(crate) struct NativeSink {
    callbacks: Callbacks,
    activity: VideoStatistics,
    report: VideoStatistics,
    frame_id: u64,
    pointer: display_transport::input::Source,
}

impl NativeSink {
    pub(crate) fn start(
        callbacks: Callbacks,
        mode: DisplayMode,
        pointer: display_transport::input::Source,
    ) -> SessionResult<Self> {
        if !(callbacks.start_video)(callbacks.context, mode.width, mode.height) {
            return Err("The native video surface could not start.".into());
        }
        Ok(Self {
            callbacks,
            activity: VideoStatistics::default(),
            report: VideoStatistics::default(),
            frame_id: 0,
            pointer,
        })
    }

    fn snapshot(&self, include_resources: bool) -> VideoStatistics {
        let mut output = VideoStatistics {
            hardware_decoder: -1,
            ..VideoStatistics::default()
        };
        (self.callbacks.stats)(self.callbacks.context, include_resources, &mut output);
        output
    }
}

impl Sink for NativeSink {
    const SYNCHRONOUS_OUTPUT: bool = true;

    fn input_source(&self) -> Option<display_transport::input::Source> {
        Some(self.pointer.clone())
    }
    fn input_changed(&mut self, grant: display_protocol::input::Grant) {
        let [x, y, width, height] = grant.rect;
        self.callbacks.emit(serde_json::json!({"kind":"input","id":grant.id,"x":x,"y":y,"width":width,"height":height}));
    }

    fn cursor_listener(&self) -> Option<Box<dyn FnMut(display_transport::cursor::Event)>> {
        use display_transport::cursor::Event;
        let context = self.callbacks.context;
        let position = self.callbacks.cursor_position?;
        let shape = self.callbacks.cursor_shape?;
        Some(Box::new(move |event| match event {
            Event::Position(p) => position(context, p.revision, p.x, p.y, p.visible),
            Event::Shape(s) => shape(
                context,
                s.revision,
                s.width,
                s.height,
                s.geometry.as_ptr(),
                s.rgba.as_ptr(),
                s.rgba.len(),
            ),
        }))
    }

    fn decode(
        &mut self,
        frame: VideoFrame,
        read_elapsed: std::time::Duration,
    ) -> SessionResult<Activity> {
        let unit = AccessUnit::parse(&frame.bytes)?;
        if frame.keyframe == unit.sps.is_empty() {
            return Err("The access unit does not match its keyframe flag.".into());
        }
        self.frame_id += 1;
        if !(self.callbacks.decode)(
            self.callbacks.context,
            unit.video_bytes.as_ptr(),
            unit.video_bytes.len(),
            unit.sps.as_ptr(),
            unit.sps.len(),
            unit.pps.as_ptr(),
            unit.pps.len(),
            self.frame_id,
            frame.captured_ns,
            read_elapsed.as_micros() as u64,
        ) {
            return Err("VideoToolbox could not decode the negotiated H.264 stream.".into());
        }
        let next = self.snapshot(false);
        let decoded = next.decoded.saturating_sub(self.activity.decoded);
        let decode_ns = next.decode_ns.saturating_sub(self.activity.decode_ns);
        self.activity = next;
        Ok(Activity {
            decoded: decoded.min(u64::from(u32::MAX)) as u32,
            decode_samples: decoded.min(u64::from(u32::MAX)) as u32,
            decode_ns,
        })
    }

    fn report(&mut self, _: &Report) -> SinkReport {
        let next = self.snapshot(true);
        let output = SinkReport {
            frames: next.submitted.saturating_sub(self.report.submitted),
            observed_dxgi_updates: None,
            dropped: next.dropped.saturating_sub(self.report.dropped),
            decode_to_scene_ms: None,
            render_ms: None,
            loopback_capture_to_scene_ms: None,
            decoder_input: Some(next.input.saturating_sub(self.report.input)),
            decoder_queue_high_water: None,
            presentation: Presentation::SceneSubmitted,
            hardware_decoder: match next.hardware_decoder {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            },
            cpu_one_core_millipercent: None,
            resident_bytes: (next.resident_bytes > 0).then_some(next.resident_bytes),
        };
        self.report = next;
        output
    }
}

impl Drop for NativeSink {
    fn drop(&mut self) {
        self.input_changed(display_protocol::input::Grant::OFF);
        (self.callbacks.finish_video)(self.callbacks.context);
    }
}
