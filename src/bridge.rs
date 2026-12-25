//! The ArkTS host owns the native controls. Its callbacks never hold GPUI
//! objects. Session and target numbers retire stale callbacks across reloads.
use std::sync::{
    Arc, Mutex,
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
    windows: Mutex<Vec<i64>>,
    pub(crate) web: bool,
    #[cfg(feature = "speech")]
    pub(crate) speech: bool,
}

static CURRENT: Mutex<Option<Arc<Host>>> = Mutex::new(None);
static NEXT: AtomicU32 = AtomicU32::new(1);

pub(crate) fn token() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn host() -> Option<Arc<Host>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

impl Host {
    #[cfg(feature = "speech")]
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
        windows: Mutex::new(vec![0]),
        web,
        #[cfg(feature = "speech")]
        speech,
    });
    let old = CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(host);
    if let Some(old) = old {
        crate::services::speech::on_session_closed(old.session);
    }
    crate::services::speech::on_session_created(speech);
    Ok(session)
}

#[napi]
pub(crate) fn gpui_disconnect(session: u32) {
    let mut slot = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|h| h.session == session) {
        slot.take();
        drop(slot);
        crate::services::speech::on_session_closed(session);
    }
}

#[napi]
pub(crate) fn gpui_windows(session: u32, ids: Vec<i64>) {
    if let Some(host) = host().filter(|h| h.session == session) {
        *host.windows.lock().unwrap_or_else(|e| e.into_inner()) = ids;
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
    crate::rt::invoke(move || {
        if host().is_some_and(|h| h.session == session) {
            if phase == "tray" {
                if let Some(surface) = crate::surface::Surface::by_key(u64::from(target)) {
                    let id = data["id"].as_u64().unwrap_or_default() as u32;
                    let role = data["role"]
                        .as_str()
                        .and_then(crate::services::menu_wire::parse_role);
                    crate::chrome::choose(&surface, id, role);
                }
            } else {
                crate::native::event(target, &phase, &data);
            }
        }
    });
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
