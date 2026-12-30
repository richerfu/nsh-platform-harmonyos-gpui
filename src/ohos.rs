//! OpenHarmony Ability entry and packaged resources.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    thread::ThreadId,
    time::Duration,
};

use crate::{AppOptions, AppSource, CacheLocation, CacheOptions};
use anyhow::{Context as _, Result};
use gpui::{Application, ApplicationHandle, RawFileAssets};
pub use openharmony_ability::OpenHarmonyApp;

static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
static PENDING_LAUNCH_URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Delivers an inbound URL (e.g. a shared file staged by `EntryAbility` /
/// `NativeHost`) to the active surface, or queues it until the app opens.
pub(crate) fn deliver_open_url(url: String) {
    if url.is_empty() {
        return;
    }
    let surfaces = crate::surface::Surface::all_live();
    if let Some(surface) = surfaces.last() {
        surface.open_url(&url);
        return;
    }
    let mut pending = PENDING_LAUNCH_URLS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if pending.len() >= nsh_core::url_scheme::MAX_PENDING {
        pending.remove(0);
    }
    pending.push(url);
}

impl AppOptions {
    /// Set up an embedded surface using the Ability's sandbox and resources.
    pub fn for_ability(app: OpenHarmonyApp) -> Self {
        let mut options = Self::default();
        options.attach(app);
        options
    }

    fn attach(&mut self, app: OpenHarmonyApp) {
        if matches!(self.cache.location, CacheLocation::System) {
            self.cache = app.cache_path().map_or_else(CacheOptions::off, |path| {
                CacheOptions::at(CacheLocation::Dir(PathBuf::from(path).join("nsh")))
                    .with_images(self.cache.images)
            });
        }
        self.ability = Some(app);
    }
}

/// Start GPUI in an Ability. Retain the returned handle for the lifetime of
/// the Ability. The first window opens when the XComponent surface is ready.
pub fn run_app(
    app: OpenHarmonyApp,
    source: AppSource,
    options: AppOptions,
) -> Result<ApplicationHandle> {
    run(app, source, options, None)
}

/// Shared root-aware Back dispatcher called by both the OS back interceptor
/// (`on_back_press_intercept`) and the test agent (`GpuiNative::back`).
pub(crate) fn dispatch_back(
    surface: &std::rc::Rc<crate::surface::Surface>,
    root: Option<nsh_core::NodeId>,
) -> bool {
    let _in = crate::window::enter(surface, root);
    if crate::chrome::close_menu(surface).is_ok() {
        surface.invalidate();
        return true;
    }
    if crate::system::handle_back(surface) {
        surface.invalidate();
        return true;
    }
    if crate::navigation::go_back(surface) {
        surface.invalidate();
        return true;
    }
    false
}

fn handle_back_on_main() -> bool {
    if crate::bridge::exit_fullscreen_video() {
        return true;
    }
    let surfaces = crate::surface::Surface::all_live();
    let mut foreground = Vec::new();
    let mut fallback = Vec::new();
    for surface in surfaces.into_iter().rev() {
        if !surface.running() {
            continue;
        }
        let child_active = crate::window::any_active(&surface);
        let visible = !surface.window_hidden.get() || crate::window::any_visible(&surface);
        if !visible {
            continue;
        }
        let active =
            surface.environment.get().lifecycle == nsh_engine::Lifecycle::Active || child_active;
        if active {
            foreground.push(surface);
        } else {
            fallback.push(surface);
        }
    }
    let candidates = if !foreground.is_empty() {
        foreground
    } else {
        fallback
    };
    for surface in candidates {
        let root = crate::window::active_back_root(&surface);
        if dispatch_back(&surface, root) {
            return true;
        }
    }
    false
}

#[cfg(feature = "dev")]
fn want_dev_url(app: &OpenHarmonyApp) -> Option<String> {
    app.take_want_parameters()
        .into_iter()
        .find(|entry| entry.key == "nsh.devUrl")
        .and_then(|entry| entry.string_value)
        .and_then(|url| crate::hap::normalize_dev_url(&url))
}

#[cfg(feature = "dev")]
fn take_dev_override(app: &OpenHarmonyApp) -> Option<String> {
    // Drain both launch sources so a consumed override never lingers in the
    // bridge slot when `want_dev_url` already supplied it.
    let want_url = want_dev_url(app);
    let bridge_url = crate::bridge::take_dev_url();
    want_url.or(bridge_url)
}

fn run(
    app: OpenHarmonyApp,
    source: AppSource,
    mut options: AppOptions,
    chunks: Option<RawFileAssets>,
) -> Result<ApplicationHandle> {
    let _ = MAIN_THREAD.set(std::thread::current().id());
    options.attach(app.clone());
    app.register_plugin(crate::bridge::NativePlugin)?;
    let assets = RawFileAssets::from_app(app.clone());
    let gpui::PlatformServices {
        platform, fonts, ..
    } = gpui::PlatformServices::try_new(app.clone(), Default::default())?;
    crate::text::set_font_catalog(fonts);
    // Register after platform creation so NSH's back handler supersedes
    // gpui-ohos's default empty back-handler interceptor.
    app.on_back_press_intercept(move || {
        if MAIN_THREAD
            .get()
            .is_some_and(|&tid| tid == std::thread::current().id())
        {
            return handle_back_on_main();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        crate::rt::invoke(move || {
            let _ = tx.send(handle_back_on_main());
        });
        rx.recv_timeout(Duration::from_millis(250)).unwrap_or(false)
    });
    let application = Application::with_platform(platform).with_assets(assets);
    application.on_reopen(|cx| {
        cx.refresh_windows();
        crate::chrome::reopen_all();
    });
    application.on_open_urls(|urls| {
        let surfaces = crate::surface::Surface::all_live();
        if let Some(surface) = surfaces.last() {
            for url in urls {
                surface.open_url(&url);
            }
        } else {
            let mut pending = PENDING_LAUNCH_URLS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for url in urls {
                if !url.is_empty() {
                    if pending.len() >= nsh_core::url_scheme::MAX_PENDING {
                        pending.remove(0);
                    }
                    pending.push(url);
                }
            }
        }
    });
    Ok(application.run_embedded(move |cx| {
        let _ = MAIN_THREAD.set(std::thread::current().id());
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() && !crate::chrome::is_any_parked() {
                cx.quit();
            }
        })
        .detach();
        if options.background {
            crate::window::run_in_background(cx);
        }
        crate::window::place_windows(options.display, options.keep_size, cx);
        #[cfg(feature = "dev")]
        let (source, chunks) = match take_dev_override(&app) {
            Some(url) => (AppSource::DevServer(url), None),
            None => (source, chunks),
        };
        let (opening, shown) = crate::app::open(source, options, chunks, cx);
        cx.spawn(async move |cx| {
            let result = opening.await;
            cx.update(|cx| match result {
                Ok(handle) => {
                    let pending = std::mem::take(
                        &mut *PENDING_LAUNCH_URLS
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()),
                    );
                    if !pending.is_empty() {
                        let _ = handle.update(cx, |view, _, _| {
                            for url in pending {
                                view.open_url(&url);
                            }
                        });
                        crate::rt::flush(cx);
                    }
                    if shown {
                        cx.activate(true);
                    }
                }
                Err(error) => {
                    log::error!("Cannot open NSH window: {error:#}");
                    cx.quit();
                }
            });
        })
        .detach();
    }))
}

pub(crate) fn asset_reader(app: &OpenHarmonyApp) -> nsh_core::image::loader::ReadAsset {
    let assets = RawFileAssets::from_app(app.clone());
    Arc::new(move |uri| {
        let path =
            crate::hap::asset_path(uri).ok_or_else(|| format!("Invalid asset URI: {uri}"))?;
        assets
            .read_bytes(&format!("assets/{path}"))
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("Missing packaged asset: {uri}"))
    })
}

/// Install the OHOS system logger in a standalone Ability.
#[cfg(feature = "dev")]
pub use crate::dev::init_logging;

/// Install HiLog for a standalone Ability.
#[cfg(not(feature = "dev"))]
pub fn init_logging() {
    use ohos_hilog_binding::log::{Config, init_once};
    init_once(Config::default().with_max_level(log::LevelFilter::Info));
}

/// Run the app packaged by the platform CLI. The Ability owns the returned
/// handle. Closure-based Rust roots stay on the native side of the boundary.
pub fn launch(app: OpenHarmonyApp, root: Option<fn() -> crate::Root>) -> Result<ApplicationHandle> {
    let files = RawFileAssets::from_app(app.clone());
    let config: serde_json::Value = serde_json::from_slice(
        &files
            .read_bytes("nsh-launch.json")?
            .context("Missing nsh-launch.json")?,
    )?;
    #[cfg_attr(not(feature = "js"), allow(unused_mut))]
    let mut options = AppOptions {
        title: config["name"]
            .as_str()
            .context("Missing app name")?
            .to_owned(),
        app_id: config["id"].as_str().context("Missing app id")?.to_owned(),
        limits: crate::Limits::standalone(),
        appearance: match config["appearance"].as_str() {
            Some("light") => crate::Appearance::Light,
            Some("dark") => crate::Appearance::Dark,
            _ => crate::Appearance::System,
        },
        ..Default::default()
    };
    #[cfg(feature = "dev")]
    if let Some(root) = root {
        crate::set_root(root);
    }
    #[cfg(feature = "dev")]
    let dev_override = take_dev_override(&app).or_else(|| {
        config["devUrl"]
            .as_str()
            .map(|raw| crate::hap::normalize_dev_url(raw).unwrap_or_else(|| raw.to_owned()))
    });
    let source = match root {
        #[cfg(feature = "dev")]
        _ if dev_override.is_some() => AppSource::DevServer(dev_override.unwrap()),
        Some(root) => AppSource::Rust(root()),
        #[cfg(feature = "js")]
        None => {
            let name = config["entry"].as_str().context("Missing HAP entry")?;
            anyhow::ensure!(
                matches!(name, "bundle.nshc" | "bundle.js"),
                "Invalid HAP entry"
            );
            let bytes = files
                .read_bytes(name)?
                .with_context(|| format!("Missing {name}"))?;
            // SAFETY: only the entry built into the installed HAP is accepted here.
            let mut bundle = unsafe { crate::hap::entry(bytes, name, |path| read(&files, path)) }
                .map_err(anyhow::Error::msg)?;
            bundle.app_id.get_or_insert_with(|| options.app_id.clone());
            let data_dir = app.base_path().map(PathBuf::from).map(|p| p.join("nsh"));
            if bundle.system_paths.home_dir.is_none() {
                bundle.system_paths.home_dir = data_dir.clone();
            }
            let updater_bytes = files.read_bytes("assets/nsh-updater.json")?;
            if let Some(package) = nsh_engine::updates::package_to_run(
                &mut bundle,
                updater_bytes,
                data_dir.as_deref(),
                &crate::host_profile(),
            ) {
                options.asset_base = Some(crate::AssetBase::Directory(package.assets));
                return run(app, AppSource::Bundle(package.bundle), options, None);
            }
            return run(app, AppSource::Bundle(bundle), options, Some(files));
        }
        #[cfg(not(feature = "js"))]
        None => anyhow::bail!("The native runner contains no Rust root and JS is disabled"),
    };
    run_app(app, source, options)
}

#[cfg(feature = "js")]
pub(crate) fn read(files: &RawFileAssets, path: &str) -> Result<Vec<u8>, String> {
    files
        .read_bytes(path)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Missing rawfile {path}"))
}
