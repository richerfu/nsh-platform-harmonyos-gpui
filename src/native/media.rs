//! GPUI owns the layout. The Ability owns the Web and Video nodes.
use super::{AssetBase, DrawCx, Emitter, Geometry, Hosted, Location, Surface, error, locate};
use crate::{
    bridge,
    web_evaluation::{EvalGuard, Evaluations, JsDone, ScriptHost},
    web_wire::{WebCommand, WebHeader, WebSettings},
};
use gpui::Window;
use nsh_core::{
    Command, EventKind, EventPayload, NodeId, PayloadValue, ResizeMode, VideoProps, WebProps,
    WebSource,
    access::{Access, WebHosts, WebMedia, WebOrigin},
};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{Arc, LazyLock, Mutex},
};

thread_local! {
    static ROUTES: RefCell<FxHashMap<u32,Weak<MediaItem>>> = RefCell::default();
}

// ArkWeb needs an immediate answer on the ArkTS thread. Never wait on
// the GPUI event loop or borrow a view from that thread.
struct Policy {
    access: Arc<Access>,
    origin: Option<WebOrigin>,
    hosts: Option<WebHosts>,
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
        "navigate" => {
            p.access.allows_webviews()
                && (matches!(url, "" | "about:blank" | "about:srcdoc")
                    || url.starts_with("data:text/html;")
                    || p.access
                        .allows_webview_in(url, p.origin.as_ref(), p.hosts.as_ref()))
        }
        _ => false,
    }
}

pub(crate) fn event(target: u32, phase: &str, data: &Value) {
    if let Some(item) = ROUTES.with(|r| r.borrow().get(&target).and_then(Weak::upgrade)) {
        item.receive(phase, data);
    }
}

pub(super) struct MediaItem {
    target: u32,
    emitter: Emitter,
    layout: Cell<Option<(i64, Option<Geometry>)>>,
    pending: RefCell<Vec<Value>>,
    web: RefCell<Option<WebProps>>,
    generation: Cell<u32>,
    evals: Rc<Evaluations>,
    replies: RefCell<FxHashMap<u32, JsDone>>,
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
            pending: RefCell::default(),
            web: RefCell::default(),
            generation: Cell::default(),
            evals,
            replies: RefCell::default(),
        });
        let host: Rc<dyn ScriptHost> = item.clone();
        item.evals.set_web(Some(&host));
        ROUTES.with(|r| r.borrow_mut().insert(target, Rc::downgrade(&item)));
        item
    }

    fn send(&self, mut message: Value) {
        message["target"] = json!(self.target);
        if self.layout.get().is_some() {
            bridge::send(message);
        } else {
            self.pending.borrow_mut().push(message);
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
        let Some(id) = bridge::window_id(app, window) else {
            if bridge::host().is_some() {
                window.refresh();
            }
            return;
        };
        if self.layout.replace(Some((id, geometry))) == Some((id, geometry)) {
            return;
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
        self.send(json!({"kind": "layout", "window": id, "rect": rect}));
        for message in self.pending.take() {
            bridge::send(message);
        }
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
        self.send(json!({
            "kind": "video",
            "video": {
                "src": src, "poster": p.poster.as_deref().and_then(resolve),
                "paused": p.paused, "muted": p.muted || p.volume == 0.0,
                "rate": p.rate, "repeat": p.repeat, "controls": p.controls,
                "fit": fit, "interval": p.progress_interval_ms
            }
        }));
    }

    pub(super) fn seek(&self, seconds: f64) {
        self.send(json!({"kind":"seek","seconds":seconds}));
    }

    pub(super) fn set_web(&self, surface: &Surface, p: &WebProps) {
        let access = surface.access.borrow().clone();
        let enabled = access.allows_webviews();
        POLICIES.lock().unwrap_or_else(|e| e.into_inner()).insert(
            self.target,
            Policy {
                access,
                origin: p.allow_origin.clone(),
                hosts: p.allow_navigation.clone(),
            },
        );
        let old = self.web.borrow_mut().replace(p.clone());
        let recreate = old.as_ref().is_some_and(|v| {
            v.javascript_enabled != p.javascript_enabled
                || v.incognito != p.incognito
                || v.injected_js_before != p.injected_js_before
        });
        if !p.javascript_enabled {
            self.evals.scripts_disabled();
        }
        if recreate || old.as_ref().is_none_or(|v| v.source != p.source) {
            self.evals.navigated();
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        let mut settings = WebSettings::from_props(
            p,
            self.target,
            None,
            self.generation.get(),
            old.is_none() || recreate,
            str::to_owned,
        );
        if let WebSource::Uri(uri) = &p.source
            && crate::hap::asset_path(uri).is_some()
        {
            settings.html = surface
                .read_asset
                .as_ref()
                .and_then(|read| read(uri).ok())
                .and_then(|bytes| String::from_utf8(bytes).ok());
            if settings.html.is_some() {
                settings.url = None;
            }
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
            self.send(json!({"kind":"clear"}));
            return;
        }
        self.send(json!({"kind":"web","settings":settings,"recreate":recreate}));
    }

    fn web_command(&self, command: WebCommand) {
        self.send(json!({"kind":"command","command":command}));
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
            Command::InjectJavaScript(script) if scripts => return self.execute(script),
            Command::PostMessage(data) if scripts => {
                return self.execute(&WebCommand::post_message_script(data));
            }
            Command::Load(load) => {
                if !allowed(self.target, "navigate", &load.src) {
                    self.emitter.emit(EventKind::Error, || {
                        error("WebView navigation denied".into())
                    });
                    return;
                }
                wire.url = Some(load.src.clone());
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
            Command::Focus => "focus",
            Command::Blur => "blur",
            _ => return,
        };
        if matches!(kind, "load" | "reload" | "go-back" | "go-forward") {
            self.evals.navigated();
        }
        wire.kind = kind.into();
        self.web_command(wire);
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
            "script" => {
                let key = data["request"].as_u64().unwrap_or_default() as u32;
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
                e.emit(EventKind::Error, || {
                    error("Web content process terminated".into())
                });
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
            "ended" => e.emit(EventKind::End, || EventPayload::None),
            "error" => e.emit(EventKind::Error, || {
                EventPayload::Map(vec![
                    ("message", string("message")),
                    ("code", number("code")),
                    ("url", string("url")),
                ])
            }),
            _ => {
                if phase == "start" {
                    self.evals.navigated();
                    e.emit(EventKind::LoadStart, state);
                }
                if phase == "finish" {
                    e.emit(EventKind::Load, state);
                }
                e.emit(EventKind::NavigationStateChange, state);
            }
        }
    }

    pub(super) fn close(&self) {
        ROUTES.with(|r| r.borrow_mut().remove(&self.target));
        POLICIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.target);
        self.evals.dispose();
        self.replies.borrow_mut().clear();
        if self.layout.take().is_some() {
            bridge::send(json!({"kind":"remove","target":self.target}));
        }
    }
}

impl ScriptHost for MediaItem {
    fn evaluate(&self, script: &str, guard: EvalGuard, done: JsDone) {
        if !guard.is_alive() {
            return;
        }
        guard.mark_dispatched();
        let request = bridge::token();
        self.replies.borrow_mut().insert(request, done);
        self.web_command(WebCommand {
            target_id: self.target,
            kind: "evaluate".into(),
            script: Some(script.into()),
            request_id: Some(request.to_string()),
            ..Default::default()
        });
    }
}
impl Hosted for MediaItem {
    fn draw(&self, _cx: &mut DrawCx<'_>, _size: (f32, f32)) {}
    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        false
    }
}
