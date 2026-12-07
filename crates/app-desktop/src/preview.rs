//! Developer-only preview of a synthetic hardware-decoded frame.

use core_video::pixel_buffer::CVPixelBuffer;
use gpui::{
    App, Bounds, Context, ObjectFit, TitlebarOptions, Window, WindowBounds, WindowOptions, black,
    canvas, div, prelude::*, px, size,
};
use raw_window_handle::HasWindowHandle;
use std::{cell::Cell, error::Error, rc::Rc};

struct Preview {
    frame: CVPixelBuffer,
    drawn: Rc<Cell<bool>>,
}

impl Render for Preview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let frame = self.frame.clone();
        let drawn = self.drawn.clone();
        let surface = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let dimensions = size(frame.get_width().into(), frame.get_height().into());
                window.paint_surface(ObjectFit::Contain.get_bounds(bounds, dimensions), frame);
                drawn.set(window.window_handle().is_ok());
            },
        );
        div().size_full().bg(black()).child(surface.size_full())
    }
}

pub fn open(cx: &mut App, drawn: Rc<Cell<bool>>) -> Result<(), Box<dyn Error>> {
    let frame = display_platform_macos::decoded_test_frame()?;
    let bounds = Bounds::centered(None, size(px(640.), px(360.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Local Display · Synthetic H.264 preview".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(options, |_, cx| cx.new(|_| Preview { frame, drawn }))?;
    Ok(())
}
