use super::ReceiverError;
use crate::h264::to_annex_b;
use std::{
    collections::VecDeque,
    mem::{ManuallyDrop, size_of},
    ptr,
    time::Instant,
};
use windows::Win32::Media::MediaFoundation::{
    MEError as MEDIA_ERROR, METransformHaveOutput as MEDIA_HAVE_OUTPUT,
    METransformNeedInput as MEDIA_NEED_INPUT,
};
use windows::{
    Win32::{
        Foundation::{E_NOTIMPL, LUID},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::Common::*,
        },
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::Interface,
};

const MAX_PENDING: usize = 4;
const MAX_TRACKED: usize = 64;
const MAX_EVENTS_PER_POLL: usize = 32;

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
    pub decode_ns: u64,
}

pub(super) struct Decoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    _activation: ActiveTransform,
    _manager: IMFDXGIDeviceManager,
    input_id: u32,
    output_id: u32,
    width: u32,
    height: u32,
    color_space: DXGI_COLOR_SPACE_TYPE,
    pending: VecDeque<(IMFSample, i64, Instant)>,
    submitted: VecDeque<(i64, Instant)>,
    next_sample_time: i64,
    duration: i64,
    credits: usize,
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
    ) -> Result<Self, ReceiverError> {
        let candidates = hardware_decoders(adapter)?;
        let mut latest_error = ReceiverError::DecoderUnavailable;
        for candidate in candidates {
            match Self::configure(candidate, device, width, height, fps) {
                Ok(decoder) => return Ok(decoder),
                Err(error) => latest_error = error,
            }
        }
        Err(latest_error)
    }

    fn configure(
        candidate: IMFActivate,
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, ReceiverError> {
        // SAFETY: The MFT, media types and manager are retained by this object. All calls run
        // on one COM MTA receiver thread. The manager receives the D3D device before streaming.
        unsafe {
            let transform: IMFTransform = candidate.ActivateObject()?;
            let activation = ActiveTransform(candidate);
            let attributes = transform.GetAttributes()?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE)? == 0 {
                return Err(ReceiverError::DecoderUnavailable);
            }
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            let events = transform.cast()?;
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
                next_sample_time: 0,
                duration: 10_000_000 / i64::from(fps),
                credits: 0,
            };
            decoder.set_output_type()?;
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

    pub fn send(&mut self, bytes: &[u8], keyframe: bool) -> Result<(), ReceiverError> {
        if self.next_sample_time == 0 && !keyframe {
            return Ok(());
        }
        if self.pending.len() == MAX_PENDING {
            // Dropping a reference picture would corrupt all the following dependent frames.
            // Let the session restart and acquire a new IDR instead.
            return Err(ReceiverError::DecoderBackpressure);
        }
        let start = Instant::now();
        let bytes = to_annex_b(bytes, keyframe).ok_or(ReceiverError::MalformedFrame)?;
        let sample_time = self.next_sample_time;
        // SAFETY: The allocated buffer is at least bytes.len() and is locked during the copy.
        // The media sample retains the buffer and the Rust byte vector is then free to drop.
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
        self.next_sample_time += self.duration;
        self.pending.push_back((sample, sample_time, start));
        self.feed()
    }

    fn feed(&mut self) -> Result<(), ReceiverError> {
        while self.credits > 0 {
            let Some((sample, sample_time, start)) = self.pending.pop_front() else {
                break;
            };
            // SAFETY: A NeedInput event permits one ProcessInput for this stream. The MFT
            // adds a COM reference if it uses the media sample beyond this call.
            unsafe { self.transform.ProcessInput(self.input_id, &sample, 0)? };
            self.credits -= 1;
            if self.submitted.len() == MAX_TRACKED {
                self.submitted.pop_front();
            }
            self.submitted.push_back((sample_time, start));
        }
        Ok(())
    }

    pub fn poll(&mut self, mut output: impl FnMut(Frame)) -> Result<(), ReceiverError> {
        for _ in 0..MAX_EVENTS_PER_POLL {
            // SAFETY: The event generator belongs to the hardware MFT and polling without
            // waiting leaves the worker free to dispatch window messages and QUIC traffic.
            let event = unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) };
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
                        if let Some(frame) = self.next_frame()? {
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

    fn next_frame(&mut self) -> Result<Option<Frame>, ReceiverError> {
        let mut data = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.output_id,
            ..Default::default()
        }];
        let mut status = 0;
        // SAFETY: Output metadata is writable and initially empty. The transform allocates
        // the sample if one is produced. Move both owned COM references out on every path.
        let (result, sample) = unsafe {
            let result = self.transform.ProcessOutput(0, &mut data, &mut status);
            let sample = ManuallyDrop::take(&mut data[0].pSample);
            ManuallyDrop::drop(&mut data[0].pEvents);
            (result, sample)
        };
        match result {
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.set_output_type()?;
                return Ok(None);
            }
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            result => result?,
        }
        let Some(sample) = sample else {
            return Ok(None);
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
            (
                texture,
                buffer.GetSubresourceIndex()?,
                sample.GetSampleTime().ok(),
            )
        };
        let decode_ns = time
            .and_then(|time| {
                let entry = self
                    .submitted
                    .iter()
                    .position(|(submitted, _)| *submitted == time)?;
                self.submitted
                    .remove(entry)
                    .map(|(_, start)| start.elapsed().as_nanos() as u64)
            })
            .unwrap_or(0);
        Ok(Some(Frame {
            _sample: sample,
            texture,
            subresource,
            color_space: self.color_space,
            decode_ns,
        }))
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
