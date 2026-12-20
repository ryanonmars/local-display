use std::mem::ManuallyDrop;
use windows::{
    Graphics::SizeInt32,
    Win32::{
        Foundation::{E_FAIL, RECT},
        Graphics::{Direct3D11::*, Dxgi::Common::*},
    },
    core::{Interface, Result},
};

pub(super) struct Processor {
    pub source: SizeInt32,
    device: ID3D11Device,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    formats: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    texture: D3D11_TEXTURE2D_DESC,
}

impl Processor {
    pub fn new(
        device: &ID3D11Device,
        source: SizeInt32,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self> {
        if source.Width <= 0 || source.Height <= 0 {
            return Err(E_FAIL.into());
        }
        let video: ID3D11VideoDevice = device.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            OutputFrameRate: rate,
            InputWidth: source.Width as u32,
            InputHeight: source.Height as u32,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let scale = (width as f64 / source.Width as f64).min(height as f64 / source.Height as f64);
        let scaled_width = (source.Width as f64 * scale) as i32 & !1;
        let scaled_height = (source.Height as f64 * scale) as i32 & !1;
        let left = ((width as i32 - scaled_width) / 2) & !1;
        let top = ((height as i32 - scaled_height) / 2) & !1;
        let destination = RECT {
            left,
            top,
            right: left + scaled_width,
            bottom: top + scaled_height,
        };
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    A: 1.,
                    ..Default::default()
                },
            },
        };
        // SAFETY: Configure one progressive BGRA stream and a letterboxed NV12 target
        // on the same D3D device. All pointers are borrowed for the duration of a call.
        unsafe {
            let context: ID3D11VideoContext1 = device.GetImmediateContext()?.cast()?;
            let formats = video.CreateVideoProcessorEnumerator(&desc)?;
            let processor = video.CreateVideoProcessor(&formats, 0)?;
            context.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            context.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&destination));
            context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            let texture = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            Ok(Self {
                source,
                device: device.clone(),
                video,
                context,
                formats,
                processor,
                texture,
            })
        }
    }

    pub fn convert(&self, source: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        // SAFETY: MF can hold each submitted surface until the encoder consumes it.
        // Give each frame its own output and transfer ownership via the MF sample.
        unsafe {
            let mut target = None;
            self.device
                .CreateTexture2D(&self.texture, None, Some(&mut target))?;
            let target = target.ok_or(E_FAIL)?;
            let mut input = None;
            self.video.CreateVideoProcessorInputView(
                source,
                &self.formats,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut input),
            )?;
            let mut output = None;
            self.video.CreateVideoProcessorOutputView(
                &target,
                &self.formats,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut output),
            )?;
            let output = output.ok_or(E_FAIL)?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(input.ok_or(E_FAIL)?)),
                ..Default::default()
            };
            let result = self.context.VideoProcessorBlt(
                &self.processor,
                &output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
            Ok(target)
        }
    }
}
