//! Follow the root view's input region when pointerEvents is box-none.
use gpui::Window;
use gpui::{Pixels, px};
use nsh_core::{Bounds, Points};
use std::{cell::RefCell, rc::Rc};
/// Where a `"box-none"` window takes the pointer, in its coordinates
/// (points from its top left corner); `None` once it is gone.
pub(crate) trait PointerArea {
    /// Whether it takes a press at a point.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn takes(&self, x: f32, y: f32) -> Option<bool>;
    /// The rectangles it takes presses in.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn rects(&self) -> Option<Vec<Bounds<Points>>>;
}

/// A `"box-none"` window's area.
pub(crate) type Area = Rc<dyn PointerArea>;
struct Entry {
    id: gpui::WindowId,
    area: Area,
    /// The region last given to the window.
    region: Option<Vec<gpui::Bounds<Pixels>>>,
}

thread_local! {
    static WINDOWS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

/// The window takes the pointer only over the views `area` finds (its
/// input region), or (`None`) no longer decides it so (the region stays
/// as the caller set it).
pub(crate) fn set(window: &Window, area: Option<Area>) {
    let id = window.window_handle().window_id();
    WINDOWS.with_borrow_mut(|e| e.retain(|e| e.id != id));
    let Some(area) = area else { return };
    WINDOWS.with_borrow_mut(|e| {
        e.push(Entry {
            id,
            area,
            region: None,
        })
    });
    drawn(window);
}

/// The window drew a frame: its input region follows its new layout.
pub(crate) fn drawn(window: &Window) {
    if WINDOWS.with_borrow(Vec::is_empty) {
        return;
    }
    let id = window.window_handle().window_id();
    let Some(area) = WINDOWS.with_borrow(|e| e.iter().find(|e| e.id == id).map(|e| e.area.clone()))
    else {
        return;
    };
    let Some(rects) = area.rects() else {
        WINDOWS.with_borrow_mut(|e| e.retain(|e| e.id != id));
        return;
    };
    let region: Vec<gpui::Bounds<Pixels>> = rects
        .iter()
        .map(|r| {
            // Out to whole pixels: GPUI cuts each field down.
            let (x, y) = (r.origin.x.0.floor(), r.origin.y.0.floor());
            let right = (r.origin.x.0 + r.size.width.0).ceil();
            let bottom = (r.origin.y.0 + r.size.height.0).ceil();
            gpui::Bounds::new(
                gpui::point(px(x), px(y)),
                gpui::size(px(right - x), px(bottom - y)),
            )
        })
        .collect();
    let changed = WINDOWS.with_borrow_mut(|e| {
        e.iter_mut().find(|e| e.id == id).is_some_and(|e| {
            let changed = e.region.as_ref() != Some(&region);
            if changed {
                e.region = Some(region.clone());
            }
            changed
        })
    });
    if changed {
        set_input_region(window, Some(&region));
    }
}

/// The window was shown: its region is given again (a surface shown
/// anew may have dropped it).
pub(crate) fn shown(window: &Window) {
    let id = window.window_handle().window_id();
    let known = WINDOWS.with_borrow_mut(|e| {
        e.iter_mut()
            .find(|e| e.id == id)
            .map(|e| e.region = None)
            .is_some()
    });
    if known {
        drawn(window);
    }
}

pub(crate) fn removing(window: &Window) {
    let id = window.window_handle().window_id();
    WINDOWS.with_borrow_mut(|e| e.retain(|e| e.id != id));
}

pub(crate) fn set_input_region(window: &Window, region: Option<&[gpui::Bounds<Pixels>]>) {
    window.set_input_region(region);
}
