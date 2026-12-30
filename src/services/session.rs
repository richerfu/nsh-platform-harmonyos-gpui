//! Keep native service requests bound to the host that accepted them.
use super::{camera, location, photos, push, share, speech};
pub(crate) use crate::bridge::Host as Services;
use crate::bridge::host;
use napi_derive_ohos::napi;
use napi_ohos::{Env, bindgen_prelude::Object};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostCommand {
    pub(crate) kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) open_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) element_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) surface_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) system: Option<super::system::SystemCommand>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) anchor: Option<[f32; 4]>,
}

pub(crate) struct Capabilities {
    flags: Value,
    foreground: AtomicBool,
}
impl Capabilities {
    pub(crate) fn new(raw: Option<String>) -> Self {
        Self {
            flags: raw
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default(),
            foreground: AtomicBool::new(true),
        }
    }
}

impl Services {
    fn enabled(&self, key: &str) -> bool {
        self.capabilities.flags[key] == true
    }
    pub(crate) fn raw_cache_dir(&self) -> &Path {
        Path::new(
            self.capabilities.flags["cacheDir"]
                .as_str()
                .unwrap_or_default(),
        )
    }
    pub(crate) fn raw_files_dir(&self) -> &Path {
        Path::new(
            self.capabilities.flags["filesDir"]
                .as_str()
                .unwrap_or_default(),
        )
    }
    #[cfg(feature = "location")]
    pub(crate) fn is_location_available(&self) -> bool {
        self.enabled("location")
    }
    #[cfg(feature = "camera")]
    pub(crate) fn is_camera_picker_available(&self) -> bool {
        self.enabled("camera") && !self.raw_cache_dir().as_os_str().is_empty()
    }
    #[cfg(feature = "photos")]
    pub(crate) fn is_photos_available(&self) -> bool {
        self.enabled("photos")
    }
    #[cfg(feature = "share")]
    pub(crate) fn is_share_available(&self) -> bool {
        self.enabled("share")
    }
    pub(crate) fn is_foreground(&self) -> bool {
        self.capabilities.foreground.load(Ordering::Acquire)
    }
    pub(crate) fn send_host_command(&self, command: HostCommand) -> Result<(), String> {
        if get(self.session).is_err() {
            return Err("OHOS host closed".into());
        }
        #[cfg(feature = "share")]
        if matches!(command.kind.as_str(), "share-show" | "share-cancel") {
            let session = self.session;
            // Queue both show and cancel in registration order, even for
            // unanchored requests. Resolve the transform on the GPUI thread.
            // The ArkTS callback
            // must never block that thread waiting for a synchronous bounds query.
            crate::rt::invoke(move || {
                let Ok(host) = get(session) else {
                    return;
                };
                let mut command = command;
                command.anchor = share_anchor(&command);
                if !host.send(json!({"kind":"extra","extra":command})) {
                    share::handle_event(
                        session,
                        command.open_id.unwrap_or_default(),
                        super::system::SystemEvent {
                            phase: None,
                            text: None,
                            error: Some("share dispatch failed".into()),
                            code: None,
                        },
                    );
                }
            });
            return Ok(());
        }
        self.send(json!({"kind":"extra","extra":command}))
            .then_some(())
            .ok_or_else(|| "OHOS host dispatch failed".into())
    }
}

#[cfg(feature = "share")]
pub(crate) struct EngineOwner(pub(crate) u64);
#[cfg(feature = "share")]
impl EngineOwner {
    pub(crate) fn surface_id(&self) -> Option<u32> {
        self.0.try_into().ok()
    }
    pub(crate) fn host(&self) -> Option<Arc<Services>> {
        host()
    }
}

static STARTED: AtomicBool = AtomicBool::new(false);
pub(crate) fn any_active_session(foreground: bool) -> Result<Arc<Services>, bool> {
    host()
        .filter(|h| !foreground || h.is_foreground())
        .ok_or_else(|| STARTED.load(Ordering::Acquire))
}
pub(crate) fn get(id: u32) -> Result<Arc<Services>, ()> {
    host().filter(|h| h.session == id).ok_or(())
}
#[cfg(feature = "push")]
pub(crate) fn any_push_session() -> Option<Arc<Services>> {
    host().filter(|h| h.enabled("push"))
}
#[cfg(feature = "push")]
pub(crate) fn any_session_push_available() -> bool {
    any_push_session().is_some()
}
pub(crate) fn created(h: &Arc<Services>, speech_enabled: bool) {
    STARTED.store(true, Ordering::Release);
    speech::on_session_created(speech_enabled);
    camera::on_session_created();
    location::on_session_created(
        h.enabled("locationAsked"),
        h.capabilities.flags["locationStatus"]
            .as_str()
            .map(str::to_owned),
    );
    photos::on_session_created(h, h.enabled("photos"), h.enabled("photosAsked"));
    share::on_session_created();
    push::on_session_created(h.enabled("push"));
}
pub(crate) fn closed(id: u32) {
    speech::on_session_closed(id);
    camera::on_session_closed(id);
    photos::on_session_closed(id);
    location::on_session_closed(id);
    push::on_session_closed(id);
    share::on_session_closed(id);
    crate::extensions::on_session_closed(id);
}

#[napi]
pub(crate) fn gpui_foreground(session_id: u32, foreground: bool) {
    if let Ok(h) = get(session_id) {
        h.capabilities
            .foreground
            .store(foreground, Ordering::Release);
    }
}

#[napi]
pub(crate) fn nsh_location_permission_event(
    session_id: u32,
    key: u32,
    asked: bool,
    prompted: bool,
    status: Option<String>,
) {
    if get(session_id).is_ok() {
        crate::services::location::handle_permission_event(key, asked, prompted, status);
    }
}

#[napi]
pub(crate) fn nsh_share_event(
    session_id: u32,
    key: u32,
    value: crate::services::system::SystemEvent,
) {
    if get(session_id).is_ok() {
        crate::services::share::handle_event(session_id, key, value);
    }
}

#[napi]
pub(crate) fn nsh_location_status_event(session_id: u32, status: Option<String>) {
    if get(session_id).is_ok() {
        crate::services::location::handle_status_event(status);
    }
}

#[napi]
pub(crate) fn nsh_location_enabled_event(session_id: u32, enabled: bool) {
    if get(session_id).is_ok() {
        crate::services::location::handle_enabled_event(enabled);
    }
}

#[napi]
pub(crate) fn nsh_camera_event(
    session_id: u32,
    key: u32,
    phase: String,
    file: Option<crate::services::system::PickedDescriptor>,
    error: Option<String>,
) {
    let handle = file.and_then(|descriptor| {
        descriptor
            .retain()
            .map_err(|err| log::warn!("OHOS camera photo descriptor: {err}"))
            .ok()
    });
    if get(session_id).is_ok() {
        crate::services::camera::handle_event(key, &phase, handle, error);
    }
}

#[napi]
pub(crate) fn nsh_photos_access_result(
    session_id: u32,
    request_id: u32,
    granted: bool,
    asked: bool,
    observing: Option<bool>,
) {
    if get(session_id).is_ok() {
        crate::services::photos::handle_access_result(
            session_id, request_id, granted, asked, observing,
        );
    }
}

#[napi]
pub(crate) fn nsh_photos_recent_result(
    session_id: u32,
    request_id: u32,
    assets: Option<Vec<crate::services::photos::PhotosAssetItem>>,
    error_code: Option<i32>,
    error_kind: Option<String>,
    error_message: Option<String>,
) {
    if get(session_id).is_ok() {
        crate::services::photos::handle_recent_result(
            session_id,
            request_id,
            assets,
            error_code,
            error_kind,
            error_message,
        );
    }
}

#[napi]
pub(crate) fn nsh_photos_read_result(
    session_id: u32,
    request_id: u32,
    reply: crate::services::photos::PhotosReadReply,
) {
    if get(session_id).is_ok() {
        crate::services::photos::handle_read_result(session_id, request_id, reply);
    }
}

#[napi]
pub(crate) fn nsh_photos_sync_state(session_id: u32, asked: Option<bool>, observing: Option<bool>) {
    if get(session_id).is_ok() {
        crate::services::photos::handle_sync_state(session_id, asked, observing);
    }
}

#[napi]
pub(crate) fn nsh_photos_change_event(session_id: u32) {
    if get(session_id).is_ok() {
        crate::services::photos::handle_change_event();
    }
}

#[napi]
pub(crate) fn nsh_push_event(
    event: crate::services::push::PushEventPayload,
) -> crate::services::push::PushEventReply {
    crate::services::push::handle_event(event)
}

#[napi]
pub(crate) fn nsh_run_ui_task(
    env: Env,
    session_id: u32,
    task_id: u32,
    #[napi(ts_arg_type = "import('@ohos.arkui.UIContext').UIContext")] ui_context: Object<'_>,
    bundle_name: String,
    module_name: Option<String>,
) {
    if get(session_id).is_err() {
        return;
    }
    let module_name = module_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("entry");
    crate::extensions::run_ui_task(&env, task_id, ui_context, &bundle_name, module_name);
}

#[napi]
pub(crate) fn nsh_ability_result(
    session_id: u32,
    request_id: u32,
    ok: bool,
    payload: Option<String>,
    code: Option<i32>,
    message: Option<String>,
) {
    if get(session_id).is_err() {
        return;
    }
    crate::extensions::complete_ability_result(request_id, ok, payload, code, message);
}

#[napi]
pub(crate) fn nsh_ability_want(kind: String, payload: String) {
    crate::extensions::deliver_ability_want(&kind, &payload);
}

#[cfg(feature = "share")]
fn share_anchor(cmd: &HostCommand) -> Option<[f32; 4]> {
    let surface = crate::surface::Surface::by_key(cmd.surface_id?.into())?;
    let view = surface.view(cmd.element_id?.try_into().ok()?)?;
    let transform = view.to_root()?;
    let size = view.state().frame.size;
    let w = size.width.0;
    let h = size.height.0;
    let (x, y, width, height) = transform.bounds(0., 0., w, h)?;
    let (ox, oy) = surface.origin.get();
    Some([x + ox, y + oy, width, height])
}
