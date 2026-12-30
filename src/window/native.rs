//! HarmonyOS window attributes, title bar metrics, and native lifecycle
//! bridged through `NativeHost.ets` and `gpui-ohos`.

use std::cell::RefCell;

use gpui::{AnyWindowHandle, Window};
use nsh_core::{
    Points,
    desktop::{TitleBarControls, TitleBarStyle, WindowAttributes, WindowKind},
    geometry::Edges,
};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy)]
struct NativeWindowMetrics {
    title_bar: Option<Edges<Points>>,
    minimized: bool,
    visible: bool,
}

impl Default for NativeWindowMetrics {
    fn default() -> Self {
        Self {
            title_bar: None,
            minimized: false,
            visible: true,
        }
    }
}

#[derive(Default)]
struct PendingNativeOps {
    /// Complete merged attributes waiting for `ohos_window_id` to resolve.
    apply: Option<WindowAttributes>,
    /// Queued origin move `(x, y)` in logical vp.
    origin: Option<(Option<f32>, Option<f32>)>,
    /// Queued click-through toggle.
    click_through: Option<bool>,
}

thread_local! {
    static REGIONS: RefCell<FxHashMap<i64,Regions>>=RefCell::default();
    static METRICS: RefCell<FxHashMap<i64, NativeWindowMetrics>> = RefCell::default();
    static PENDING: RefCell<FxHashMap<AnyWindowHandle, PendingNativeOps>> = RefCell::default();
}

/// Resolves the OpenHarmony WindowManager id for `window` (`0` = main window).
pub(crate) fn window_id(window: &Window) -> Option<i64> {
    let surfaces = crate::surface::Surface::all_live();
    let app = surfaces.iter().find_map(|s| s.ability.as_ref())?;
    crate::bridge::window_id(app, window)
}

/// Receives live SceneBoard title-bar button bounds and window visibility /
/// minimization updates emitted by `NativeHost.ets`.
pub(crate) fn on_metrics(data: &Value) {
    let Some(window_id) = data["windowId"].as_i64() else {
        return;
    };
    if let Some(raw) = data.get("regions")
        && let Ok(regions) = serde_json::from_value::<Regions>(raw.clone())
    {
        REGIONS.with(|map| map.borrow_mut().insert(window_id, regions));
    }
    METRICS.with(|map| {
        let mut map = map.borrow_mut();
        let entry = map.entry(window_id).or_default();
        if let Some(top) = data["titleBarTop"].as_f64() {
            let right = data["titleBarRight"].as_f64().unwrap_or(0.0);
            let left = data["titleBarLeft"].as_f64().unwrap_or(0.0);
            entry.title_bar = Some(Edges {
                top: Points(top as f32),
                right: Points(right as f32),
                bottom: Points(0.0),
                left: Points(left as f32),
            });
        }
        if let Some(minimized) = data["minimized"].as_bool() {
            entry.minimized = minimized;
        }
        if let Some(visible) = data["visible"].as_bool() {
            entry.visible = visible;
        }
    });
}

/// Returns real SceneBoard title bar insets for `window`, if reported.
pub(crate) fn title_bar_insets(window: &Window) -> Option<Edges<Points>> {
    let id = window_id(window)?;
    METRICS.with(|map| map.borrow().get(&id).and_then(|m| m.title_bar))
}

fn send_apply_payload(window_id: i64, payload: Value) {
    crate::bridge::send(json!({
        "kind": "window-apply",
        "target": 0,
        "window": window_id,
        "windowApply": payload,
    }));
}

fn send_origin(window_id: i64, window: &Window, x: Option<f32>, y: Option<f32>) {
    let origin = window.bounds().origin;
    let target_x = x.unwrap_or_else(|| f32::from(origin.x));
    let target_y = y.unwrap_or_else(|| f32::from(origin.y));
    crate::bridge::send(json!({
        "kind": "window-move",
        "target": 0,
        "window": window_id,
        "windowMove": {
            "windowId": window_id,
            "x": target_x,
            "y": target_y,
        }
    }));
}

fn send_click_through(window_id: i64, through: bool) {
    crate::bridge::send(json!({
        "kind": "window-apply",
        "target": 0,
        "window": window_id,
        "windowApply": {
            "windowId": window_id,
            "touchable": !through,
        }
    }));
}

/// Replays queued native window operations for `window` once `window_id` resolves.
pub(crate) fn flush_pending(window: &Window) {
    let handle = window.window_handle();
    let has_pending = PENDING.with(|map| map.borrow().contains_key(&handle));
    if !has_pending {
        return;
    }
    let Some(id) = window_id(window) else {
        return;
    };
    let Some(pending) = PENDING.with(|map| map.borrow_mut().remove(&handle)) else {
        return;
    };
    let scale = window.scale_factor().max(1.0);
    if let Some(merged) = pending.apply
        && let Some(payload) =
            crate::window_wire::build_window_apply_payload(id, scale, &merged, &merged)
    {
        send_apply_payload(id, payload);
    }
    if let Some(through) = pending.click_through {
        send_click_through(id, through);
    }
    if let Some((x, y)) = pending.origin {
        send_origin(id, window, x, y);
    }
}

/// Replays queued native window operations across all windows awaiting native IDs.
pub(crate) fn flush_all_pending() {
    let handles: Vec<AnyWindowHandle> = PENDING.with(|map| map.borrow().keys().copied().collect());
    if handles.is_empty() {
        return;
    }
    crate::rt::on_app(move |cx| {
        for handle in handles {
            let still_open = handle
                .update(cx, |_, window, _| flush_pending(window))
                .is_ok();
            if !still_open {
                PENDING.with(|map| {
                    map.borrow_mut().remove(&handle);
                });
            }
        }
    });
}

/// Applies HarmonyOS window attributes (`capture`, `level`, size limits,
/// `resizable`/`minimizable`/`maximizable`/`closable`, `pointer_events`,
/// `frame`/`title_bar`) from `merged` and incremental `patch` via `NativeHost.ets`.
/// If `window_id` has not attached yet, queues `merged` for automatic replay.
pub(crate) fn apply(window: &Window, merged: &WindowAttributes, patch: &WindowAttributes) {
    let handle = window.window_handle();
    let Some(id) = window_id(window) else {
        PENDING.with(|map| {
            let mut map = map.borrow_mut();
            let entry = map.entry(handle).or_default();
            entry.apply = Some(merged.clone());
        });
        return;
    };
    let had_pending = PENDING.with(|map| map.borrow_mut().remove(&handle));
    let scale = window.scale_factor().max(1.0);
    let effective_patch = if had_pending
        .as_ref()
        .and_then(|p| p.apply.as_ref())
        .is_some()
    {
        merged
    } else {
        patch
    };
    if let Some(payload) =
        crate::window_wire::build_window_apply_payload(id, scale, merged, effective_patch)
    {
        send_apply_payload(id, payload);
    }
    if let Some(pending) = had_pending {
        if let Some(through) = pending.click_through {
            send_click_through(id, through);
        }
        if let Some((x, y)) = pending.origin {
            send_origin(id, window, x, y);
        }
    }
}

/// The window manager draws the frame.
pub(crate) fn set_scheme(_window: &Window, _dark: Option<bool>) {}

/// Applies title bar visibility and native SceneBoard caption button visibility
/// using the full merged attributes so previously disabled buttons or
/// `TitleBarControls::App` are never reset.
pub(crate) fn set_title_bar_with_height(
    window: &mut Window,
    merged: &WindowAttributes,
    style: TitleBarStyle,
    frameless: bool,
    height: Option<f32>,
) {
    let hide = frameless || style == TitleBarStyle::Hidden;
    window.request_decorations(if hide {
        gpui::WindowDecorations::Client
    } else {
        gpui::WindowDecorations::Server
    });
    let app_controls = merged
        .title_bar
        .as_ref()
        .is_some_and(|b| b.controls == TitleBarControls::App);
    let Some(id) = window_id(window) else {
        let handle = window.window_handle();
        PENDING.with(|map| {
            map.borrow_mut().entry(handle).or_default().apply = Some(merged.clone());
        });
        return;
    };
    let mut payload = serde_json::Map::new();
    payload.insert("windowId".into(), json!(id));
    payload.insert("decorVisible".into(), json!(!hide));
    payload.insert("buttonsVisible".into(), json!(!frameless && !app_controls));
    payload.insert(
        "maximizable".into(),
        json!(merged.maximizable.unwrap_or(true)),
    );
    payload.insert(
        "minimizable".into(),
        json!(merged.minimizable.unwrap_or(true)),
    );
    payload.insert("closable".into(), json!(merged.closable.unwrap_or(true)));
    if let Some(h) = height {
        payload.insert("decorHeight".into(), json!(h));
    }
    send_apply_payload(id, Value::Object(payload));
}

/// Applies `setWindowTouchable(!through)` via ArkTS (queued if not attached yet).
pub(crate) fn set_click_through(window: &Window, through: bool) {
    if let Some(id) = window_id(window) {
        send_click_through(id, through);
    } else {
        let handle = window.window_handle();
        PENDING.with(|map| {
            map.borrow_mut().entry(handle).or_default().click_through = Some(through);
        });
    }
}

/// GPUI shows its windows as they open.
pub(crate) fn show(_window: &Window, _activate: bool, _keep: bool) {}

/// Cleans up tracked metrics, pending queue, and ArkTS window listeners when a window closes.
pub(crate) fn removing(window: &Window) {
    let handle = window.window_handle();
    PENDING.with(|map| {
        map.borrow_mut().remove(&handle);
    });
    if let Some(id) = window_id(window) {
        METRICS.with(|map| {
            map.borrow_mut().remove(&id);
        });
        if id != 0 {
            crate::bridge::send(json!({
                "kind": "window-unwatch",
                "target": 0,
                "window": id,
            }));
        }
    }
}

/// GPUI's displays, the primary one first.
pub(crate) fn displays(cx: &gpui::App) -> Vec<(gpui::DisplayId, gpui::Bounds<gpui::Pixels>)> {
    super::gpui_displays(cx)
}

#[derive(serde::Deserialize)]
struct Regions {
    display: u64,
    offset: [f32; 2],
    cutouts: Vec<[f32; 4]>,
    creases: Vec<[f32; 4]>,
}

fn logical_rect([x, y, w, h]: [f32; 4]) -> nsh_core::Bounds<Points> {
    nsh_core::Bounds {
        origin: nsh_core::Point::new(Points(x), Points(y)),
        size: nsh_core::Size::new(Points(w), Points(h)),
    }
}

pub(crate) fn reserved_regions(
    window: &Window,
    frame: [f32; 4],
) -> nsh_core::platform::ReservedRegions {
    use nsh_core::platform::{ReservedRegion, ReservedRegionKind as Kind, ReservedRegions};
    let id = window_id(window).unwrap_or_default();
    REGIONS.with(|m| {
        let m = m.borrow();
        let Some(r) = m.get(&id) else {
            return ReservedRegions::default();
        };
        let regions = r
            .cutouts
            .iter()
            .map(|r| (Kind::Occlusion, r))
            .chain(r.creases.iter().map(|r| (Kind::Division, r)))
            .filter_map(|(kind, rect)| {
                crate::viewport::region(frame, *rect)
                    .map(|rect| ReservedRegion::new(kind, logical_rect(rect)))
            });
        ReservedRegions::new(regions)
    })
}

pub(crate) fn cutouts(
    id: gpui::DisplayId,
    bounds: nsh_core::Bounds<Points>,
) -> Vec<nsh_core::Bounds<Points>> {
    REGIONS.with(|m| {
        let m = m.borrow();
        let mut out = Vec::new();
        for r in m.values().filter(|r| gpui::DisplayId::new(r.display) == id) {
            for &[x, y, w, h] in &r.cutouts {
                let rect = logical_rect([
                    bounds.origin.x.0 + x + r.offset[0],
                    bounds.origin.y.0 + y + r.offset[1],
                    w,
                    h,
                ]);
                if !out.contains(&rect) {
                    out.push(rect);
                }
            }
        }
        out
    })
}

pub(crate) fn run_in_background() {}

/// Hides (minimizes) `window` via both GPUI and ArkTS.
pub(crate) fn hide(window: &Window) {
    if let Some(id) = window_id(window) {
        METRICS.with(|map| {
            let mut map = map.borrow_mut();
            let entry = map.entry(id).or_default();
            entry.visible = false;
            entry.minimized = true;
        });
        crate::bridge::send(json!({
            "kind": "window-hide",
            "target": 0,
            "window": id,
        }));
    }
    window.minimize_window();
}

/// Parks the main ability window in background when `QuitMode::Explicit` or tray is active.
pub(crate) fn park_main() {
    METRICS.with(|map| {
        let mut map = map.borrow_mut();
        let entry = map.entry(0).or_default();
        entry.visible = false;
    });
    crate::bridge::send(json!({
        "kind": "window-park",
        "target": 0,
        "window": 0,
    }));
}

/// Restores the main ability window from parked/minimized state.
pub(crate) fn restore_main() {
    METRICS.with(|map| {
        let mut map = map.borrow_mut();
        let entry = map.entry(0).or_default();
        entry.visible = true;
        entry.minimized = false;
    });
    crate::bridge::send(json!({
        "kind": "window-restore",
        "target": 0,
        "window": 0,
    }));
}

pub(crate) fn restore(window: &Window) {
    if let Some(id) = window_id(window) {
        METRICS.with(|map| {
            let mut map = map.borrow_mut();
            let entry = map.entry(id).or_default();
            entry.visible = true;
            entry.minimized = false;
        });
        crate::bridge::send(json!({
            "kind": "window-restore",
            "target": 0,
            "window": id,
        }));
    }
    window.activate_window();
}

pub(crate) fn minimized(window: &Window) -> bool {
    window_id(window)
        .and_then(|id| METRICS.with(|map| map.borrow().get(&id).map(|m| m.minimized)))
        .unwrap_or(false)
}

pub(crate) fn visible(window: &Window) -> bool {
    window_id(window)
        .and_then(|id| METRICS.with(|map| map.borrow().get(&id).map(|m| m.visible)))
        .unwrap_or(true)
}

/// Moves `window` to screen coordinates `(x, y)` in logical vp via `moveWindowTo`.
/// Queued until `window_id` resolves if the native window has not attached yet.
pub(crate) fn set_origin(window: &Window, x: Option<f32>, y: Option<f32>) {
    if let Some(id) = window_id(window) {
        send_origin(id, window, x, y);
    } else {
        let handle = window.window_handle();
        PENDING.with(|map| {
            let mut map = map.borrow_mut();
            let entry = map.entry(handle).or_default();
            entry.origin = match entry.origin {
                Some((px, py)) => Some((x.or(px), y.or(py))),
                None => Some((x, y)),
            };
        });
    }
}

pub(crate) fn bounds_origin(_window: &Window) -> gpui::Point<gpui::Pixels> {
    gpui::Point::default()
}

pub(crate) fn request_attention(window: &Window, _critical: bool) {
    window.request_attention();
}

pub(crate) fn set_parent(
    _window: &Window,
    _parent: Option<&Window>,
    _modal: bool,
    _kind: WindowKind,
) {
}

pub(crate) fn enable(_window: &Window, _enabled: bool) {}
