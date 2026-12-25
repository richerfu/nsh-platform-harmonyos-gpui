//! OpenHarmony Ability entry and packaged resources.

use std::{path::PathBuf, sync::Arc};

use crate::{AppOptions, AppSource, CacheLocation, CacheOptions};
use anyhow::{Context as _, Result};
use gpui::{Application, ApplicationHandle, RawFileAssets};
pub use openharmony_ability::OpenHarmonyApp;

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

fn run(
    app: OpenHarmonyApp,
    source: AppSource,
    mut options: AppOptions,
    chunks: Option<RawFileAssets>,
) -> Result<ApplicationHandle> {
    options.attach(app.clone());
    app.register_plugin(crate::bridge::NativePlugin)?;
    let assets = RawFileAssets::from_app(app.clone());
    let platform = gpui::try_current_platform(app, Default::default())?;
    let application = Application::with_platform(platform).with_assets(assets);
    application.on_reopen(|cx| cx.refresh_windows());
    Ok(application.run_embedded(move |cx| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if options.background {
            crate::window::run_in_background(cx);
        }
        crate::window::place_windows(options.display, options.keep_size, cx);
        let (opening, shown) = crate::app::open(source, options, chunks, cx);
        cx.spawn(async move |cx| {
            let result = opening.await;
            cx.update(|cx| match result {
                Ok(_) if shown => cx.activate(true),
                Ok(_) => {}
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
    let options = AppOptions {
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
    let source = match root {
        #[cfg(feature = "dev")]
        root if config["devUrl"].is_string() => {
            if let Some(root) = root {
                crate::set_root(root);
            }
            AppSource::DevServer(config["devUrl"].as_str().unwrap().to_owned())
        }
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
            bundle.updater_config = files.read_bytes("assets/nsh-updater.json")?.map(Arc::from);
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
