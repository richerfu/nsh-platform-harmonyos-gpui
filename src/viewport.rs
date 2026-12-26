//! GPUI gives window-relative logical pixels. Only the overlapping part
//! of a system inset belongs to a surface embedded inside that window.

/// Default HarmonyOS soft-keyboard animation duration in milliseconds.
pub(crate) const DEFAULT_KEYBOARD_DURATION_MS: f32 = 250.0;

/// Computes the surface-local `[top, right, bottom, left, keyboard_height]`
/// insets from the surface bounds inside the GPUI window, the window's safe
/// area insets, and the visual viewport bottom edge (already reduced by any
/// soft keyboard overlap).
///
/// If `visual_bottom` is non-positive while `window_height` is positive (an
/// uninitialized visual viewport during early startup), it falls back to
/// `window_height - ime_bottom` so the whole screen is never reported as
/// covered by the keyboard.
#[cfg_attr(target_env = "ohos", allow(dead_code))]
pub(crate) fn overlap(
    [x, y, width, height]: [f32; 4],
    [window_width, window_height]: [f32; 2],
    [top, right, bottom, left]: [f32; 4],
    visible_bottom: f32,
) -> [f32; 5] {
    overlap_with_ime(
        [x, y, width, height],
        [window_width, window_height],
        [top, right, bottom, left],
        visible_bottom,
        0.0,
    )
}

/// Like [`overlap`], also incorporating an explicit `ime_bottom` inset reported
/// by `WindowInsets::ime.bottom` when the platform exposes it separately from
/// `visual_viewport_bounds()`.
pub(crate) fn overlap_with_ime(
    [x, y, width, height]: [f32; 4],
    [window_width, window_height]: [f32; 2],
    [top, right, bottom, left]: [f32; 4],
    visible_bottom: f32,
    ime_bottom: f32,
) -> [f32; 5] {
    let across = |n: f32| n.max(0.0).min(width);
    let down = |n: f32| n.max(0.0).min(height);
    let ime_limit = (window_height - ime_bottom.max(0.0)).max(0.0);
    let effective_bottom = if visible_bottom > 0.0 && visible_bottom.is_finite() {
        visible_bottom.min(ime_limit)
    } else if window_height > 0.0 {
        ime_limit
    } else {
        0.0
    };
    [
        down(top - y),
        across(x + width - (window_width - right)),
        down(y + height - (window_height - bottom)),
        across(left - x),
        down(y + height - effective_bottom),
    ]
}

/// Keyboard animation duration (ms) for NSH's `Environment::keyboard_duration`:
/// `0` on desktop or when reduced motion is enabled, `250ms` on mobile.
pub(crate) fn keyboard_duration(desktop: bool, reduce_motion: bool) -> f32 {
    if desktop || reduce_motion {
        0.0
    } else {
        DEFAULT_KEYBOARD_DURATION_MS
    }
}

pub(crate) fn font_scale(scale: f64) -> f32 {
    let scale = scale as f32;
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}
