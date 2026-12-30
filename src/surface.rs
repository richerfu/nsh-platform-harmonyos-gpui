//! One surface: an engine thread and the views it mounts on GPUI's main
//! thread.
//!
//! The engine thread hands each commit to [`Sink`], which queues it and
//! sends one wake-up to the main thread ([`crate::rt::invoke`]); the main
//! thread drains the queue and applies every batch in order
//! ([`Surface::drain`]). Drawing is coalesced: changes mark the surface
//! invalid, and [`flush_all`] (which ends every main-thread entry point)
//! notifies the GPUI view showing it, which draws the tree in its next
//! frame ([`crate::render`]). Native animations and JS frame requests tick
//! on the window's frames ([`Surface::tick`], called while drawing) while
//! there is something to do. A window that is not presented (minimized,
//! hidden, a suspended Wayland toplevel) draws no frames, so what changes
//! the app's state when an animation ends (a view detached, a screen's
//! `onDismiss`, an animation's `finished`, a scroll's end) is kept by a
//! timer instead, which ticks at its deadline if no frame did
//! ([`Surface::keep_deadline`]).

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::{Receiver, Sender};
use nsh_core::{EventKind, EventPayload, MountBatch, MountItem, NodeId, Points, ROOT_ID, Size};
use nsh_engine::{
    AppError, Engine, EngineConfig, EngineControl, Environment, MainThreadTask, MountSink,
};
use rustc_hash::FxHashMap;

use crate::{
    animation::UiAnimation,
    mount::Mounter,
    text::GpuiTextEngine,
    view::{Hosted, NshView},
};

/// What the engine thread sends the main thread.
enum Message {
    Batch(MountBatch, Option<Points>, Option<f32>),
    Error(AppError),
    Frame,
    HotUpdateFailed,
    Handled(u64),
    #[cfg(feature = "js")]
    Chunk(Result<nsh_engine::Chunk, (String, String)>),
    /// A function the app runs on the main thread
    /// ([`MountSink::run_on_main_thread`]), after the batches before it.
    Run(MainThreadTask),
}

thread_local! {
    /// The surfaces of this (main) thread, by key.
    static SURFACES: RefCell<FxHashMap<u64, Weak<Surface>>> = RefCell::default();
}

static NEXT_KEY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Forwards batches from the engine thread to the main thread.
#[derive(Clone)]
struct Sink {
    // Only the installed entry may import rawfile chunks. Embedders, updates
    // and development sessions keep their own bundle boundaries.
    #[cfg(feature = "js")]
    chunks: Option<gpui::RawFileAssets>,
    /// The surface to wake ([`Surface::by_key`]).
    key: u64,
    tx: Sender<Message>,
    /// A wake-up is on its way: no need for another.
    pending: Arc<AtomicBool>,
}

impl Sink {
    fn send(&self, message: Message) {
        let _ = self.tx.send(message);
        if !self.pending.swap(true, Ordering::AcqRel) {
            let key = self.key;
            crate::rt::invoke(move || {
                if let Some(surface) = Surface::by_key(key) {
                    surface.drain();
                }
            });
        }
    }
}

impl MountSink for Sink {
    fn submit(&self, batch: MountBatch) {
        self.submit_with_content_height(batch, None);
    }

    fn needs_content_height(&self) -> bool {
        true
    }

    fn submit_with_content_height(&self, batch: MountBatch, content_height: Option<Points>) {
        self.send(Message::Batch(batch, content_height, None));
    }

    fn submit_with_app_environment(
        &self,
        batch: MountBatch,
        app: &nsh_engine::HostEnvironment,
        height: Option<Option<Points>>,
    ) {
        self.send(Message::Batch(batch, height.flatten(), app.font_scale));
    }

    fn report(&self, error: &AppError) {
        self.send(Message::Error(error.clone()));
    }

    fn request_frame(&self) {
        self.send(Message::Frame);
    }

    fn hot_update_failed(&self) {
        self.send(Message::HotUpdateFailed);
    }

    fn handled(&self, events: u64) {
        self.send(Message::Handled(events));
    }

    #[cfg(feature = "js")]
    fn load_chunk(&self, id: &str) -> bool {
        let Some(files) = self.chunks.clone() else {
            return false;
        };
        let sink = self.clone();
        let name = id.to_owned();
        let result = crate::services::executor::Executor::assets().and_then(|pool| {
            pool.submit(move || {
                let chunk = crate::hap::read_chunk(&name, |path| crate::ohos::read(&files, path));
                sink.send(Message::Chunk(chunk.map_err(|e| (name, e))));
            })
        });
        if let Err(e) = result {
            self.send(Message::Chunk(Err((id.to_owned(), e))));
        }
        true
    }

    fn run_on_main_thread(&self, task: MainThreadTask) {
        self.send(Message::Run(task));
    }
}

/// How long after a deadline the timer that keeps it fires
/// ([`Surface::keep_deadline`]): more than a frame, so while the window
/// draws, its frames always come first.
const LATE: f64 = 0.05;

/// Called on every frame with the frame's time (seconds, [`Surface::clock`])
/// until it is done ([`Surface::on_frame`]).
pub(crate) type FrameClient = Box<dyn FnMut(&Rc<Surface>, f64) -> Next>;

/// What a frame client has left after a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Next {
    /// Nothing: it is not called again.
    Done,
    /// Drawing only (a fade, a shader, a scroll indicator): the next frame,
    /// when there is one.
    Frame,
    /// Something that changes the app's state ends at this time (seconds,
    /// [`Surface::clock`]: a view detached, an event sent): it is called by
    /// then even while no frames are drawn ([`Surface::keep_deadline`]),
    /// and on every frame until then.
    At(f64),
}

impl From<bool> for Next {
    /// Whether it wants the next frame, for drawing only.
    fn from(more: bool) -> Self {
        if more { Next::Frame } else { Next::Done }
    }
}

/// Called with the new size (points) when the surface is resized.
pub(crate) type ResizeHandler = Box<dyn Fn(f32, f32)>;

/// A window shortcut: true if it took the key (down).
pub(crate) type ShortcutHandler = Box<dyn Fn(&crate::input::KeyEvent) -> bool>;

/// Called when the app reports an error (development hosts show it).
pub(crate) type ErrorHandler = Box<dyn Fn(&AppError)>;

/// A handler as kept: shared, so it is called with nothing borrowed (it may
/// restart the app or set another handler).
type Handler<F> = RefCell<Option<Rc<F>>>;

/// One engine and its views.
pub(crate) struct Surface {
    pub(crate) ability: Option<crate::OpenHarmonyApp>,
    pub(crate) read_asset: Option<nsh_core::image::loader::ReadAsset>,
    key: u64,
    /// The root view (node [`ROOT_ID`]): fills the window.
    pub(crate) root: NshView,
    /// Logical in-flow root geometry, applied with its mount batch.
    pub(crate) content_height: Cell<Option<Points>>,
    /// Views by node id, and what mounting needs between items.
    pub(crate) mounter: RefCell<Mounter>,
    /// The views by node id (the mounter's, readable while it applies a
    /// batch).
    views: Rc<crate::mount::Views>,
    /// The native animation graph.
    pub(crate) anim: RefCell<UiAnimation>,
    /// Stacks, screens and modals.
    pub(crate) nav: RefCell<crate::navigation::Nav>,
    /// Pointer input state ([`crate::input`]).
    pub(crate) input: crate::input::Input,
    /// The destination of a file dragged in from another application.
    pub(crate) file_drop: crate::file_drop::State,
    engine: RefCell<Option<Engine>>,
    control: RefCell<Option<EngineControl>>,
    rx: RefCell<Option<Receiver<Message>>>,
    pending: RefCell<Arc<AtomicBool>>,
    /// Pixels per point (the window's scale factor).
    scale: Cell<f32>,
    /// The GPUI view drawing the surface ([`crate::app::AppView`]): notified
    /// when the surface changed.
    pub(crate) entity: Cell<Option<gpui::EntityId>>,
    /// The GPUI window that view is in, as it was made or last drawn: what
    /// reaches the window between frames uses it (native components' props
    /// and commands, [`crate::native`]).
    pub(crate) main_window: Cell<Option<gpui::AnyWindowHandle>>,
    /// The GPUI text system (fonts the engine thread shapes with, and the
    /// main thread draws with).
    pub(crate) text_system: RefCell<Option<Arc<gpui::TextSystem>>>,
    /// Where the surface was drawn last, in window coordinates (points):
    /// input arrives in window coordinates.
    pub(crate) origin: Cell<(f32, f32)>,
    /// A draw is requested.
    invalid: Cell<bool>,
    /// Mouse buttons pressed on the surface (bit per button): their moves
    /// and releases are the surface's wherever they happen.
    pub(crate) input_pressed: Cell<u8>,
    /// Whether the active primary press came from touch compatibility synthesis.
    pub(crate) input_touch_press: Cell<bool>,
    /// Whether a direct `TouchDragEvent` gesture is currently claimed.
    pub(crate) touch_dragging: Cell<bool>,
    /// Whether a `LongPressEvent` gesture is currently claimed.
    pub(crate) long_pressing: Cell<bool>,
    /// Whether any real `MouseMoveEvent` has been observed on this surface.
    pub(crate) seen_mouse_move: Cell<bool>,
    /// The mouse is over the surface.
    pub(crate) input_hovered: Cell<bool>,
    /// A field took the surface's focus. The view takes the window's at the
    /// next paint, or the keys for the field go to whatever element of the
    /// embedding app had it ([`crate::events::install`]).
    pub(crate) window_focus_requested: RefCell<rustc_hash::FxHashSet<Option<NodeId>>>,
    /// The surface's window is not presented (minimized, on another
    /// workspace, a suspended Wayland toplevel): its caret does not blink
    /// ([`crate::text_input::window_visibility`]). Kept across the app's
    /// reloads, which do not change the window's visibility.
    pub(crate) window_hidden: Cell<bool>,
    /// The environment the engine was last told about.
    pub(crate) environment: Cell<Environment>,
    /// Kept out of the environment reported back to the engine.
    app_font_scale: Cell<Option<f32>>,
    /// The app's appearance (`nsh.json`, `setColorScheme`): the color
    /// scheme is the system's resolved with it ([`crate::system`]).
    pub(crate) appearance: Cell<nsh_core::platform::Appearance>,
    /// JS asked for a display frame.
    js_frame: Cell<bool>,
    /// Extra frame clients (transitions, glides, spinners), called on every
    /// frame until they are done, each with its deadline ([`Next::At`]; a
    /// new one's is when it was added, [`Surface::on_frame`]).
    frame_clients: RefCell<Vec<(FrameClient, Option<f64>)>>,
    /// When the last tick ran ([`Surface::clock`]).
    last_tick: Cell<f64>,
    /// A tick runs: what it adds is scheduled when it ends.
    ticking: Cell<bool>,
    /// True while [`Surface::tick`] runs for a drawn frame (as opposed to a
    /// background deadline timer), so transitions commit their first frame
    /// timestamp via `step_frame`.
    draw_tick: Cell<bool>,
    /// A batch was applied since the last tick: it may have moved what the
    /// frame clients last reported (a transition retargeted), so a tick is
    /// due at once ([`Surface::deadline`]).
    restep: Cell<bool>,
    /// The deadline the scheduled timer waits for
    /// ([`Surface::keep_deadline`]).
    keeper: Cell<Option<f64>>,
    /// The GPU device shader views render with, opened when the first
    /// shader is mounted (`None` inside: there is none).
    shader_renderer: std::cell::OnceCell<Option<Rc<nsh_engine::shader::Renderer>>>,
    /// The model of the app the agent's steps see: a test session's (`nsh
    /// test --target harmonyos-gpui`), or a development session's (`nsh test
    /// --attach`).
    #[cfg(feature = "dev")]
    test_model: RefCell<Option<std::sync::Arc<nsh_testing::agent::Model>>>,
    /// Frame statistics, while they are logged ([`crate::stats`]).
    pub(crate) stats: RefCell<Option<crate::stats::FrameStats>>,
    epoch: std::time::Instant,
    on_error: Handler<dyn Fn(&AppError)>,
    /// A dev session's error overlay: hears the errors besides `on_error`.
    #[cfg(feature = "dev")]
    on_dev_error: Handler<dyn Fn(&AppError)>,
    on_hot_update_failed: Handler<dyn Fn()>,
    /// Counts the apps stopped ([`Surface::stop`]): what an engine sent
    /// before is not applied to the next one.
    generation: Cell<u64>,
    /// Where `asset:/` image URIs resolve ([`crate::image::set_asset_base`]).
    pub(crate) asset_base: RefCell<Option<crate::image::AssetBase>>,
    /// The disk cache of downloaded images ([`crate::image::set_disk_cache`]).
    pub(crate) image_cache: RefCell<Option<nsh_core::image::DiskCache>>,
    /// The roots the app's `<Image>` files are read under
    /// ([`nsh_engine::Engine::media_files`]).
    pub(crate) media_files: RefCell<Arc<nsh_core::access::MediaFiles>>,
    /// What the running app may reach (checked for image redirects).
    pub(crate) access: RefCell<Arc<nsh_core::access::Access>>,
    /// Videos, web views and registered native components.
    pub(crate) native: crate::native::NativeState,
    /// The app's keyboard shortcuts ([`crate::keymap`]).
    pub(crate) keymap: crate::keymap::KeymapState,
    /// Hosted items drawn by the last frame ([`Hosted::placed`]).
    placed: RefCell<Vec<Rc<dyn Hosted>>>,
    /// The window's chrome: title bar, menus ([`crate::chrome`]).
    pub(crate) chrome: crate::chrome::Chrome,
    /// Called after the surface is resized (development overlays).
    pub(crate) on_resized: RefCell<Vec<ResizeHandler>>,
    /// Keys the window takes before anything focused sees them (the
    /// standalone app's full screen, the dev host's reload).
    pub(crate) shortcuts: RefCell<Vec<ShortcutHandler>>,
    /// How many batches were applied.
    pub(crate) batches: Cell<u64>,
    /// Events sent to the engine, and how many of them it has handled
    /// with what they changed applied here.
    events_sent: Cell<u64>,
    events_handled: Cell<u64>,
    /// The embedding app's theme ([`crate::AppView::set_theme`]): sent to
    /// every engine the surface starts, before its first frame.
    pub(crate) host_theme: RefCell<Option<nsh_base::Theme>>,
    /// The embedding app's theme overrides
    /// ([`crate::AppView::set_theme_overrides`]): over the host's theme if
    /// it gave one, else over the app's own.
    pub(crate) host_overrides: RefCell<Option<nsh_engine::Tokens>>,
    /// The window is see-through where the app draws nothing
    /// ([`crate::AppOptions::transparent`]): no window background.
    pub(crate) transparent: Cell<bool>,
    /// The embedding app's appearance (dark or not), standing in for the
    /// window's ([`crate::AppView::set_appearance`]).
    pub(crate) host_dark: Cell<Option<bool>>,
    /// The embedding app's locale and text size, standing in for the
    /// system's ([`crate::AppView::set_locale`], `set_font_scale`).
    pub(crate) host_environment: Cell<nsh_core::platform::HostEnvironment>,
    /// The app's windows of its own besides the main one, oldest first
    /// ([`crate::window`]).
    pub(crate) windows: RefCell<Vec<Rc<crate::window::AppWindow>>>,
    /// While one of those windows handles input, its root: the views input
    /// picks are in it ([`Surface::input_root`], [`crate::window::enter`]).
    pub(crate) input_root: RefCell<Option<NshView>>,
    /// The root view's anchored overlays shown past the surface's edges
    /// ([`crate::beyond`]).
    pub(crate) beyond: crate::beyond::State,
    /// Scheme / universal URLs delivered before an engine started.
    pending_urls: RefCell<Vec<String>>,
    /// Theme tokens pushed by `Command::Tokens` for native chrome/dialogs.
    pub(crate) theme_tokens: RefCell<Option<Arc<nsh_core::element::Tokens>>>,
    /// Native audio playback engine (`Command::Audio`).
    pub(crate) audio: crate::audio::Audio,
    /// Last mobile status bar config (`Command::StatusBar`/`SetStatusBar`).
    pub(crate) status_bar: Cell<Option<nsh_core::StatusBarConfig>>,
    /// Whether this surface applied a non-default mobile orientation mask.
    pub(crate) orientations_set: Cell<bool>,
    /// Last perf monitor mode (`Command::PerfMonitorMode`).
    pub(crate) perf_mode: Cell<nsh_core::FpsMode>,
    /// Explicit text shaping locale (`Command::TextLocale`).
    pub(crate) text_locale: RefCell<Option<nsh_core::platform::Locale>>,
    /// Live `ohos-net-connection-binding` subscription handle.
    pub(crate) network_sub: RefCell<Option<Arc<crate::services::network_monitor::SurfaceHandle>>>,
}

impl Surface {
    /// A surface with no app and no window yet.
    pub(crate) fn new(
        environment: Environment,
        ability: Option<crate::OpenHarmonyApp>,
    ) -> Rc<Surface> {
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let root = NshView::new(ROOT_ID, nsh_core::ViewKind::View);
        let mounter = Mounter::new(root.clone());
        let surface = Rc::new(Surface {
            read_asset: ability.as_ref().map(crate::ohos::asset_reader),
            ability,
            key,
            root: root.clone(),
            content_height: Cell::new(None),
            views: mounter.views.clone(),
            mounter: RefCell::new(mounter),
            anim: RefCell::new(UiAnimation::default()),
            nav: RefCell::default(),
            input: Default::default(),
            file_drop: Default::default(),
            engine: RefCell::new(None),
            control: RefCell::new(None),
            rx: RefCell::new(None),
            pending: RefCell::new(Arc::new(AtomicBool::new(false))),
            scale: Cell::new(1.0),
            entity: Cell::new(None),
            main_window: Cell::new(None),
            text_system: RefCell::new(None),
            origin: Cell::new((0.0, 0.0)),
            invalid: Cell::new(false),
            input_pressed: Cell::new(0),
            input_touch_press: Cell::new(false),
            touch_dragging: Cell::new(false),
            long_pressing: Cell::new(false),
            seen_mouse_move: Cell::new(false),
            input_hovered: Cell::new(false),
            window_focus_requested: RefCell::default(),
            window_hidden: Cell::new(false),
            environment: Cell::new(environment),
            app_font_scale: Cell::default(),
            appearance: Cell::default(),
            js_frame: Cell::new(false),
            frame_clients: RefCell::default(),
            last_tick: Cell::new(f64::NEG_INFINITY),
            ticking: Cell::new(false),
            draw_tick: Cell::new(false),
            restep: Cell::new(false),
            keeper: Cell::new(None),
            shader_renderer: std::cell::OnceCell::new(),
            #[cfg(feature = "dev")]
            test_model: RefCell::default(),
            stats: RefCell::new(None),
            epoch: std::time::Instant::now(),
            on_error: RefCell::new(None),
            #[cfg(feature = "dev")]
            on_dev_error: RefCell::new(None),
            on_hot_update_failed: RefCell::new(None),
            generation: Cell::new(0),
            asset_base: RefCell::new(None),
            image_cache: RefCell::new(None),
            media_files: RefCell::default(),
            access: RefCell::new(Arc::default()),
            native: Default::default(),
            keymap: Default::default(),
            placed: RefCell::default(),
            on_resized: RefCell::default(),
            shortcuts: RefCell::default(),
            batches: Cell::new(0),
            events_sent: Cell::new(0),
            events_handled: Cell::new(0),
            chrome: Default::default(),
            host_theme: RefCell::new(None),
            host_overrides: RefCell::new(None),
            transparent: Cell::new(false),
            host_dark: Cell::new(None),
            host_environment: Cell::default(),
            windows: RefCell::default(),
            input_root: RefCell::default(),
            beyond: Default::default(),
            pending_urls: RefCell::default(),
            theme_tokens: RefCell::new(None),
            audio: crate::audio::Audio::default(),
            status_bar: Cell::new(None),
            orientations_set: Cell::new(false),
            perf_mode: Cell::new(nsh_core::FpsMode::default()),
            text_locale: RefCell::new(None),
            network_sub: RefCell::new(None),
        });
        SURFACES.with(|s| s.borrow_mut().insert(key, Rc::downgrade(&surface)));
        let weak = Rc::downgrade(&surface);
        root.set_invalidate(Rc::new(move || {
            if let Some(surface) = weak.upgrade() {
                surface.invalidate();
            }
        }));
        surface
    }

    /// The surface with `key`, if it is alive.
    pub(crate) fn by_key(key: u64) -> Option<Rc<Surface>> {
        SURFACES.with(|s| s.borrow().get(&key).and_then(Weak::upgrade))
    }

    /// All live surfaces on this (main) thread, newest last.
    pub(crate) fn all_live() -> Vec<Rc<Surface>> {
        SURFACES.with(|s| {
            let mut entries: Vec<(u64, Rc<Surface>)> = s
                .borrow()
                .iter()
                .filter_map(|(&k, w)| w.upgrade().map(|surface| (k, surface)))
                .collect();
            entries.sort_by_key(|(k, _)| *k);
            entries.into_iter().map(|(_, surface)| surface).collect()
        })
    }

    /// Delivers an inbound URL (`EventKind::UrlScheme`) to the running app,
    /// or queues it until the engine starts.
    pub(crate) fn open_url(&self, url: &str) {
        if url.is_empty() {
            return;
        }
        if self.running() {
            self.event(
                ROOT_ID,
                EventKind::UrlScheme,
                EventPayload::Map(vec![(
                    nsh_core::url_scheme::URL,
                    nsh_core::PayloadValue::Str(url.to_owned()),
                )]),
            );
            self.invalidate();
            return;
        }
        let mut pending = self.pending_urls.borrow_mut();
        if pending.len() >= nsh_core::url_scheme::MAX_PENDING {
            pending.remove(0);
        }
        pending.push(url.to_owned());
    }

    /// Its key ([`Surface::by_key`]).
    pub(crate) fn key(&self) -> u64 {
        self.key
    }

    /// Requests GPUI keyboard focus on window root `root` (`None` = main window)
    /// during the next frame paint.
    pub(crate) fn request_window_focus(&self, root: Option<NodeId>) {
        self.window_focus_requested.borrow_mut().insert(root);
    }

    /// Consumes a pending GPUI keyboard focus request for window root `root`.
    pub(crate) fn take_window_focus_request(&self, root: Option<NodeId>) -> bool {
        self.window_focus_requested.borrow_mut().remove(&root)
    }

    /// Pixels per point (the window's scale factor).
    pub(crate) fn scale(&self) -> f32 {
        self.scale.get()
    }

    /// The GPU device shader views render with ([`crate::shader`]), opened
    /// the first time one asks; without one the app hears that shader views
    /// draw nothing (`shadersAvailable()`).
    pub(crate) fn shader_renderer(&self) -> Option<Rc<nsh_engine::shader::Renderer>> {
        self.shader_renderer
            .get_or_init(|| {
                let renderer =
                    nsh_engine::shader::Renderer::new(nsh_engine::shader::PixelFormat::Bgra);
                if renderer.is_none() {
                    self.control(EngineControl::shaders_unavailable);
                }
                renderer.map(Rc::new)
            })
            .clone()
    }

    /// The root input picks views in: a window's of the app's own while it
    /// handles input ([`crate::window::enter`]), else the main one.
    pub(crate) fn input_root(&self) -> NshView {
        self.input_root
            .borrow()
            .clone()
            .unwrap_or_else(|| self.root.clone())
    }

    /// The surface's size in points.
    pub(crate) fn size(&self) -> (f32, f32) {
        let s = self.root.state();
        (s.frame.size.width.0, s.frame.size.height.0)
    }

    /// Seconds since the surface was made (the animation clock).
    pub(crate) fn clock(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    /// Starts `config`'s app, replacing what ran.
    pub(crate) fn start(
        self: &Rc<Self>,
        mut config: EngineConfig,
        chunks: Option<gpui::RawFileAssets>,
    ) {
        #[cfg(not(feature = "js"))]
        let _ = chunks;
        self.stop();
        *self.access.borrow_mut() = Arc::new(match &config.app {
            nsh_engine::App::Js(bundle) => bundle.policy.access(),
            nsh_engine::App::Rust(root) => nsh_engine::Policy {
                declared: root.capabilities_ref().cloned(),
                ..nsh_engine::Policy::default()
            }
            .access(),
        });
        let env = self.environment.get();
        config.viewport = Size::new(env.window.width, env.window.height);
        config.environment = env;
        #[cfg(feature = "share")]
        {
            config.context = config
                .context
                .with(crate::services::session::EngineOwner(self.key));
        }
        // A test session's app: the test's storage, network and trace.
        #[cfg(feature = "dev")]
        if let Some(model) = &*self.test_model.borrow() {
            model.set_up_engine(&mut config);
        }
        let (tx, rx) = crossbeam_channel::unbounded();
        let pending = Arc::new(AtomicBool::new(false));
        let sink = Sink {
            #[cfg(feature = "js")]
            chunks,
            key: self.key,
            tx,
            pending: pending.clone(),
        };
        *self.rx.borrow_mut() = Some(rx);
        *self.pending.borrow_mut() = pending;
        let Some(text_system) = self.text_system.borrow().clone() else {
            log::error!("cannot start the engine: the surface is not in a GPUI app yet");
            return;
        };
        let family: Arc<str> = Arc::from(&*crate::text::ui_family_for(&text_system));
        let tokens = self.host_tokens();
        match Engine::start_with(
            config,
            move || GpuiTextEngine::new(text_system, family),
            sink,
            |control| {
                if tokens.is_some() {
                    control.set_tokens(tokens);
                }
            },
        ) {
            Ok(engine) => {
                // The app's downloaded images go through its disk cache.
                crate::image::set_disk_cache(self, engine.image_cache());
                *self.media_files.borrow_mut() = engine.media_files();
                // The test moves its clock through the engine.
                #[cfg(feature = "dev")]
                if let Some(model) = &*self.test_model.borrow() {
                    model.engine_started(engine.control());
                }
                if self.stats.borrow().is_some() {
                    engine.control().set_perf_monitor(Some(Default::default()));
                }
                *self.control.borrow_mut() = Some(engine.control());
                *self.engine.borrow_mut() = Some(engine);
                let pending = std::mem::take(&mut *self.pending_urls.borrow_mut());
                for url in pending {
                    self.open_url(&url);
                }
            }
            Err(err) => log::error!("cannot start the engine: {err}"),
        }
    }

    /// Stops the app and removes its views.
    pub(crate) fn stop(&self) {
        self.generation.set(self.generation.get() + 1);
        // Dropping the engine joins its thread.
        self.control.borrow_mut().take();
        self.engine.borrow_mut().take();
        self.rx.borrow_mut().take();
        crate::window::close_all(self);
        self.mounter.borrow_mut().clear();
        self.content_height.set(None);
        self.native.clear();
        self.audio.close();
        *self.theme_tokens.borrow_mut() = None;
        let reset_status_bar = self.status_bar.take().is_some();
        let reset_orientations = self.orientations_set.replace(false);
        if !self.environment.get().desktop() {
            let others: Vec<Rc<Surface>> = Surface::all_live()
                .into_iter()
                .filter(|s| s.key != self.key && s.running())
                .collect();
            if reset_status_bar && !others.iter().any(|s| s.status_bar.get().is_some()) {
                crate::bridge::send(serde_json::json!({
                    "kind": "status-bar",
                    "target": 0,
                    "window": 0,
                    "statusBar": { "reset": true }
                }));
            }
            if reset_orientations && !others.iter().any(|s| s.orientations_set.get()) {
                crate::bridge::send(serde_json::json!({
                    "kind": "orientations",
                    "target": 0,
                    "window": 0,
                    "orientations": 0
                }));
            }
        }
        *self.text_locale.borrow_mut() = None;
        crate::system::clear(self);
        crate::chrome::stopped(self);
        crate::key_focus::forget(self);
        *self.anim.borrow_mut() = UiAnimation::default();
        self.nav.borrow_mut().reset();
        crate::input::reset(self);
        crate::keymap::clear(self);
        crate::text_input::surface_stopped(self.key);
        self.js_frame.set(false);
        self.frame_clients.borrow_mut().clear();
        self.restep.set(false);
        // The timer waiting finds it no longer kept.
        self.keeper.set(None);
        self.events_sent.set(0);
        self.events_handled.set(0);
        self.invalidate();
    }

    /// Calls `f` with the engine's control, if an app runs.
    /// Logs frame statistics once a second, or stops
    /// ([`crate::AppView::set_fps_monitor`]). The engine measures its
    /// commits meanwhile, which `fpsEnabled()` follows.
    pub(crate) fn set_stats(&self, on: bool) {
        *self.stats.borrow_mut() = on.then(Default::default);
        self.control(|c| c.set_perf_monitor(on.then(Default::default)));
    }

    /// The tokens the embedding app gives the engine: its overrides over
    /// its theme.
    pub(crate) fn host_tokens(&self) -> Option<nsh_engine::Tokens> {
        let theme = self.host_theme.borrow();
        let overrides = self.host_overrides.borrow();
        match (&*theme, &*overrides) {
            (Some(theme), Some(overrides)) => Some(overrides.over(theme.tokens())),
            (Some(theme), None) => Some(theme.tokens().clone()),
            (None, overrides) => overrides.clone(),
        }
    }

    /// Sends [`Surface::host_tokens`] to the engine.
    pub(crate) fn host_tokens_changed(&self) {
        let tokens = self.host_tokens();
        self.control(|c| c.set_tokens(tokens));
    }

    /// An engine runs (what [`Surface::control`] sends reaches one).
    pub(crate) fn running(&self) -> bool {
        self.control.borrow().is_some()
    }

    /// Counts the apps stopped: what was told an engine is told the next
    /// one again.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub(crate) fn control(&self, f: impl FnOnce(&EngineControl)) {
        if let Some(control) = &*self.control.borrow() {
            f(control);
        }
    }

    /// Sends an event to JS.
    pub(crate) fn event(&self, id: NodeId, kind: EventKind, payload: EventPayload) {
        self.control(|c| {
            c.dispatch_event(id, kind, payload);
            self.events_sent.set(self.events_sent.get() + 1);
        });
    }

    /// Events sent to the engine so far.
    pub(crate) fn events_sent(&self) -> u64 {
        self.events_sent.get()
    }

    /// Events the engine has handled, with what they changed applied.
    pub(crate) fn events_handled(&self) -> u64 {
        self.events_handled.get()
    }

    /// The view of node `id`.
    pub(crate) fn view(&self, id: NodeId) -> Option<NshView> {
        self.views.get(id)
    }

    /// Shows fatal app errors with `f` (development hosts, embedding apps).
    pub(crate) fn set_error_handler(&self, f: ErrorHandler) {
        *self.on_error.borrow_mut() = Some(Rc::from(f));
    }

    /// Shows fatal app errors with `f` too, besides the handler of
    /// [`Surface::set_error_handler`] (a dev session's overlay).
    #[cfg(feature = "dev")]
    pub(crate) fn set_dev_error_handler(&self, f: ErrorHandler) {
        *self.on_dev_error.borrow_mut() = Some(Rc::from(f));
    }

    /// Runs `f` when a hot update could not be applied in place.
    #[cfg(feature = "dev")]
    pub(crate) fn set_hot_update_failed(&self, f: impl Fn() + 'static) {
        *self.on_hot_update_failed.borrow_mut() = Some(Rc::new(f));
    }

    /// The text size the app is showing, including its own override.
    pub(crate) fn font_scale(&self) -> f32 {
        self.app_font_scale
            .get()
            .unwrap_or_else(|| self.environment.get().font_scale)
    }

    /// Updates the environment and tells the engine, with the embedding
    /// app's settings over the system's.
    pub(crate) fn set_environment(&self, mut environment: Environment) {
        self.host_environment.get().apply(&mut environment);
        let old = self.environment.replace(environment);
        if old != environment {
            self.control(|c| c.set_environment(environment));
            crate::system::environment_applied(self);
            if old.locale != environment.locale || old.rtl != environment.rtl {
                crate::access::locale_changed(self);
            }
        }
    }

    /// The surface is drawn `width` × `height` points big at `scale`
    /// pixels per point.
    pub(crate) fn resized(self: &Rc<Self>, width: f32, height: f32, scale: f32) {
        let scale_changed = (self.scale.replace(scale) - scale).abs() > f32::EPSILON;
        let size_changed = {
            let s = self.root.state();
            s.frame.size.width.0 != width || s.frame.size.height.0 != height
        };
        if !scale_changed && !size_changed {
            return;
        }
        if size_changed {
            let mut s = self.root.state_mut();
            s.frame.size.width.0 = width;
            s.frame.size.height.0 = height;
        }
        let mut env = self.environment.get();
        env.window = nsh_core::Size::new(nsh_core::Points(width), nsh_core::Points(height));
        env.pixel_ratio = scale;
        self.environment.set(env);
        self.control(|c| {
            c.resize(Size::new(Points(width), Points(height)));
            c.set_environment(env);
        });
        crate::navigation::surface_resized(self, width, height);
        crate::system::surface_resized(self, width, height);
        for f in self.on_resized.borrow().iter() {
            f(width, height);
        }
        self.invalidate();
    }

    /// Asks for the surface to be drawn again (once, however often asked
    /// before it is): [`flush_all`] notifies its view.
    pub(crate) fn invalidate(&self) {
        if !self.invalid.replace(true) {
            // Entry points flush when they end; a change made anywhere else
            // (a GPUI callback, an observer) is flushed by the main-thread
            // queue, which flushes after its jobs: GPUI's retained frames
            // never show a stale tree.
            crate::rt::invoke(|| {});
        }
    }

    /// It changed since it was last drawn.
    pub(crate) fn invalidated(&self) -> bool {
        self.invalid.get()
    }

    /// The surface is being drawn: what changed so far is in this frame.
    pub(crate) fn drawing(&self) {
        self.invalid.set(false);
    }

    /// Hosted items drawn by the frame just drawn, with their window
    /// bounds: tells them, and the ones no longer drawn.
    pub(crate) fn items_placed(&self, drawn: Vec<(Rc<dyn Hosted>, gpui::Bounds<gpui::Pixels>)>) {
        place_items(&self.placed, drawn);
    }
}

/// Hosted items drawn by a window's frame just drawn, with their window
/// bounds: tells them, and those of `placed` (the window's last frame's)
/// no longer drawn.
pub(crate) fn place_items(
    placed: &RefCell<Vec<Rc<dyn Hosted>>>,
    drawn: Vec<(Rc<dyn Hosted>, gpui::Bounds<gpui::Pixels>)>,
) {
    let mut placed = placed.borrow_mut();
    for old in placed.iter() {
        if !drawn.iter().any(|(item, _)| Rc::ptr_eq(item, old)) {
            old.placed(None);
        }
    }
    placed.clear();
    for (item, rect) in drawn {
        item.placed(Some(rect));
        placed.push(item);
    }
}

impl Surface {
    /// Applies what the engine sent.
    pub(crate) fn drain(self: &Rc<Self>) {
        self.pending.borrow().store(false, Ordering::Release);
        let messages: Vec<Message> = match &*self.rx.borrow() {
            Some(rx) => rx.try_iter().collect(),
            None => return,
        };
        let generation = self.generation.get();
        let mut applied = false;
        for message in messages {
            // A handler restarted or stopped the app: the rest was the old
            // engine's.
            if self.generation.get() != generation {
                return;
            }
            match message {
                Message::Batch(batch, content_height, scale) => {
                    self.app_font_scale.set(scale);
                    self.apply(&batch);
                    if self.content_height.replace(content_height) != content_height {
                        self.invalidate();
                    }
                    applied = true;
                    self.batches.set(self.batches.get() + 1);
                }
                Message::Error(error) => {
                    log::error!("{error}");
                    #[cfg(feature = "dev")]
                    if let Some(model) = &*self.test_model.borrow() {
                        model.error(error.to_string());
                    }
                    #[cfg(feature = "dev")]
                    {
                        let handler = self.on_dev_error.borrow().clone();
                        if let Some(f) = handler {
                            f(&error);
                        }
                    }
                    let handler = self.on_error.borrow().clone();
                    if let Some(f) = handler {
                        f(&error);
                    }
                }
                Message::Frame => self.js_frame.set(true),
                Message::HotUpdateFailed => {
                    let handler = self.on_hot_update_failed.borrow().clone();
                    if let Some(f) = handler {
                        f();
                    }
                }
                Message::Handled(events) => {
                    self.events_handled.set(events);
                    crate::text_input::engine_caught_up(self);
                }
                #[cfg(feature = "js")]
                Message::Chunk(result) => self.control(|control| match result {
                    Ok(chunk) => control.chunk_loaded(chunk),
                    Err((id, error)) => control.chunk_failed(id, error),
                }),
                Message::Run(task) => task.run(),
            }
        }
        if applied {
            self.write_animations();
            // Views may have come under (or gone from under) a still mouse.
            crate::input::rehover(self);
            if !self.frame_clients.borrow().is_empty() {
                self.restep.set(true);
            }
        }
        self.ensure_ticking();
    }

    fn apply(self: &Rc<Self>, batch: &MountBatch) {
        let now = self.clock();
        let was_suppressed = self.anim.borrow().animating() && !self.anim_wants_frames();
        let has_anim_ops = batch
            .items
            .iter()
            .any(|item| matches!(item, MountItem::Animation(_)));
        if was_suppressed && has_anim_ops {
            self.anim.borrow_mut().tick(now);
        }
        crate::access::prepare(batch);
        for item in &batch.items {
            self.anim.borrow_mut().apply(item);
            if !matches!(
                item,
                MountItem::Animation(_) | MountItem::AnimationBindings { .. }
            ) {
                self.mounter.borrow_mut().apply(self, item);
            }
        }
        self.mounter.borrow_mut().end_batch(self);
        self.anim.borrow().invalidate_visibility();
        if was_suppressed && self.anim_wants_frames() {
            self.anim.borrow_mut().mark_bound_dirty();
            if !has_anim_ops {
                self.anim.borrow_mut().tick(now);
            }
        }
        #[cfg(feature = "dev")]
        if let Some(model) = &*self.test_model.borrow() {
            model.apply(batch);
        }
        crate::access::batch_applied(self);
        crate::selectable_view::batch_applied(self);
    }

    /// Writes the animated values to the views and reports finished
    /// animations.
    pub(crate) fn write_animations(&self) {
        let (finished, moved) = {
            let mut anim = self.anim.borrow_mut();
            anim.write(&self.mounter.borrow());
            let mut moved = Vec::new();
            anim.write_components(
                |id| crate::native::has_component(self, id),
                |id, name, value| moved.push((id, std::sync::Arc::<str>::from(name), value)),
            );
            (std::mem::take(&mut anim.finished), moved)
        };
        // No surface state borrowed while the app's components run.
        crate::native::component_animated(self, moved);
        crate::scroll::pin_animated_sticky(self);
        if !finished.is_empty() {
            self.control(|c| c.animations_finished(finished));
        }
    }

    /// Calls `f` on every frame (with the frame's time) until it is done
    /// ([`Next`]): transitions, scroll glides, navigation; the first time
    /// by now even while no frames are drawn.
    pub(crate) fn on_frame(self: &Rc<Self>, f: impl FnMut(&Rc<Surface>, f64) -> Next + 'static) {
        let now = self.clock();
        self.frame_clients
            .borrow_mut()
            .push((Box::new(f), Some(now)));
        self.ensure_ticking();
    }

    /// Calls `f` on every frame while it returns true, for what only draws
    /// (a fade, a field waiting to be shown): nothing it does comes due
    /// without frames ([`Next::Frame`]).
    pub(crate) fn on_draw(self: &Rc<Self>, mut f: impl FnMut(&Rc<Surface>, f64) -> bool + 'static) {
        self.frame_clients
            .borrow_mut()
            .push((Box::new(move |surface, now| f(surface, now).into()), None));
        self.ensure_ticking();
    }

    /// [`Surface::on_draw`] while the animation graph is borrowed (its
    /// writes into the views): asks for a frame without looking at it.
    pub(crate) fn add_frame_client(&self, f: impl FnMut(&Rc<Surface>, f64) -> Next + 'static) {
        self.frame_clients.borrow_mut().push((Box::new(f), None));
        self.invalidate();
    }

    /// True while the current tick is driven by a drawn window frame.
    pub(crate) fn is_draw_tick(&self) -> bool {
        self.draw_tick.get()
    }

    /// Runs [`Surface::tick`] for a drawn window frame (`is_draw_tick() == true`).
    pub(crate) fn tick_drawn(self: &Rc<Self>) {
        self.draw_tick.set(true);
        self.tick();
        self.draw_tick.set(false);
    }

    /// Whether a native animation runs: the graph's (not one looping
    /// forever, which no test step waits for), or the platform's own
    /// (scroll glides).
    #[cfg(feature = "dev")]
    pub(crate) fn animating(&self) -> bool {
        self.anim.borrow().finishing() || !self.frame_clients.borrow().is_empty()
    }

    /// Keeps the model the agent's steps see of the app
    /// ([`nsh_testing::agent::Model`]): every batch applied and every error
    /// go to it from now on.
    #[cfg(feature = "dev")]
    pub(crate) fn set_test_model(&self, model: Option<std::sync::Arc<nsh_testing::agent::Model>>) {
        *self.test_model.borrow_mut() = model;
    }

    /// Whether mounted view `id` is effectively visible in the live tree.
    /// The walk happens only when animation frame demand is recomputed;
    /// borrow-blocked trees stay conservatively visible.
    fn view_visible(&self, id: NodeId) -> bool {
        let Ok(mounter) = self.mounter.try_borrow() else {
            return true;
        };
        let Some(found) = mounter.views.try_get(id) else {
            return true;
        };
        let Some(mut cur) = found else {
            return false;
        };
        for _ in 0..256 {
            {
                let state = cur.state();
                if state.style.hidden {
                    return false;
                }
                if state.props.beyond_root && state.props.overlay_anchor.is_some() {
                    return true;
                }
            }
            if cur.id() == ROOT_ID {
                return true;
            }
            let Some(parent) = cur.parent_view() else {
                return false;
            };
            cur = parent;
        }
        false
    }

    /// Frame demand of the animation graph, using the live mounter tree
    /// only when the epoch-keyed cache misses.
    fn anim_wants_frames(&self) -> bool {
        let Ok(anim) = self.anim.try_borrow() else {
            return true;
        };
        if !anim.animating() {
            return false;
        }
        if let Some(cached) = anim.cached_wants_frames() {
            return cached;
        }
        anim.wants_frames(|id| self.view_visible(id))
    }

    /// Something animates or JS wants a frame: the view keeps drawing
    /// frames ([`crate::render`]).
    pub(crate) fn wants_frames(&self) -> bool {
        self.js_frame.get() || self.anim_wants_frames() || !self.frame_clients.borrow().is_empty()
    }

    /// Draws frames while animations run or JS wants a frame, and keeps
    /// their deadlines while no frames come.
    pub(crate) fn ensure_ticking(self: &Rc<Self>) {
        if self.wants_frames() {
            self.keep_deadline();
            self.invalidate();
        } else if self.anim.borrow().animating() {
            self.keep_deadline();
        }
    }

    /// One animation frame (called while the surface is drawn, before its
    /// views are, or by [`Surface::keep_deadline`] when no frame came).
    pub(crate) fn tick(self: &Rc<Self>) {
        let now = self.clock();
        self.last_tick.set(now);
        self.restep.set(false);
        self.ticking.set(true);
        if self.anim.borrow().animating() {
            self.anim.borrow_mut().tick(now);
            self.write_animations();
        }
        if self.js_frame.replace(false) {
            self.control(|c| c.frame());
        }
        let clients = std::mem::take(&mut *self.frame_clients.borrow_mut());
        let mut kept: Vec<(FrameClient, Option<f64>)> = clients
            .into_iter()
            .filter_map(|(mut f, _)| match f(self, now) {
                Next::Done => None,
                Next::Frame => Some((f, None)),
                Next::At(at) => Some((f, Some(at))),
            })
            .collect();
        // Clients added while running stay after the ones kept.
        let mut added = std::mem::take(&mut *self.frame_clients.borrow_mut());
        kept.append(&mut added);
        *self.frame_clients.borrow_mut() = kept;
        self.ticking.set(false);
        self.keep_deadline();
    }

    /// When the next thing that changes the app's state comes due without
    /// a frame (seconds, [`Surface::clock`]): an animation of the graph or
    /// a frame client ending, or `now` after a batch moved what the frame
    /// clients reported. `None` when only drawing is left: an animation
    /// looping forever, a fade, a JS frame request. Batches are applied as
    /// they arrive ([`Surface::drain`]), never held for a frame.
    fn deadline(&self, now: f64) -> Option<f64> {
        let restep = self.restep.get().then_some(now);
        let clients = self
            .frame_clients
            .borrow()
            .iter()
            .filter_map(|(_, at)| *at)
            .reduce(f64::min);
        [self.anim.borrow().deadline(now), clients, restep]
            .into_iter()
            .flatten()
            .reduce(f64::min)
    }

    /// Makes what comes due happen on time while no frames are drawn: a
    /// window that is not presented (minimized, hidden, a suspended Wayland
    /// toplevel) or a view no longer rendered gets no frames, and
    /// animations must still end (a transition detaches its views when it
    /// does, a modal reports its dismissal, an animation its end to JS). A
    /// timer on the main thread ([`crate::rt::after_ms`]) waits for the
    /// next deadline ([`Surface::deadline`]) and a little more ([`LATE`]);
    /// if no tick ran since it came due, it ticks outside the paint, which
    /// steps everything to the time, ends what ended and gives the next
    /// deadline. Nothing in a tick needs GPUI's window: what it changes
    /// only marks the surface invalid, and the window draws it when it
    /// shows again. While frames come they always tick first and the timer
    /// only schedules the next; nothing is scheduled for what only draws
    /// (a spinner, a JS frame request), so a hidden window with an endless
    /// animation does no work.
    fn keep_deadline(self: &Rc<Self>) {
        // The tick schedules when it ends, with every client's deadline.
        if self.ticking.get() {
            return;
        }
        let now = self.clock();
        let Some(at) = self.deadline(now) else {
            return;
        };
        // One timer at a time: the one waiting for an earlier deadline
        // schedules the next when it fires.
        if self.keeper.get().is_some_and(|pending| pending <= at) {
            return;
        }
        self.keeper.set(Some(at));
        let key = self.key;
        let ms = ((at + LATE - now).max(0.0) * 1000.0).ceil() as u64;
        crate::rt::after_ms(ms, move || {
            let Some(surface) = Surface::by_key(key) else {
                return;
            };
            // An earlier deadline (or a restart) took its place.
            if surface.keeper.get() != Some(at) {
                return;
            }
            surface.keeper.set(None);
            if surface.last_tick.get() < at
                && (surface.wants_frames() || surface.anim.borrow().animating())
            {
                surface.tick();
            } else {
                surface.keep_deadline();
            }
        });
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let key = self.key;
        let _ = SURFACES.try_with(|s| s.borrow_mut().remove(&key));
    }
}

/// Notifies the views of this thread's surfaces that changed, and those
/// of their windows of their own.
pub(crate) fn flush_all(cx: &mut gpui::App) {
    let ids: Vec<gpui::EntityId> = SURFACES.with(|s| {
        let mut ids = Vec::new();
        for surface in s.borrow().values().filter_map(Weak::upgrade) {
            crate::window::changed_windows(&surface, &mut ids);
            if !surface.invalid.get() {
                continue;
            }
            if let Some(stats) = surface.stats.borrow_mut().as_mut() {
                stats.notified();
            }
            ids.extend(surface.entity.get());
        }
        ids
    });
    for id in ids {
        cx.notify(id);
    }
}
