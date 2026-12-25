//! GPUI gives window-relative logical pixels. Only the overlapping part
//! of a system inset belongs to a surface embedded inside that window.

pub(crate) fn overlap(
    [x, y, width, height]: [f32; 4],
    [window_width, window_height]: [f32; 2],
    [top, right, bottom, left]: [f32; 4],
    visible_bottom: f32,
) -> [f32; 5] {
    let across = |n: f32| n.max(0.0).min(width);
    let down = |n: f32| n.max(0.0).min(height);
    [
        down(top - y),
        across(x + width - (window_width - right)),
        down(y + height - (window_height - bottom)),
        across(left - x),
        down(y + height - visible_bottom),
    ]
}

pub(crate) fn font_scale(scale: f64) -> f32 {
    let scale = scale as f32;
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}
