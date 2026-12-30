//! GPUI owns the layout. The Ability owns the Web and Video nodes.
use super::{AssetBase, DrawCx, Emitter, Geometry, Hosted, Location, Surface, error, locate};
use crate::{
    bridge,
    services::executor::Executor,
    web_downloads,
    web_evaluation::{EvalGuard, Evaluations, JsDone, ScriptHost},
    web_policy::{self, ReceiveAction},
    web_wire::{WebCommand, WebHeader, WebSettings},
};
use base64::Engine as _;
use gpui::Window;
use nsh_core::{
    Command, EventKind, EventPayload, NodeId, PayloadValue, Points, ResizeMode, VideoProps,
    WebProps, WebSource,
    access::{Access, WebHosts, WebMedia, WebOrigin},
    geometry::point,
    web_resource::{WebResourceCancel, WebResourceRequest},
    webview::WebViewOperation,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{Arc, LazyLock, Mutex},
};

struct DownloadSink {
    surface: Weak<Surface>,
    node_id: NodeId,
    in_flight: FxHashSet<String>,
    pending_replies: FxHashSet<String>,
}

thread_local! {
    static ROUTES: RefCell<FxHashMap<u32, Weak<MediaItem>>> = RefCell::default();
    /// Retains `(surface, node_id)` past `MediaItem::close` ONLY while a
    /// WebView has active downloads or pending download replies so teardown
    /// events reach `nsh-core` and then removes the entry on completion.
    static DOWNLOAD_SINKS: RefCell<FxHashMap<u32, DownloadSink>> = RefCell::default();
}

// ArkWeb needs an immediate answer on the ArkTS thread. Never wait on
// the GPUI event loop or borrow a view from that thread.
struct Policy {
    access: Arc<Access>,
    origin: Option<WebOrigin>,
    hosts: Option<WebHosts>,
    schemes: Vec<String>,
    downloads: bool,
}
static POLICIES: LazyLock<Mutex<FxHashMap<u32, Policy>>> = LazyLock::new(Default::default);

pub(crate) fn allowed(target: u32, kind: &str, url: &str) -> bool {
    let policies = POLICIES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = policies.get(&target) else {
        return false;
    };
    match kind {
        "camera" => p.access.allows_web_media(WebMedia::Camera),
        "microphone" => p.access.allows_web_media(WebMedia::Microphone),
        "download" => p.access.allows_webviews() && p.downloads,
        "navigate" => web_policy::allows_navigation(
            &p.access,
            url,
            &p.schemes,
            p.origin.as_ref(),
            p.hosts.as_ref(),
        ),
        _ => false,
    }
}

pub(crate) fn event(target: u32, phase: &str, data: &Value) {
    if let Some(item) = ROUTES.with(|r| r.borrow().get(&target).and_then(Weak::upgrade)) {
        item.receive(phase, data);
        return;
    }
    if matches!(phase, "download-end" | "web-reply") {
        let surface_and_node = DOWNLOAD_SINKS.with(|s| {
            let mut sinks = s.borrow_mut();
            let entry = sinks.get_mut(&target)?;
            let surface = entry.surface.upgrade();
            let node_id = entry.node_id;
            let dl = &data["download"];
            if phase == "download-end" {
                if let Some(id) = dl["id"].as_str() {
                    entry.in_flight.remove(id);
                }
            } else if phase == "web-reply" {
                if let Some(req_id) = dl["requestId"].as_str() {
                    entry.pending_replies.remove(req_id);
                }
                if dl["state"].as_str() == Some("cancel-ok")
                    && let Some(id) = dl["id"].as_str()
                {
                    entry.in_flight.remove(id);
                }
            }
            let done = surface.is_none()
                || (entry.in_flight.is_empty() && entry.pending_replies.is_empty());
            if done {
                sinks.remove(&target);
            }
            surface.map(|surf| (surf, node_id))
        });
        if let Some((surface, node_id)) = surface_and_node {
            dispatch_download_event(&surface, node_id, phase, data);
        }
    }
}

/// Resets cached native slot attachment state across all live `MediaItem`s
/// when ArkUI destroys its UI context (`ui-context-destroy`).
pub(crate) fn slots_reset() {
    let live: Vec<Rc<MediaItem>> =
        ROUTES.with(|r| r.borrow().values().filter_map(Weak::upgrade).collect());
    for item in live {
        item.reset_slot();
    }
    DOWNLOAD_SINKS.with(|s| {
        s.borrow_mut()
            .retain(|_, sink| sink.surface.upgrade().is_some());
    });
}

fn dispatch_download_event(surface: &Surface, node_id: NodeId, phase: &str, data: &Value) {
    let dl = &data["download"];
    match phase {
        "download-offer" => {
            let id = dl["id"].as_str().unwrap_or_default().to_owned();
            if id.is_empty() {
                return;
            }
            let payload = web_downloads::build_offer_payload(
                id,
                data["url"].as_str().unwrap_or_default().to_owned(),
                dl["filename"].as_str().unwrap_or("download"),
                dl["mimeType"].as_str().map(str::to_owned),
                dl["bytes"].as_f64().unwrap_or(-1.0),
                dl["method"].as_str().map(str::to_owned),
            );
            surface.event(node_id, EventKind::DownloadOffer, payload);
        }
        "download-progress" => {
            let id = dl["id"].as_str().unwrap_or_default().to_owned();
            if id.is_empty() {
                return;
            }
            let payload =
                web_downloads::build_progress_payload(id, dl["bytes"].as_f64().unwrap_or(0.0));
            surface.event(node_id, EventKind::DownloadProgress, payload);
        }
        "download-end" => {
            let id = dl["id"].as_str().unwrap_or_default().to_owned();
            let state = dl["state"].as_str().unwrap_or_default();
            if id.is_empty() {
                return;
            }
            if let Some(payload) = web_downloads::build_end_payload(
                id,
                state,
                dl["bytes"].as_f64().unwrap_or(0.0),
                dl["errorCode"].as_str().map(str::to_owned),
                data["code"].as_i64().map(|c| c as i32),
                data["message"].as_str().map(str::to_owned),
            ) {
                surface.event(node_id, EventKind::DownloadEnd, payload);
            }
        }
        "web-reply" => {
            if let Some(payload) = web_downloads::build_reply_payload(
                dl["requestId"].as_str(),
                dl["ok"].as_bool().unwrap_or(false),
                data["message"].as_str().map(str::to_owned),
            ) {
                surface.event(node_id, EventKind::WebViewReply, payload);
            }
        }
        _ => {}
    }
}

enum PendingMsg {
    Raw(Value),
    Eval {
        request: u32,
        guard: EvalGuard,
        message: Value,
    },
}

pub(super) struct MediaItem {
    target: u32,
    emitter: Emitter,
    layout: Cell<Option<(i64, Option<Geometry>)>>,
    layout_gen: Cell<u32>,
    slot_attached: Cell<bool>,
    needs_replay: Cell<bool>,
    window_id: Cell<Option<i64>>,
    pending: RefCell<Vec<PendingMsg>>,
    dispatched_evals: RefCell<Vec<(u32, EvalGuard)>>,
    web: RefCell<Option<WebProps>>,
    control: RefCell<Option<Value>>,
    generation: Cell<u32>,
    evals: Rc<Evaluations>,
    replies: RefCell<FxHashMap<u32, JsDone>>,
    scheme_cancels: RefCell<FxHashMap<u32, WebResourceCancel>>,
    in_flight_downloads: RefCell<FxHashSet<String>>,
    pending_dl_replies: RefCell<FxHashSet<String>>,
}

impl MediaItem {
    pub(super) fn new(surface: &Rc<Surface>, id: NodeId) -> Rc<Self> {
        let weak = Rc::downgrade(surface);
        let evals = Evaluations::new(
            id,
            Box::new(move |id, kind, payload| {
                if let Some(surface) = weak.upgrade() {
                    surface.event(id, kind, payload);
                }
            }),
            Box::new(|duration, callback| {
                crate::rt::after_ms(duration.as_millis() as u64, callback);
            }),
        );
        let target = bridge::token();
        let item = Rc::new(Self {
            target,
            emitter: Emitter::new(surface, id),
            layout: Cell::default(),
            layout_gen: Cell::new(0),
            slot_attached: Cell::new(false),
            needs_replay: Cell::new(false),
            window_id: Cell::new(None),
            pending: RefCell::default(),
            dispatched_evals: RefCell::default(),
            web: RefCell::default(),
            control: RefCell::default(),
            generation: Cell::default(),
            evals,
            replies: RefCell::default(),
            scheme_cancels: RefCell::default(),
            in_flight_downloads: RefCell::default(),
            pending_dl_replies: RefCell::default(),
        });
        let host: Rc<dyn ScriptHost> = item.clone();
        item.evals.set_web(Some(&host));
        ROUTES.with(|r| r.borrow_mut().insert(target, Rc::downgrade(&item)));
        item
    }

    fn send(&self, mut message: Value) {
        message["target"] = json!(self.target);
        if self.slot_attached.get() {
            bridge::send(message);
        } else {
            self.pending.borrow_mut().push(PendingMsg::Raw(message));
        }
    }

    fn drain_replies(&self) {
        self.dispatched_evals.borrow_mut().clear();
        let drained: Vec<JsDone> = self
            .replies
            .borrow_mut()
            .drain()
            .map(|(_, done)| done)
            .collect();
        for done in drained {
            done(None);
        }
    }

    fn cancel_all_schemes(&self) {
        for (_, cancel) in self.scheme_cancels.borrow_mut().drain() {
            cancel.cancel();
        }
    }

    fn reset_slot(&self) {
        self.layout.set(None);
        self.slot_attached.set(false);
        self.layout_gen.set(self.layout_gen.get().wrapping_add(1));
        self.pending.borrow_mut().clear();
        self.cancel_all_schemes();
        self.evals.navigated();
        self.drain_replies();
        if self.web.borrow().is_some() || self.control.borrow().is_some() {
            self.needs_replay.set(true);
        }
        if let Some(surface) = self.emitter.surface.upgrade() {
            surface.invalidate();
        }
    }

    fn refresh_download_policy(&self, surface: &Surface) {
        let listens = surface.view(self.emitter.id).is_some_and(|v| {
            v.try_state().is_some_and(|s| {
                s.events.contains(EventKind::Download)
                    || s.events.contains(EventKind::DownloadPending)
            })
        });
        if let Some(policy) = POLICIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&self.target)
        {
            policy.downloads = listens;
        }
    }

    pub(super) fn prepaint(
        &self,
        surface: &Surface,
        geometry: Option<Geometry>,
        window: &mut Window,
    ) {
        let Some(app) = surface.ability.as_ref() else {
            return;
        };
        self.refresh_download_policy(surface);
        let Some(id) = bridge::window_id(app, window) else {
            if bridge::host().is_some() {
                window.refresh();
            }
            return;
        };
        let window_changed = self
            .window_id
            .replace(Some(id))
            .is_some_and(|prev| prev != id);
        let replay = self.needs_replay.take();
        if !window_changed && !replay && self.layout.get() == Some((id, geometry)) {
            return;
        }
        self.layout.set(Some((id, geometry)));
        let layout_gen = self.layout_gen.get().wrapping_add(1);
        self.layout_gen.set(layout_gen);
        if window_changed {
            self.slot_attached.set(false);
            self.cancel_all_schemes();
            self.evals.navigated();
            self.drain_replies();
        }
        let rect = geometry.filter(Geometry::shows).map(|g| {
            let d = g.document;
            let v = g.visible;
            json!({
                "x": f32::from(d.origin.x), "y": f32::from(d.origin.y),
                "width": f32::from(d.size.width), "height": f32::from(d.size.height),
                "left": f32::from(v.origin.x), "top": f32::from(v.origin.y),
                "w": f32::from(v.size.width), "h": f32::from(v.size.height)
            })
        });
        bridge::send(json!({
            "kind": "layout",
            "target": self.target,
            "window": id,
            "generation": layout_gen,
            "rect": rect
        }));
        if window_changed || replay {
            // End the RefCell borrow before `set_web_inner` mutably borrows `self.web`.
            let web_props = self.web.borrow().clone();
            if let Some(props) = web_props {
                self.slot_attached.set(false);
                self.set_web_inner(surface, &props, true);
            } else {
                let control_msg = self.control.borrow().clone();
                if let Some(msg) = control_msg {
                    self.slot_attached.set(false);
                    self.send(msg);
                }
            }
        }
    }

    // Recreate the current props after a window move or UIContext replacement.
    pub(super) fn set_mobile(&self, name: &str, props: &[(std::sync::Arc<str>, Option<Value>)]) {
        let mut saved = self.control.borrow_mut();
        let msg = saved.get_or_insert_with(|| json!({"kind":"mobile","mobile":name,"changes":[]}));
        let changes = msg["changes"].as_array_mut().unwrap();
        let mut delta = Vec::with_capacity(props.len());
        for (key, value) in props {
            changes.retain(|item| item["name"] != key.as_ref());
            let item = json!({"name":key.as_ref(),"value":value,"removed":value.is_none()});
            if value.is_some() {
                changes.push(item.clone());
            }
            delta.push(item);
        }
        self.send(json!({"kind":"mobile","mobile":msg["mobile"],"changes":delta}));
    }

    pub(super) fn set_video(&self, surface: &Surface, p: &VideoProps, base: Option<&AssetBase>) {
        let resolve = |uri: &str| -> Option<String> {
            let access = surface.access.borrow();
            let src = access.media_url(uri, None, Some(&surface.media_files.borrow()))?;
            if let Some(path) = crate::hap::asset_path(&src)
                && base.is_none()
            {
                return Some(format!("asset:/assets/{path}"));
            }
            match locate(&src, base)? {
                Location::Url(url) => Some(url),
                Location::Path(path) => Some(format!("file://{}", path.to_str()?)),
            }
        };
        let src = p.source.as_deref().and_then(resolve);
        if p.source.is_some() && src.is_none() {
            self.emitter.emit(EventKind::Error, || {
                error("Video source denied or missing".into())
            });
        }
        let fit = match p.resize_mode {
            ResizeMode::Contain => "contain",
            ResizeMode::Stretch => "fill",
            ResizeMode::Center => "none",
            ResizeMode::ScaleDown => "scale-down",
            _ => "cover",
        };
        let msg = json!({
            "kind": "video",
            "video": {
                "src": src,
                "poster": p.poster.as_deref().and_then(resolve),
                "paused": p.paused,
                "muted": p.muted,
                "volume": p.volume,
                "rate": p.rate,
                "repeat": p.repeat,
                "controls": p.controls,
                "fit": fit,
                "interval": p.progress_interval_ms
            }
        });
        *self.control.borrow_mut() = Some(msg.clone());
        self.send(msg);
    }

    pub(super) fn seek(&self, seconds: f64) {
        self.send(json!({"kind": "seek", "seconds": seconds}));
    }

    pub(super) fn set_web(&self, surface: &Surface, p: &WebProps) {
        self.set_web_inner(surface, p, false);
    }

    fn set_web_inner(&self, surface: &Surface, p: &WebProps, force_recreate: bool) {
        let access = surface.access.borrow().clone();
        let enabled = access.allows_webviews();
        let schemes = web_policy::sanitize_custom_schemes(p.url_schemes.iter().map(|s| s.scheme()));
        let downloads = surface.view(self.emitter.id).is_some_and(|v| {
            v.try_state().is_some_and(|s| {
                s.events.contains(EventKind::Download)
                    || s.events.contains(EventKind::DownloadPending)
            })
        });
        POLICIES.lock().unwrap_or_else(|e| e.into_inner()).insert(
            self.target,
            Policy {
                access,
                origin: p.allow_origin.clone(),
                hosts: p.allow_navigation.clone(),
                schemes: schemes.clone(),
                downloads,
            },
        );
        let old = self.web.borrow_mut().replace(p.clone());
        let recreate = force_recreate
            || old.as_ref().is_some_and(|v| {
                v.javascript_enabled != p.javascript_enabled
                    || v.incognito != p.incognito
                    || v.injected_js_before != p.injected_js_before
                    || v.url_schemes != p.url_schemes
            });
        if !p.javascript_enabled {
            self.evals.scripts_disabled();
        }
        if recreate || old.as_ref().is_none_or(|v| v.source != p.source) {
            self.evals.navigated();
            self.drain_replies();
            if recreate {
                self.cancel_all_schemes();
            }
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        let mut settings = WebSettings::from_props(
            p,
            self.target,
            self.window_id.get().and_then(|id| u32::try_from(id).ok()),
            self.generation.get(),
            old.is_none() || recreate,
            web_policy::asset_url,
        );
        settings.url_schemes = schemes;
        if let WebSource::Uri(uri) = &p.source
            && crate::hap::asset_path(uri).is_some()
        {
            settings.url = Some(web_policy::asset_url(uri));
            settings.html = None;
        }
        if !enabled
            || settings
                .url
                .iter()
                .chain(&settings.html_base_url)
                .any(|url| !allowed(self.target, "navigate", url))
        {
            self.emitter.emit(EventKind::Error, || {
                error("WebView navigation denied".into())
            });
            self.send(json!({"kind": "clear"}));
            return;
        }
        self.send(json!({"kind": "web", "settings": settings, "recreate": recreate}));
    }

    fn web_command(&self, command: WebCommand) {
        self.send(json!({"kind": "command", "command": command}));
    }

    pub(super) fn command(&self, cmd: &Command) {
        let scripts = self
            .web
            .borrow()
            .as_ref()
            .is_some_and(|p| p.javascript_enabled);
        let mut wire = WebCommand {
            target_id: self.target,
            ..Default::default()
        };
        let kind = match cmd {
            Command::Evaluate { request, script } => {
                return self.evals.start(*request, script, scripts);
            }
            Command::CancelEvaluate { request } => return self.evals.cancel(*request),
            Command::SendInput(input) => {
                if let Some(wire) = WebCommand::input(self.target, input.clone()) {
                    self.web_command(wire);
                }
                return;
            }
            Command::WebViewRequest(req) => {
                self.handle_webview_request(req);
                return;
            }
            Command::InjectJavaScript(script) if scripts => return self.execute(script),
            Command::PostMessage(data) if scripts => {
                return self.execute(&WebCommand::post_message_script(data));
            }
            Command::Load(load) => {
                let target_url = web_policy::asset_url(&load.src);
                if !allowed(self.target, "navigate", &target_url) {
                    self.emitter.emit(EventKind::Error, || {
                        error("WebView navigation denied".into())
                    });
                    return;
                }
                wire.url = Some(target_url);
                wire.headers = Some(
                    load.headers
                        .iter()
                        .cloned()
                        .map(|(header_key, header_value)| WebHeader {
                            header_key,
                            header_value,
                        })
                        .collect(),
                );
                "load"
            }
            Command::Reload => "reload",
            Command::GoBack => "go-back",
            Command::GoForward => "go-forward",
            Command::StopLoading => "stop-loading",
            Command::Focus | Command::FocusInPlace => "focus",
            Command::Blur => "blur",
            _ => return,
        };
        if matches!(kind, "load" | "reload" | "go-back" | "go-forward") {
            self.evals.navigated();
            self.drain_replies();
        }
        wire.kind = kind.into();
        self.web_command(wire);
    }

    fn handle_webview_request(&self, req: &nsh_core::webview::WebViewRequest) {
        match &req.operation {
            WebViewOperation::StartDownload { id, staging } => {
                match web_downloads::validate_staging_path(staging) {
                    Ok(path) => {
                        self.in_flight_downloads.borrow_mut().insert(id.clone());
                        self.pending_dl_replies
                            .borrow_mut()
                            .insert(req.id.to_string());
                        self.web_command(WebCommand {
                            target_id: self.target,
                            kind: "download-start".into(),
                            request_id: Some(req.id.to_string()),
                            download_id: Some(id.clone()),
                            path: Some(path),
                            ..Default::default()
                        });
                    }
                    Err(msg) => {
                        if let Some(surface) = self.emitter.surface.upgrade() {
                            surface.event(
                                self.emitter.id,
                                EventKind::WebViewReply,
                                nsh_core::webview::reply(req.id, Err(msg)),
                            );
                        }
                    }
                }
            }
            WebViewOperation::CancelDownload { id } => {
                self.in_flight_downloads.borrow_mut().insert(id.clone());
                self.pending_dl_replies
                    .borrow_mut()
                    .insert(req.id.to_string());
                self.web_command(WebCommand {
                    target_id: self.target,
                    kind: "download-cancel".into(),
                    request_id: Some(req.id.to_string()),
                    download_id: Some(id.clone()),
                    ..Default::default()
                });
            }
            _ => {}
        }
    }

    fn send_scheme_response(
        target: u32,
        req_id: u32,
        status: u16,
        status_text: &str,
        mime_type: &str,
        headers: Vec<(&str, String)>,
        body: &[u8],
    ) {
        let headers_wire: Vec<Value> = headers
            .into_iter()
            .map(|(k, v)| json!({ "headerKey": k, "headerValue": v }))
            .collect();
        let body_b64 = if body.is_empty() {
            String::new()
        } else {
            base64::engine::general_purpose::STANDARD.encode(body)
        };
        bridge::send(json!({
            "kind": "scheme-response",
            "target": target,
            "schemeResponse": {
                "reqId": req_id,
                "status": status,
                "statusText": status_text,
                "mimeType": mime_type,
                "headers": headers_wire,
                "bodyBase64": body_b64,
            }
        }));
    }

    fn handle_scheme_request(&self, data: &Value) {
        let req_id = data["reqId"].as_u64().unwrap_or_default() as u32;
        let url = data["url"].as_str().unwrap_or_default().to_owned();
        let method = data["method"].as_str().unwrap_or("GET").to_owned();
        let range = data["range"].as_str().map(str::to_owned);
        let target = self.target;

        // Built-in `nsh-asset://` subresource loader (HTML, JS, CSS, images, Range 206).
        if let Some(asset_name) = web_policy::asset_name_from_url(&url) {
            let Some(surface) = self.emitter.surface.upgrade() else {
                Self::send_scheme_response(
                    target,
                    req_id,
                    404,
                    "Not Found",
                    "text/plain",
                    vec![],
                    &[],
                );
                return;
            };
            let asset_base = surface.asset_base.borrow().clone();
            let read_asset = surface.read_asset.clone();
            let work = move || {
                let uri = format!("asset:/{asset_name}");
                let bytes = match asset_base.as_ref() {
                    Some(dirs @ (AssetBase::Directory(_) | AssetBase::Directories(_))) => {
                        dirs.file(&asset_name).and_then(|p| std::fs::read(p).ok())
                    }
                    Some(AssetBase::Http(base_url)) => {
                        let full = format!("{}/{asset_name}", base_url.trim_end_matches('/'));
                        ureq::get(&full)
                            .call()
                            .ok()
                            .and_then(|mut resp| resp.body_mut().read_to_vec().ok())
                    }
                    None => read_asset.as_ref().and_then(|r| r(&uri).ok()),
                };
                let Some(bytes) = bytes else {
                    Self::send_scheme_response(
                        target,
                        req_id,
                        404,
                        "Not Found",
                        "text/plain",
                        vec![],
                        b"Asset not found",
                    );
                    return;
                };
                let mime = web_policy::asset_mime_type(&asset_name);
                if let Some(range_hdr) = range.as_deref()
                    && let Some(parsed) = web_policy::parse_byte_range(range_hdr, bytes.len())
                {
                    match parsed {
                        Ok((start, end)) => {
                            let slice = &bytes[start..=end];
                            let headers = vec![
                                ("Accept-Ranges", "bytes".to_owned()),
                                (
                                    "Content-Range",
                                    format!("bytes {start}-{end}/{}", bytes.len()),
                                ),
                                ("Content-Length", slice.len().to_string()),
                            ];
                            Self::send_scheme_response(
                                target,
                                req_id,
                                206,
                                "Partial Content",
                                mime,
                                headers,
                                slice,
                            );
                        }
                        Err(()) => {
                            let headers =
                                vec![("Content-Range", format!("bytes */{}", bytes.len()))];
                            Self::send_scheme_response(
                                target,
                                req_id,
                                416,
                                "Range Not Satisfiable",
                                "text/plain",
                                headers,
                                &[],
                            );
                        }
                    }
                    return;
                }
                let headers = vec![
                    ("Accept-Ranges", "bytes".to_owned()),
                    ("Content-Length", bytes.len().to_string()),
                ];
                Self::send_scheme_response(target, req_id, 200, "OK", mime, headers, &bytes);
            };
            if let Ok(pool) = Executor::assets() {
                if pool.submit(work).is_err() {
                    Self::send_scheme_response(
                        target,
                        req_id,
                        500,
                        "Error",
                        "text/plain",
                        vec![],
                        &[],
                    );
                }
            } else {
                std::thread::spawn(work);
            }
            return;
        }

        // App-registered custom URL schemes (`WebProps.url_schemes`).
        let scheme_handler = self.web.borrow().as_ref().and_then(|p| {
            let (scheme, _) = url.split_once(':')?;
            p.url_schemes
                .iter()
                .find(|s| s.scheme().eq_ignore_ascii_case(scheme))
                .cloned()
        });
        let Some(handler) = scheme_handler else {
            Self::send_scheme_response(target, req_id, 404, "Not Found", "text/plain", vec![], &[]);
            return;
        };
        let (request, cancel) = WebResourceRequest::new(url, method, move |resource| {
            crate::rt::invoke(move || {
                if let Some(item) = ROUTES.with(|r| r.borrow().get(&target).and_then(Weak::upgrade))
                {
                    item.scheme_cancels.borrow_mut().remove(&req_id);
                }
                match resource {
                    Some(res) => {
                        let mime = res.mime_type_or_default().to_owned();
                        let bytes = res.bytes;
                        let headers = vec![("Content-Length", bytes.len().to_string())];
                        Self::send_scheme_response(
                            target, req_id, 200, "OK", &mime, headers, &bytes,
                        );
                    }
                    None => {
                        Self::send_scheme_response(target, req_id, 0, "", "", vec![], &[]);
                    }
                }
            });
        });
        self.scheme_cancels.borrow_mut().insert(req_id, cancel);
        handler.handle(request);
    }

    fn receive(&self, phase: &str, data: &Value) {
        let text = |name: &str| data[name].as_str().unwrap_or_default();
        let string = |name: &str| PayloadValue::Str(text(name).to_owned());
        let number = |name: &str| PayloadValue::Number(data[name].as_f64().unwrap_or_default());
        let boolean = |name: &str| PayloadValue::Bool(data[name].as_bool().unwrap_or_default());
        let state = || {
            EventPayload::Map(vec![
                ("url", string("url")),
                ("title", string("title")),
                ("loading", boolean("loading")),
                ("canGoBack", boolean("canGoBack")),
                ("canGoForward", boolean("canGoForward")),
            ])
        };
        let e = &self.emitter;
        match phase {
            "mobile-size" => {
                let width = data["width"].as_f64().unwrap_or_default() as f32;
                let height = data["height"].as_f64().unwrap_or_default() as f32;
                if (0.0..=16384.0).contains(&width)
                    && (0.0..=16384.0).contains(&height)
                    && let Some(surface) = e.surface.upgrade()
                {
                    surface.control(|control| {
                        control.set_component_size(
                            e.id,
                            nsh_core::Size::new(Points(width), Points(height)),
                        )
                    });
                }
            }
            "mobile-event" => {
                e.emit(EventKind::NativeEvent, || EventPayload::Native {
                    name: text("name").into(),
                    data: data["data"].clone(),
                });
            }
            "layout-ack" => {
                let ack_gen = data["generation"].as_u64().unwrap_or(0) as u32;
                if ack_gen != 0 && ack_gen != self.layout_gen.get() {
                    return;
                }
                self.slot_attached.set(true);
                let queued = std::mem::take(&mut *self.pending.borrow_mut());
                for item in queued {
                    match item {
                        PendingMsg::Raw(message) => {
                            bridge::send(message);
                        }
                        PendingMsg::Eval {
                            request,
                            guard,
                            message,
                        } => {
                            if !guard.is_alive() {
                                self.replies.borrow_mut().remove(&request);
                                continue;
                            }
                            guard.mark_dispatched();
                            self.dispatched_evals.borrow_mut().push((request, guard));
                            bridge::send(message);
                        }
                    }
                }
            }
            "layout-retry" => {
                let retry_gen = data["generation"].as_u64().unwrap_or(0) as u32;
                if retry_gen != 0 && retry_gen != self.layout_gen.get() {
                    return;
                }
                self.layout.set(None);
                self.slot_attached.set(false);
                if let Some(surface) = e.surface.upgrade() {
                    surface.invalidate();
                }
            }
            "script" => {
                let key = data["request"].as_u64().unwrap_or_default() as u32;
                self.dispatched_evals
                    .borrow_mut()
                    .retain(|(req, _)| *req != key);
                let done = self.replies.borrow_mut().remove(&key);
                if let Some(done) = done {
                    done(data["text"].as_str().map(str::as_bytes));
                }
            }
            "eval" => self.evals.push_result(text("key"), text("text")),
            "message" => e.emit(EventKind::Message, || {
                EventPayload::Map(vec![("data", string("data"))])
            }),
            "focus" => e.emit(EventKind::Focus, || EventPayload::None),
            "blur" => e.emit(EventKind::Blur, || EventPayload::None),
            "render-exited" => {
                self.evals.process_terminated();
                self.drain_replies();
                e.emit(EventKind::Error, || {
                    error("Web content process terminated".into())
                });
            }
            "download-offer" | "download-progress" | "download-end" | "web-reply" => {
                let dl = &data["download"];
                match phase {
                    "download-offer" => {
                        if let Some(id) = dl["id"].as_str().filter(|s| !s.is_empty()) {
                            self.in_flight_downloads.borrow_mut().insert(id.to_owned());
                        }
                    }
                    "download-end" => {
                        if let Some(id) = dl["id"].as_str() {
                            self.in_flight_downloads.borrow_mut().remove(id);
                        }
                    }
                    "web-reply" => {
                        if let Some(req_id) = dl["requestId"].as_str() {
                            self.pending_dl_replies.borrow_mut().remove(req_id);
                        }
                        if dl["state"].as_str() == Some("cancel-ok")
                            && let Some(id) = dl["id"].as_str()
                        {
                            self.in_flight_downloads.borrow_mut().remove(id);
                        }
                    }
                    _ => {}
                }
                if let Some(surface) = e.surface.upgrade() {
                    dispatch_download_event(&surface, e.id, phase, data);
                }
            }
            "scheme-request" => self.handle_scheme_request(data),
            "scheme-stop" => {
                let req_id = data["reqId"].as_u64().unwrap_or_default() as u32;
                if let Some(cancel) = self.scheme_cancels.borrow_mut().remove(&req_id) {
                    cancel.cancel();
                }
            }
            "video-start" => e.emit(EventKind::LoadStart, || EventPayload::None),
            "prepared" => e.emit(EventKind::Load, || {
                EventPayload::Map(vec![
                    ("duration", number("duration")),
                    ("width", number("width")),
                    ("height", number("height")),
                ])
            }),
            "progress" => e.emit(EventKind::Progress, || {
                EventPayload::Map(vec![
                    ("currentTime", number("time")),
                    ("duration", number("duration")),
                ])
            }),
            "buffer" => e.emit(EventKind::Buffer, || {
                EventPayload::Map(vec![("isBuffering", boolean("buffering"))])
            }),
            "ended" => e.emit(EventKind::End, || EventPayload::None),
            "error" => e.emit(EventKind::Error, || {
                EventPayload::Map(vec![
                    ("message", string("message")),
                    ("code", number("code")),
                    ("url", string("url")),
                ])
            }),
            _ => match web_policy::classify_nav_phase(phase) {
                ReceiveAction::Ready | ReceiveAction::Ignore => {}
                ReceiveAction::Press => {
                    if let Some(surface) = e.surface.upgrade() {
                        let _ = crate::chrome::close_menu(&surface);
                        crate::system::close_edit_menu(&surface);
                        let x = data["x"].as_f64().unwrap_or_default() as f32;
                        let y = data["y"].as_f64().unwrap_or_default() as f32;
                        let (ox, oy) = surface.origin.get();
                        let page = point(Points(x - ox), Points(y - oy));
                        let id = e.id;
                        surface.control(|c| c.press_on_native(id, page));
                    }
                }
                ReceiveAction::LoadStart => {
                    self.evals.navigated();
                    self.drain_replies();
                    e.emit(EventKind::LoadStart, state);
                    e.emit(EventKind::NavigationStateChange, state);
                }
                ReceiveAction::LoadFinish => {
                    e.emit(EventKind::Load, state);
                    e.emit(EventKind::NavigationStateChange, state);
                }
                ReceiveAction::NavigationState => {
                    e.emit(EventKind::NavigationStateChange, state);
                }
            },
        }
    }

    pub(super) fn close(&self) {
        ROUTES.with(|r| r.borrow_mut().remove(&self.target));
        POLICIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.target);
        self.cancel_all_schemes();
        let in_flight = std::mem::take(&mut *self.in_flight_downloads.borrow_mut());
        let pending_replies = std::mem::take(&mut *self.pending_dl_replies.borrow_mut());
        if !in_flight.is_empty() || !pending_replies.is_empty() {
            DOWNLOAD_SINKS.with(|s| {
                s.borrow_mut().insert(
                    self.target,
                    DownloadSink {
                        surface: self.emitter.surface.clone(),
                        node_id: self.emitter.id,
                        in_flight,
                        pending_replies,
                    },
                );
            });
        }
        self.evals.dispose();
        self.drain_replies();
        self.pending.borrow_mut().clear();
        self.slot_attached.set(false);
        if self.layout.take().is_some() {
            bridge::send(json!({"kind": "remove", "target": self.target}));
        }
    }
}

impl ScriptHost for MediaItem {
    fn evaluate(&self, script: &str, guard: EvalGuard, done: JsDone) {
        if !guard.is_alive() {
            return;
        }
        let request = bridge::token();
        let cmd = WebCommand {
            target_id: self.target,
            kind: "evaluate".into(),
            script: Some(script.into()),
            request_id: Some(request.to_string()),
            ..Default::default()
        };
        let message = json!({
            "kind": "command",
            "target": self.target,
            "command": cmd,
        });
        self.replies.borrow_mut().insert(request, done);
        if self.slot_attached.get() {
            guard.mark_dispatched();
            self.dispatched_evals.borrow_mut().push((request, guard));
            bridge::send(message);
        } else {
            self.pending.borrow_mut().push(PendingMsg::Eval {
                request,
                guard,
                message,
            });
        }
    }

    fn on_cancelled(&self) {
        let mut dropped_requests = Vec::new();
        self.pending.borrow_mut().retain(|msg| match msg {
            PendingMsg::Eval { request, guard, .. } if !guard.is_alive() => {
                dropped_requests.push(*request);
                false
            }
            _ => true,
        });
        for req in dropped_requests {
            self.replies.borrow_mut().remove(&req);
        }
        let mut cancel_ids = Vec::new();
        self.dispatched_evals.borrow_mut().retain(|(req, guard)| {
            if !guard.is_alive() {
                cancel_ids.push(*req);
                false
            } else {
                true
            }
        });
        for req in cancel_ids {
            self.replies.borrow_mut().remove(&req);
            self.web_command(WebCommand {
                target_id: self.target,
                kind: "cancel-evaluate".into(),
                request_id: Some(req.to_string()),
                ..Default::default()
            });
        }
    }
}

impl Hosted for MediaItem {
    fn draw(&self, _cx: &mut DrawCx<'_>, _size: (f32, f32)) {}
    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        false
    }
}
