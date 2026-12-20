//! DirectComposition overlays the remote cursor without submitting another
//! video frame, moving the local pointer or changing its input ownership.
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, HWND, POINT, RECT},
        Graphics::{
            Direct3D11::{D3D11_BOX, ID3D11Device, ID3D11Texture2D},
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionScaleTransform,
                IDCompositionTarget, IDCompositionVisual,
            },
            Dxgi::{
                Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
                IDXGIDevice, IDXGISurface,
            },
        },
    },
    core::{Interface, Result},
};

pub(super) struct Cursor {
    composition: IDCompositionDevice,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
    scale: IDCompositionScaleTransform,
    geometry: [f32; 4],
    last: Option<(RECT, (u16, u16))>,
    changed: bool,
}

impl Cursor {
    pub fn new(hwnd: HWND, device: &ID3D11Device) -> Result<Self> {
        let dxgi: IDXGIDevice = device.cast()?;
        // SAFETY: Receiver owns the HWND and D3D device on this same thread
        // and drops the overlay before either of them.
        unsafe {
            let composition: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = composition.CreateTargetForHwnd(hwnd, true)?;
            let visual = composition.CreateVisual()?;
            let scale = composition.CreateScaleTransform()?;
            visual.SetTransform(&scale)?;
            Ok(Self {
                composition,
                target,
                visual,
                scale,
                geometry: [0.; 4],
                last: None,
                changed: false,
            })
        }
    }

    pub fn upload(
        &mut self,
        device: &ID3D11Device,
        (w, h): (u16, u16),
        geometry: [f32; 4],
        mut rgba: Vec<u8>,
    ) -> Result<()> {
        if w == 0 || h == 0 || rgba.len() != usize::from(w) * usize::from(h) * 4 {
            return Err(E_INVALIDARG.into());
        }
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let (width, height) = (u32::from(w), u32::from(h));
        // SAFETY: BeginDraw supplies the origin in a potentially larger atlas.
        // The validated buffer covers every row. Release draw references before
        // EndDraw, including on a failed interface query.
        unsafe {
            let context = device.GetImmediateContext()?;
            let surface = self.composition.CreateSurface(
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            let mut offset = POINT::default();
            let dxgi: IDXGISurface = surface.BeginDraw(None, &mut offset)?;
            let upload = dxgi.cast::<ID3D11Texture2D>().map(|texture| {
                let left = offset.x as u32;
                let top = offset.y as u32;
                let region = D3D11_BOX {
                    left,
                    top,
                    right: left + width,
                    bottom: top + height,
                    front: 0,
                    back: 1,
                };
                context.UpdateSubresource(
                    &texture,
                    0,
                    Some(&region),
                    rgba.as_ptr().cast(),
                    width * 4,
                    0,
                );
            });
            drop(dxgi);
            surface.EndDraw()?;
            upload?;
            self.visual.SetContent(&surface)?;
        }
        let [sx, sy, hx, hy] = geometry;
        self.geometry = [sx / f32::from(w), sy / f32::from(h), hx, hy];
        self.changed = true;
        Ok(())
    }

    pub fn place(&mut self, video: RECT, position: Option<(u16, u16)>) -> Result<()> {
        let next = position.map(|p| (video, p));
        if self.last == next && !self.changed {
            return Ok(());
        }
        // SAFETY: The visual, transform, and target belong to this device.
        // Commit visibility, image and coordinates together.
        unsafe {
            if let Some((x, y)) = position {
                let [sx, sy, hx, hy] = self.geometry;
                let w = (video.right - video.left) as f32;
                let h = (video.bottom - video.top) as f32;
                self.scale.SetScaleX2(w * sx)?;
                self.scale.SetScaleY2(h * sy)?;
                self.visual
                    .SetOffsetX2(video.left as f32 + w * (f32::from(x) / 65535. - hx))?;
                self.visual
                    .SetOffsetY2(video.top as f32 + h * (f32::from(y) / 65535. - hy))?;
                if self.last.is_none() {
                    self.target.SetRoot(&self.visual)?;
                }
            } else if self.last.is_some() {
                self.target.SetRoot(None::<&IDCompositionVisual>)?;
            }
            self.composition.Commit()?;
        }
        self.last = next;
        self.changed = false;
        Ok(())
    }
}
