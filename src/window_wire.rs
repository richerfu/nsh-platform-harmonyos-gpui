//! Pure serialization of HarmonyOS `window-apply` payloads from merged
//! `WindowAttributes` + changed patches, shared between `window::native` and
//! host unit tests.

use nsh_core::desktop::{
    TitleBarControls, TitleBarStyle, WindowAttributes, WindowFrameStyle, WindowLevel,
    WindowPointerEvents,
};
use serde_json::{Map, Value, json};

/// Builds a `windowApply` JSON object for `window_id` from the complete
/// `merged` window attributes and the incremental `patch` that triggered the
/// update.
///
/// Button and decoration flags (`decorVisible`, `buttonsVisible`, `maximizable`,
/// `minimizable`, `closable`) are always emitted together from `merged` whenever
/// any of them or `frame`/`title_bar` changes so ArkTS never resets previously
/// disabled buttons via `?? true`. Explicit `Some(None)` on `min_size`/`max_size`
/// emits `clearMinSize`/`clearMaxSize`.
///
/// Returns `None` if no HarmonyOS-relevant fields changed in `patch`.
pub(crate) fn build_window_apply_payload(
    window_id: i64,
    scale: f32,
    merged: &WindowAttributes,
    patch: &WindowAttributes,
) -> Option<Value> {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let mut payload = Map::new();
    payload.insert("windowId".into(), json!(window_id));

    if patch.capture.is_some()
        && let Some(capture) = merged.capture
    {
        payload.insert("capture".into(), json!(capture));
    }
    if patch.level.is_some()
        && let Some(level) = merged.level
    {
        let topmost = matches!(level, WindowLevel::Floating | WindowLevel::AboveDock);
        payload.insert("topmost".into(), json!(topmost));
    }
    if patch.resizable.is_some()
        && let Some(resizable) = merged.resizable
    {
        payload.insert("resizable".into(), json!(resizable));
    }
    if patch.pointer_events.is_some()
        && let Some(pointer) = merged.pointer_events
    {
        let touchable = pointer != WindowPointerEvents::None;
        payload.insert("touchable".into(), json!(touchable));
    }
    if let Some(opt_min) = patch.min_size {
        match opt_min {
            Some(min) => {
                payload.insert("minWidth".into(), json!((min.width.0 * scale).round()));
                payload.insert("minHeight".into(), json!((min.height.0 * scale).round()));
            }
            None => {
                payload.insert("clearMinSize".into(), json!(true));
            }
        }
    }
    if let Some(opt_max) = patch.max_size {
        match opt_max {
            Some(max) => {
                payload.insert("maxWidth".into(), json!((max.width.0 * scale).round()));
                payload.insert("maxHeight".into(), json!((max.height.0 * scale).round()));
            }
            None => {
                payload.insert("clearMaxSize".into(), json!(true));
            }
        }
    }

    let decor_or_buttons_changed = patch.frame.is_some()
        || patch.title_bar.is_some()
        || patch.maximizable.is_some()
        || patch.minimizable.is_some()
        || patch.closable.is_some();

    if decor_or_buttons_changed {
        let frameless = merged.frame == Some(WindowFrameStyle::None);
        let bar = merged.title_bar.as_ref();
        let hidden_bar = bar.is_some_and(|b| b.style == TitleBarStyle::Hidden);
        let app_controls = bar.is_some_and(|b| b.controls == TitleBarControls::App);
        let decor_visible = !frameless && !hidden_bar;
        let buttons_visible = !frameless && !app_controls;

        if patch.frame.is_some() || patch.title_bar.is_some() {
            payload.insert("decorVisible".into(), json!(decor_visible));
            if let Some(h) = bar.and_then(|b| b.height) {
                payload.insert("decorHeight".into(), json!(h.0));
            }
        }
        payload.insert("buttonsVisible".into(), json!(buttons_visible));
        payload.insert(
            "maximizable".into(),
            json!(merged.maximizable.unwrap_or(true)),
        );
        payload.insert(
            "minimizable".into(),
            json!(merged.minimizable.unwrap_or(true)),
        );
        payload.insert("closable".into(), json!(merged.closable.unwrap_or(true)));
    }

    (payload.len() > 1).then_some(Value::Object(payload))
}
