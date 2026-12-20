use super::Frame;
use crate::h264::ParameterSets;
use std::{mem::ManuallyDrop, ptr};
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_NOTIMPL, LUID},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
        },
        Media::MediaFoundation::*,
        System::{
            Com::CoTaskMemFree,
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI4},
        },
    },
    core::{Error, GUID, Interface, Result},
};

struct Activation(IMFActivate);

impl Drop for Activation {
    fn drop(&mut self) {
        // SAFETY: Match each activated transform even if format negotiation fails.
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

fn encoders(device: &ID3D11Device) -> Result<Vec<IMFActivate>> {
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: Limit enumeration to hardware on this adapter. The native array
    // is task-allocated and contains one owned COM reference per entry.
    unsafe {
        let luid = dxgi.GetAdapter()?.GetDesc()?.AdapterLuid;
        let bytes =
            std::slice::from_raw_parts(ptr::from_ref(&luid).cast::<u8>(), size_of::<LUID>());
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or(E_FAIL)?;
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, bytes)?;
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut entries = ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &attributes,
            &mut entries,
            &mut count,
        )?;
        let mut result = Vec::new();
        if !entries.is_null() {
            for index in 0..count as usize {
                if let Some(activation) = entries.add(index).read() {
                    result.push(activation);
                }
            }
            CoTaskMemFree(Some(entries.cast()));
        }
        Ok(result)
    }
}

fn property(codec: &ICodecAPI, key: &GUID, value: u32) -> Result<()> {
    let value = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                Anonymous: VARIANT_0_0_0 { ulVal: value },
                ..Default::default()
            }),
        },
    };
    // SAFETY: Non-owning ULONG VARIANT lives through SetValue.
    unsafe { codec.SetValue(key, &value) }
}

pub(super) struct Encoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _activation: Activation,
    _manager: IMFDXGIDeviceManager,
    input: u32,
    output: u32,
    credits: u32,
    duration: i64,
    timestamp: i64,
    sets: ParameterSets,
}

impl Encoder {
    pub fn new(device: &ID3D11Device, width: u32, height: u32, fps: u32) -> Result<Self> {
        let mut failure = Error::new(E_FAIL, "No hardware H.264 encoder on this adapter");
        for candidate in encoders(device)? {
            match Self::configure(device, candidate, width, height, fps) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }

    fn configure(
        device: &ID3D11Device,
        candidate: IMFActivate,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self> {
        // SAFETY: Retain the activated MFT and its D3D manager on this worker.
        // Hardware MFTs require asynchronous unlock and output-first negotiation.
        unsafe {
            let transform: IMFTransform = candidate.ActivateObject()?;
            let activation = Activation(candidate);
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE)? == 0 {
                return Err(E_FAIL.into());
            }
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            let codec: ICodecAPI = transform.cast()?;
            let _ = property(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            let _ = property(&codec, &CODECAPI_AVEncMPVGOPSize, fps * 2);
            let mut manager = None;
            let mut token = 0;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or(E_FAIL)?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let (mut inputs, mut outputs) = ([0], [0]);
            match transform.GetStreamIDs(&mut inputs, &mut outputs) {
                Err(e) if e.code() == E_NOTIMPL => {}
                result => result?,
            }
            let (input, output) = (inputs[0], outputs[0]);
            for subtype in [MFVideoFormat_H264, MFVideoFormat_NV12] {
                let media = MFCreateMediaType()?;
                media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                media.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                media.SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    (u64::from(width) << 32) | u64::from(height),
                )?;
                media.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
                media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
                media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                if subtype == MFVideoFormat_H264 {
                    let bitrate = (u64::from(width) * u64::from(height) * u64::from(fps) / 10)
                        .clamp(2_000_000, 48_000_000);
                    media.SetUINT32(&MF_MT_AVG_BITRATE, bitrate as u32)?;
                    media.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
                    transform.SetOutputType(output, &media, 0)?;
                } else {
                    transform.SetInputType(input, &media, 0)?;
                }
            }
            let mut sets = ParameterSets::default();
            let negotiated = transform.GetOutputCurrentType(output)?;
            if let Ok(size @ 1..=131072) = negotiated.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                let mut bytes = vec![0; size as usize];
                negotiated.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut bytes, None)?;
                sets.convert(&bytes)
                    .map_err(|message| Error::new(E_FAIL, message))?;
            }
            let events = transform.cast()?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                events,
                codec,
                _activation: activation,
                _manager: manager,
                input,
                output,
                credits: 0,
                duration: 10_000_000 / i64::from(fps),
                timestamp: 0,
                sets,
            })
        }
    }

    pub fn ready(&self) -> bool {
        self.credits != 0
    }

    pub fn submit(&mut self, texture: &ID3D11Texture2D, force: bool) -> Result<()> {
        // SAFETY: The sample retains the NV12 surface until the encoder releases it.
        unsafe {
            let sample = MFCreateSample()?;
            let surface = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
            sample.AddBuffer(&surface)?;
            sample.SetSampleTime(self.timestamp)?;
            sample.SetSampleDuration(self.duration)?;
            if force && self.timestamp != 0 {
                property(&self.codec, &CODECAPI_AVEncVideoForceKeyFrame, 1)?;
            }
            self.transform.ProcessInput(self.input, &sample, 0)?;
            self.credits -= 1;
            self.timestamp += self.duration;
            Ok(())
        }
    }

    pub fn poll(&mut self) -> Result<Option<Frame>> {
        // SAFETY: Nonblocking event polling on the encoder worker only.
        unsafe {
            for _ in 0..32 {
                let event = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    result => result?,
                };
                event.GetStatus()?.ok()?;
                let kind = MF_EVENT_TYPE(event.GetType()? as i32);
                if kind == METransformNeedInput {
                    self.credits = self.credits.saturating_add(1);
                } else if kind == METransformHaveOutput {
                    return self.output_frame();
                } else if kind == MEError {
                    return Err(E_FAIL.into());
                }
            }
        }
        Ok(None)
    }

    fn output_frame(&mut self) -> Result<Option<Frame>> {
        // SAFETY: Observe the MFT allocation contract. Release every output
        // sample and event reference, including on ProcessOutput failure.
        unsafe {
            let info = self.transform.GetOutputStreamInfo(self.output)?;
            let mut data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output,
                ..Default::default()
            }];
            if info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                == 0
            {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateAlignedMemoryBuffer(
                    info.cbSize,
                    info.cbAlignment.saturating_sub(1),
                )?)?;
                data[0].pSample = ManuallyDrop::new(Some(sample));
            }
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut data, &mut status);
            let sample = ManuallyDrop::take(&mut data[0].pSample);
            ManuallyDrop::drop(&mut data[0].pEvents);
            if matches!(&result, Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT) {
                return Ok(None);
            }
            result?;
            let Some(sample) = sample else {
                return Ok(None);
            };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = ptr::null_mut();
            let mut size = 0;
            buffer.Lock(&mut ptr, None, Some(&mut size))?;
            let frame = if !ptr.is_null() && size != 0 {
                self.sets
                    .convert(std::slice::from_raw_parts(ptr, size as usize))
            } else {
                Ok(None)
            };
            buffer.Unlock()?;
            Ok(frame
                .map_err(|e| Error::new(E_FAIL, e))?
                .map(|(avcc, keyframe)| Frame { avcc, keyframe }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: Abort queued work before the device manager is dropped.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
    }
}
