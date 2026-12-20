use super::{
    ReceiverError,
    decoder::Frame,
    diagnostics::{PresentationReport, Timing, TimingSummary},
};
use std::{
    mem::ManuallyDrop,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{DXGI_STATUS_OCCLUDED, HMODULE, HWND, LUID, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

pub(super) struct Renderer {
    pub device: ID3D11Device,
    pub adapter: LUID,
    pub adapter_name: String,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    swap_chain: IDXGISwapChain1,
    size: (u32, u32),
    processor: Option<Processor>,
    source: (u32, u32),
    fps: u32,
    drawn_sequence: Option<u64>,
    detailed_timing: bool,
    blit_call: Timing,
    present_call: Timing,
    busy: u64,
    occluded: u64,
    last_display_sample: Option<Instant>,
    display_counts: DisplayCounts,
}

#[derive(Default)]
struct DisplayCounts {
    last: Option<u32>,
    updates: Option<u64>,
    gaps: u64,
}

impl DisplayCounts {
    fn note(&mut self, count: u32) {
        if let Some(previous) = self.last.replace(count) {
            let delta = count.wrapping_sub(previous);
            // An implausibly large delta indicates a reset. Start a new sequence.
            if delta <= 1000 {
                *self.updates.get_or_insert(0) += u64::from(delta != 0);
                self.gaps += u64::from(delta.saturating_sub(1));
            }
        }
    }
}

struct Processor {
    enumerator: ID3D11VideoProcessorEnumerator,
    video: ID3D11VideoProcessor,
}

pub(super) struct Surface<'a> {
    pub texture: &'a ID3D11Texture2D,
    pub subresource: u32,
    pub color_space: DXGI_COLOR_SPACE_TYPE,
}

pub(super) fn create_video_device() -> Result<(ID3D11Device, ID3D11DeviceContext), ReceiverError> {
    // SAFETY: Output storage stays live through the call. Protect the immediate context
    // before Media Foundation can issue D3D11 operations on the same device.
    unsafe {
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.ok_or(ReceiverError::GraphicsUnavailable)?;
        let context = context.ok_or(ReceiverError::GraphicsUnavailable)?;
        let multi: ID3D11Multithread = context.cast()?;
        let _ = multi.SetMultithreadProtected(true);
        Ok((device, context))
    }
}

pub(super) fn video_adapter(
    device: &ID3D11Device,
) -> Result<(IDXGIAdapter, LUID, String), ReceiverError> {
    let dxgi: IDXGIDevice1 = device.cast()?;
    // SAFETY: The device owns the adapter; GetAdapter and GetDesc return owned values.
    unsafe {
        let adapter = dxgi.GetAdapter()?;
        let description = adapter.GetDesc()?;
        let name = String::from_utf16_lossy(
            description
                .Description
                .split(|&unit| unit == 0)
                .next()
                .unwrap_or_default(),
        );
        Ok((adapter, description.AdapterLuid, name))
    }
}

impl Renderer {
    pub fn new(
        hwnd: HWND,
        size: (u32, u32),
        source: (u32, u32),
        fps: u32,
    ) -> Result<Self, ReceiverError> {
        let (device, context) = create_video_device()?;
        let (adapter, luid, adapter_name) = video_adapter(&device)?;
        let video_context = context.cast()?;
        let video_device = device.cast()?;
        // SAFETY: The swap chain belongs to the current thread's window and uses this device.
        unsafe {
            let dxgi: IDXGIDevice1 = device.cast()?;
            dxgi.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let description = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0,
                Height: size.1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            let swap_chain =
                factory.CreateSwapChainForHwnd(&device, hwnd, &description, None, None)?;
            // Fullscreen is controlled by the owned HWND, with no output-mode switch.
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            Ok(Self {
                device,
                adapter: luid,
                adapter_name,
                video_device,
                video_context,
                swap_chain,
                size,
                processor: None,
                source,
                fps,
                drawn_sequence: None,
                detailed_timing: true,
                blit_call: Timing::default(),
                present_call: Timing::default(),
                busy: 0,
                occluded: 0,
                last_display_sample: None,
                display_counts: DisplayCounts::default(),
            })
        }
    }

    pub(super) fn video_rect(&self) -> RECT {
        letterboxed(self.source, self.size)
    }

    pub fn needs_resize(&self, size: (u32, u32)) -> bool {
        self.size != size
    }

    pub fn set_detailed_timing(&mut self, enabled: bool) {
        self.detailed_timing = enabled;
    }

    pub fn present(&mut self, frame: &Frame, size: (u32, u32)) -> Result<bool, ReceiverError> {
        self.present_surface(
            Surface {
                texture: &frame.texture,
                subresource: frame.subresource,
                color_space: frame.color_space,
            },
            frame.sequence,
            size,
        )
    }

    pub fn present_surface(
        &mut self,
        surface: Surface<'_>,
        sequence: u64,
        size: (u32, u32),
    ) -> Result<bool, ReceiverError> {
        if self.needs_resize(size) {
            // SAFETY: No back-buffer COM references are held between calls.
            unsafe {
                self.swap_chain.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
            }
            self.size = size;
            self.processor = None;
            self.drawn_sequence = None;
            self.display_counts.last = None;
        }
        if self.drawn_sequence != Some(sequence) {
            let start = self.detailed_timing.then(Instant::now);
            self.blit(surface)?;
            if let Some(start) = start {
                self.blit_call.note(start.elapsed());
            }
            self.drawn_sequence = Some(sequence);
        }
        let start = self.detailed_timing.then(Instant::now);
        // SAFETY: The flip-model swap chain belongs to this window and current thread.
        let result = unsafe { self.swap_chain.Present(0, DXGI_PRESENT_DO_NOT_WAIT) };
        if let Some(start) = start {
            self.present_call.note(start.elapsed());
        }
        if result == DXGI_ERROR_WAS_STILL_DRAWING {
            // Nothing flipped. The back buffer already contains this frame if no newer
            // decode replaces it before retry. Reissuing the BLT would do duplicate GPU work.
            self.busy += 1;
            return Ok(false);
        }
        self.drawn_sequence = None;
        if result == DXGI_STATUS_OCCLUDED {
            self.occluded += 1;
            self.display_counts.last = None;
            return Ok(false);
        }
        result.ok()?;
        Ok(true)
    }

    fn blit(&mut self, surface: Surface<'_>) -> Result<(), ReceiverError> {
        // SAFETY: Resources belong to this D3D device and COM references live through the BLT.
        unsafe {
            let mut description = D3D11_TEXTURE2D_DESC::default();
            surface.texture.GetDesc(&mut description);
            if !matches!(
                description.Format,
                DXGI_FORMAT_NV12 | DXGI_FORMAT_420_OPAQUE
            ) || description.Width < self.source.0
                || description.Height < self.source.1
                || description.MipLevels != 1
                || surface.subresource >= description.ArraySize
            {
                return Err(ReceiverError::UnexpectedSurface);
            }
            if self.processor.is_none() {
                self.processor = Some(self.create_processor()?);
            }
            let processor = self.processor.as_ref().expect("processor created");
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: surface.subresource,
                    },
                },
            };
            let mut input = None;
            self.video_device.CreateVideoProcessorInputView(
                surface.texture,
                &processor.enumerator,
                &input_desc,
                Some(&mut input),
            )?;
            let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut output = None;
            self.video_device.CreateVideoProcessorOutputView(
                &back_buffer,
                &processor.enumerator,
                &output_desc,
                Some(&mut output),
            )?;
            let output = output.ok_or(ReceiverError::GraphicsUnavailable)?;
            self.video_context.VideoProcessorSetStreamColorSpace1(
                &processor.video,
                0,
                surface.color_space,
            );
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(
                    input.ok_or(ReceiverError::GraphicsUnavailable)?,
                )),
                ..Default::default()
            };
            let blit = self.video_context.VideoProcessorBlt(
                &processor.video,
                &output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            blit?;
            Ok(())
        }
    }

    pub fn sample_display(&mut self) {
        if !self.detailed_timing {
            return;
        }
        let now = Instant::now();
        if self
            .last_display_sample
            .is_some_and(|last| now - last < Duration::from_millis(8))
        {
            return;
        }
        self.last_display_sample = Some(now);
        let mut stats = DXGI_FRAME_STATISTICS::default();
        // SAFETY: The swap chain writes into an initialized DXGI_FRAME_STATISTICS.
        let result = unsafe { self.swap_chain.GetFrameStatistics(&mut stats) };
        if result.is_ok() && stats.SyncQPCTime > 0 {
            self.display_counts.note(stats.PresentCount);
        } else {
            self.display_counts.last = None;
        }
    }

    pub fn take_diagnostics(
        &mut self,
        decode_to_present_submit: Option<TimingSummary>,
    ) -> PresentationReport {
        PresentationReport {
            gpu_blt_call: self.blit_call.finish(),
            present_call: self.present_call.finish(),
            decode_to_present_submit,
            busy: std::mem::take(&mut self.busy),
            occluded: std::mem::take(&mut self.occluded),
            observed_updates: self.display_counts.updates.take(),
            presentation_id_gaps: std::mem::take(&mut self.display_counts.gaps),
        }
    }

    fn create_processor(&self) -> Result<Processor, ReceiverError> {
        let (width, height) = self.source;
        let (out_width, out_height) = self.size;
        let frame_rate = DXGI_RATIONAL {
            Numerator: self.fps,
            Denominator: 1,
        };
        let description = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: frame_rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: frame_rate,
            OutputWidth: out_width,
            OutputHeight: out_height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let source = rectangle(0, 0, width, height);
        let target = rectangle(0, 0, out_width, out_height);
        let destination = self.video_rect();
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        // SAFETY: Description, rectangles and color are initialized and copied during each call.
        unsafe {
            let enumerator = self
                .video_device
                .CreateVideoProcessorEnumerator(&description)?;
            let video = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            self.video_context.VideoProcessorSetOutputColorSpace1(
                &video,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            self.video_context
                .VideoProcessorSetOutputTargetRect(&video, true, Some(&target));
            self.video_context
                .VideoProcessorSetOutputBackgroundColor(&video, false, &black);
            self.video_context
                .VideoProcessorSetStreamAutoProcessingMode(&video, 0, false);
            self.video_context
                .VideoProcessorSetStreamSourceRect(&video, 0, true, Some(&source));
            self.video_context
                .VideoProcessorSetStreamDestRect(&video, 0, true, Some(&destination));
            Ok(Processor { enumerator, video })
        }
    }
}

fn rectangle(x: u32, y: u32, w: u32, h: u32) -> RECT {
    RECT {
        left: x as i32,
        top: y as i32,
        right: (x + w) as i32,
        bottom: (y + h) as i32,
    }
}

fn letterboxed(source: (u32, u32), window: (u32, u32)) -> RECT {
    let (width, height) = (u64::from(source.0), u64::from(source.1));
    let (out_width, out_height) = (u64::from(window.0), u64::from(window.1));
    let w = (out_height * width / height).clamp(1, out_width) as u32;
    let h = (out_width * height / width).clamp(1, out_height) as u32;
    rectangle((window.0 - w) / 2, (window.1 - h) / 2, w, h)
}

#[cfg(test)]
mod tests {
    use super::DisplayCounts;

    #[test]
    fn counts_observations_without_assuming_every_intermediate_frame_was_displayed() {
        let mut counts = DisplayCounts::default();
        counts.note(u32::MAX);
        assert_eq!(counts.updates, None);
        counts.note(0);
        counts.note(0);
        counts.note(4);
        assert_eq!(counts.updates, Some(2));
        assert_eq!(counts.gaps, 3);
        counts.note(1);
        assert_eq!(counts.updates, Some(2));
    }
}
