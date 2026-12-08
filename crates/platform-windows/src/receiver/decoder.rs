use super::{DecoderReport, ReceiverError, diagnostics::DecodeTiming};
use crate::h264::to_annex_b;
use std::{
    collections::VecDeque,
    mem::{ManuallyDrop, size_of},
    ptr,
    time::{Duration, Instant},
};
use windows::Win32::Media::MediaFoundation::{
    MEError as MEDIA_ERROR, METransformHaveOutput as MEDIA_HAVE_OUTPUT,
    METransformNeedInput as MEDIA_NEED_INPUT,
};
use windows::{
    Win32::{
        Foundation::{E_NOTIMPL, LUID},
        Graphics::{
            Direct3D11::{D3D11_BIND_DECODER, D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D},
            Dxgi::Common::*,
        },
        Media::MediaFoundation::*,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            Variant::{
                VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4, VariantClear,
            },
        },
    },
    core::{GUID, Interface},
};

const MAX_PENDING: usize = 4;
const MAX_TRACKED: usize = 64;
const MAX_EVENTS_PER_POLL: usize = 32;
// CLSID_CMSH264DecoderMFT from wmcodecdsp.h.
const SYSTEM_H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);

pub(super) struct MediaRuntime;

impl MediaRuntime {
    pub fn new() -> Result<Self, ReceiverError> {
        // SAFETY: Initialize COM and MF on the dedicated receiver thread. The guard balances
        // every successful initialization even if a later setup operation fails.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(error.into());
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaRuntime {
    fn drop(&mut self) {
        // SAFETY: All Media Foundation COM interfaces are dropped before the runtime.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub(super) struct Frame {
    // Keep both the DXGI buffer's parent sample and texture until presentation completes.
    _sample: IMFSample,
    pub texture: ID3D11Texture2D,
    pub subresource: u32,
    pub color_space: DXGI_COLOR_SPACE_TYPE,
    pub decode_elapsed: Option<Duration>,
    pub captured_ns: Option<u64>,
    pub sequence: u64,
    pub decoded_at: Instant,
}

struct InputTiming {
    sample_time: i64,
    captured_ns: u64,
    started_at: Instant,
    ready_at: Instant,
}

pub(super) struct Decoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    _activation: Option<ActiveTransform>,
    _manager: IMFDXGIDeviceManager,
    input_id: u32,
    output_id: u32,
    width: u32,
    height: u32,
    color_space: DXGI_COLOR_SPACE_TYPE,
    pending: VecDeque<(IMFSample, InputTiming)>,
    submitted: VecDeque<(InputTiming, Instant)>,
    output_sequence: u64,
    next_sample_time: i64,
    duration: i64,
    credits: usize,
    sync_needs_input: bool,
    pub name: Option<String>,
    pub low_latency_requested: bool,
    pub codec_low_latency: Option<CodecLowLatency>,
    pub timing: DecodeTiming,
    detailed_timing: bool,
}

/// The Microsoft H.264 transform's separate codec property, sampled at setup.
#[derive(Clone, Copy, Debug)]
pub struct CodecLowLatency {
    pub requested: bool,
    pub interface: Result<(), i32>,
    pub before: Option<Result<CodecLowLatencyValue, i32>>,
    pub set: Option<Result<(), i32>>,
    pub after: Option<Result<CodecLowLatencyValue, i32>>,
}

#[derive(Clone, Copy, Debug)]
pub struct CodecLowLatencyValue {
    pub variant_type: u16,
    pub enabled: Option<bool>,
}

enum Output {
    Frame(Frame),
    FormatChanged,
    NeedInput,
    NoSample,
}

struct ActiveTransform(IMFActivate);

impl Drop for ActiveTransform {
    fn drop(&mut self) {
        // SAFETY: The activation is from a successful ActivateObject on this thread.
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

impl Decoder {
    pub fn new(
        device: &ID3D11Device,
        adapter: LUID,
        width: u32,
        height: u32,
        fps: u32,
        codec_low_latency: bool,
    ) -> Result<Self, ReceiverError> {
        let candidates = hardware_decoders(adapter)?;
        for candidate in candidates {
            // SAFETY: This is an activation returned by Media Foundation on the receiver MTA.
            if let Ok(transform) = unsafe { candidate.ActivateObject() }
                && let Ok(decoder) = Self::configure(
                    transform,
                    Some(ActiveTransform(candidate)),
                    device,
                    (width, height),
                    fps,
                    codec_low_latency,
                )
            {
                return Ok(decoder);
            }
        }
        // The inbox transform uses the GPU's D3D11 video decoder even when the
        // driver has no separate H.264 hardware MFT registration.
        // SAFETY: The inbox COM class is activated on the initialized receiver MTA.
        let transform =
            unsafe { CoCreateInstance(&SYSTEM_H264_DECODER, None, CLSCTX_INPROC_SERVER)? };
        Self::configure(
            transform,
            None,
            device,
            (width, height),
            fps,
            codec_low_latency,
        )
    }

    fn configure(
        transform: IMFTransform,
        activation: Option<ActiveTransform>,
        device: &ID3D11Device,
        mode: (u32, u32),
        fps: u32,
        codec_low_latency: bool,
    ) -> Result<Self, ReceiverError> {
        let (width, height) = mode;
        // SAFETY: The MFT, media types and manager are retained by this object. All calls run
        // on one COM MTA receiver thread. The manager receives the D3D device before streaming.
        unsafe {
            let attributes = transform.GetAttributes()?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE)? == 0 {
                return Err(ReceiverError::DecoderUnavailable);
            }
            let low_latency_requested = attributes.SetUINT32(&MF_LOW_LATENCY, 1).is_ok();
            let name = match &activation {
                Some(activation) => decoder_name(&activation.0),
                None => Some("Microsoft H.264 decoder with DXVA".to_owned()),
            };
            let events = if activation.is_some() {
                attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                Some(transform.cast()?)
            } else {
                attributes.SetUINT32(&CODECAPI_AVDecVideoAcceleration_H264, 1)?;
                None
            };
            let (mut input_count, mut output_count) = (0, 0);
            transform.GetStreamCount(&mut input_count, &mut output_count)?;
            if (input_count, output_count) != (1, 1) {
                return Err(ReceiverError::DecoderUnavailable);
            }
            let (mut input_ids, mut output_ids) = ([0], [0]);
            match transform.GetStreamIDs(&mut input_ids, &mut output_ids) {
                Err(error) if error.code() == E_NOTIMPL => {}
                result => result?,
            }
            let mut manager = None;
            let mut token = 0;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(ReceiverError::GraphicsUnavailable)?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let media = MFCreateMediaType()?;
            media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            media.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )?;
            media.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
            media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
            media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(input_ids[0], &media, 0)?;
            let mut decoder = Self {
                transform,
                events,
                _activation: activation,
                _manager: manager,
                input_id: input_ids[0],
                output_id: output_ids[0],
                width,
                height,
                color_space: DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
                pending: VecDeque::new(),
                submitted: VecDeque::new(),
                output_sequence: 0,
                next_sample_time: 0,
                duration: 10_000_000 / i64::from(fps),
                credits: 0,
                sync_needs_input: false,
                name,
                low_latency_requested,
                codec_low_latency: None,
                timing: DecodeTiming::default(),
                detailed_timing: true,
            };
            decoder.set_output_type()?;
            if decoder.events.is_none() {
                decoder.codec_low_latency = Some(probe_codec_low_latency(
                    &decoder.transform,
                    codec_low_latency,
                ));
            }
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    fn set_output_type(&mut self) -> Result<(), ReceiverError> {
        // SAFETY: The output stream ID belongs to this configured transform.
        unsafe {
            for index in 0..32 {
                let media = match self.transform.GetOutputAvailableType(self.output_id, index) {
                    Err(error) if error.code() == MF_E_NO_MORE_TYPES => break,
                    result => result?,
                };
                if media.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                if let Ok(dimensions) = media.GetUINT64(&MF_MT_FRAME_SIZE) {
                    let (width, height) = ((dimensions >> 32) as u32, dimensions as u32);
                    if !(self.width..=self.width.next_multiple_of(16)).contains(&width)
                        || !(self.height..=self.height.next_multiple_of(16)).contains(&height)
                    {
                        continue;
                    }
                }
                if self
                    .transform
                    .SetOutputType(self.output_id, &media, 0)
                    .is_err()
                {
                    continue;
                }
                let info = self.transform.GetOutputStreamInfo(self.output_id)?;
                let provides =
                    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
                if info.dwFlags & provides as u32 == 0 {
                    continue;
                }
                let limited = media.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok()
                    == Some(MFNominalRange_16_235.0 as u32);
                self.color_space = if limited {
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709
                } else {
                    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
                };
                return Ok(());
            }
        }
        Err(ReceiverError::DecoderUnavailable)
    }

    pub fn send(
        &mut self,
        bytes: &mut [u8],
        keyframe: bool,
        captured_ns: u64,
    ) -> Result<(), ReceiverError> {
        if self.next_sample_time == 0 && !keyframe {
            return Ok(());
        }
        if self.pending.len() == MAX_PENDING {
            // Dropping a reference picture would corrupt all the following dependent frames.
            // Let the session restart and acquire a new IDR instead.
            return Err(ReceiverError::DecoderBackpressure);
        }
        let start = Instant::now();
        to_annex_b(bytes, keyframe).ok_or(ReceiverError::MalformedFrame)?;
        let sample_time = self.next_sample_time;
        // SAFETY: The allocated buffer is at least bytes.len() and is locked during the copy.
        // The media sample retains the buffer. It does not reference the source payload.
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut data = ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(sample_time)?;
            sample.SetSampleDuration(self.duration)?;
            if keyframe {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            if sample_time == 0 {
                sample.SetUINT32(&MFSampleExtension_Discontinuity, 1)?;
            }
            sample
        };
        let ready_at = Instant::now();
        if self.detailed_timing {
            self.timing.prepared.note(ready_at - start);
        }
        self.next_sample_time += self.duration;
        self.pending.push_back((
            sample,
            InputTiming {
                sample_time,
                captured_ns,
                started_at: start,
                ready_at,
            },
        ));
        self.note_depth();
        self.feed()
    }

    pub fn benchmark_has_input_space(&self) -> bool {
        self.pending.len() < MAX_PENDING && self.submitted.len() < MAX_TRACKED - MAX_PENDING
    }

    pub fn set_detailed_timing(&mut self, enabled: bool) {
        self.detailed_timing = enabled;
    }

    pub fn is_asynchronous(&self) -> bool {
        self.events.is_some()
    }

    pub fn take_diagnostics(&mut self) -> DecoderReport {
        let report = self.timing.finish();
        self.note_depth();
        report
    }

    fn note_depth(&mut self) {
        let pending = self.pending.len() as u32;
        let inflight = self.submitted.len() as u32;
        self.timing.pending_high_water = self.timing.pending_high_water.max(pending);
        self.timing.inflight_high_water = self.timing.inflight_high_water.max(inflight);
        self.timing.queue_high_water = self.timing.queue_high_water.max(pending + inflight);
    }

    fn feed(&mut self) -> Result<(), ReceiverError> {
        while self.credits > 0 {
            if !self.feed_sample()? {
                break;
            }
            self.credits -= 1;
        }
        Ok(())
    }

    fn feed_sample(&mut self) -> Result<bool, ReceiverError> {
        let Some((sample, timing)) = self.pending.pop_front() else {
            return Ok(false);
        };
        if self.submitted.len() == MAX_TRACKED {
            // Do not queue another reference picture behind a stalled decoder.
            // The caller restarts the session at a fresh keyframe on this error.
            return Err(ReceiverError::DecoderBackpressure);
        }
        let started_at = Instant::now();
        if self.detailed_timing {
            self.timing.pending.note(started_at - timing.ready_at);
        }
        // SAFETY: The MFT requested input and takes its own reference if needed.
        unsafe { self.transform.ProcessInput(self.input_id, &sample, 0)? };
        let submitted_at = Instant::now();
        if self.detailed_timing {
            self.timing.input_call.note(submitted_at - started_at);
        }
        self.timing.submitted += 1;
        self.submitted.push_back((timing, submitted_at));
        self.note_depth();
        Ok(true)
    }

    pub fn poll(&mut self, mut output: impl FnMut(Frame)) -> Result<(), ReceiverError> {
        if self.events.is_none() {
            for _ in 0..MAX_EVENTS_PER_POLL {
                // NEED_MORE_INPUT tells us calling ProcessOutput again without another
                // successful ProcessInput cannot produce a picture.
                if self.sync_needs_input {
                    if !self.feed_sample()? {
                        break;
                    }
                    self.sync_needs_input = false;
                }
                match self.next_frame()? {
                    Output::Frame(frame) => output(frame),
                    Output::FormatChanged => {}
                    Output::NeedInput => self.sync_needs_input = true,
                    Output::NoSample => break,
                }
            }
            return Ok(());
        }
        for _ in 0..MAX_EVENTS_PER_POLL {
            // SAFETY: The event generator belongs to the hardware MFT and polling without
            // waiting leaves the worker free to dispatch window messages and QUIC traffic.
            let event = unsafe {
                self.events
                    .as_ref()
                    .expect("asynchronous transform")
                    .GetEvent(MF_EVENT_FLAG_NO_WAIT)
            };
            let event = match event {
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                result => result?,
            };
            // SAFETY: A successfully retrieved native event owns both properties.
            unsafe {
                event.GetStatus()?.ok()?;
                match MF_EVENT_TYPE(event.GetType()? as i32) {
                    MEDIA_NEED_INPUT => {
                        if event.GetUINT32(&MF_EVENT_MFT_INPUT_STREAM_ID)? != self.input_id {
                            return Err(ReceiverError::DecoderUnavailable);
                        }
                        self.credits = self
                            .credits
                            .checked_add(1)
                            .ok_or(ReceiverError::DecoderBackpressure)?;
                        self.feed()?;
                    }
                    MEDIA_HAVE_OUTPUT => {
                        if let Output::Frame(frame) = self.next_frame()? {
                            output(frame);
                        }
                    }
                    MEDIA_ERROR => return Err(ReceiverError::DecoderUnavailable),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn next_frame(&mut self) -> Result<Output, ReceiverError> {
        let mut data = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.output_id,
            ..Default::default()
        }];
        let mut status = 0;
        let started = self.detailed_timing.then(Instant::now);
        // SAFETY: Output metadata is writable and initially empty. The transform allocates
        // the sample if one is produced. Move both owned COM references out on every path.
        let (result, sample) = unsafe {
            let result = self.transform.ProcessOutput(0, &mut data, &mut status);
            let sample = ManuallyDrop::take(&mut data[0].pSample);
            ManuallyDrop::drop(&mut data[0].pEvents);
            (result, sample)
        };
        if let Some(started) = started {
            self.timing.output_call.note(started.elapsed());
        }
        match result {
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.set_output_type()?;
                return Ok(Output::FormatChanged);
            }
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                return Ok(Output::NeedInput);
            }
            result => result?,
        }
        let Some(sample) = sample else {
            return Ok(Output::NoSample);
        };
        // SAFETY: DXGI supplies an owned resource pointer for the requested texture IID.
        // The sample stays alive while D3D reads the decoder's texture-array slice.
        let (texture, subresource, time) = unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut resource = ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut resource)?;
            if resource.is_null() {
                return Err(ReceiverError::UnexpectedSurface);
            }
            let texture = ID3D11Texture2D::from_raw(resource);
            if self.events.is_none() {
                let mut description = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut description);
                if description.BindFlags & D3D11_BIND_DECODER.0 as u32 == 0 {
                    return Err(ReceiverError::UnexpectedSurface);
                }
            }
            (
                texture,
                buffer.GetSubresourceIndex()?,
                sample.GetSampleTime().ok(),
            )
        };
        let decoded_at = Instant::now();
        let timing = time.and_then(|time| {
            let entry = self
                .submitted
                .iter()
                .position(|(input, _)| input.sample_time == time)?;
            self.submitted.remove(entry)
        });
        let (captured_ns, decode_elapsed) = if let Some((input, submitted_at)) = timing {
            if self.detailed_timing {
                self.timing.decoder.note(decoded_at - submitted_at);
            }
            (Some(input.captured_ns), Some(decoded_at - input.started_at))
        } else {
            self.timing.unmatched += 1;
            // The driver delivered output without an identifiable timestamp. Retire
            // one outstanding picture for the queue estimate, without reporting timing.
            self.submitted.pop_front();
            (None, None)
        };
        self.output_sequence = self.output_sequence.wrapping_add(1);
        Ok(Output::Frame(Frame {
            _sample: sample,
            texture,
            subresource,
            color_space: self.color_space,
            decode_elapsed,
            captured_ns,
            sequence: self.output_sequence,
            decoded_at,
        }))
    }
}

fn probe_codec_low_latency(transform: &IMFTransform, requested: bool) -> CodecLowLatency {
    let codec: Result<ICodecAPI, _> = transform.cast();
    let mut report = CodecLowLatency {
        requested,
        interface: codec.as_ref().map(|_| ()).map_err(|error| error.code().0),
        before: None,
        set: None,
        after: None,
    };
    let Ok(codec) = codec else { return report };
    report.before = Some(read_codec_low_latency(&codec));
    if requested {
        // Unlike other codecs, the inbox H.264 decoder expects VT_UI4 for this
        // property. A successful MF_LOW_LATENCY attribute write does not imply
        // this codec property was accepted.
        let value = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_UI4,
                    Anonymous: VARIANT_0_0_0 { ulVal: 1 },
                    ..Default::default()
                }),
            },
        };
        // SAFETY: The variant contains an initialized, non-owning ULONG and
        // both the GUID and variant outlive this COM call.
        report.set = Some(
            unsafe { codec.SetValue(&CODECAPI_AVLowLatencyMode, &value) }
                .map_err(|error| error.code().0),
        );
        report.after = Some(read_codec_low_latency(&codec));
    }
    report
}

fn read_codec_low_latency(codec: &ICodecAPI) -> Result<CodecLowLatencyValue, i32> {
    // SAFETY: The initialized COM interface owns the returned tagged VARIANT.
    // Read the appropriate union member based on its tag and then clear it.
    unsafe {
        let mut value = codec
            .GetValue(&CODECAPI_AVLowLatencyMode)
            .map_err(|error| error.code().0)?;
        let tagged = &*value.Anonymous.Anonymous;
        let enabled = match tagged.vt {
            VT_UI4 => Some(tagged.Anonymous.ulVal != 0),
            VT_BOOL => Some(tagged.Anonymous.boolVal.0 != 0),
            _ => None,
        };
        let report = CodecLowLatencyValue {
            variant_type: tagged.vt.0,
            enabled,
        };
        let _ = VariantClear(&mut value);
        Ok(report)
    }
}

fn decoder_name(activation: &IMFActivate) -> Option<String> {
    // SAFETY: Media Foundation writes at most the supplied buffer size, including its NUL.
    unsafe {
        let length = activation
            .GetStringLength(&MFT_FRIENDLY_NAME_Attribute)
            .ok()? as usize;
        if !(1..=512).contains(&length) {
            return None;
        }
        let mut buffer = vec![0; length + 1];
        activation
            .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, None)
            .ok()?;
        Some(String::from_utf16_lossy(&buffer[..length]))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: Stop the async transform before dropping its event generator and device.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, self.input_id as usize);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
        self.pending.clear();
        self.submitted.clear();
    }
}

fn hardware_decoders(adapter: LUID) -> Result<Vec<IMFActivate>, ReceiverError> {
    // SAFETY: Windows LUID is two adjacent 32-bit integers without padding. Media Foundation
    // copies the little-endian blob into its attribute store and owns the enumeration call.
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or(ReceiverError::DecoderUnavailable)?;
        let bytes =
            std::slice::from_raw_parts((&adapter as *const LUID).cast::<u8>(), size_of::<LUID>());
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut entries = ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &attributes,
            &mut entries,
            &mut count,
        )?;
        if count > 0 && entries.is_null() {
            return Err(ReceiverError::DecoderUnavailable);
        }
        let mut decoders = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            if let Some(activate) = entries.add(index).read() {
                decoders.push(activate);
            }
        }
        CoTaskMemFree(Some(entries.cast()));
        Ok(decoders)
    }
}
