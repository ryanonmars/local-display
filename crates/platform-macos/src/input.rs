//! One remote pointer per authorized display session. Quartz coordinates
//! are global logical points with a top-left origin, as in the cursor feed.
use core_foundation::base::CFRelease;
use display_protocol::input::{Event, Position};
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn ld_open_accessibility_settings() -> bool;
    fn ld_input_source() -> *mut c_void;
    fn ld_input_bounds(display: u32, bounds: *mut Bounds) -> bool;
    fn ld_input_cursor(point: *mut Point) -> bool;
    fn ld_input_local_drag() -> bool;
    fn ld_input_post(
        source: *mut c_void,
        display: u32,
        point: Point,
        kind: u8,
        right: bool,
        clicks: u8,
        dx: i32,
        dy: i32,
    ) -> bool;
}

/// Posting access only. This does not prompt or request Input Monitoring.
pub fn available() -> bool {
    // SAFETY: System preflight takes no pointers.
    unsafe { CGPreflightPostEventAccess() }
}

/// Call on the UI thread only after an explicit user request.
pub fn request_access() -> bool {
    // SAFETY: System authorization request takes no pointers.
    unsafe { CGRequestPostEventAccess() }
}

pub fn open_settings() -> bool {
    // SAFETY: AppKit opens a fixed Privacy & Security pane.
    unsafe { ld_open_accessibility_settings() }
}

// Match CGPoint and CGRect on 64-bit macOS.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

impl Point {
    fn cursor() -> Option<Self> {
        let mut point = Self::default();
        // SAFETY: Writes a single CGPoint during the call.
        unsafe { ld_input_cursor(&mut point) }.then_some(point)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Bounds {
    origin: Point,
    width: f64,
    height: f64,
}

impl Bounds {
    fn read(display: u32) -> Option<Self> {
        let mut bounds = Self::default();
        // SAFETY: Writes a single CGRect during the call.
        unsafe { ld_input_bounds(display, &mut bounds) }.then_some(bounds)
    }

    // ScreenCaptureKit preserves display aspect ratio inside the encode.
    // The receiver separately accounts for the view's own aspect fit.
    fn content(self, encoded: (u32, u32)) -> [f32; 4] {
        let (w, h) = (f64::from(encoded.0), f64::from(encoded.1));
        let scale = (w / self.width).min(h / self.height);
        let width = (self.width * scale / w) as f32;
        let height = (self.height * scale / h) as f32;
        [(1. - width) / 2., (1. - height) / 2., width, height]
    }

    fn contains(self, p: Point) -> bool {
        (self.origin.x..self.origin.x + self.width).contains(&p.x)
            && (self.origin.y..self.origin.y + self.height).contains(&p.y)
    }

    fn target(self, encoded: (u32, u32), position: Position, cursor: Point) -> Option<Point> {
        let (x, y) = match position {
            Position::Absolute { x, y } => {
                let [left, top, w, h] = self.content(encoded);
                if !(left..=left + w).contains(&x) || !(top..=top + h).contains(&y) {
                    return None;
                }
                (
                    f64::from((x - left) / w) * self.width,
                    f64::from((y - top) / h) * self.height,
                )
            }
            Position::Relative { x, y } if x.is_finite() && y.is_finite() => {
                // Enter at the center on first motion from a different screen.
                let (cx, cy) = if self.contains(cursor) {
                    (cursor.x - self.origin.x, cursor.y - self.origin.y)
                } else {
                    (self.width / 2., self.height / 2.)
                };
                (cx + f64::from(x), cy + f64::from(y))
            }
            Position::Current if self.contains(cursor) => return Some(cursor),
            _ => return None,
        };
        Some(self.global(x, y))
    }

    fn global(self, x: f64, y: f64) -> Point {
        // A point on the far seam belongs to another display.
        Point {
            x: self.origin.x + x.clamp(0., self.width - 1.),
            y: self.origin.y + y.clamp(0., self.height - 1.),
        }
    }
}

/// Normalized active desktop inside the encoded surface, in x,y,w,h order.
pub fn content_rect(display_id: u32, encoded_width: u32, encoded_height: u32) -> Option<[f32; 4]> {
    if encoded_width == 0 || encoded_height == 0 {
        return None;
    }
    Some(Bounds::read(display_id)?.content((encoded_width, encoded_height)))
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Kind {
    Move,
    Down,
    Up,
    Drag,
    Scroll,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Press {
    right: bool,
    clicks: u8,
}

#[derive(Default)]
struct Motion {
    held: Option<Press>,
    last: Option<(Bounds, Point, Instant)>,
    scroll_remainder: Point,
}

impl Motion {
    fn cursor(&self, bounds: Bounds) -> Option<Point> {
        // Quartz posting is asynchronous. Consecutive relative samples and
        // a direct-scroll anchor must not use an older system cursor sample.
        self.last
            .filter(|(_, _, time)| {
                self.held.is_some() || time.elapsed() < Duration::from_millis(40)
            })
            .map(|(old, point, _)| bounds.global(point.x - old.origin.x, point.y - old.origin.y))
    }

    // Consume the press before attempting cleanup, even if macOS has
    // already withdrawn access or removed the display.
    fn cancel(&mut self, bounds: Bounds) -> Option<(Press, Point)> {
        let previous = std::mem::take(self);
        Some((previous.held?, previous.cursor(bounds)?))
    }

    fn release_point(&mut self, display: u32) -> Option<(Press, Point)> {
        let (last_bounds, _, _) = self.last?;
        self.cancel(Bounds::read(display).unwrap_or(last_bounds))
    }

    fn apply(
        &mut self,
        event: Event,
        encoded: (u32, u32),
        bounds: Bounds,
        cursor: Point,
        mut post: impl FnMut(Kind, Point, Press, Point) -> bool,
    ) -> bool {
        let position = match event {
            Event::Move(position) | Event::Button { position, .. } => position,
            Event::Scroll { .. } => Position::Current,
            Event::Reset => unreachable!(),
        };
        let Some(target) = bounds.target(encoded, position, cursor) else {
            // Ignore an inner letterbox or a trackpad tap while the local
            // cursor is on another display. Cancel an existing drag.
            if let Some((press, point)) = self.cancel(bounds) {
                return post(Kind::Up, point, press, Point::default());
            }
            return true;
        };
        let mut delta = Point::default();
        let (kind, press, next) = match event {
            Event::Move(_) => {
                delta = Point {
                    x: target.x - cursor.x,
                    y: target.y - cursor.y,
                };
                let kind = if self.held.is_some() {
                    Kind::Drag
                } else {
                    Kind::Move
                };
                (kind, self.held.unwrap_or_default(), self.held)
            }
            Event::Button {
                right,
                down,
                clicks,
                ..
            } => {
                let press = Press { right, clicks };
                if down && self.held.is_none() && matches!(clicks, 1 | 2) {
                    (Kind::Down, press, Some(press))
                } else if !down && self.held == Some(press) {
                    (Kind::Up, press, None)
                } else if !down && self.held.is_none() {
                    return true; // Up after a cancelled or ignored press.
                } else {
                    return false;
                }
            }
            Event::Scroll { x, y } if self.held.is_none() && x.is_finite() && y.is_finite() => {
                delta = Point {
                    x: self.scroll_remainder.x + f64::from(x),
                    y: self.scroll_remainder.y + f64::from(y),
                };
                // A retained half pixel on a stationary axis must not flip
                // between +1 and -1 on the next vertical or horizontal sample.
                let pixels = Point {
                    x: delta.x.round_ties_even(),
                    y: delta.y.round_ties_even(),
                };
                self.scroll_remainder = Point {
                    x: delta.x - pixels.x,
                    y: delta.y - pixels.y,
                };
                delta = pixels;
                if delta == Point::default() {
                    return true;
                }
                (Kind::Scroll, Press::default(), None)
            }
            _ => {
                return false;
            }
        };
        if !post(kind, target, press, delta) {
            return false;
        }
        self.held = next;
        self.last = Some((bounds, target, Instant::now()));
        true
    }
}

struct Quartz {
    source: Option<NonNull<c_void>>,
    display: u32,
}

impl Quartz {
    fn post(&mut self, kind: Kind, point: Point, press: Press, delta: Point) -> bool {
        if self.source.is_none() {
            // SAFETY: Takes ownership of the returned +1 Quartz source.
            self.source = NonNull::new(unsafe { ld_input_source() });
        }
        let Some(source) = self.source else {
            return false;
        };
        // SAFETY: Quartz owns the source until drop. All event values are
        // scalars. Native code rechecks live bounds and posting access.
        unsafe {
            ld_input_post(
                source.as_ptr(),
                self.display,
                point,
                kind as u8,
                press.right,
                press.clicks,
                delta.x.round() as i32,
                delta.y.round() as i32,
            )
        }
    }
}

impl Drop for Quartz {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            // SAFETY: Balance the single retained source, including its
            // private button state if the OS has already withdrawn access.
            unsafe { CFRelease(source.as_ptr()) };
        }
    }
}

pub struct Pointer {
    id: u64,
    last_event: u64,
    quartz: Quartz,
    encoded: (u32, u32),
    motion: Motion,
}

// macOS has one system pointer. All sessions may use it, but a press must
// finish on its owning session before another receiver can steer it.
#[derive(Default)]
struct PointerRouting {
    last_event: u64,
    drag_owner: Option<u64>,
}

impl PointerRouting {
    fn permits(&self, id: u64) -> bool {
        self.drag_owner.is_none_or(|owner| owner == id)
    }

    fn posted(&mut self, id: u64, kind: Kind) {
        self.last_event = self.last_event.wrapping_add(1);
        match kind {
            Kind::Down => self.drag_owner = Some(id),
            Kind::Up => self.drag_owner = None,
            _ => {}
        }
    }

    fn release(&mut self, id: u64) {
        if self.drag_owner == Some(id) {
            self.drag_owner = None;
        }
    }
}

static NEXT_POINTER: AtomicU64 = AtomicU64::new(1);
static ROUTING: Mutex<PointerRouting> = Mutex::new(PointerRouting {
    last_event: 0,
    drag_owner: None,
});

impl Pointer {
    pub fn new(display_id: u32, encoded_width: u32, encoded_height: u32) -> Self {
        Self {
            id: NEXT_POINTER.fetch_add(1, Ordering::Relaxed),
            last_event: 0,
            quartz: Quartz {
                source: None,
                display: display_id,
            },
            encoded: (encoded_width, encoded_height),
            motion: Motion::default(),
        }
    }

    /// Returns false if the session must stop accepting input. No frame,
    /// decoder or AppKit main queue work is needed on the injection path.
    pub fn apply(&mut self, event: Event) -> bool {
        let mut routing = ROUTING.lock().unwrap_or_else(|error| error.into_inner());
        // SAFETY: A scalar hardware state query. Give a local drag priority.
        if matches!(event, Event::Reset)
            || (self.motion.held.is_none() && unsafe { ld_input_local_drag() })
        {
            self.release_pointer(&mut routing);
            return true;
        }
        if !routing.permits(self.id) {
            return true;
        }
        // A different receiver's event invalidates cached relative motion.
        if self.last_event != routing.last_event {
            self.motion = Motion::default();
        }
        let posted = self.dispatch(event, &mut routing).unwrap_or(false);
        self.last_event = routing.last_event;
        if !posted {
            self.release_pointer(&mut routing);
        }
        posted
    }

    fn dispatch(&mut self, event: Event, routing: &mut PointerRouting) -> Option<bool> {
        let bounds = Bounds::read(self.quartz.display)?;
        let cursor = self.motion.cursor(bounds).or_else(Point::cursor)?;
        Some(self.motion.apply(
            event,
            self.encoded,
            bounds,
            cursor,
            |kind, point, press, delta| {
                let posted = self.quartz.post(kind, point, press, delta);
                if posted {
                    routing.posted(self.id, kind);
                }
                posted
            },
        ))
    }

    pub fn release(&mut self) {
        self.release_pointer(&mut ROUTING.lock().unwrap_or_else(|error| error.into_inner()));
    }

    fn release_pointer(&mut self, routing: &mut PointerRouting) {
        if routing.drag_owner == Some(self.id)
            && let Some((press, point)) = self.motion.release_point(self.quartz.display)
            && self.quartz.post(Kind::Up, point, press, Point::default())
        {
            routing.posted(self.id, Kind::Up);
        }
        routing.release(self.id);
        self.motion = Motion::default();
        // Discard the private state table before any subsequent grant,
        // even if the OS no longer permitted posting the final mouse-up.
        self.quartz = Quartz {
            source: None,
            display: self.quartz.display,
        };
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLET: (u32, u32) = (2732, 2048);
    const SCREEN: Bounds = Bounds {
        origin: Point {
            x: -1366.,
            y: -200.,
        },
        width: 1366.,
        height: 1024.,
    };

    #[test]
    fn native_tablet_to_negative_hidpi_desktop_and_seams() {
        assert_eq!(SCREEN.content(TABLET), [0., 0., 1., 1.]);
        for (x, y, expected) in [
            (0., 0., SCREEN.origin),
            (0.5, 0.75, Point { x: -683., y: 568. }),
            (1., 1., Point { x: -1., y: 823. }),
        ] {
            let target = SCREEN.target(TABLET, Position::Absolute { x, y }, Point::default());
            assert_eq!(target, Some(expected));
        }
    }

    #[test]
    fn mirror_padding_tracks_live_aspect_and_rotation() {
        let mut display = Bounds {
            width: 1440.,
            height: 1080.,
            ..SCREEN
        };
        let mode = (1920, 1080);
        assert_eq!(display.content(mode), [0.125, 0., 0.75, 1.]);
        assert_eq!(
            display.target(
                mode,
                Position::Absolute { x: 0.125, y: 0. },
                Point::default()
            ),
            Some(SCREEN.origin)
        );
        std::mem::swap(&mut display.width, &mut display.height);
        for x in [0., 0.125, 0.8, 1., f32::NAN] {
            assert_eq!(
                display.target(mode, Position::Absolute { x, y: 0.5 }, Point::default()),
                None
            );
        }
        assert_eq!(
            display.target(
                mode,
                Position::Absolute { x: 0.5, y: 0.5 },
                Point::default()
            ),
            Some(Point { x: -826., y: 520. })
        );
        let wide = Bounds {
            width: 1920.,
            height: 1080.,
            ..SCREEN
        };
        assert_eq!(wide.content((1440, 1080)), [0., 0.125, 1., 0.75]);
    }

    #[test]
    fn relative_reentry_never_clicks_on_another_display() {
        let other = Point::default();
        assert_eq!(SCREEN.target(TABLET, Position::Current, other), None);
        assert_eq!(
            SCREEN.target(TABLET, Position::Relative { x: 3., y: 2. }, other),
            Some(Point { x: -680., y: 314. })
        );
        assert_eq!(
            SCREEN.target(
                TABLET,
                Position::Relative { x: -1., y: -200. },
                SCREEN.origin
            ),
            Some(SCREEN.origin)
        );
    }

    fn button(right: bool, down: bool) -> Event {
        Event::Button {
            position: Position::Current,
            right,
            down,
            clicks: if right { 1 } else { 2 },
        }
    }

    #[test]
    fn interrupted_drag_releases_once_at_repositioned_display() {
        let mut state = Motion::default();
        let mut events = Vec::new();
        let mut record = |kind, _, press, _| {
            events.push((kind, press));
            true
        };
        assert!(state.apply(
            button(false, true),
            TABLET,
            SCREEN,
            SCREEN.origin,
            &mut record
        ));
        assert!(state.apply(
            Event::Move(Position::Relative { x: 7., y: 8. }),
            TABLET,
            SCREEN,
            SCREEN.origin,
            &mut record
        ));
        let held = Press {
            right: false,
            clicks: 2,
        };
        assert_eq!(events, [(Kind::Down, held), (Kind::Drag, held)]);
        let moved = Bounds {
            origin: Point { x: 100., y: -400. },
            ..SCREEN
        };
        assert_eq!(
            state.cancel(moved),
            Some((held, Point { x: 107., y: -392. }))
        );
        assert_eq!(state.cancel(moved), None);
    }

    #[test]
    fn denied_post_does_not_acquire_button_and_up_must_match_down() {
        let mut state = Motion::default();
        assert!(!state.apply(
            button(true, true),
            TABLET,
            SCREEN,
            SCREEN.origin,
            |_, _, _, _| false
        ));
        assert_eq!(state.cancel(SCREEN), None);
        assert!(state.apply(
            button(true, true),
            TABLET,
            SCREEN,
            SCREEN.origin,
            |_, _, _, _| true
        ));
        assert!(!state.apply(
            button(false, false),
            TABLET,
            SCREEN,
            SCREEN.origin,
            |_, _, _, _| panic!()
        ));
        assert!(state.apply(
            button(true, false),
            TABLET,
            SCREEN,
            SCREEN.origin,
            |kind, _, press, _| kind == Kind::Up && press.right
        ));
        assert_eq!(state.cancel(SCREEN), None);
    }

    #[test]
    fn one_receiver_cannot_steer_or_release_another_receivers_drag() {
        let mut routing = PointerRouting::default();
        assert!(routing.permits(10) && routing.permits(20));
        routing.posted(10, Kind::Down);
        assert!(routing.permits(10));
        assert!(!routing.permits(20));
        let last_event = routing.last_event;
        routing.release(20);
        assert!(!routing.permits(20));
        assert_eq!(routing.last_event, last_event);
        routing.posted(10, Kind::Up);
        assert!(routing.permits(20));
        assert_ne!(routing.last_event, last_event);
        routing.posted(20, Kind::Down);
        routing.release(20);
        assert!(routing.permits(10));
    }

    #[test]
    fn pixel_scroll_preserves_fractional_motion_on_both_axes() {
        let mut state = Motion::default();
        let mut total = Point::default();
        for _ in 0..8 {
            assert!(state.apply(
                Event::Scroll { x: 0.25, y: -0.125 },
                TABLET,
                SCREEN,
                SCREEN.origin,
                |kind, _, _, delta| {
                    assert_eq!(kind, Kind::Scroll);
                    total.x += delta.x.round();
                    total.y += delta.y.round();
                    true
                }
            ));
        }
        assert_eq!(total, Point { x: 2., y: -1. });
        for x in [0.5, 0., 0.] {
            assert!(state.apply(
                Event::Scroll { x, y: 1. },
                TABLET,
                SCREEN,
                SCREEN.origin,
                |_, _, _, delta| delta == Point { x: 0., y: 1. }
            ));
        }
    }
}
