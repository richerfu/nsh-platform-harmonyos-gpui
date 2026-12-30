//! The ArkTS host owns the native controls. Its callbacks never hold GPUI
//! objects. Session and target numbers retire stale callbacks across reloads.
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicU32, Ordering},
};

use futures_channel::oneshot;
use napi_derive_ohos::napi;
use napi_ohos::{
    Status,
    bindgen_prelude::Function,
    threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode},
};
use raw_window_handle::HasWindowHandle;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

type Dispatch = ThreadsafeFunction<String, (), String, Status, false>;
pub(crate) struct Host {
    pub(crate) session: u32,
    dispatch: Dispatch,
    requests: Mutex<FxHashMap<u32, oneshot::Sender<Value>>>,
    picks: Mutex<FxHashMap<u32, oneshot::Sender<Vec<crate::services::picker_core::PickedHandle>>>>,
    windows: Mutex<Vec<i64>>,
    pub(crate) web: bool,
    pub(crate) capabilities: crate::services::session::Capabilities,
    #[cfg(feature = "speech")]
    pub(crate) speech: bool,
}

static CURRENT: Mutex<Option<Arc<Host>>> = Mutex::new(None);
static FULLSCREEN: AtomicU32 = AtomicU32::new(0);
pub(crate) fn exit_fullscreen_video() -> bool {
    let id = FULLSCREEN.swap(0, Ordering::AcqRel);
    id != 0 && send(json!({"kind":"exit-video","target":id}))
}

static NEXT: AtomicU32 = AtomicU32::new(1);
static LAST_ENV_UPDATE: Mutex<Option<Value>> = Mutex::new(None);
static LAST_WINDOW_METRICS: LazyLock<Mutex<FxHashMap<i64, Value>>> =
    LazyLock::new(Default::default);
#[cfg(feature = "dev")]
static PENDING_DEV_URL: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn cached_env_update() -> Option<Value> {
    LAST_ENV_UPDATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub(crate) fn cached_window_metrics() -> Vec<Value> {
    LAST_WINDOW_METRICS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect()
}

#[cfg(feature = "dev")]
pub(crate) fn take_dev_url() -> Option<String> {
    PENDING_DEV_URL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

pub(crate) fn token() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn host() -> Option<Arc<Host>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Host {
    pub(crate) fn session_id(&self) -> u32 {
        self.session
    }
    pub(crate) fn send(&self, msg: Value) -> bool {
        self.dispatch
            .call(msg.to_string(), ThreadsafeFunctionCallMode::NonBlocking)
            == Status::Ok
    }
}

pub(crate) fn send(msg: Value) -> bool {
    host().is_some_and(|h| h.send(msg))
}

#[napi]
pub(crate) fn gpui_connect(
    dispatch: Function<'_, String, ()>,
    speech: bool,
    web: bool,
    capabilities: Option<String>,
) -> napi_ohos::Result<u32> {
    let dispatch = dispatch
        .build_threadsafe_function::<String>()
        .callee_handled::<false>()
        .build()?;
    let session = token();
    let host = Arc::new(Host {
        session,
        dispatch,
        requests: Mutex::default(),
        picks: Mutex::default(),
        windows: Mutex::new(vec![0]),
        web,
        capabilities: crate::services::session::Capabilities::new(capabilities),
        #[cfg(feature = "speech")]
        speech,
    });
    let old = CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(host.clone());
    if let Some(old) = old {
        crate::services::session::closed(old.session);
    }
    crate::services::session::created(&host, speech);
    crate::rt::invoke(crate::system::refresh_bridge_capabilities);
    Ok(session)
}

#[napi]
pub(crate) fn gpui_disconnect(session: u32) {
    let mut slot = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|h| h.session == session) {
        slot.take();
        FULLSCREEN.store(0, Ordering::Release);
        drop(slot);
        crate::services::session::closed(session);
        crate::rt::invoke(crate::system::refresh_bridge_capabilities);
    }
}

#[napi]
pub(crate) fn gpui_windows(session: u32, ids: Vec<i64>) {
    if let Some(host) = host().filter(|h| h.session == session) {
        *host.windows.lock().unwrap_or_else(|e| e.into_inner()) = ids;
        crate::rt::invoke(crate::window::flush_pending_native);
    }
}

/// GPUI, the Ability and WindowManager each use separate id spaces.
/// Match the live XComponent handles instead of relying on creation order.
pub(crate) fn window_id(app: &crate::OpenHarmonyApp, window: &gpui::Window) -> Option<i64> {
    let raw = HasWindowHandle::window_handle(window).ok()?.as_raw();
    let matches = |&id: &i64| {
        app.native_window_for(id)
            .and_then(|w| w.raw_window_handle())
            == Some(raw)
    };
    if matches(&0) {
        return Some(0);
    }
    let host = host()?;
    let found = host
        .windows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .find(matches);
    if found.is_none() {
        host.send(json!({"kind":"windows"}));
    }
    found
}

#[napi]
pub(crate) fn gpui_event(session: u32, target: u32, phase: String, payload: String) {
    if !host().is_some_and(|h| h.session == session) {
        return;
    }
    let Ok(data) = serde_json::from_str::<Value>(&payload) else {
        return;
    };
    if phase == "video-fullscreen" {
        if data["active"] == true {
            FULLSCREEN.store(target, Ordering::Release);
        } else {
            let _ = FULLSCREEN.compare_exchange(target, 0, Ordering::AcqRel, Ordering::Acquire);
        }
        return;
    }
    if phase == "dev-url" {
        #[cfg(feature = "dev")]
        if let Some(url) = data["url"].as_str().and_then(crate::hap::normalize_dev_url) {
            *PENDING_DEV_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url);
            crate::rt::invoke(move || {
                crate::rt::on_app(move |cx| {
                    let views: Vec<_> = cx
                        .windows()
                        .into_iter()
                        .filter_map(|handle| handle.downcast::<crate::AppView>())
                        .collect();
                    if views.is_empty() {
                        return;
                    }
                    let Some(url) = take_dev_url() else {
                        return;
                    };
                    for handle in views {
                        let _ = handle.update(cx, |view, _, cx| {
                            view.connect_dev_server(url.clone(), cx);
                        });
                    }
                });
            });
        }
        return;
    }
    if phase == "service" {
        if let Some(host) = host().filter(|h| h.session == session) {
            let pending = host
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&target);
            if let Some(tx) = pending {
                let _ = tx.send(data);
            }
        }
        return;
    }
    #[cfg(feature = "speech")]
    if phase == "speech" {
        crate::services::speech::from_gpui(target, data);
        return;
    }
    if phase == "env-update" {
        *LAST_ENV_UPDATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(data.clone());
    } else if phase == "window-metrics"
        && let Some(wid) = data["windowId"].as_i64()
    {
        let mut map = LAST_WINDOW_METRICS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(wid).or_insert_with(|| json!({ "windowId": wid }));
        if let (Some(dst), Some(src)) = (entry.as_object_mut(), data.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    } else if phase == "open-url" {
        if let Some(url) = data["url"].as_str().filter(|s| !s.is_empty()) {
            let owned = url.to_owned();
            crate::rt::invoke(move || crate::ohos::deliver_open_url(owned));
        }
        return;
    }
    crate::rt::invoke(move || {
        if host().is_some_and(|h| h.session == session) {
            match phase.as_str() {
                "tray" => {
                    if let Some(surface) = crate::surface::Surface::by_key(u64::from(target)) {
                        let id = data["id"].as_u64().unwrap_or_default() as u32;
                        let role = data["role"]
                            .as_str()
                            .and_then(crate::services::menu_wire::parse_role);
                        crate::chrome::choose(&surface, id, role);
                    }
                }
                "reopen" => {
                    crate::chrome::reopen_all();
                }
                "env-update" => {
                    crate::system::apply_host_env_update(&data);
                }
                "window-metrics" => {
                    crate::window::native_metrics(&data);
                }
                "notification" => {
                    if let Some(pressed) = data["pressed"].as_str() {
                        crate::system::notification_pressed(target, pressed);
                    }
                }
                "quit-system" => {
                    let token = data["token"].as_u64().unwrap_or_default() as u32;
                    crate::chrome::system_quit_request(token);
                }
                "quit-timeout" => {
                    let token = data["token"].as_u64().unwrap_or_default() as u32;
                    crate::chrome::system_quit_timeout(token);
                }
                "slots-reset" => {
                    crate::native::slots_reset();
                }
                _ => {
                    crate::native::event(target, &phase, &data);
                }
            }
        }
    });
}

#[derive(serde::Deserialize)]
struct PickMetaWire {
    name: String,
    mime: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

/// Receives picked file descriptors synchronously from ArkTS and duplicates them
/// before ArkTS closes its `fs.File` handles in `finally`.
#[napi]
pub(crate) fn gpui_picked(session: u32, target: u32, fds: Vec<i32>, meta: String) {
    let Some(host) = host().filter(|h| h.session == session) else {
        return;
    };
    let meta_items: Vec<PickMetaWire> = serde_json::from_str(&meta).unwrap_or_default();
    let mut handles = Vec::with_capacity(fds.len());
    for (idx, fd) in fds.into_iter().enumerate() {
        let m = meta_items.get(idx);
        let name = m
            .map(|item| item.name.clone())
            .unwrap_or_else(|| format!("file_{idx}"));
        let mime = m.and_then(|item| item.mime.clone());
        let width = m.and_then(|item| item.width);
        let height = m.and_then(|item| item.height);
        if let Ok(handle) =
            crate::services::picker_core::retain_picked_fd(fd, name, mime, width, height)
        {
            handles.push(handle);
        }
    }
    if let Some(tx) = host
        .picks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&target)
    {
        let _ = tx.send(handles);
    }
}

pub(crate) async fn pick(
    mut command: Value,
) -> Result<Vec<crate::services::picker_core::PickedHandle>, String> {
    let (tx, rx) = oneshot::channel();
    let id = token();
    if let Some(obj) = command.as_object_mut() {
        obj.insert("target".into(), json!(id));
    }
    {
        let host = host().ok_or("HarmonyOS picker host unavailable")?;
        host.picks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if !host.send(command) {
            host.picks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err("HarmonyOS picker dispatch failed".into());
        }
    }
    rx.await
        .map_err(|_| "HarmonyOS picker session closed".to_owned())
}

#[napi]
pub(crate) fn gpui_allow(session: u32, target: u32, kind: String, value: String) -> bool {
    host().is_some_and(|h| h.session == session) && crate::native::allowed(target, &kind, &value)
}

/// Declares the ArkTS plugin that owns the native overlay in DefaultXComponent.
pub(crate) struct NativePlugin;

impl openharmony_ability::BridgePlugin for NativePlugin {
    type Mode = openharmony_ability::AsyncBridge;
    const ID: &'static str = "nsh.native";
}

pub(crate) async fn service(request: Value) -> Result<Value, String> {
    let (tx, rx) = oneshot::channel();
    let id = token();
    {
        let host = host().ok_or("HarmonyOS service host unavailable")?;
        host.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if !host.send(json!({"kind":"service","target":id,"request":request})) {
            host.requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err("HarmonyOS service dispatch failed".into());
        }
    }
    let reply = rx.await.map_err(|_| "HarmonyOS service session closed")?;
    if let Some(error) = reply["error"].as_str() {
        return Err(error.to_owned());
    }
    Ok(reply)
}

/// Content presented by the configured HarmonyOS share provider.
#[derive(Default, Debug)]
pub struct ShareRequest {
    /// Optional share sheet title.
    pub title: Option<String>,
    /// Plain text to share.
    pub text: Option<String>,
    /// A web link to include.
    pub uri: Option<String>,
    /// Files the application wants to share.
    pub paths: Vec<std::path::PathBuf>,
}

/// The provider's final phase and selected destination, if reported.
#[derive(Debug)]
pub struct ShareOutcome {
    /// Final phase returned by the share provider.
    pub phase: String,
    /// Selected share destination when available.
    pub target: Option<String>,
}

/// Open the native share sheet from an embedded Rust application.
pub async fn share(request: ShareRequest) -> Result<ShareOutcome, String> {
    let result = service(json!({
        "op": "share", "title": request.title, "text": request.text,
        "uri": request.uri, "paths": request.paths
    }))
    .await?;
    Ok(ShareOutcome {
        phase: result["phase"]
            .as_str()
            .ok_or("Missing share result")?
            .to_owned(),
        target: result["text"].as_str().map(str::to_owned),
    })
}

#[napi(object)]
pub(crate) struct TabSvgIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: napi_ohos::bindgen_prelude::Uint8Array,
}

#[napi]
pub(crate) fn gpui_tab_icon(markup: String, max_px: u32) -> Option<TabSvgIcon> {
    if markup.is_empty() || markup.len() > 256 * 1024 {
        return None;
    }
    let raster = nsh_core::svg::rasterize(markup.as_bytes(), max_px.clamp(1, 256)).ok()?;
    Some(TabSvgIcon {
        width: raster.width,
        height: raster.height,
        pixels: raster.pixels.into(),
    })
}
