//! Positions in logical pixels from the top left of the primary display.

use gpui::{App, Bounds, Pixels, PlatformDisplay, Point};

/// A display as windows are placed on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Screen {
    /// GPUI's id of the display.
    pub(crate) id: gpui::DisplayId,
    /// Its bounds, in screen coordinates.
    pub(crate) bounds: Bounds<Pixels>,
    /// Where GPUI's coordinates on it start, in screen coordinates.
    pub(crate) origin: Point<Pixels>,
}

pub(crate) fn origin(_d: &dyn PlatformDisplay) -> Point<Pixels> {
    Point::default()
}

/// Display `d` as windows are placed on it.
pub(crate) fn screen(d: &dyn PlatformDisplay) -> Screen {
    let origin = origin(d);
    Screen {
        id: d.id(),
        bounds: global(d.bounds(), origin),
        origin,
    }
}

/// Every display as windows are placed on it.
pub(crate) fn screens(cx: &App) -> Vec<Screen> {
    cx.displays().iter().map(|d| screen(&**d)).collect()
}

/// `local`, in coordinates that start at `origin`, in screen coordinates.
pub(crate) fn global(local: Bounds<Pixels>, origin: Point<Pixels>) -> Bounds<Pixels> {
    local + origin
}

/// Where GPUI opens a window at `bounds` (screen coordinates): on the
/// display holding their center (else the nearest one), at these bounds in
/// its coordinates. Without displays, GPUI's own choice at `bounds`.
pub(crate) fn place(
    screens: &[Screen],
    bounds: Bounds<Pixels>,
) -> (Option<gpui::DisplayId>, Bounds<Pixels>) {
    match screen_at(screens, bounds.center()) {
        Some(s) => (Some(s.id), bounds - s.origin),
        None => (None, bounds),
    }
}

/// The display at `p` (screen coordinates): the one holding it, else the
/// nearest one.
pub(crate) fn screen_at(screens: &[Screen], p: Point<Pixels>) -> Option<&Screen> {
    screens.iter().find(|s| s.bounds.contains(&p)).or_else(|| {
        screens
            .iter()
            .min_by(|a, b| distance(a.bounds, p).total_cmp(&distance(b.bounds, p)))
    })
}

/// The squared distance from `p` to the nearest point of `b`.
fn distance(b: Bounds<Pixels>, p: Point<Pixels>) -> f32 {
    let (x, y) = (f32::from(p.x), f32::from(p.y));
    let (left, top) = (f32::from(b.origin.x), f32::from(b.origin.y));
    let (right, bottom) = (
        left + f32::from(b.size.width),
        top + f32::from(b.size.height),
    );
    let dx = (left - x).max(x - right).max(0.0);
    let dy = (top - y).max(y - bottom).max(0.0);
    dx * dx + dy * dy
}
