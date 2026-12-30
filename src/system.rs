//! Surface environment, async clipboard, native pickers/file requests, audio,
//! notifications, haptics, system commands and in-surface dialogs.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{
    AnyWindowHandle, Context, FontWeight, Hsla, SharedString, TextAlign, TextRun, Window,
    WindowAppearance, WindowTextSystem, px,
};
use nsh_core::{
    AlertDialogRequest, Color, Command, DialogButtonStyle, EventKind, EventPayload, NodeId,
    PayloadValue, Points, ROOT_ID,
    element::PropEnum as _,
    notifications::{NotificationCommand, NotificationEvent},
    platform::{Appearance, HourCycle, clipboard},
};
use nsh_engine::{
    ColorScheme, Edges, Environment, Languages, Lifecycle, Locale, LocaleSettings, TimeZone,
};
use serde_json::json;

use crate::{
    app::AppView,
    dialog_policy::{self, DialogInputState},
    geom::rect,
    input::{Cursor, KeyEvent, PointerKind},
    render::{DrawCx, border_quad, corners},
    services::picker_core,
    surface::{Next, Surface},
    view::{Hosted, ItemPointer, NshView},
};

/// Fades of overlays, in seconds.
const FADE_IN: f64 = 0.167;
const FADE_OUT: f64 = 0.12;

/// Virtual keys a dialog answers ([`crate::keys`] maps GPUI's to them).
const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;
const VK_A: u16 = 0x41;
const VK_C: u16 = 0x43;
const VK_V: u16 = 0x56;
const VK_X: u16 = 0x58;

static WAKE_BOUND: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Default)]
struct HostEnvData {
    locales: Vec<String>,
    region: String,
    is_24_hour_clock: Option<bool>,
    time_zone: String,
    font_size_scale: Option<f32>,
    screen_reader: bool,
    reduce_motion: bool,
}

thread_local! {
    /// The system appearance a test switched to (`nsh test --target`).
    static SIMULATED: Cell<Option<bool>> = const { Cell::new(None) };
    /// The surfaces whose environment this module keeps.
    static WATCHED: RefCell<Vec<Watched>> = const { RefCell::new(Vec::new()) };
    /// The dialogs of this thread's surfaces.
    static OVERLAYS: RefCell<Vec<Overlay>> = const { RefCell::new(Vec::new()) };
    /// Numbers overlays, to find them again from deferred calls.
    static NEXT_SERIAL: Cell<u64> = const { Cell::new(1) };
    /// Latest HarmonyOS system configuration pushed from ArkTS `NativeHost`.
    static HOST_ENV: RefCell<Option<HostEnvData>> = const { RefCell::new(None) };
    /// Surface key currently listening for notification taps.
    static NOTIFICATION_LISTENER: Cell<Option<u64>> = const { Cell::new(None) };
}

// ---------------------------------------------------------------------------
// The environment

/// What this module knows of a surface's window.
struct Watched {
    key: u64,
    surface: Weak<Surface>,
    /// The window's appearance is dark, as last seen.
    system_dark: bool,
    /// The window the surface was last drawn in.
    window: Option<AnyWindowHandle>,
    /// The surface fills a window of its own ([`own_window`]).
    owns_window: bool,
    /// The appearance last given to the window (owned windows).
    forced: Option<Appearance>,
    /// The window is the active one, as last seen.
    active: bool,
    /// The window is presented (GPUI's visibility), as last seen.
    visible: bool,
}

/// Runs `f` on the record of the surface with `key`, if it is watched.
fn with_watched<R>(key: u64, f: impl FnOnce(&mut Watched) -> R) -> Option<R> {
    WATCHED.with(|w| w.borrow_mut().iter_mut().find(|w| w.key == key).map(f))
}

/// What the system's settings say (besides the color scheme, which is the
/// window's).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    font_scale: f32,
    reduce_motion: bool,
    rtl: bool,
    screen_reader: bool,
    locale: Locale,
    locale_settings: LocaleSettings,
    os_version: (u16, u16),
}

/// Receives real HarmonyOS i18n, fontSizeScale, accessibility and configuration
/// updates pushed from `NativeHost.ets`.
pub(crate) fn apply_host_env_update(data: &serde_json::Value) {
    let locales = data["locales"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let region = data["region"].as_str().unwrap_or_default().to_owned();
    let is_24_hour_clock = data["is24HourClock"].as_bool();
    let time_zone = data["timeZone"].as_str().unwrap_or_default().to_owned();
    let font_size_scale = data["fontSizeScale"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(crate::viewport::font_scale);
    let screen_reader = data["screenReader"].as_bool().unwrap_or(false);
    let reduce_motion = data["reduceMotion"].as_bool().unwrap_or(false);

    HOST_ENV.with(|cell| {
        *cell.borrow_mut() = Some(HostEnvData {
            locales,
            region,
            is_24_hour_clock,
            time_zone,
            font_size_scale,
            screen_reader,
            reduce_motion,
        });
    });

    let surfaces: Vec<Rc<Surface>> = WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.surface.strong_count() > 0);
        w.iter().filter_map(|w| w.surface.upgrade()).collect()
    });
    for surface in surfaces {
        update(&surface);
        surface.invalidate();
    }
}

/// Makes the system look dark (or light) from now on (`nsh test
/// --target`'s color scheme).
#[cfg(feature = "dev")]
pub(crate) fn simulate_system_scheme(dark: bool) {
    SIMULATED.with(|s| s.set(Some(dark)));
    let surfaces: Vec<Rc<Surface>> = WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.surface.strong_count() > 0);
        w.iter_mut()
            .filter_map(|w| {
                w.system_dark = dark;
                w.surface.upgrade()
            })
            .collect()
    });
    for surface in surfaces {
        update(&surface);
        surface.invalidate();
        crate::window::scheme_simulated(&surface);
    }
}

/// A surface's window (or one of its child `<Window>`s) was activated,
/// deactivated, shown or hidden: every surface follows.
pub(crate) fn lifecycle_changed() {
    let surfaces: Vec<Rc<Surface>> = WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.surface.strong_count() > 0);
        w.iter().filter_map(|w| w.surface.upgrade()).collect()
    });
    for surface in surfaces {
        let mut env: Environment = surface.environment.get();
        env.lifecycle = lifecycle(&surface, env.lifecycle);
        surface.set_environment(env);
    }
}

/// The app's state as `surface` sees it; `current` while it is not watched.
/// Considers both the main window and any open child `<Window>`.
fn lifecycle(surface: &Surface, current: Lifecycle) -> Lifecycle {
    let child_active = crate::window::any_active(surface);
    let child_visible = crate::window::any_visible(surface);
    WATCHED.with(|w| {
        let w = w.borrow();
        let Some(this) = w.iter().find(|w| w.key == surface.key()) else {
            return current;
        };
        if !this.visible && !child_visible {
            Lifecycle::Background
        } else if child_active || w.iter().any(|w| w.active && w.surface.strong_count() > 0) {
            Lifecycle::Active
        } else {
            Lifecycle::Inactive
        }
    })
}

/// The system appearance a test switched to (`nsh test --target`), if
/// any: dark when true.
pub(crate) fn simulated_scheme() -> Option<bool> {
    SIMULATED.with(Cell::get)
}

/// True when the window looks dark (or a test made the system look so).
fn window_dark(window: &Window) -> bool {
    if let Some(dark) = SIMULATED.with(Cell::get) {
        return dark;
    }
    matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// True when the surface draws in its dark appearance. The environment is
/// kept current by this module, so drawing never asks the system.
pub(crate) fn dark(surface: &Surface) -> bool {
    surface.environment.get().color_scheme == ColorScheme::Dark
}

/// The color behind the app's views (the default theme's background).
pub(crate) fn window_background(surface: &Surface) -> Color {
    if dark(surface) {
        Color(0x0a0a_0aff)
    } else {
        Color(0xffff_ffff)
    }
}

fn ensure_system_wake_observed(cx: &mut gpui::App) {
    if WAKE_BOUND.swap(true, Ordering::AcqRel) {
        return;
    }
    cx.on_system_wake(|cx| {
        let surfaces: Vec<Rc<Surface>> = WATCHED.with(|w| {
            let mut w = w.borrow_mut();
            w.retain(|w| w.surface.strong_count() > 0);
            w.iter().filter_map(|w| w.surface.upgrade()).collect()
        });
        for surface in surfaces {
            let mut env = surface.environment.get();
            env.wake_count = env.wake_count.wrapping_add(1);
            surface.set_environment(env);
            surface.invalidate();
        }
        crate::rt::flush(cx);
    })
    .detach();
}

/// Reads the environment of `surface`, shown in `window`, and keeps it
/// current: appearance, activation, visibility, live network monitor, and
/// system wake events.
pub(crate) fn watch_environment(
    surface: &Rc<Surface>,
    window: &mut Window,
    cx: &mut Context<AppView>,
) {
    ensure_system_wake_observed(cx);
    WATCHED.with(|w| {
        let mut w = w.borrow_mut();
        w.retain(|w| w.surface.strong_count() > 0);
        w.push(Watched {
            key: surface.key(),
            surface: Rc::downgrade(surface),
            system_dark: window_dark(window),
            window: Some(window.window_handle()),
            owns_window: false,
            forced: None,
            active: window.is_window_active(),
            visible: window.is_visible(),
        });
    });
    let net_handle = crate::services::network_monitor::register_surface(surface.key());
    *surface.network_sub.borrow_mut() = Some(net_handle);
    let mut env = surface.environment.get();
    env.network = crate::services::network_monitor::current_network();
    surface.set_environment(env);

    crate::text_input::window_visibility(surface, window.is_visible());
    cx.observe_window_appearance(window, |view, window, cx| {
        let surface = view.surface().clone();
        appearance_changed(&surface, window);
        crate::rt::flush(cx);
    })
    .detach();
    cx.observe_window_activation(window, |view, window, cx| {
        let active = window.is_window_active();
        with_watched(view.surface().key(), |w| w.active = active);
        lifecycle_changed();
        if active {
            update(view.surface());
        }
        crate::rt::flush(cx);
    })
    .detach();
    cx.observe_window_visibility(window, |view, visibility, _, cx| {
        let surface = view.surface().clone();
        with_watched(surface.key(), |w| w.visible = visibility.is_visible());
        crate::text_input::window_visibility(&surface, visibility.is_visible());
        lifecycle_changed();
        crate::rt::flush(cx);
    })
    .detach();

    if HOST_ENV.with(|c| c.borrow().is_none())
        && let Some(cached) = crate::bridge::cached_env_update()
    {
        apply_host_env_update(&cached);
    }
    for metrics in crate::bridge::cached_window_metrics() {
        crate::window::native_metrics(&metrics);
    }
    update(surface);
}

/// Refreshes bridge-backed capability flags (`env.web_*`) on every live
/// surface when `gpui_connect` attaches after `Surface::new`.
pub(crate) fn refresh_bridge_capabilities() {
    let web = crate::bridge::host().is_some_and(|h| h.web);
    for surface in Surface::all_live() {
        let mut env = surface.environment.get();
        let clipboard = crate::bridge::host().is_some();
        if env.clipboard_write_result != clipboard
            || env.web_views != web
            || env.web_input != web
            || env.web_evaluate != web
            || env.webview_requests != web
        {
            env.clipboard_write_result = clipboard;
            env.web_views = web;
            env.web_input = web;
            env.web_evaluate = web;
            env.webview_requests = web;
            surface.set_environment(env);
            surface.invalidate();
        }
    }
}

/// The surface fills a window of its own (the standalone app): the app's
/// appearance is given to the window too.
pub(crate) fn own_window(surface: &Surface) {
    with_watched(surface.key(), |w| w.owns_window = true);
    surface.invalidate();
}

/// The window's appearance changed: the settings are read again.
fn appearance_changed(surface: &Rc<Surface>, window: &Window) {
    let dark = window_dark(window);
    with_watched(surface.key(), |w| w.system_dark = dark);
    update(surface);
    surface.invalidate();
}

/// The surface is about to be drawn in `window`: remembers the window,
/// catches an appearance change no observer reported, and gives an owned
/// window the app's appearance.
pub(crate) fn window_prepaint(surface: &Rc<Surface>, window: &mut Window, cx: &mut gpui::App) {
    let handle = window.window_handle();
    let dark = window_dark(window);
    let appearance = surface.appearance.get();
    let Some((changed, force)) = with_watched(surface.key(), |w| {
        w.window = Some(handle);
        let force = (w.owns_window && w.forced != Some(appearance)).then(|| {
            w.forced = Some(appearance);
            appearance
        });
        let follows = !w.owns_window || appearance == Appearance::System;
        let changed = follows && std::mem::replace(&mut w.system_dark, dark) != dark;
        (changed, force)
    }) else {
        return;
    };
    if let Some(appearance) = force {
        cx.set_window_appearance(match appearance {
            Appearance::System => None,
            Appearance::Light => Some(WindowAppearance::Light),
            Appearance::Dark => Some(WindowAppearance::Dark),
        });
    }
    let mut env = surface.environment.get();
    let insets = window.insets();
    let safe = insets.safe_area;
    let visual = window.visual_viewport_bounds();
    let viewport = window.viewport_size();
    let (x, y) = surface.origin.get();
    let area = crate::viewport::overlap_with_ime(
        [x, y, env.window.width.0, env.window.height.0],
        [viewport.width.into(), viewport.height.into()],
        [
            safe.top.into(),
            safe.right.into(),
            safe.bottom.into(),
            safe.left.into(),
        ],
        visual.bottom().into(),
        insets.ime.bottom.into(),
    );
    env.safe_area = Edges {
        top: Points(area[0]),
        right: Points(area[1]),
        bottom: Points(area[2]),
        left: Points(area[3]),
    };
    env.reserved_regions =
        crate::window::reserved_regions(window, [x, y, env.window.width.0, env.window.height.0]);
    env.keyboard_height = Points(area[4]);
    env.keyboard_duration = crate::viewport::keyboard_duration(env.desktop(), env.reduce_motion);
    surface.set_environment(env);
    if changed {
        update(surface);
    }
}

/// The environment changed (from the system, the app or a test): the
/// root's background follows its scheme.
pub(crate) fn environment_applied(surface: &Surface) {
    if let Some(cfg) = surface.status_bar.get() {
        apply_status_bar(surface, cfg);
    }
    surface.invalidate();
}

/// `MountItem::Appearance`: the app forces light or dark (or follows the
/// system again).
pub(crate) fn set_appearance(surface: &Rc<Surface>, appearance: Appearance) {
    if surface.appearance.replace(appearance) != appearance {
        update(surface);
        surface.invalidate();
    }
}

/// The embedding app set its appearance ([`crate::AppView::set_appearance`]),
/// locale or text size: the system's settings are read again, with the
/// host's over them.
pub(crate) fn host_appearance_changed(surface: &Surface) {
    update(surface);
    surface.invalidate();
}

/// Writes the system's settings and the surface's own values into its
/// environment.
fn update(surface: &Surface) {
    let system_dark = surface
        .host_dark
        .get()
        .unwrap_or_else(|| with_watched(surface.key(), |w| w.system_dark).unwrap_or(false));
    let settings = settings(surface);
    let mut env: Environment = surface.environment.get();
    let system = if system_dark {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    };
    env.color_scheme = surface.appearance.get().resolve(system);
    env.locale = settings.locale;
    env.locale_settings = settings.locale_settings;
    env.font_scale = settings.font_scale;
    env.reduce_motion = settings.reduce_motion;
    env.rtl = settings.rtl;
    env.screen_reader = settings.screen_reader;
    env.os_version = settings.os_version;
    env.lifecycle = lifecycle(surface, env.lifecycle);
    if let Some(host) = crate::bridge::host() {
        env.web_views = host.web;
        env.web_input = host.web;
        env.web_evaluate = host.web;
        env.webview_requests = host.web;
    }
    surface.set_environment(env);
}

#[cfg_attr(windows, allow(dead_code))]
fn posix_time_zone() -> TimeZone {
    TimeZone::posix(std::env::var("TZ").ok().as_deref(), || {
        std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|target| TimeZone::parse(&target.to_string_lossy()))
            .or_else(|| {
                std::fs::read_to_string("/etc/timezone")
                    .ok()
                    .and_then(|name| TimeZone::parse(name.trim()))
            })
    })
}

/// True when the language of locale `tag` (`ar-EG`, `he`) is written right
/// to left.
fn rtl_language(tag: &str) -> bool {
    const RTL: [&str; 12] = [
        "ar", "ckb", "dv", "fa", "he", "iw", "ks", "ps", "sd", "ug", "ur", "yi",
    ];
    let language = tag.split(['-', '_']).next().unwrap_or_default();
    RTL.iter().any(|l| language.eq_ignore_ascii_case(l))
}

// ---------------------------------------------------------------------------
// Device configuration

fn settings(surface: &Surface) -> Settings {
    let config = surface
        .ability
        .as_ref()
        .map(|app| app.config())
        .unwrap_or_default();
    let host = HOST_ENV.with(|cell| cell.borrow().clone());

    let host_languages = host
        .as_ref()
        .and_then(|h| Languages::parse(h.locales.iter().map(String::as_str)));
    let base_locale = host_languages
        .map(|l| l.first())
        .or_else(|| Locale::parse(&config.language))
        .unwrap_or_default();

    // If i18n reported a separate system region (e.g., "CN" with "en"), enrich
    // a bare language tag so LocaleSettings picks the right region defaults.
    let locale = if let Some(region) = host
        .as_ref()
        .map(|h| h.region.trim())
        .filter(|r| !r.is_empty())
        && !base_locale.as_str().contains('-')
    {
        Locale::parse(&format!("{}-{region}", base_locale.as_str())).unwrap_or(base_locale)
    } else {
        base_locale
    };

    let mut locale_settings = LocaleSettings::of(locale);
    locale_settings.languages = match host_languages {
        Some(langs) => langs.preferring(locale),
        None => Languages::one(locale),
    };
    if let Some(is_24) = host.as_ref().and_then(|h| h.is_24_hour_clock) {
        locale_settings.hour_cycle = if is_24 {
            HourCycle::H24
        } else {
            HourCycle::H12
        };
    }
    locale_settings.time_zone = host
        .as_ref()
        .and_then(|h| TimeZone::parse(h.time_zone.trim()))
        .unwrap_or_else(posix_time_zone);

    let font_scale = host
        .as_ref()
        .and_then(|h| h.font_size_scale)
        .unwrap_or_else(|| crate::viewport::font_scale(config.font_size_scale));
    let reduce_motion = host.as_ref().is_some_and(|h| h.reduce_motion);
    let screen_reader = host.as_ref().is_some_and(|h| h.screen_reader);

    Settings {
        font_scale,
        reduce_motion,
        rtl: rtl_language(locale.as_str()),
        screen_reader,
        locale,
        locale_settings,
        os_version: (openharmony_ability::version::sdk_api_version() as u16, 0),
    }
}

// ---------------------------------------------------------------------------
// Async Clipboard Helpers

fn pasted_image(image: gpui::Image) -> nsh_core::PastedFile {
    nsh_core::PastedFile::new(
        format!("image.{}", image.format.extension()),
        image.format.mime_type(),
        image.bytes,
    )
}

fn paste_from_gpui_item(
    item: Option<gpui::ClipboardItem>,
    max_bytes: Option<u64>,
) -> nsh_core::PasteEvent {
    let text = item.as_ref().and_then(|i| i.text()).unwrap_or_default();
    let mut paste = nsh_core::PasteEvent::new(text);
    for entry in item.into_iter().flat_map(|item| item.into_entries()) {
        match entry {
            gpui::ClipboardEntry::Image(image) => {
                let len = image.bytes.len() as u64;
                if max_bytes.is_some_and(|limit| len > limit) {
                    paste.too_large.push(nsh_core::PastedFile::too_large(
                        format!("image.{}", image.format.extension()),
                        image.format.mime_type(),
                        len,
                    ));
                } else {
                    paste.files.push(pasted_image(image));
                }
            }
            gpui::ClipboardEntry::ExternalPaths(paths) => paste.uris.extend(
                paths
                    .paths()
                    .iter()
                    .filter(|path| path.is_absolute())
                    .map(|path| clipboard::file_url(&path.to_string_lossy())),
            ),
            _ => {}
        }
    }
    paste
}

fn paste_from_host_reply(reply: &serde_json::Value) -> Option<nsh_core::PasteEvent> {
    if reply["denied"].as_bool() == Some(true) {
        return None;
    }
    let text = reply["text"].as_str().unwrap_or_default().to_owned();
    let mut paste = nsh_core::PasteEvent::new(text);
    if let Some(html) = reply["html"].as_str()
        && !html.is_empty()
    {
        paste.html = html.to_owned();
    }
    if let Some(files) = reply["files"].as_str() {
        for line in files.lines() {
            if !line.is_empty() {
                paste.uris.push(line.to_owned());
            }
        }
    }
    if let Some(uri) = reply["uri"].as_str()
        && let Some((mime, bytes)) = clipboard::decode_data_uri(uri)
    {
        let ext = match mime {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        };
        paste.files.push(nsh_core::PastedFile::new(
            format!("image.{ext}"),
            mime,
            bytes,
        ));
    } else if let Some(too_large) = reply["tooLarge"].as_u64() {
        paste.too_large.push(nsh_core::PastedFile::too_large(
            "image.png",
            "image/png",
            too_large,
        ));
    }
    Some(paste)
}

/// Checks asynchronously whether pasteboard holds pasteable content without
/// showing a paste confirmation prompt.
pub(crate) fn has_paste_async(
    cx: &mut gpui::App,
    include_media: bool,
    on_done: impl FnOnce(bool) + 'static,
) {
    cx.spawn(async move |cx| {
        let mut has = crate::bridge::service(json!({ "op": "clipboard-has-text" }))
            .await
            .ok()
            .and_then(|v| v["has"].as_bool())
            .unwrap_or(false);
        if !has && include_media {
            has = crate::bridge::service(json!({ "op": "clipboard-has-image" }))
                .await
                .ok()
                .and_then(|v| v["has"].as_bool())
                .unwrap_or(false);
        }
        cx.update(move |cx| {
            on_done(has);
            crate::rt::flush(cx);
        });
    })
    .detach();
}

/// Reads pasteboard content asynchronously. When `MIMETYPE_TEXT_HTML` is
/// present on the system pasteboard, uses ArkTS `NativeClipboard` first so
/// rich HTML content is preserved; otherwise reads through GPUI's async
/// clipboard API and falls back to `NativeClipboard` (`PasteButton`) on denial.
pub(crate) fn read_paste_async(
    cx: &mut gpui::App,
    max_bytes: Option<u64>,
    on_done: impl FnOnce(Option<nsh_core::PasteEvent>) + 'static,
) {
    cx.spawn(async move |cx| {
        let has_html = crate::bridge::service(json!({ "op": "clipboard-has-html" }))
            .await
            .ok()
            .and_then(|v| v["has"].as_bool())
            .unwrap_or(false);
        let paste = if has_html {
            let mut req = json!({ "op": "clipboard-paste" });
            if let Some(limit) = max_bytes {
                req["maxBytes"] = json!(limit);
            }
            match crate::bridge::service(req).await {
                Ok(reply) => paste_from_host_reply(&reply),
                Err(_) => {
                    let read = cx.update(|cx| cx.read_from_clipboard_async());
                    read.await
                        .ok()
                        .map(|item| paste_from_gpui_item(item, max_bytes))
                }
            }
        } else {
            let read = cx.update(|cx| cx.read_from_clipboard_async());
            match read.await {
                Ok(item) => Some(paste_from_gpui_item(item, max_bytes)),
                Err(gpui::ClipboardReadError::Denied(_)) => {
                    let mut req = json!({ "op": "clipboard-paste" });
                    if let Some(limit) = max_bytes {
                        req["maxBytes"] = json!(limit);
                    }
                    crate::bridge::service(req)
                        .await
                        .ok()
                        .and_then(|reply| paste_from_host_reply(&reply))
                }
                Err(_) => None,
            }
        };
        cx.update(move |cx| {
            on_done(paste);
            crate::rt::flush(cx);
        });
    })
    .detach();
}

fn clipboard_answer(id: u32, has: bool, text: Option<String>, denied: bool) -> EventPayload {
    let mut fields = vec![
        ("id", PayloadValue::Number(id as f64)),
        ("has", PayloadValue::Bool(has)),
    ];
    if denied {
        fields.push(("denied", PayloadValue::Bool(true)));
    }
    if let Some(text) = text {
        fields.push(("text", PayloadValue::Str(text)));
    }
    EventPayload::Map(fields)
}

fn clipboard_denied_answer(id: u32) -> EventPayload {
    EventPayload::Map(vec![
        ("id", PayloadValue::Number(id as f64)),
        ("has", PayloadValue::Bool(false)),
        ("denied", PayloadValue::Bool(true)),
    ])
}

/// Puts `text` on the clipboard.
pub(crate) fn set_clipboard_text(text: &str) -> bool {
    set_clipboard_item(text, None)
}

/// Puts `text` (and optional `html` representation via `@ohos.pasteboard`) on
/// the system clipboard without racing plain-text and rich-HTML writes.
pub(crate) fn set_clipboard_item(text: &str, html: Option<&str>) -> bool {
    queue_clipboard_write(None, text, html);
    true
}

// NSH resolves receipt promises in submission order. Internal editor copies
// share the queue, but never consume a receipt belonging to an app command.
fn queue_clipboard_write(surface: Option<&Surface>, text: &str, html: Option<&str>) {
    thread_local! {
        static LAST:RefCell<Option<futures_channel::oneshot::Receiver<()>>>=RefCell::new(None);
    }
    let text = text.to_owned();
    let Some(session) = crate::bridge::host().map(|h| h.session) else {
        crate::rt::on_app(move |cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)));
        return;
    };
    let mut reporter = None;
    if let Some(surface) = surface {
        surface.control(|control| reporter = Some(control.clone()));
    }
    let html = html.filter(|h| !h.is_empty()).map(str::to_owned);
    let (done, wait) = futures_channel::oneshot::channel();
    let previous = LAST.with(|slot| slot.replace(Some(wait)));
    crate::rt::on_app(move |cx| {
        cx.spawn(async move |_| {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let written = crate::bridge::host().is_some_and(|h| h.session == session)
                && crate::bridge::service(
                    json!({"op":"clipboard-write-html","text":text,"html":html}),
                )
                .await
                .is_ok_and(|v| v["has"] == true);
            if let Some(control) = reporter {
                control.dispatch_event(
                    ROOT_ID,
                    EventKind::ClipboardWrite,
                    EventPayload::Map(vec![("written", PayloadValue::Bool(written))]),
                );
            }
            let _ = done.send(());
        })
        .detach();
    });
}

fn read_clipboard_text(key: u64, id: u32, has_only: bool) {
    crate::rt::on_app(move |cx| {
        if has_only {
            cx.spawn(async move |cx| {
                let payload =
                    match crate::bridge::service(json!({ "op": "clipboard-has-text" })).await {
                        Ok(reply) => {
                            let denied = reply["denied"].as_bool().unwrap_or(false);
                            let has = reply["has"].as_bool().unwrap_or(false);
                            clipboard_answer(id, has, None, denied)
                        }
                        Err(_) => clipboard_answer(id, false, None, false),
                    };
                cx.update(move |cx| {
                    if let Some(surface) = Surface::by_key(key) {
                        surface.event(ROOT_ID, EventKind::Clipboard, payload);
                    }
                    crate::rt::flush(cx);
                });
            })
            .detach();
            return;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn(async move |cx| {
            let payload = match read.await {
                Ok(item) => {
                    let text = item.and_then(|i| i.text());
                    let has = text.is_some();
                    clipboard_answer(id, has, text, false)
                }
                Err(gpui::ClipboardReadError::Denied(_)) => {
                    match crate::bridge::service(json!({ "op": "clipboard-read" })).await {
                        Ok(reply) => {
                            if reply["denied"].as_bool() == Some(true) {
                                clipboard_denied_answer(id)
                            } else {
                                let has = reply["has"].as_bool().unwrap_or(false);
                                let text = has
                                    .then(|| reply["text"].as_str().unwrap_or_default().to_owned());
                                clipboard_answer(id, has, text, false)
                            }
                        }
                        Err(_) => clipboard_denied_answer(id),
                    }
                }
                Err(_) => clipboard_answer(id, false, None, false),
            };
            cx.update(move |cx| {
                if let Some(surface) = Surface::by_key(key) {
                    surface.event(ROOT_ID, EventKind::Clipboard, payload);
                }
                crate::rt::flush(cx);
            });
        })
        .detach();
    });
}

fn read_clipboard_files(key: u64, id: u32) {
    crate::rt::on_app(move |cx| {
        let read = cx.read_from_clipboard_async();
        cx.spawn(async move |cx| {
            let payload = match read.await {
                Ok(item) => {
                    let files: Vec<String> = item
                        .into_iter()
                        .flat_map(|item| item.into_entries())
                        .filter_map(|entry| match entry {
                            gpui::ClipboardEntry::ExternalPaths(paths) => Some(paths),
                            _ => None,
                        })
                        .flat_map(|paths| paths.paths().to_vec())
                        .filter(|path| path.is_absolute())
                        .map(|path| clipboard::file_url(&path.to_string_lossy()))
                        .collect();
                    clipboard::files_answer(id, &files)
                }
                Err(gpui::ClipboardReadError::Denied(_)) => {
                    match crate::bridge::service(json!({ "op": "clipboard-files" })).await {
                        Ok(reply) if reply["denied"].as_bool() == Some(true) => {
                            clipboard_denied_answer(id)
                        }
                        Ok(reply) => {
                            let files: Vec<String> = reply["files"]
                                .as_str()
                                .unwrap_or_default()
                                .lines()
                                .filter(|l| !l.is_empty())
                                .map(str::to_owned)
                                .collect();
                            clipboard::files_answer(id, &files)
                        }
                        Err(_) => clipboard_denied_answer(id),
                    }
                }
                Err(_) => clipboard::files_answer(id, &[]),
            };
            cx.update(move |cx| {
                if let Some(surface) = Surface::by_key(key) {
                    surface.event(ROOT_ID, EventKind::Clipboard, payload);
                }
                crate::rt::flush(cx);
            });
        })
        .detach();
    });
}

fn set_clipboard_image(uri: &str) {
    let Some((mime, bytes)) = clipboard::decode_data_uri(uri) else {
        log::warn!("Clipboard.writeImage: not a base64 data: URI");
        return;
    };
    let Some(format) = gpui::ImageFormat::from_mime_type(mime) else {
        log::warn!("Clipboard.writeImage: unsupported image type {mime}");
        return;
    };
    let image = gpui::Image::from_bytes(format, bytes);
    crate::rt::on_app(move |cx| cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image)));
}

fn read_clipboard_image(key: u64, id: u32, has_only: bool) {
    crate::rt::on_app(move |cx| {
        if has_only {
            cx.spawn(async move |cx| {
                let payload = match crate::bridge::service(json!({ "op": "clipboard-has-image" }))
                    .await
                {
                    Ok(reply) if reply["denied"].as_bool() == Some(true) => {
                        clipboard_denied_answer(id)
                    }
                    Ok(reply) => {
                        clipboard::image_answer(id, reply["has"].as_bool().unwrap_or(false), None)
                    }
                    Err(_) => clipboard::image_answer(id, false, None),
                };
                cx.update(move |cx| {
                    if let Some(surface) = Surface::by_key(key) {
                        surface.event(ROOT_ID, EventKind::Clipboard, payload);
                    }
                    crate::rt::flush(cx);
                });
            })
            .detach();
            return;
        }
        let read = cx.read_from_clipboard_async();
        cx.spawn(async move |cx| {
            let answer = move |payload: EventPayload| {
                if let Some(surface) = Surface::by_key(key) {
                    surface.event(ROOT_ID, EventKind::Clipboard, payload);
                }
            };
            match read.await {
                Ok(item) => {
                    let image = item
                        .into_iter()
                        .flat_map(|item| item.into_entries())
                        .find_map(|entry| match entry {
                            gpui::ClipboardEntry::Image(image) => Some(image),
                            _ => None,
                        });
                    let Some(image) = image else {
                        cx.update(move |cx| {
                            answer(clipboard::image_answer(id, false, None));
                            crate::rt::flush(cx);
                        });
                        return;
                    };
                    std::thread::spawn(move || {
                        let png = match clipboard::Image::sniff(&image.bytes) {
                            Some(_) => None,
                            None => to_png(&image.bytes),
                        };
                        let bytes = png.as_deref().unwrap_or(&image.bytes);
                        let payload =
                            clipboard::image_answer(id, true, clipboard::Image::sniff(bytes));
                        crate::rt::invoke(move || answer(payload));
                    });
                }
                Err(gpui::ClipboardReadError::Denied(_)) => {
                    let payload =
                        match crate::bridge::service(json!({ "op": "clipboard-image" })).await {
                            Ok(reply) if reply["denied"].as_bool() == Some(true) => {
                                clipboard_denied_answer(id)
                            }
                            Ok(reply) => {
                                let has = reply["has"].as_bool().unwrap_or(false);
                                if let Some(too_large) = reply["tooLarge"].as_u64() {
                                    EventPayload::Map(vec![
                                        ("id", PayloadValue::Number(id as f64)),
                                        ("has", PayloadValue::Bool(true)),
                                        ("tooLarge", PayloadValue::Number(too_large as f64)),
                                    ])
                                } else if let Some(uri) = reply["uri"].as_str() {
                                    let mut fields = vec![
                                        ("id", PayloadValue::Number(id as f64)),
                                        ("has", PayloadValue::Bool(true)),
                                        ("uri", PayloadValue::Str(uri.to_owned())),
                                    ];
                                    if let Some(w) = reply["width"].as_f64() {
                                        fields.push(("width", PayloadValue::Number(w)));
                                    }
                                    if let Some(h) = reply["height"].as_f64() {
                                        fields.push(("height", PayloadValue::Number(h)));
                                    }
                                    EventPayload::Map(fields)
                                } else {
                                    clipboard::image_answer(id, has, None)
                                }
                            }
                            Err(_) => clipboard_denied_answer(id),
                        };
                    cx.update(move |cx| {
                        answer(payload);
                        crate::rt::flush(cx);
                    });
                }
                Err(_) => {
                    cx.update(move |cx| {
                        answer(clipboard::image_answer(id, false, None));
                        crate::rt::flush(cx);
                    });
                }
            }
        })
        .detach();
    });
}

fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = image::load_from_memory(bytes)
        .map_err(|e| log::warn!("clipboard image: {e}"))
        .ok()?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| log::warn!("clipboard image: {e}"))
        .ok()?;
    Some(png)
}

// ---------------------------------------------------------------------------
// Notifications, Haptics, Mobile Bars & System Commands

/// Delivers a notification tap emitted by `NativeNotifications.ets`.
pub(crate) fn notification_pressed(_target: u32, name: &str) {
    let target_key = NOTIFICATION_LISTENER.with(Cell::get);
    let surface = target_key
        .and_then(Surface::by_key)
        .or_else(|| Surface::all_live().into_iter().last());
    if let Some(surface) = surface {
        surface.event(
            ROOT_ID,
            EventKind::Notification,
            EventPayload::Map(vec![(
                NotificationEvent::PRESSED,
                PayloadValue::Str(name.to_owned()),
            )]),
        );
        surface.invalidate();
    }
}

fn handle_notification(surface: &Rc<Surface>, cmd: &NotificationCommand) {
    let key = surface.key();
    match cmd {
        NotificationCommand::Permission { id, ask } => {
            let (id, ask) = (*id, *ask);
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |cx| {
                    let permission = crate::bridge::service(json!({
                        "op": "notification-permission",
                        "ask": ask,
                    }))
                    .await
                    .ok()
                    .and_then(|v| v["permission"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unavailable".to_owned());
                    cx.update(move |cx| {
                        if let Some(surface) = Surface::by_key(key) {
                            surface.event(
                                ROOT_ID,
                                EventKind::Notification,
                                EventPayload::Map(vec![
                                    (NotificationEvent::ID, PayloadValue::Number(id as f64)),
                                    (NotificationEvent::PERMISSION, PayloadValue::Str(permission)),
                                ]),
                            );
                        }
                        crate::rt::flush(cx);
                    });
                })
                .detach();
            });
        }
        NotificationCommand::Show { id, notification } => {
            let id = *id;
            let name = notification.id.clone();
            let title = notification.title.clone();
            let body = notification.body.clone();
            let silent = notification.silent;
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |cx| {
                    let shown = crate::bridge::service(json!({
                        "op": "notification-show",
                        "name": name,
                        "title": title,
                        "body": body,
                        "silent": silent,
                    }))
                    .await
                    .ok()
                    .and_then(|v| v["shown"].as_bool())
                    .unwrap_or(false);
                    cx.update(move |cx| {
                        if let Some(surface) = Surface::by_key(key) {
                            surface.event(
                                ROOT_ID,
                                EventKind::Notification,
                                EventPayload::Map(vec![
                                    (NotificationEvent::ID, PayloadValue::Number(id as f64)),
                                    (NotificationEvent::SHOWN, PayloadValue::Bool(shown)),
                                ]),
                            );
                        }
                        crate::rt::flush(cx);
                    });
                })
                .detach();
            });
        }
        NotificationCommand::Close(name) => {
            let name = name.clone();
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |_| {
                    let _ = crate::bridge::service(json!({
                        "op": "notification-close",
                        "name": name,
                    }))
                    .await;
                })
                .detach();
            });
        }
        NotificationCommand::CloseAll => {
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |_| {
                    let _ = crate::bridge::service(json!({ "op": "notification-close-all" })).await;
                })
                .detach();
            });
        }
        NotificationCommand::SetBadge(count) => {
            let count = *count;
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |_| {
                    let _ = crate::bridge::service(json!({
                        "op": "notification-badge",
                        "count": count,
                    }))
                    .await;
                })
                .detach();
            });
        }
        NotificationCommand::Listen => {
            NOTIFICATION_LISTENER.with(|slot| slot.set(Some(key)));
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |_| {
                    let _ = crate::bridge::service(json!({ "op": "notification-listen" })).await;
                })
                .detach();
            });
        }
        _ => {}
    }
}

fn trigger_haptic(haptic: nsh_core::Haptic) {
    let (duration, usage) = match haptic {
        nsh_core::Haptic::Selection => (10, ohos_vibrator_binding::VibratorUsage::Touch),
        nsh_core::Haptic::Impact(nsh_core::HapticImpact::Soft) => {
            (12, ohos_vibrator_binding::VibratorUsage::Touch)
        }
        nsh_core::Haptic::Impact(nsh_core::HapticImpact::Light) => {
            (15, ohos_vibrator_binding::VibratorUsage::Touch)
        }
        nsh_core::Haptic::Impact(nsh_core::HapticImpact::Rigid) => {
            (20, ohos_vibrator_binding::VibratorUsage::PhysicalFeedback)
        }
        nsh_core::Haptic::Impact(nsh_core::HapticImpact::Medium) => {
            (25, ohos_vibrator_binding::VibratorUsage::PhysicalFeedback)
        }
        nsh_core::Haptic::Impact(nsh_core::HapticImpact::Heavy) => {
            (40, ohos_vibrator_binding::VibratorUsage::PhysicalFeedback)
        }
        nsh_core::Haptic::Notification(nsh_core::HapticNotification::Success) => {
            (30, ohos_vibrator_binding::VibratorUsage::Notification)
        }
        nsh_core::Haptic::Notification(nsh_core::HapticNotification::Warning) => {
            (45, ohos_vibrator_binding::VibratorUsage::Notification)
        }
        nsh_core::Haptic::Notification(nsh_core::HapticNotification::Error) => {
            (60, ohos_vibrator_binding::VibratorUsage::Notification)
        }
        _ => return,
    };
    let _ = ohos_vibrator_binding::start(
        duration,
        ohos_vibrator_binding::Attribute {
            vibrator_id: 0,
            usage,
        },
    );
}

fn apply_status_bar(surface: &Surface, cfg: nsh_core::StatusBarConfig) {
    if surface.environment.get().desktop() {
        return;
    }
    let light_content = match cfg.style {
        nsh_core::StatusBarStyle::Light => true,
        nsh_core::StatusBarStyle::Dark => false,
        _ => dark(surface),
    };
    crate::bridge::send(json!({
        "kind": "status-bar",
        "target": 0,
        "window": 0,
        "statusBar": {
            "enabled": !cfg.hidden,
            "lightContent": light_content,
            "animated": cfg.animated,
        }
    }));
}

// ---------------------------------------------------------------------------
// Commands

/// A command not addressed to a kind of view.
pub(crate) fn command(surface: &Rc<Surface>, _id: NodeId, command: &Command) {
    match command {
        Command::Dialog(dialog) => show_dialog(surface, dialog),
        Command::CloseDialog(dialog) => close_dialog(surface, *dialog),
        Command::SetClipboard(text) => {
            queue_clipboard_write(Some(surface), text, None);
        }
        Command::SetClipboardItem(item) => {
            queue_clipboard_write(Some(surface), &item.text, item.html.as_deref());
        }
        Command::ReadClipboard { id, has_only } => {
            read_clipboard_text(surface.key(), *id, *has_only);
        }
        Command::SetClipboardImage(uri) => set_clipboard_image(uri),
        Command::ReadClipboardImage { id, has_only } => {
            read_clipboard_image(surface.key(), *id, *has_only);
        }
        Command::ReadClipboardFiles { id } => {
            read_clipboard_files(surface.key(), *id);
        }
        Command::OpenUrl { id, url } => {
            let (key, id, url) = (surface.key(), *id, url.clone());
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |cx| {
                    let opened = crate::bridge::service(json!({
                        "op": "open-url",
                        "uri": url,
                    }))
                    .await
                    .ok()
                    .and_then(|v| v["opened"].as_bool())
                    .unwrap_or(false);
                    cx.update(move |cx| {
                        if let Some(surface) = Surface::by_key(key) {
                            surface.event(
                                ROOT_ID,
                                EventKind::OpenUrl,
                                EventPayload::Map(vec![
                                    ("id", PayloadValue::Number(id as f64)),
                                    ("opened", PayloadValue::Bool(opened)),
                                ]),
                            );
                        }
                        crate::rt::flush(cx);
                    });
                })
                .detach();
            });
        }
        Command::OpenAppSettings { id } => {
            let (key, id) = (surface.key(), *id);
            crate::rt::on_app(move |cx| {
                cx.spawn(async move |cx| {
                    let opened = crate::bridge::service(json!({
                        "op": "open-app-settings",
                    }))
                    .await
                    .ok()
                    .and_then(|v| v["opened"].as_bool())
                    .unwrap_or(false);
                    cx.update(move |cx| {
                        if let Some(surface) = Surface::by_key(key) {
                            surface.event(
                                ROOT_ID,
                                EventKind::OpenAppSettings,
                                EventPayload::Map(vec![
                                    ("id", PayloadValue::Number(id as f64)),
                                    ("opened", PayloadValue::Bool(opened)),
                                ]),
                            );
                        }
                        crate::rt::flush(cx);
                    });
                })
                .detach();
            });
        }
        Command::PickImages { id, request } => pick_images(surface, *id, *request),
        Command::PickFiles { id, request } => pick_files(surface, *id, request.clone()),
        Command::FileRequest { id, request } => file_request(surface, *id, request),
        Command::Audio(cmd) => surface.audio.command(surface, cmd.clone()),
        Command::Notification(cmd) => handle_notification(surface, cmd),
        Command::Haptic(h) => trigger_haptic(*h),
        Command::StatusBar(cfg) => {
            surface.status_bar.set(Some(*cfg));
            apply_status_bar(surface, *cfg);
        }
        Command::SetStatusBar(setting) => {
            let mut cfg = surface.status_bar.get().unwrap_or_default();
            if let Some(style) = setting.style {
                cfg.style = style;
            }
            if let Some(hidden) = setting.hidden {
                cfg.hidden = hidden;
            }
            if let Some(animated) = setting.animated {
                cfg.animated = animated;
            }
            surface.status_bar.set(Some(cfg));
            apply_status_bar(surface, cfg);
        }
        Command::Orientations(bits) => {
            if !surface.environment.get().desktop() {
                surface.orientations_set.set(*bits != 0);
                crate::bridge::send(json!({
                    "kind": "orientations",
                    "target": 0,
                    "window": 0,
                    "orientations": bits,
                }));
            }
        }
        Command::TextLocale(locale) => {
            *surface.text_locale.borrow_mut() = Some(*locale);
        }
        Command::PerfMonitorMode(mode) => {
            surface.perf_mode.set(*mode);
        }
        Command::Tokens(tokens) => {
            *surface.theme_tokens.borrow_mut() = Some(tokens.clone());
            surface.invalidate();
        }
        Command::RenderCanvas {
            id,
            drawing,
            width,
            height,
            scale,
            format,
        } => crate::canvas::render_offscreen(
            surface,
            *id,
            drawing.clone(),
            (*width, *height),
            *scale,
            *format,
        ),
        Command::ExitApp => {
            let window = with_watched(surface.key(), |w| w.window).flatten();
            if let Some(window) = window {
                crate::rt::on_app(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                });
            }
        }
        Command::Announce(text) => crate::access::announce(surface, text),
        Command::PerfMonitor(on) => surface.set_stats(*on),
        Command::LayoutAnimation(_)
        | Command::CancelPress
        | Command::SetAppUrl(_)
        | Command::PushAppUrl(_)
        | Command::MediaSession(_) => {}
        other => nsh_core::platform::warn_unsupported("gpui", other),
    }
}

// ---------------------------------------------------------------------------
// Native Pickers & FileRequests

fn pick_images(surface: &Rc<Surface>, id: u32, request: nsh_core::picker::PickRequest) {
    let mut control = None;
    surface.control(|c| control = Some(c.clone()));
    let Some(control) = control else { return };
    crate::rt::on_app(move |cx| {
        cx.spawn(async move |_| {
            let cmd = json!({
                "kind": "pick-images",
                "window": 0,
                "limit": request.limit,
                "maxDimension": request.max_dimension.map(|d| d.0),
                "quality": request.quality.map(|q| q.0),
                "compatible": request.format == nsh_core::picker::PickFormat::Compatible,
            });
            let handles = crate::bridge::pick(cmd).await.unwrap_or_default();
            std::thread::spawn(move || {
                let files = picker_core::read_picked_images(handles, &request);
                control.dispatch_event(
                    ROOT_ID,
                    EventKind::Pick,
                    EventPayload::Picked { id, files },
                );
            });
        })
        .detach();
    });
}

fn pick_files(surface: &Rc<Surface>, id: u32, request: nsh_core::picker::FilePickRequest) {
    let mut control = None;
    surface.control(|c| control = Some(c.clone()));
    let Some(control) = control else { return };
    let filters = picker_core::format_ohos_open_filters(&request.filters);
    crate::rt::on_app(move |cx| {
        cx.spawn(async move |_| {
            let cmd = json!({
                "kind": "pick-files",
                "window": 0,
                "limit": request.limit,
                "filters": filters,
            });
            let handles = crate::bridge::pick(cmd).await.unwrap_or_default();
            std::thread::spawn(move || {
                let files = picker_core::read_picked_files(handles, &request);
                control.dispatch_event(
                    ROOT_ID,
                    EventKind::Pick,
                    EventPayload::Picked { id, files },
                );
            });
        })
        .detach();
    });
}

fn file_request(surface: &Rc<Surface>, id: u32, request: &nsh_core::file_dialog::FileRequest) {
    use nsh_core::file_dialog::{FileRequest, OpenDialogKind};
    let mut control = None;
    surface.control(|c| control = Some(c.clone()));
    let Some(control) = control else { return };
    let request = request.clone();
    crate::rt::on_app(move |cx| {
        let answer =
            move |payload| control.dispatch_event(ROOT_ID, EventKind::FileRequest, payload);
        match request {
            FileRequest::OpenDialog(dialog) => {
                let mode = match dialog.kind {
                    OpenDialogKind::Folders => "folders",
                    _ => "files",
                };
                let count = if dialog.multiple { 500 } else { 1 };
                let filters = picker_core::format_ohos_open_filters(&dialog.filters);
                let default_uri = dialog
                    .directory
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());
                cx.spawn(async move |_| {
                    let reply = crate::bridge::service(json!({
                        "op": "file-open-dialog",
                        "count": count,
                        "name": mode,
                        "paths": filters,
                        "uri": default_uri,
                    }))
                    .await;
                    answer(match reply {
                        Ok(data) => EventPayload::file_answer(
                            id,
                            picker_core::parse_file_request_paths(data["files"].as_str()),
                        ),
                        Err(error) => EventPayload::file_failed(id, error),
                    });
                })
                .detach();
            }
            FileRequest::SaveDialog(dialog) => {
                let choices = picker_core::format_ohos_save_choices(&dialog.filters);
                let default_uri = dialog
                    .directory
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());
                cx.spawn(async move |_| {
                    let reply = crate::bridge::service(json!({
                        "op": "file-save-dialog",
                        "name": dialog.file_name,
                        "paths": choices,
                        "uri": default_uri,
                    }))
                    .await;
                    answer(match reply {
                        Ok(data) => EventPayload::file_answer(
                            id,
                            picker_core::parse_file_request_paths(data["files"].as_str()),
                        ),
                        Err(error) => EventPayload::file_failed(id, error),
                    });
                })
                .detach();
            }
            FileRequest::OpenPath(path) => {
                if let Err(err) = picker_core::validate_existing_file_request_path(&path) {
                    answer(EventPayload::file_failed(id, err));
                    return;
                }
                cx.spawn(async move |_| {
                    let reply = crate::bridge::service(json!({
                        "op": "file-open-path",
                        "uri": path.to_string_lossy(),
                    }))
                    .await;
                    answer(match reply {
                        Ok(_) => EventPayload::file_answer(id, Vec::new()),
                        Err(error) => EventPayload::file_failed(id, error),
                    });
                })
                .detach();
            }
            FileRequest::RevealPath(path) => {
                if let Err(err) = picker_core::validate_existing_file_request_path(&path) {
                    answer(EventPayload::file_failed(id, err));
                    return;
                }
                cx.spawn(async move |_| {
                    let reply = crate::bridge::service(json!({
                        "op": "file-reveal-path",
                        "uri": path.to_string_lossy(),
                    }))
                    .await;
                    answer(match reply {
                        Ok(_) => EventPayload::file_answer(id, Vec::new()),
                        Err(error) => EventPayload::file_failed(id, error),
                    });
                })
                .detach();
            }
            FileRequest::MoveToTrash(path) => {
                if let Err(err) = picker_core::validate_existing_file_request_path(&path) {
                    answer(EventPayload::file_failed(id, err));
                    return;
                }
                cx.spawn(async move |_| {
                    let reply = crate::bridge::service(json!({
                        "op": "file-move-to-trash",
                        "uri": path.to_string_lossy(),
                    }))
                    .await;
                    answer(match reply {
                        Ok(data) => {
                            let mut paths =
                                picker_core::parse_file_request_paths(data["files"].as_str());
                            if paths.is_empty()
                                && let Some(uri) = data["uri"].as_str().filter(|s| !s.is_empty())
                            {
                                paths.push(std::path::PathBuf::from(uri));
                            }
                            EventPayload::file_answer(id, paths)
                        }
                        Err(error) => EventPayload::file_failed(id, error),
                    });
                })
                .detach();
            }
            other => {
                log::debug!("gpui: file request {other:?} is not supported");
                answer(EventPayload::file_failed(id, "not supported"));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Dialog answers & Overlays

fn dialog_answer(id: u32, index: i32, value: Option<String>) -> EventPayload {
    let mut fields = vec![
        ("id", PayloadValue::Number(id as f64)),
        ("index", PayloadValue::Number(index as f64)),
    ];
    if let Some(value) = value {
        fields.push(("value", PayloadValue::Str(value)));
    }
    EventPayload::Map(fields)
}

/// A dialog or edit menu over a surface (hosted on `host_root`: either main
/// `ROOT_ID` or an active child `<Window>`'s root node).
struct Overlay {
    key: u64,
    serial: u64,
    host_root: Cell<NodeId>,
    kind: OverlayKind,
}

#[derive(Clone)]
enum OverlayKind {
    Dialog(Rc<DialogItem>),
    EditMenu(Rc<EditMenuItem>),
}

impl OverlayKind {
    fn item(&self) -> Rc<dyn Hosted> {
        match self {
            OverlayKind::Dialog(d) => d.clone(),
            OverlayKind::EditMenu(m) => m.clone(),
        }
    }

    fn opacity(&self) -> &Cell<f32> {
        match self {
            OverlayKind::Dialog(d) => &d.opacity,
            OverlayKind::EditMenu(m) => &m.opacity,
        }
    }

    fn closing(&self) -> bool {
        match self {
            OverlayKind::Dialog(d) => d.closing.get(),
            OverlayKind::EditMenu(m) => m.closing.get(),
        }
    }
}

fn next_serial() -> u64 {
    NEXT_SERIAL.with(|n| n.replace(n.get() + 1))
}

fn find(serial: u64) -> Option<OverlayKind> {
    OVERLAYS.with(|o| {
        o.borrow()
            .iter()
            .find(|o| o.serial == serial)
            .map(|o| o.kind.clone())
    })
}

fn host_view(surface: &Surface, host_root: NodeId) -> NshView {
    if host_root == ROOT_ID {
        surface.root.clone()
    } else {
        surface
            .view(host_root)
            .unwrap_or_else(|| surface.root.clone())
    }
}

fn host_size(surface: &Surface, host_root: NodeId) -> (f32, f32) {
    let view = host_view(surface, host_root);
    let s = view.state();
    (s.frame.size.width.0, s.frame.size.height.0)
}

fn overlays_of(surface: &Surface) -> Vec<(NodeId, OverlayKind)> {
    OVERLAYS.with(|o| {
        o.borrow()
            .iter()
            .filter(|o| o.key == surface.key())
            .map(|o| (o.host_root.get(), o.kind.clone()))
            .collect()
    })
}

fn raise_overlays_on(host: &NshView, ours: &[Rc<dyn Hosted>]) {
    if ours.is_empty() {
        return;
    }
    let is_ours = |item: &Rc<dyn Hosted>| ours.iter().any(|o| Rc::ptr_eq(o, item));
    let mut state = host.state_mut();
    let natives = &mut state.natives;
    let last_other = natives.iter().rposition(|n| !is_ours(&n.item));
    let first_ours = natives.iter().position(|n| is_ours(&n.item));
    if let (Some(last), Some(first)) = (last_other, first_ours)
        && last > first
    {
        let (mut others, mut overlays): (Vec<_>, Vec<_>) =
            natives.drain(..).partition(|n| !is_ours(&n.item));
        others.append(&mut overlays);
        *natives = others;
        drop(state);
        host.changed();
    }
}

/// Keeps overlays above any newly hosted items on main and child windows.
pub(crate) fn end_batch(surface: &Surface) {
    let all = overlays_of(surface);
    if all.is_empty() {
        return;
    }
    let mut roots: Vec<NodeId> = Vec::new();
    for (root_id, _) in &all {
        if !roots.contains(root_id) {
            roots.push(*root_id);
        }
    }
    for root_id in roots {
        let ours: Vec<Rc<dyn Hosted>> = all
            .iter()
            .filter(|(r, _)| *r == root_id)
            .map(|(_, k)| k.item())
            .collect();
        raise_overlays_on(&host_view(surface, root_id), &ours);
    }
}

/// The main surface is `width` × `height`: overlays on `ROOT_ID` follow.
pub(crate) fn surface_resized(surface: &Surface, width: f32, height: f32) {
    window_resized(surface, ROOT_ID, width, height);
}

/// A window (`ROOT_ID` or child `<Window>` root) resized: its overlays follow.
pub(crate) fn window_resized(surface: &Surface, root_id: NodeId, width: f32, height: f32) {
    let host = host_view(surface, root_id);
    for (r, kind) in overlays_of(surface) {
        if r == root_id {
            host.set_native(&kind.item(), rect(0.0, 0.0, width, height));
        }
    }
}

/// A child `<Window>` closed: dismiss any floating edit menu on it and migrate
/// any open dialog back to `surface.root` so the user is never stranded.
pub(crate) fn window_closed(surface: &Surface, root_id: NodeId) {
    if root_id == ROOT_ID {
        return;
    }
    let (width, height) = surface.size();
    let old_host = surface.view(root_id);
    let mut migrated = false;
    let mut drop_menus = Vec::new();
    OVERLAYS.with(|o| {
        for overlay in o.borrow().iter() {
            if overlay.key == surface.key() && overlay.host_root.get() == root_id {
                match &overlay.kind {
                    OverlayKind::EditMenu(_) => drop_menus.push(overlay.serial),
                    OverlayKind::Dialog(d) => {
                        if let Some(old) = &old_host {
                            old.remove_native(&overlay.kind.item());
                        }
                        overlay.host_root.set(ROOT_ID);
                        d.host_root.set(ROOT_ID);
                        *d.layout.borrow_mut() = None;
                        surface
                            .root
                            .set_native(&overlay.kind.item(), rect(0.0, 0.0, width, height));
                        migrated = true;
                    }
                }
            }
        }
    });
    for serial in drop_menus {
        drop_overlay(surface, serial);
    }
    if migrated {
        surface.root.changed();
        surface.invalidate();
    }
}

/// Whether `root_id` currently hosts a non-closing modal dialog overlay
/// (used to hide ArkUI native `Slot` overlays that would otherwise cover it).
pub(crate) fn has_dialog_on(surface: &Surface, root_id: NodeId) -> bool {
    topmost_dialog_on(surface, root_id).is_some()
}

/// The app stopped: its dialogs and notification listener go too.
pub(crate) fn clear(surface: &Surface) {
    NOTIFICATION_LISTENER.with(|slot| {
        if slot.get() == Some(surface.key()) {
            slot.set(None);
        }
    });
    let removed: Vec<Overlay> = OVERLAYS.with(|o| {
        let mut o = o.borrow_mut();
        let (removed, kept) = std::mem::take(&mut *o)
            .into_iter()
            .partition(|o| o.key == surface.key());
        *o = kept;
        removed
    });
    for overlay in removed {
        host_view(surface, overlay.host_root.get()).remove_native(&overlay.kind.item());
    }
}

fn add_overlay(surface: &Rc<Surface>, serial: u64, host_root: NodeId, kind: OverlayKind) {
    let host = host_view(surface, host_root);
    let (width, height) = host_size(surface, host_root);
    host.set_native(&kind.item(), rect(0.0, 0.0, width, height));
    OVERLAYS.with(|o| {
        o.borrow_mut().push(Overlay {
            key: surface.key(),
            serial,
            host_root: Cell::new(host_root),
            kind: kind.clone(),
        })
    });
    if surface.environment.get().reduce_motion {
        kind.opacity().set(1.0);
    } else {
        kind.opacity().set(0.0);
        fade(surface, serial, 1.0, FADE_IN, false);
    }
    host.changed();
    surface.invalidate();
}

fn close_dialog(surface: &Rc<Surface>, id: u32) {
    let serial = OVERLAYS.with(|o| {
        o.borrow().iter().find_map(|o| match &o.kind {
            OverlayKind::Dialog(d) if o.key == surface.key() && d.id == id && !d.closing.get() => {
                Some(o.serial)
            }
            _ => None,
        })
    });
    if let Some(serial) = serial {
        remove_overlay(surface, serial);
    }
}

fn remove_overlay(surface: &Rc<Surface>, serial: u64) {
    let Some(kind) = find(serial) else {
        return;
    };
    match &kind {
        OverlayKind::Dialog(d) => d.closing.set(true),
        OverlayKind::EditMenu(m) => m.closing.set(true),
    }
    if surface.environment.get().reduce_motion {
        drop_overlay(surface, serial);
    } else {
        fade(surface, serial, 0.0, FADE_OUT, true);
    }
}

fn drop_overlay(surface: &Surface, serial: u64) {
    let removed = OVERLAYS.with(|o| {
        let mut o = o.borrow_mut();
        let i = o.iter().position(|o| o.serial == serial)?;
        Some(o.remove(i))
    });
    if let Some(overlay) = removed {
        host_view(surface, overlay.host_root.get()).remove_native(&overlay.kind.item());
        surface.invalidate();
    }
}

fn fade(surface: &Rc<Surface>, serial: u64, to: f32, secs: f64, remove: bool) {
    let Some(kind) = find(serial) else {
        return;
    };
    let from = kind.opacity().get();
    let mut start = None;
    surface.on_frame(move |surface, now| {
        let Some((host_root, kind)) = OVERLAYS.with(|o| {
            o.borrow()
                .iter()
                .find(|o| o.serial == serial)
                .map(|o| (o.host_root.get(), o.kind.clone()))
        }) else {
            return Next::Done;
        };
        if !remove && kind.closing() {
            return Next::Done;
        }
        let t0 = *start.get_or_insert(now);
        let t = ((now - t0) / secs).clamp(0.0, 1.0) as f32;
        let eased = 1.0 - (1.0 - t) * (1.0 - t);
        kind.opacity().set(from + (to - from) * eased);
        host_view(surface, host_root).changed();
        if t < 1.0 {
            return if remove {
                Next::At(t0 + secs + 0.001)
            } else {
                Next::Frame
            };
        }
        if remove {
            drop_overlay(surface, serial);
        }
        Next::Done
    });
}

// ---------------------------------------------------------------------------
// Drawing helpers

struct Label {
    text: SharedString,
    size: f32,
    weight: f32,
    align: TextAlign,
    wrap: bool,
}

impl Label {
    fn new(text: &str, size: f32, weight: f32, align: TextAlign, wrap: bool) -> Label {
        Label {
            text: SharedString::from(text.to_owned()),
            size,
            weight,
            align,
            wrap,
        }
    }

    fn line_height(&self) -> f32 {
        (self.size * 1.33).round()
    }

    fn shape(&self, window: &Window, width: f32, color: Hsla) -> Vec<gpui::WrappedLine> {
        let mut font = gpui::font(SharedString::from(crate::text::ui_family().to_string()));
        font.weight = FontWeight(self.weight);
        let run = TextRun {
            len: self.text.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let wrap = (self.wrap && width.is_finite()).then(|| px(width.max(1.0)));
        window
            .text_system()
            .shape_text(self.text.clone(), px(self.size), &[run], wrap, None)
            .map(|lines| lines.into_iter().collect())
            .unwrap_or_default()
    }

    fn measure(&self, window: &Window, max_width: f32) -> (f32, f32) {
        let lh = px(self.line_height());
        let (w, h) = self
            .shape(window, max_width, Hsla::default())
            .iter()
            .map(|l| l.size(lh))
            .fold((0.0_f32, 0.0_f32), |(w, h), s| {
                (w.max(f32::from(s.width)), h + f32::from(s.height))
            });
        (w.ceil(), h.ceil())
    }

    fn draw(&self, cx: &mut DrawCx<'_>, r: nsh_core::Bounds<Points>, color: Color) {
        if cx.culled() {
            return;
        }
        let lh = self.line_height();
        let lines = self.shape(cx.window, r.size.width.0, cx.color(color));
        let mut y = if self.wrap {
            r.origin.y.0
        } else {
            r.origin.y.0 + ((r.size.height.0 - lh) / 2.0).round()
        };
        let k = cx.transform_scale();
        for line in lines {
            let origin = cx.map(r.origin.x.0, y);
            let b = cx.rect(r.origin.x.0, y, r.size.width.0, lh);
            let height = f32::from(line.size(px(lh)).height);
            let align = self.align;
            cx.paint(|window, app| {
                let _ = line.paint(origin, px(lh * k), align, Some(b), window, app);
            });
            y += height;
        }
    }
}

fn fill_rounded(cx: &mut DrawCx<'_>, r: nsh_core::Bounds<Points>, radius: f32, color: Color) {
    cx.fill_rect(r, [radius; 4], color);
}

fn stroke_rounded(
    cx: &mut DrawCx<'_>,
    r: nsh_core::Bounds<Points>,
    radius: f32,
    color: Color,
    width: f32,
) {
    if color.0 & 0xff == 0 {
        return;
    }
    let k = cx.transform_scale();
    let quad = border_quad(
        cx.rect(r.origin.x.0, r.origin.y.0, r.size.width.0, r.size.height.0),
        corners([radius; 4], k),
        gpui::Edges::all(px(width * k)),
        cx.color(color),
        gpui::BorderStyle::Solid,
    );
    cx.paint_quad(quad);
}

fn draw_shadow(cx: &mut DrawCx<'_>, r: nsh_core::Bounds<Points>, radius: f32, dy: f32, alpha: f32) {
    if cx.culled() {
        return;
    }
    let k = cx.transform_scale();
    let b = cx.rect(r.origin.x.0, r.origin.y.0, r.size.width.0, r.size.height.0);
    let shadow = gpui::BoxShadow {
        color: cx.color(with_alpha(Color::BLACK, alpha)),
        offset: gpui::point(px(0.0), px(dy * k)),
        blur_radius: px(2.0 * dy.max(4.0) * k),
        spread_radius: px(0.0),
        inset: false,
    };
    let radii = corners([radius; 4], k);
    cx.paint(|window, _| window.paint_drop_shadows(b, radii, &[shadow]));
}

fn with_alpha(c: Color, alpha: f32) -> Color {
    Color((c.0 & 0xffff_ff00) | (alpha.clamp(0.0, 1.0) * 255.0).round() as u32)
}

fn mix(c: Color, other: Color, t: f32) -> Color {
    let ch = |v: u32, s: u32| ((v >> s) & 0xff) as f32;
    let part = |s: u32| {
        let v = ch(c.0, s) + (ch(other.0, s) - ch(c.0, s)) * t;
        (v.round().clamp(0.0, 255.0) as u32) << s
    };
    Color(part(24) | part(16) | part(8) | part(0))
}

struct Palette {
    scrim: Color,
    card: Color,
    footer: Color,
    stroke: Color,
    text: Color,
    secondary: Color,
    button: Color,
    button_hover: Color,
    button_pressed: Color,
    button_stroke: Color,
    accent: Color,
    accent_text: Color,
    critical: Color,
    focus: Color,
    separator: Color,
    row_hover: Color,
}

impl Palette {
    fn new(dark: bool) -> Palette {
        if dark {
            Palette {
                scrim: Color(0x0000_0080),
                card: Color(0x2b2b_2bff),
                footer: Color(0x2020_20ff),
                stroke: Color(0x0000_0066),
                text: Color(0xffff_ffff),
                secondary: Color(0xc5c5_c5ff),
                button: Color(0x3737_37ff),
                button_hover: Color(0x3d3d_3dff),
                button_pressed: Color(0x3030_30ff),
                button_stroke: Color(0x4444_44ff),
                accent: Color(0x60cd_ffff),
                accent_text: Color(0x0000_00ff),
                critical: Color(0xd134_38ff),
                focus: Color(0xffff_ffff),
                separator: Color(0x3d3d_3dff),
                row_hover: Color(0xffff_ff0f),
            }
        } else {
            Palette {
                scrim: Color(0x0000_004d),
                card: Color(0xffff_ffff),
                footer: Color(0xf3f3_f3ff),
                stroke: Color(0x0000_0024),
                text: Color(0x1a1a_1aff),
                secondary: Color(0x5d5d_5dff),
                button: Color(0xfbfb_fbff),
                button_hover: Color(0xf6f6_f6ff),
                button_pressed: Color(0xf0f0_f0ff),
                button_stroke: Color(0xe0e0_e0ff),
                accent: Color(0x005f_b8ff),
                accent_text: Color(0xffff_ffff),
                critical: Color(0xc42b_1cff),
                focus: Color(0x0000_00e4),
                separator: Color(0xe5e5_e5ff),
                row_hover: Color(0x0000_000a),
            }
        }
    }

    fn for_surface(key: u64, dark: bool) -> Palette {
        let mut p = Palette::new(dark);
        let tokens = Surface::by_key(key).and_then(|s| s.theme_tokens.borrow().clone());
        if let Some(t) = dialog_policy::resolve_dialog_theme(tokens.as_deref(), dark) {
            if let Some(c) = t.surface {
                p.card = c;
            }
            if let Some(c) = t.footer {
                p.footer = c;
            }
            if let Some(c) = t.border {
                p.stroke = c;
                p.button_stroke = c;
                p.separator = c;
            }
            if let Some(c) = t.title {
                p.text = c;
                p.focus = c;
            }
            if let Some(c) = t.message {
                p.secondary = c;
            }
            if let Some(c) = t.button {
                p.accent = c;
            }
            if let Some(c) = t.button_foreground {
                p.accent_text = c;
            }
            if let Some(c) = t.destructive {
                p.critical = c;
            }
            if let Some(c) = t.hover {
                p.row_hover = c;
            }
        }
        p
    }
}

// ---------------------------------------------------------------------------
// Dialog layout

mod metrics {
    pub(super) const GUTTER: f32 = 16.0;
    pub(super) const PAD: f32 = 24.0;
    pub(super) const MIN_WIDTH: f32 = 320.0;
    pub(super) const MAX_WIDTH: f32 = 548.0;
    pub(super) const TITLE_GAP: f32 = 12.0;
    pub(super) const INPUT_GAP: f32 = 14.0;
    pub(super) const INPUT_HEIGHT: f32 = 34.0;
    pub(super) const INPUT_PAD_X: f32 = 10.0;
    pub(super) const BUTTON_HEIGHT: f32 = 32.0;
    pub(super) const BUTTON_PAD: f32 = 12.0;
    pub(super) const BUTTON_GAP: f32 = 8.0;
    pub(super) const RADIUS: f32 = 8.0;
    pub(super) const BUTTON_RADIUS: f32 = 4.0;
    pub(super) const SHEET_MAX_WIDTH: f32 = 420.0;
    pub(super) const SHEET_ROW: f32 = 40.0;
    pub(super) const SHEET_INSET: f32 = 4.0;
    pub(super) const SHEET_TEXT_PAD: f32 = 12.0;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Title,
    Message,
    Button(usize),
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Geometry {
    cards: Vec<nsh_core::Bounds<Points>>,
    footer: Option<nsh_core::Bounds<Points>>,
    separator: Option<nsh_core::Bounds<Points>>,
    title: Option<nsh_core::Bounds<Points>>,
    message: Option<nsh_core::Bounds<Points>>,
    input: Option<nsh_core::Bounds<Points>>,
    buttons: Vec<nsh_core::Bounds<Points>>,
    row: bool,
}

fn layout_alert(
    view: (f32, f32),
    title: bool,
    message: bool,
    has_input: bool,
    keyboard_height: f32,
    buttons: usize,
    measure: &dyn Fn(Part, f32) -> (f32, f32),
) -> Geometry {
    use metrics::*;
    let available = (view.0 - 2.0 * GUTTER).max(0.0);
    let button_widths: Vec<f32> = (0..buttons)
        .map(|i| measure(Part::Button(i), f32::INFINITY).0 + 2.0 * BUTTON_PAD)
        .collect();
    let widest_button = button_widths.iter().copied().fold(0.0, f32::max);
    let n = buttons.max(1) as f32;
    let natural = [
        title.then(|| measure(Part::Title, f32::INFINITY).0),
        message.then(|| measure(Part::Message, f32::INFINITY).0),
        Some(widest_button * n + BUTTON_GAP * (n - 1.0)),
    ]
    .into_iter()
    .flatten()
    .fold(0.0, f32::max)
        + 2.0 * PAD;
    let width = natural.clamp(MIN_WIDTH, MAX_WIDTH).min(available);
    let inner = (width - 2.0 * PAD).max(0.0);
    let column = (inner - BUTTON_GAP * (n - 1.0)) / n;
    let row = buttons <= 3 && button_widths.iter().all(|w| *w <= column);

    let title_h = if title {
        measure(Part::Title, inner).1
    } else {
        0.0
    };
    let message_h = if message {
        measure(Part::Message, inner).1
    } else {
        0.0
    };
    let gap = if title && message { TITLE_GAP } else { 0.0 };
    let text_h = title_h + gap + message_h;
    let input_top_gap = if has_input && (title || message) {
        INPUT_GAP
    } else {
        0.0
    };
    let input_h = if has_input { INPUT_HEIGHT } else { 0.0 };
    let body = PAD + text_h + input_top_gap + input_h + PAD;
    let buttons_h = if row {
        BUTTON_HEIGHT
    } else {
        n * BUTTON_HEIGHT + (n - 1.0) * BUTTON_GAP
    };
    let footer_h = PAD + buttons_h + PAD;
    let height = body + footer_h;
    let x = ((view.0 - width) / 2.0).round();
    let visible_h = (view.1 - keyboard_height.max(0.0)).max(height + 2.0 * GUTTER);
    let y = ((visible_h - height) / 2.0)
        .min((view.1 - keyboard_height.max(0.0) - height - GUTTER).max(GUTTER))
        .round()
        .max(GUTTER.min((view.1 - height).max(0.0)));
    let card = rect(x, y, width, height);
    let footer = rect(x, y + body, width, footer_h);
    let buttons = (0..buttons)
        .map(|i| {
            let i = i as f32;
            if row {
                rect(
                    x + PAD + i * (column + BUTTON_GAP),
                    footer.origin.y.0 + PAD,
                    column,
                    BUTTON_HEIGHT,
                )
            } else {
                rect(
                    x + PAD,
                    footer.origin.y.0 + PAD + i * (BUTTON_HEIGHT + BUTTON_GAP),
                    inner,
                    BUTTON_HEIGHT,
                )
            }
        })
        .collect();
    Geometry {
        cards: vec![card],
        footer: Some(footer),
        separator: None,
        title: title.then(|| rect(x + PAD, y + PAD, inner, title_h)),
        message: message.then(|| rect(x + PAD, y + PAD + title_h + gap, inner, message_h)),
        input: has_input.then(|| {
            rect(
                x + PAD,
                y + PAD + text_h + input_top_gap,
                inner,
                INPUT_HEIGHT,
            )
        }),
        buttons,
        row,
    }
}

fn layout_sheet(
    view: (f32, f32),
    title: bool,
    message: bool,
    buttons: usize,
    cancel: Option<usize>,
    measure: &dyn Fn(Part, f32) -> (f32, f32),
) -> Geometry {
    use metrics::*;
    let width = (view.0 - 2.0 * BUTTON_GAP).clamp(0.0, SHEET_MAX_WIDTH);
    let x = ((view.0 - width) / 2.0).round();
    let text_w = (width - 2.0 * SHEET_TEXT_PAD).max(0.0);
    let title_h = if title {
        measure(Part::Title, text_w).1
    } else {
        0.0
    };
    let message_h = if message {
        measure(Part::Message, text_w).1
    } else {
        0.0
    };
    let has_text = title || message;
    let header = if has_text {
        SHEET_TEXT_PAD
            + title_h
            + if title && message { 4.0 } else { 0.0 }
            + message_h
            + SHEET_TEXT_PAD
    } else {
        0.0
    };
    let options = (0..buttons).filter(|i| Some(*i) != cancel).count();
    let has_options_card = has_text || options > 0;
    let options_h = if has_options_card {
        header
            + if has_text && options > 0 { 1.0 } else { 0.0 }
            + if options > 0 {
                2.0 * SHEET_INSET + options as f32 * SHEET_ROW
            } else {
                0.0
            }
    } else {
        0.0
    };
    let cancel_h = if cancel.is_some() {
        2.0 * SHEET_INSET + SHEET_ROW
    } else {
        0.0
    };
    let gap = if has_options_card && cancel.is_some() {
        BUTTON_GAP
    } else {
        0.0
    };
    let bottom = (view.1 - 2.0 * BUTTON_GAP).max(options_h + gap + cancel_h);
    let cancel_y = bottom - cancel_h;
    let options_y = cancel_y - gap - options_h;
    let mut cards = Vec::new();
    if has_options_card {
        cards.push(rect(x, options_y, width, options_h));
    }
    if cancel.is_some() {
        cards.push(rect(x, cancel_y, width, cancel_h));
    }
    let row_w = width - 2.0 * SHEET_INSET;
    let first_row =
        options_y + header + if has_text && options > 0 { 1.0 } else { 0.0 } + SHEET_INSET;
    let mut k = 0.0;
    let buttons = (0..buttons)
        .map(|i| {
            if Some(i) == cancel {
                rect(x + SHEET_INSET, cancel_y + SHEET_INSET, row_w, SHEET_ROW)
            } else {
                let r = rect(x + SHEET_INSET, first_row + k * SHEET_ROW, row_w, SHEET_ROW);
                k += 1.0;
                r
            }
        })
        .collect();
    let title_y = options_y + SHEET_TEXT_PAD;
    Geometry {
        cards,
        footer: None,
        separator: (has_text && options > 0).then(|| rect(x, options_y + header, width, 1.0)),
        title: title.then(|| rect(x + SHEET_TEXT_PAD, title_y, text_w, title_h)),
        message: message.then(|| {
            rect(
                x + SHEET_TEXT_PAD,
                title_y + title_h + if title { 4.0 } else { 0.0 },
                text_w,
                message_h,
            )
        }),
        input: None,
        buttons,
        row: false,
    }
}

fn focus_order(count: usize, cancel: Option<usize>, sheet: bool) -> Vec<usize> {
    let mut order: Vec<usize> = (0..count)
        .filter(|i| !sheet || Some(*i) != cancel)
        .collect();
    if sheet && let Some(c) = cancel {
        order.push(c);
    }
    order
}

fn step_focus(order: &[usize], current: Option<usize>, step: isize) -> Option<usize> {
    let n = order.len() as isize;
    if n == 0 {
        return None;
    }
    let at = current.and_then(|c| order.iter().position(|i| *i == c));
    let next = match at {
        Some(at) => (at as isize + step).rem_euclid(n),
        None if step < 0 => n - 1,
        None => 0,
    };
    Some(order[next as usize])
}

// ---------------------------------------------------------------------------
// Dialogs

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Button(usize),
    Input,
    Card,
    Outside,
}

struct DialogTexts {
    title: Option<Label>,
    message: Option<Label>,
    placeholder: Option<Label>,
    buttons: Vec<Label>,
}

type CachedDialogLayout = ((f32, f32), f32, Geometry);

struct DialogItem {
    key: u64,
    serial: u64,
    host_root: Cell<NodeId>,
    id: u32,
    sheet: bool,
    cancelable: bool,
    cancel: Option<usize>,
    /// The accent button (never auto-falls back to a Destructive button).
    default: Option<usize>,
    styles: Vec<DialogButtonStyle>,
    texts: DialogTexts,
    input: Option<RefCell<DialogInputState>>,
    input_focused: Cell<bool>,
    input_font_size: f32,
    input_line: RefCell<Option<(String, Arc<gpui::LineLayout>)>>,
    input_scroll_x: Cell<f32>,
    input_drag_anchor: Cell<Option<usize>>,
    /// The geometry of the last frame and `(size, keyboard_height)`.
    layout: RefCell<Option<CachedDialogLayout>>,
    hover: Cell<Option<usize>>,
    pressed: Cell<Option<Target>>,
    focus: Cell<Option<usize>>,
    keyboard: Cell<bool>,
    opacity: Cell<f32>,
    closing: Cell<bool>,
    #[cfg_attr(not(feature = "dev"), allow(dead_code))]
    labels: Vec<String>,
}

impl DialogItem {
    fn keyboard_height(&self) -> f32 {
        Surface::by_key(self.key)
            .map(|s| s.environment.get().keyboard_height.0)
            .unwrap_or(0.0)
    }

    fn button_enabled(&self, index: usize) -> bool {
        let Some(&style) = self.styles.get(index) else {
            return false;
        };
        match &self.input {
            Some(input) => input.borrow().button_enabled(style),
            None => true,
        }
    }

    fn geometry(&self, window: &Window, size: (f32, f32)) -> Geometry {
        let kb = if self.input.is_some() {
            self.keyboard_height()
        } else {
            0.0
        };
        if let Some((s, cached_kb, g)) = &*self.layout.borrow()
            && *s == size
            && (*cached_kb - kb).abs() < 0.5
        {
            return g.clone();
        }
        let t = &self.texts;
        let measure = |part: Part, width: f32| {
            let label = match part {
                Part::Title => t.title.as_ref(),
                Part::Message => t.message.as_ref(),
                Part::Button(i) => t.buttons.get(i),
            };
            label.map_or((0.0, 0.0), |l| l.measure(window, width))
        };
        let geometry = if self.sheet {
            layout_sheet(
                size,
                t.title.is_some(),
                t.message.is_some(),
                t.buttons.len(),
                self.cancel,
                &measure,
            )
        } else {
            layout_alert(
                size,
                t.title.is_some(),
                t.message.is_some(),
                self.input.is_some(),
                kb,
                t.buttons.len(),
                &measure,
            )
        };
        *self.layout.borrow_mut() = Some((size, kb, geometry.clone()));
        geometry
    }

    fn target(&self, x: f32, y: f32) -> Target {
        let layout = self.layout.borrow();
        let Some((_, _, g)) = &*layout else {
            return Target::Outside;
        };
        let inside = |r: &nsh_core::Bounds<Points>| {
            x >= r.origin.x.0
                && y >= r.origin.y.0
                && x < r.origin.x.0 + r.size.width.0
                && y < r.origin.y.0 + r.size.height.0
        };
        if let Some(i) = g.buttons.iter().position(inside) {
            Target::Button(i)
        } else if g.input.as_ref().is_some_and(inside) {
            Target::Input
        } else if g.cards.iter().any(inside) {
            Target::Card
        } else {
            Target::Outside
        }
    }

    fn invalidate(&self) {
        if let Some(surface) = Surface::by_key(self.key) {
            host_view(&surface, self.host_root.get()).changed();
            surface.invalidate();
        }
    }

    fn answer(&self, index: i32) {
        if index >= 0 && !self.button_enabled(index as usize) {
            return;
        }
        if self.closing.replace(true) {
            return;
        }
        let value = self.input.as_ref().map(|i| i.borrow().value.clone());
        let (key, serial, id) = (self.key, self.serial, self.id);
        crate::rt::invoke(move || {
            let Some(surface) = Surface::by_key(key) else {
                return;
            };
            remove_overlay(&surface, serial);
            surface.event(ROOT_ID, EventKind::Dialog, dialog_answer(id, index, value));
        });
    }

    fn escape(&self) {
        match self.cancel {
            Some(cancel) => self.answer(cancel as i32),
            None if self.cancelable => self.answer(-1),
            None => {}
        }
    }

    fn enabled_order(&self) -> Vec<usize> {
        focus_order(self.styles.len(), self.cancel, self.sheet)
            .into_iter()
            .filter(|i| self.button_enabled(*i))
            .collect()
    }

    fn handle_input_key(&self, event: &KeyEvent) -> bool {
        let Some(input_cell) = &self.input else {
            return false;
        };
        if !self.input_focused.get() {
            return false;
        }
        let m = event.modifiers;
        let cmd = if cfg!(target_os = "macos") {
            m.meta && !m.ctrl
        } else {
            m.ctrl
        } && !m.alt
            && !m.alt_graph;
        match event.vk {
            VK_ESCAPE => {
                self.escape();
                return true;
            }
            VK_RETURN => {
                if let Some(default) = self.default
                    && self.button_enabled(default)
                {
                    self.answer(default as i32);
                }
                return true;
            }
            VK_TAB => {
                let order = self.enabled_order();
                if !order.is_empty() {
                    self.input_focused.set(false);
                    let next = if m.shift {
                        order.last().copied()
                    } else {
                        order.first().copied()
                    };
                    self.focus.set(next);
                    self.keyboard.set(true);
                    self.invalidate();
                }
                return true;
            }
            VK_BACK => {
                input_cell.borrow_mut().backspace();
                self.invalidate();
                return true;
            }
            VK_DELETE => {
                input_cell.borrow_mut().delete_forward();
                self.invalidate();
                return true;
            }
            VK_LEFT => {
                input_cell.borrow_mut().move_left(m.shift);
                self.invalidate();
                return true;
            }
            VK_RIGHT => {
                input_cell.borrow_mut().move_right(m.shift);
                self.invalidate();
                return true;
            }
            VK_HOME => {
                input_cell.borrow_mut().move_home(m.shift);
                self.invalidate();
                return true;
            }
            VK_END => {
                input_cell.borrow_mut().move_end(m.shift);
                self.invalidate();
                return true;
            }
            VK_A if cmd => {
                input_cell.borrow_mut().select_all();
                self.invalidate();
                return true;
            }
            VK_C if cmd => {
                let sel = input_cell.borrow().selected_text().to_owned();
                if !sel.is_empty() {
                    set_clipboard_text(&sel);
                }
                return true;
            }
            VK_X if cmd => {
                let sel = {
                    let mut st = input_cell.borrow_mut();
                    let s = st.selected_text().to_owned();
                    if !s.is_empty() {
                        st.insert("");
                    }
                    s
                };
                if !sel.is_empty() {
                    set_clipboard_text(&sel);
                    self.invalidate();
                }
                return true;
            }
            VK_V if cmd => {
                let serial = self.serial;
                crate::rt::on_app(move |cx| {
                    read_paste_async(cx, None, move |paste| {
                        let Some(paste) = paste else {
                            return;
                        };
                        if paste.text.is_empty() {
                            return;
                        }
                        if let Some(OverlayKind::Dialog(dialog)) = find(serial)
                            && !dialog.closing.get()
                            && let Some(cell) = &dialog.input
                        {
                            cell.borrow_mut().insert(&paste.text);
                            dialog.invalidate();
                        }
                    });
                });
                return true;
            }
            _ => {}
        }
        false
    }

    fn key(&self, event: &KeyEvent) {
        if !event.down || self.closing.get() {
            return;
        }
        if self.handle_input_key(event) {
            return;
        }
        let order = self.enabled_order();
        let step = match event.vk {
            VK_TAB if event.modifiers.shift => {
                if self.input.is_some() && self.focus.get() == order.first().copied() {
                    self.input_focused.set(true);
                    self.focus.set(None);
                    self.keyboard.set(false);
                    self.invalidate();
                    return;
                }
                -1
            }
            VK_TAB => {
                if self.input.is_some() && self.focus.get() == order.last().copied() {
                    self.input_focused.set(true);
                    self.focus.set(None);
                    self.keyboard.set(false);
                    self.invalidate();
                    return;
                }
                1
            }
            VK_RIGHT | VK_DOWN => 1,
            VK_LEFT | VK_UP => -1,
            VK_RETURN | VK_SPACE => {
                if let Some(i) = self.focus.get()
                    && self.button_enabled(i)
                {
                    self.answer(i as i32);
                }
                return;
            }
            VK_ESCAPE => return self.escape(),
            _ => return,
        };
        self.focus.set(step_focus(&order, self.focus.get(), step));
        self.keyboard.set(true);
        self.invalidate();
    }

    fn input_inner_rect(&self) -> Option<nsh_core::Bounds<Points>> {
        use metrics::*;
        let layout = self.layout.borrow();
        let (_, _, g) = layout.as_ref()?;
        let r = g.input?;
        Some(rect(
            r.origin.x.0 + INPUT_PAD_X,
            r.origin.y.0,
            (r.size.width.0 - 2.0 * INPUT_PAD_X).max(1.0),
            r.size.height.0,
        ))
    }

    fn shape_input_line(&self, text: &str) -> Option<Arc<gpui::LineLayout>> {
        if text.is_empty() {
            return None;
        }
        if let Some((cached, line)) = &*self.input_line.borrow()
            && cached == text
        {
            return Some(line.clone());
        }
        let system = Surface::by_key(self.key)?.text_system.borrow().clone()?;
        let mut font = gpui::font(SharedString::from(crate::text::ui_family().to_string()));
        font.weight = FontWeight(400.0);
        let run = TextRun {
            len: text.len(),
            font,
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaper = WindowTextSystem::new(system);
        let line = shaper.layout_line(text, px(self.input_font_size), &[run], None);
        *self.input_line.borrow_mut() = Some((text.to_owned(), line.clone()));
        Some(line)
    }

    fn x_for_input_byte(&self, text: &str, byte_idx: usize) -> f32 {
        self.shape_input_line(text)
            .map(|line| f32::from(line.x_for_index(byte_idx.min(text.len()))))
            .unwrap_or(0.0)
    }

    fn hit_input_byte(&self, x: f32) -> Option<usize> {
        let inner = self.input_inner_rect()?;
        let state = self.input.as_ref()?.borrow();
        if state.value.is_empty() {
            return Some(0);
        }
        let scroll_x = self.input_scroll_x.get();
        let local_x = (x - inner.origin.x.0 + scroll_x).max(0.0);
        let line = self.shape_input_line(&state.value)?;
        let mut idx = line.closest_index_for_x(px(local_x)).min(state.value.len());
        while idx > 0 && !state.value.is_char_boundary(idx) {
            idx -= 1;
        }
        Some(idx)
    }

    fn draw_input(&self, cx: &mut DrawCx<'_>, r: nsh_core::Bounds<Points>, p: &Palette) {
        use metrics::*;
        let Some(input_cell) = &self.input else {
            return;
        };
        let focused = self.input_focused.get();
        fill_rounded(cx, r, BUTTON_RADIUS, p.button);
        let (border_color, border_width) = if focused {
            (p.accent, 1.5)
        } else {
            (p.button_stroke, 1.0)
        };
        stroke_rounded(cx, r, BUTTON_RADIUS, border_color, border_width);

        let inner = rect(
            r.origin.x.0 + INPUT_PAD_X,
            r.origin.y.0,
            (r.size.width.0 - 2.0 * INPUT_PAD_X).max(1.0),
            r.size.height.0,
        );
        let state = input_cell.borrow();
        let text = state.value.as_str();
        if text.is_empty() {
            self.input_scroll_x.set(0.0);
            if let Some(ph) = &self.texts.placeholder {
                ph.draw(cx, inner, p.secondary);
            }
            if focused {
                let caret_h = (self.input_font_size * 1.25).min(r.size.height.0 - 10.0);
                let caret_y = r.origin.y.0 + ((r.size.height.0 - caret_h) / 2.0).round();
                cx.fill_rect(
                    rect(inner.origin.x.0, caret_y, 1.5, caret_h),
                    [0.0; 4],
                    p.accent,
                );
            }
            return;
        }

        let label = Label::new(text, self.input_font_size, 400.0, TextAlign::Left, false);
        let lines = label.shape(cx.window, f32::INFINITY, cx.color(p.text));
        let lh = label.line_height();
        let y = inner.origin.y.0 + ((inner.size.height.0 - lh) / 2.0).round();
        let (sel_start, sel_end) = (state.selection.start, state.selection.end);
        let marked = state.marked_range.clone();

        let x_for_byte = |byte_idx: usize| -> f32 {
            lines
                .first()
                .map(|line| f32::from(line.unwrapped_layout.x_for_index(byte_idx)))
                .unwrap_or(0.0)
        };

        let caret_x = x_for_byte(state.caret());
        let scroll_x = (caret_x - (inner.size.width.0 - 4.0)).max(0.0);
        self.input_scroll_x.set(scroll_x);
        let sel_span = (focused && sel_start < sel_end)
            .then(|| {
                let sx0 = (x_for_byte(sel_start) - scroll_x).clamp(0.0, inner.size.width.0);
                let sx1 = (x_for_byte(sel_end) - scroll_x).clamp(0.0, inner.size.width.0);
                (sx1 > sx0).then_some((sx0, sx1))
            })
            .flatten();
        let marked_span = marked.filter(|m| m.start < m.end).and_then(|m| {
            let mx0 = (x_for_byte(m.start) - scroll_x).clamp(0.0, inner.size.width.0);
            let mx1 = (x_for_byte(m.end) - scroll_x).clamp(0.0, inner.size.width.0);
            (mx1 > mx0).then_some((mx0, mx1))
        });

        // Selection highlight.
        if let Some((sx0, sx1)) = sel_span {
            cx.fill_rect(
                rect(inner.origin.x.0 + sx0, y, sx1 - sx0, lh),
                [2.0; 4],
                with_alpha(p.accent, 0.28),
            );
        }

        // Paint shaped text clipped to input box.
        let k = cx.transform_scale();
        let clip_bounds = cx.rect(
            inner.origin.x.0,
            inner.origin.y.0,
            inner.size.width.0,
            inner.size.height.0,
        );
        for line in lines {
            let origin = cx.map(inner.origin.x.0 - scroll_x, y);
            cx.paint(|window, app| {
                let _ = line.paint(
                    origin,
                    px(lh * k),
                    TextAlign::Left,
                    Some(clip_bounds),
                    window,
                    app,
                );
            });
        }

        // Preedit underline.
        if let Some((mx0, mx1)) = marked_span {
            cx.fill_rect(
                rect(inner.origin.x.0 + mx0, y + lh - 1.5, mx1 - mx0, 1.5),
                [0.0; 4],
                p.text,
            );
        }

        // Caret.
        if focused && sel_start == sel_end {
            let cx_local = (caret_x - scroll_x).clamp(0.0, inner.size.width.0 - 1.5);
            cx.fill_rect(
                rect(
                    inner.origin.x.0 + cx_local,
                    y + 1.0,
                    1.5,
                    (lh - 2.0).max(8.0),
                ),
                [0.0; 4],
                p.accent,
            );
        }
    }
}

impl Hosted for DialogItem {
    fn draw(&self, cx: &mut DrawCx<'_>, size: (f32, f32)) {
        use metrics::*;
        let opacity = self.opacity.get();
        if opacity <= 0.0 {
            return;
        }
        let g = self.geometry(cx.window, size);
        let p = Palette::for_surface(self.key, cx.dark);
        cx.push_opacity(opacity);
        if self.sheet {
            cx.fill_rect(rect(0.0, 0.0, size.0, size.1), [0.0; 4], p.scrim);
        }
        for card in &g.cards {
            draw_shadow(cx, *card, RADIUS, 8.0, if cx.dark { 0.6 } else { 0.25 });
            fill_rounded(cx, *card, RADIUS, p.card);
        }
        if let Some(footer) = g.footer {
            cx.fill_rect(footer, [0.0, 0.0, RADIUS, RADIUS], p.footer);
        }
        for card in &g.cards {
            stroke_rounded(cx, *card, RADIUS, p.stroke, 1.0);
        }
        if let Some(sep) = g.separator {
            cx.fill_rect(sep, [0.0; 4], p.separator);
        }
        let t = &self.texts;
        let text_color = if self.sheet { p.secondary } else { p.text };
        if let (Some(l), Some(r)) = (&t.title, g.title) {
            l.draw(cx, r, text_color);
        }
        if let (Some(l), Some(r)) = (&t.message, g.message) {
            l.draw(cx, r, text_color);
        }
        if let Some(input_rect) = g.input {
            self.draw_input(cx, input_rect, &p);
        }
        let hover = self.hover.get();
        let pressed = match self.pressed.get() {
            Some(Target::Button(i)) => Some(i),
            _ => None,
        };
        for (i, (label, r)) in t.buttons.iter().zip(&g.buttons).enumerate() {
            let style = self.styles[i];
            let enabled = self.button_enabled(i);
            let (is_hover, is_pressed) = (
                enabled && hover == Some(i),
                enabled && pressed == Some(i) && hover == Some(i),
            );
            let text = if self.sheet {
                if is_hover || is_pressed {
                    let a = if is_pressed { 2.0 } else { 1.0 };
                    let c = p.row_hover;
                    fill_rounded(
                        cx,
                        *r,
                        BUTTON_RADIUS,
                        with_alpha(c, (c.0 & 0xff) as f32 / 255.0 * a),
                    );
                }
                match style {
                    DialogButtonStyle::Destructive => p.critical,
                    _ => p.text,
                }
            } else {
                let accent = Some(i) == self.default;
                let (mut fill, mut text) = match style {
                    DialogButtonStyle::Destructive => (p.critical, Color(0xffff_ffff)),
                    _ if accent => (p.accent, p.accent_text),
                    _ => (p.button, p.text),
                };
                let filled = accent || style == DialogButtonStyle::Destructive;
                if !enabled {
                    fill = mix(fill, p.footer, 0.55);
                    text = mix(text, p.footer, 0.55);
                } else {
                    fill = match (filled, is_pressed, is_hover) {
                        (true, true, _) => mix(fill, p.card, 0.2),
                        (true, false, true) => mix(fill, p.card, 0.1),
                        (false, true, _) => p.button_pressed,
                        (false, false, true) => p.button_hover,
                        _ => fill,
                    };
                    if is_pressed && !filled {
                        text = p.secondary;
                    }
                }
                fill_rounded(cx, *r, BUTTON_RADIUS, fill);
                if !filled {
                    stroke_rounded(cx, *r, BUTTON_RADIUS, p.button_stroke, 1.0);
                }
                text
            };
            let pad = if self.sheet {
                SHEET_TEXT_PAD
            } else {
                BUTTON_PAD
            };
            label.draw(
                cx,
                rect(
                    r.origin.x.0 + pad,
                    r.origin.y.0,
                    r.size.width.0 - 2.0 * pad,
                    r.size.height.0,
                ),
                text,
            );
            if enabled && self.keyboard.get() && self.focus.get() == Some(i) {
                let ring = rect(
                    r.origin.x.0 - 3.0,
                    r.origin.y.0 - 3.0,
                    r.size.width.0 + 6.0,
                    r.size.height.0 + 6.0,
                );
                stroke_rounded(cx, ring, BUTTON_RADIUS + 3.0, p.focus, 2.0);
            }
        }
        cx.pop();
    }

    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        !self.closing.get()
    }

    fn pointer(&self, event: &ItemPointer) -> bool {
        if self.closing.get() {
            return true;
        }
        let target = self.target(event.x, event.y);
        let over = match target {
            Target::Button(i) if self.button_enabled(i) => Some(i),
            _ => None,
        };
        if self.hover.replace(over) != over {
            self.invalidate();
        }
        match event.kind {
            PointerKind::Down => {
                self.pressed.set(Some(target));
                if target == Target::Input
                    && let Some(cell) = &self.input
                {
                    self.input_focused.set(true);
                    self.focus.set(None);
                    let hit = self.hit_input_byte(event.x);
                    if let Some(hit) = hit {
                        let mut state = cell.borrow_mut();
                        if event.clicks >= 3 {
                            state.select_all();
                            self.input_drag_anchor.set(None);
                        } else if event.clicks == 2 {
                            state.unmark();
                            let (s, e) = nsh_core::text_edit::word_at(&state.value, hit);
                            state.select_bytes(s, e);
                            self.input_drag_anchor.set(None);
                        } else {
                            let anchor = if event.modifiers.shift {
                                if state.caret_at_end {
                                    state.selection.start
                                } else {
                                    state.selection.end
                                }
                            } else {
                                hit
                            };
                            state.set_caret_byte(hit, event.modifiers.shift);
                            self.input_drag_anchor.set(Some(anchor));
                        }
                    }
                    if let Some(surface) = Surface::by_key(self.key) {
                        let root = self.host_root.get();
                        surface.request_window_focus((root != ROOT_ID).then_some(root));
                    }
                    self.invalidate();
                } else {
                    self.input_drag_anchor.set(None);
                    if self.keyboard.replace(false) || over.is_some() {
                        self.invalidate();
                    }
                }
            }
            PointerKind::Up => {
                self.input_drag_anchor.set(None);
                let pressed = self.pressed.take();
                match (pressed, target) {
                    (Some(Target::Button(a)), Target::Button(b))
                        if a == b && self.button_enabled(a) =>
                    {
                        self.answer(a as i32)
                    }
                    (Some(Target::Outside), Target::Outside) if self.cancelable => self.answer(-1),
                    _ => {}
                }
                self.invalidate();
            }
            PointerKind::Cancel | PointerKind::Leave => {
                self.input_drag_anchor.set(None);
                self.pressed.set(None);
                self.hover.set(None);
                self.invalidate();
            }
            PointerKind::Move => {
                if let Some(anchor) = self.input_drag_anchor.get()
                    && let Some(cell) = &self.input
                    && let Some(hit) = self.hit_input_byte(event.x)
                {
                    cell.borrow_mut().select_bytes(anchor, hit);
                    self.invalidate();
                }
            }
        }
        true
    }

    fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        Some(match self.target(x, y) {
            Target::Input => Cursor::Text,
            Target::Button(i) if !self.button_enabled(i) => Cursor::NotAllowed,
            _ => Cursor::Arrow,
        })
    }
}

fn show_dialog(surface: &Rc<Surface>, dialog: &AlertDialogRequest) {
    let buttons = &dialog.buttons[..];
    let styles: Vec<DialogButtonStyle> = buttons.iter().map(|b| b.style).collect();
    let cancel = styles.iter().position(|s| *s == DialogButtonStyle::Cancel);
    let fs = surface.font_scale();
    let sheet = dialog.sheet;
    let dialog_input = if sheet { None } else { dialog.input.as_ref() };
    let (title_size, title_weight, text_align) = if sheet {
        (13.0, 400.0, TextAlign::Center)
    } else {
        (20.0, 600.0, TextAlign::Left)
    };
    let input_font_size = 14.0 * fs;
    let texts = DialogTexts {
        title: dialog
            .title
            .as_deref()
            .map(|t| Label::new(t, title_size * fs, title_weight, text_align, true)),
        message: dialog.message.as_deref().map(|t| {
            Label::new(
                t,
                if sheet { 13.0 } else { 14.0 } * fs,
                400.0,
                text_align,
                true,
            )
        }),
        placeholder: dialog_input
            .and_then(|i| i.placeholder.as_deref())
            .filter(|p| !p.is_empty())
            .map(|p| Label::new(p, input_font_size, 400.0, TextAlign::Left, false)),
        buttons: buttons
            .iter()
            .map(|b| {
                let weight = if sheet && b.style == DialogButtonStyle::Cancel {
                    600.0
                } else {
                    400.0
                };
                Label::new(&b.text, 14.0 * fs, weight, TextAlign::Center, false)
            })
            .collect(),
    };
    let default = if sheet {
        None
    } else {
        dialog_policy::default_button_index(buttons)
    };
    let initial_focus = if dialog_input.is_some() {
        None
    } else {
        dialog_policy::initial_focus_button_index(buttons)
    };
    let input_state = dialog_input.map(|i| RefCell::new(DialogInputState::from_request(i)));
    let has_input = input_state.is_some();
    let host_root = crate::window::active_dialog_root(surface);
    if has_input {
        surface.request_window_focus((host_root != ROOT_ID).then_some(host_root));
    }
    let serial = next_serial();
    let item = Rc::new(DialogItem {
        key: surface.key(),
        serial,
        host_root: Cell::new(host_root),
        id: dialog.id,
        sheet,
        cancelable: dialog.cancelable,
        cancel,
        default: if sheet { None } else { default },
        styles,
        texts,
        input: input_state,
        input_focused: Cell::new(has_input),
        input_font_size,
        input_line: RefCell::new(None),
        input_scroll_x: Cell::new(0.0),
        input_drag_anchor: Cell::new(None),
        layout: RefCell::new(None),
        hover: Cell::new(None),
        pressed: Cell::new(None),
        focus: Cell::new(initial_focus),
        keyboard: Cell::new(false),
        opacity: Cell::new(0.0),
        closing: Cell::new(false),
        labels: buttons.iter().map(|b| b.text.clone()).collect(),
    });
    add_overlay(surface, serial, host_root, OverlayKind::Dialog(item));
}

fn current_root(surface: &Surface) -> NodeId {
    crate::window::entered(surface).unwrap_or(ROOT_ID)
}

fn topmost_dialog_on(surface: &Surface, root_id: NodeId) -> Option<Rc<DialogItem>> {
    OVERLAYS.with(|o| {
        o.borrow().iter().rev().find_map(|o| match &o.kind {
            OverlayKind::Dialog(d)
                if o.key == surface.key() && o.host_root.get() == root_id && !d.closing.get() =>
            {
                Some(d.clone())
            }
            _ => None,
        })
    })
}

// ---------------------------------------------------------------------------
// DialogInput IME Handler (`gpui::EntityInputHandler` delegation)

pub(crate) mod dialog_ime {
    use super::*;

    fn active_dialog(surface: &Surface) -> Option<Rc<DialogItem>> {
        let top = topmost_dialog_on(surface, current_root(surface))?;
        (top.input.is_some() && top.input_focused.get()).then_some(top)
    }

    pub(crate) fn active(surface: &Surface) -> bool {
        active_dialog(surface).is_some()
    }

    #[cfg(feature = "dev")]
    pub(crate) fn char_input(surface: &Surface, text: &str) {
        if let Some(dialog) = active_dialog(surface)
            && let Some(cell) = &dialog.input
        {
            cell.borrow_mut().insert(text);
            dialog.invalidate();
        }
    }

    pub(crate) fn text_for_range(
        surface: &Surface,
        range: std::ops::Range<usize>,
        adjusted: &mut Option<std::ops::Range<usize>>,
    ) -> Option<String> {
        let dialog = active_dialog(surface)?;
        let state = dialog.input.as_ref()?.borrow();
        let (text, clamped) = state.text_for_utf16_range(range);
        *adjusted = Some(clamped);
        Some(text)
    }

    pub(crate) fn selected_text_range(surface: &Surface) -> Option<gpui::UTF16Selection> {
        let dialog = active_dialog(surface)?;
        let state = dialog.input.as_ref()?.borrow();
        Some(gpui::UTF16Selection {
            range: state.selection_utf16(),
            reversed: !state.caret_at_end && state.has_selection(),
        })
    }

    pub(crate) fn marked_text_range(surface: &Surface) -> Option<std::ops::Range<usize>> {
        let dialog = active_dialog(surface)?;
        let state = dialog.input.as_ref()?.borrow();
        state.marked_utf16()
    }

    pub(crate) fn unmark_text(surface: &Surface) {
        if let Some(dialog) = active_dialog(surface)
            && let Some(cell) = &dialog.input
        {
            cell.borrow_mut().unmark();
            dialog.invalidate();
        }
    }

    pub(crate) fn replace_text_in_range(
        surface: &Surface,
        range: Option<std::ops::Range<usize>>,
        text: &str,
    ) {
        if let Some(dialog) = active_dialog(surface)
            && let Some(cell) = &dialog.input
        {
            cell.borrow_mut().replace_utf16(range, text);
            dialog.invalidate();
        }
    }

    pub(crate) fn replace_and_mark_text_in_range(
        surface: &Surface,
        range: Option<std::ops::Range<usize>>,
        text: &str,
        selected: Option<std::ops::Range<usize>>,
    ) {
        if let Some(dialog) = active_dialog(surface)
            && let Some(cell) = &dialog.input
        {
            cell.borrow_mut()
                .replace_and_mark_utf16(range, text, selected);
            dialog.invalidate();
        }
    }

    pub(crate) fn bounds_for_range(
        surface: &Surface,
        range: std::ops::Range<usize>,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let dialog = active_dialog(surface)?;
        let inner = dialog.input_inner_rect()?;
        let state = dialog.input.as_ref()?.borrow();
        let (ox, oy) = surface.origin.get();
        let lh = (dialog.input_font_size * 1.33).round();
        let y = inner.origin.y.0 + ((inner.size.height.0 - lh) / 2.0).round();
        let caret_x = dialog.x_for_input_byte(&state.value, state.caret());
        let scroll_x = (caret_x - (inner.size.width.0 - 4.0)).max(0.0);
        dialog.input_scroll_x.set(scroll_x);
        let bytes = state.utf16_range_to_bytes(range);
        let x0 = (dialog.x_for_input_byte(&state.value, bytes.start) - scroll_x)
            .clamp(0.0, inner.size.width.0);
        let x1 = (dialog.x_for_input_byte(&state.value, bytes.end) - scroll_x)
            .clamp(0.0, inner.size.width.0);
        let width = (x1 - x0).abs().max(1.5);
        Some(gpui::Bounds::new(
            gpui::point(px(ox + inner.origin.x.0 + x0.min(x1)), px(oy + y)),
            gpui::size(px(width), px(lh)),
        ))
    }

    pub(crate) fn character_index_for_point(
        surface: &Surface,
        point: gpui::Point<gpui::Pixels>,
    ) -> Option<usize> {
        let dialog = active_dialog(surface)?;
        let (ox, _oy) = surface.origin.get();
        let byte_idx = dialog.hit_input_byte(f32::from(point.x) - ox)?;
        let state = dialog.input.as_ref()?.borrow();
        Some(state.byte_to_utf16_offset(byte_idx))
    }

    pub(crate) fn set_selected_text_range(surface: &Surface, range: std::ops::Range<usize>) {
        if let Some(dialog) = active_dialog(surface)
            && let Some(cell) = &dialog.input
        {
            cell.borrow_mut().set_selection_utf16(range);
            dialog.invalidate();
        }
    }

    pub(crate) fn text_length_utf16(surface: &Surface) -> Option<usize> {
        let dialog = active_dialog(surface)?;
        let state = dialog.input.as_ref()?.borrow();
        Some(state.utf16_len())
    }

    pub(crate) fn configuration() -> gpui::TextInputConfiguration {
        gpui::TextInputConfiguration::default()
    }
}

#[cfg(feature = "dev")]
pub(crate) fn dialog_drawn(surface: &Surface) -> bool {
    OVERLAYS
        .with(|o| {
            o.borrow().iter().rev().find_map(|o| match &o.kind {
                OverlayKind::Dialog(d) if o.key == surface.key() && !d.closing.get() => {
                    Some(d.layout.borrow().is_some())
                }
                _ => None,
            })
        })
        .unwrap_or(true)
}

#[cfg(feature = "dev")]
pub(crate) fn dialog_point(
    surface: &Rc<Surface>,
    button: Option<&str>,
) -> Result<(f32, f32), String> {
    let dialog = OVERLAYS
        .with(|o| {
            o.borrow().iter().rev().find_map(|o| match &o.kind {
                OverlayKind::Dialog(d) if o.key == surface.key() && !d.closing.get() => {
                    Some(d.clone())
                }
                _ => None,
            })
        })
        .ok_or("no dialog is shown")?;
    let layout = dialog.layout.borrow();
    let (_, _, geometry) = layout.as_ref().ok_or("the dialog is not drawn yet")?;
    match button {
        Some(text) => {
            let index = dialog
                .labels
                .iter()
                .position(|l| l == text)
                .ok_or_else(|| format!("the dialog has no button {text:?}"))?;
            let r = geometry
                .buttons
                .get(index)
                .ok_or("the dialog's button is not laid out")?;
            Ok((
                r.origin.x.0 + r.size.width.0 / 2.0,
                r.origin.y.0 + r.size.height.0 / 2.0,
            ))
        }
        None if dialog.cancelable => Ok((1.0, 1.0)),
        None => Err("the dialog can only be answered with a button".into()),
    }
}

// ---------------------------------------------------------------------------
// Floating edit menu (`Command::OpenEditMenu` / `Command::CloseEditMenu`)

struct EditMenuGeometry {
    pill: nsh_core::Bounds<Points>,
    buttons: Vec<nsh_core::Bounds<Points>>,
}

struct EditMenuItem {
    key: u64,
    serial: u64,
    host_root: Cell<NodeId>,
    target: NodeId,
    anchor: nsh_core::Bounds<Points>,
    actions: Vec<nsh_core::EditAction>,
    labels: Vec<Label>,
    layout: RefCell<Option<((f32, f32), EditMenuGeometry)>>,
    hover: Cell<Option<usize>>,
    pressed: Cell<Option<usize>>,
    opacity: Cell<f32>,
    closing: Cell<bool>,
}

impl EditMenuItem {
    fn geometry(&self, window: &Window, size: (f32, f32)) -> EditMenuGeometry {
        if let Some((s, g)) = &*self.layout.borrow()
            && *s == size
        {
            return EditMenuGeometry {
                pill: g.pill,
                buttons: g.buttons.clone(),
            };
        }
        const PAD_X: f32 = 12.0;
        const PILL_H: f32 = 34.0;
        const GAP_Y: f32 = 8.0;
        const MARGIN: f32 = 8.0;
        let widths: Vec<f32> = self
            .labels
            .iter()
            .map(|l| (l.measure(window, f32::INFINITY).0 + 2.0 * PAD_X).max(44.0))
            .collect();
        let total_w: f32 = widths
            .iter()
            .sum::<f32>()
            .min((size.0 - 2.0 * MARGIN).max(1.0));
        let anchor_cx = self.anchor.origin.x.0 + self.anchor.size.width.0 / 2.0;
        let x = (anchor_cx - total_w / 2.0)
            .clamp(MARGIN, (size.0 - total_w - MARGIN).max(MARGIN))
            .round();
        let above = self.anchor.origin.y.0 - PILL_H - GAP_Y;
        let below = self.anchor.origin.y.0 + self.anchor.size.height.0 + GAP_Y;
        let y = if above >= MARGIN {
            above
        } else if below + PILL_H <= size.1 - MARGIN {
            below
        } else {
            (size.1 - PILL_H - MARGIN).max(MARGIN)
        }
        .round();
        let pill = rect(x, y, total_w, PILL_H);
        let mut bx = x;
        let mut buttons = Vec::with_capacity(widths.len());
        let scale = if widths.iter().sum::<f32>() > total_w {
            total_w / widths.iter().sum::<f32>().max(1.0)
        } else {
            1.0
        };
        for w in widths {
            let bw = (w * scale).max(1.0);
            buttons.push(rect(bx, y, bw, PILL_H));
            bx += bw;
        }
        *self.layout.borrow_mut() = Some((
            size,
            EditMenuGeometry {
                pill,
                buttons: buttons.clone(),
            },
        ));
        EditMenuGeometry { pill, buttons }
    }

    fn hit_button(&self, x: f32, y: f32) -> Option<usize> {
        let layout = self.layout.borrow();
        let (_, g) = layout.as_ref()?;
        g.buttons.iter().position(|r| {
            x >= r.origin.x.0
                && y >= r.origin.y.0
                && x < r.origin.x.0 + r.size.width.0
                && y < r.origin.y.0 + r.size.height.0
        })
    }

    fn inside_pill(&self, x: f32, y: f32) -> bool {
        let layout = self.layout.borrow();
        let Some((_, g)) = layout.as_ref() else {
            return false;
        };
        let r = g.pill;
        x >= r.origin.x.0
            && y >= r.origin.y.0
            && x < r.origin.x.0 + r.size.width.0
            && y < r.origin.y.0 + r.size.height.0
    }

    fn invalidate(&self) {
        if let Some(surface) = Surface::by_key(self.key) {
            host_view(&surface, self.host_root.get()).changed();
            surface.invalidate();
        }
    }

    fn dismiss(&self) {
        if self.closing.replace(true) {
            return;
        }
        let (key, serial) = (self.key, self.serial);
        crate::rt::invoke(move || {
            if let Some(surface) = Surface::by_key(key) {
                drop_overlay(&surface, serial);
            }
        });
    }

    fn choose(&self, index: usize) {
        let Some(&action) = self.actions.get(index) else {
            return;
        };
        if self.closing.replace(true) {
            return;
        }
        let (key, serial, target) = (self.key, self.serial, self.target);
        crate::rt::invoke(move || {
            let Some(surface) = Surface::by_key(key) else {
                return;
            };
            drop_overlay(&surface, serial);
            if action == nsh_core::EditAction::Paste {
                if let Some(view) = surface.view(target)
                    && view.kind() == nsh_core::ViewKind::Input
                {
                    crate::text_input::paste_view(&surface, &view);
                    return;
                }
                let surface_key = surface.key();
                crate::rt::on_app(move |cx| {
                    read_paste_async(cx, None, move |paste| {
                        let Some(paste) = paste else {
                            return;
                        };
                        let Some(surface) = Surface::by_key(surface_key) else {
                            return;
                        };
                        if let Some(view) = surface.view(target) {
                            if view.state().events.contains(EventKind::Paste) {
                                surface.event(
                                    target,
                                    EventKind::Paste,
                                    EventPayload::Paste(Box::new(paste)),
                                );
                            } else if !paste.text.is_empty()
                                && view.state().events.contains(EventKind::TextInput)
                            {
                                surface.event(
                                    target,
                                    EventKind::TextInput,
                                    EventPayload::Map(vec![(
                                        "text",
                                        PayloadValue::Str(paste.text),
                                    )]),
                                );
                            }
                        }
                    });
                });
                return;
            }
            surface.event(
                target,
                EventKind::EditAction,
                EventPayload::Map(vec![(
                    "action",
                    PayloadValue::Str(action.js_name().to_owned()),
                )]),
            );
        });
    }
}

impl Hosted for EditMenuItem {
    fn draw(&self, cx: &mut DrawCx<'_>, size: (f32, f32)) {
        let opacity = self.opacity.get();
        if opacity <= 0.0 {
            return;
        }
        let g = self.geometry(cx.window, size);
        let p = Palette::for_surface(self.key, cx.dark);
        const RADIUS: f32 = 8.0;
        cx.push_opacity(opacity);
        draw_shadow(cx, g.pill, RADIUS, 4.0, if cx.dark { 0.5 } else { 0.2 });
        fill_rounded(cx, g.pill, RADIUS, p.card);
        stroke_rounded(cx, g.pill, RADIUS, p.stroke, 1.0);
        let hover = self.hover.get();
        let pressed = self.pressed.get();
        for (i, (label, r)) in self.labels.iter().zip(&g.buttons).enumerate() {
            if i > 0 {
                cx.fill_rect(
                    rect(
                        r.origin.x.0,
                        r.origin.y.0 + 6.0,
                        1.0,
                        r.size.height.0 - 12.0,
                    ),
                    [0.0; 4],
                    p.separator,
                );
            }
            if pressed == Some(i) || hover == Some(i) {
                let inset = rect(
                    r.origin.x.0 + 2.0,
                    r.origin.y.0 + 2.0,
                    (r.size.width.0 - 4.0).max(0.0),
                    (r.size.height.0 - 4.0).max(0.0),
                );
                let fill = if pressed == Some(i) {
                    p.button_pressed
                } else {
                    p.row_hover
                };
                fill_rounded(cx, inset, RADIUS - 2.0, fill);
            }
            label.draw(cx, *r, p.text);
        }
        cx.pop();
    }

    fn hit(&self, x: f32, y: f32, _size: (f32, f32)) -> bool {
        if self.closing.get() {
            return false;
        }
        self.inside_pill(x, y)
    }

    fn pointer(&self, event: &ItemPointer) -> bool {
        if self.closing.get() {
            return false;
        }
        let over = self.hit_button(event.x, event.y);
        if self.hover.replace(over) != over {
            self.invalidate();
        }
        match event.kind {
            PointerKind::Down => {
                if over.is_some() {
                    self.pressed.set(over);
                    self.invalidate();
                    return true;
                }
                self.dismiss();
                false
            }
            PointerKind::Up => {
                let pressed = self.pressed.take();
                if let (Some(a), Some(b)) = (pressed, over)
                    && a == b
                {
                    self.choose(a);
                }
                self.invalidate();
                true
            }
            PointerKind::Cancel | PointerKind::Leave => {
                self.pressed.set(None);
                self.hover.set(None);
                self.invalidate();
                true
            }
            PointerKind::Move => over.is_some(),
        }
    }

    fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        self.inside_pill(x, y).then_some(Cursor::Hand)
    }
}

pub(crate) fn open_edit_menu(
    surface: &Rc<Surface>,
    target: NodeId,
    bounds: nsh_core::Bounds<Points>,
    actions: &[nsh_core::EditAction],
) {
    close_edit_menu(surface);
    if actions.is_empty() {
        return;
    }
    let fs = surface.font_scale();
    let ordered: Vec<nsh_core::EditAction> = [
        nsh_core::EditAction::Cut,
        nsh_core::EditAction::Copy,
        nsh_core::EditAction::Paste,
        nsh_core::EditAction::SelectAll,
    ]
    .into_iter()
    .filter(|a| actions.contains(a))
    .collect();
    if ordered.is_empty() {
        return;
    }
    let labels = ordered
        .iter()
        .map(|a| {
            let text = match a {
                nsh_core::EditAction::Cut => "Cut",
                nsh_core::EditAction::Copy => "Copy",
                nsh_core::EditAction::Paste => "Paste",
                nsh_core::EditAction::SelectAll => "Select All",
                _ => a.js_name(),
            };
            Label::new(text, 13.0 * fs, 500.0, TextAlign::Center, false)
        })
        .collect();
    let serial = next_serial();
    let host_root = surface.input_root().id();
    let item = Rc::new(EditMenuItem {
        key: surface.key(),
        serial,
        host_root: Cell::new(host_root),
        target,
        anchor: bounds,
        actions: ordered,
        labels,
        layout: RefCell::new(None),
        hover: Cell::new(None),
        pressed: Cell::new(None),
        opacity: Cell::new(0.0),
        closing: Cell::new(false),
    });
    add_overlay(surface, serial, host_root, OverlayKind::EditMenu(item));
}

pub(crate) fn close_edit_menu(surface: &Surface) -> bool {
    let serials: Vec<u64> = OVERLAYS.with(|o| {
        o.borrow()
            .iter()
            .filter_map(|o| match &o.kind {
                OverlayKind::EditMenu(m) if o.key == surface.key() && !m.closing.get() => {
                    Some(o.serial)
                }
                _ => None,
            })
            .collect()
    });
    if serials.is_empty() {
        return false;
    }
    for serial in serials {
        drop_overlay(surface, serial);
    }
    true
}

fn close_edit_menu_on(surface: &Surface, root_id: NodeId) -> bool {
    let serials: Vec<u64> = OVERLAYS.with(|o| {
        o.borrow()
            .iter()
            .filter_map(|o| match &o.kind {
                OverlayKind::EditMenu(m)
                    if o.key == surface.key()
                        && o.host_root.get() == root_id
                        && !m.closing.get() =>
                {
                    Some(o.serial)
                }
                _ => None,
            })
            .collect()
    });
    if serials.is_empty() {
        return false;
    }
    for serial in serials {
        drop_overlay(surface, serial);
    }
    true
}

pub(crate) fn handle_back(surface: &Rc<Surface>) -> bool {
    let root = current_root(surface);
    if close_edit_menu_on(surface, root) {
        return true;
    }
    match topmost_dialog_on(surface, root) {
        Some(dialog) => {
            dialog.escape();
            true
        }
        None => false,
    }
}

/// Outcome of delivering a hardware key event to an active modal dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialogKeyOutcome {
    /// No modal dialog (or dismissible edit menu) handled the key.
    NotOpen,
    /// Handled by the dialog (stop propagation & prevent default).
    Consumed,
    /// Modal dialog owns focus with an active text field: block underlying
    /// views/shortcuts, but let GPUI deliver printable text to `EntityInputHandler`.
    PassToIme,
}

impl DialogItem {
    fn key_outcome(&self, event: &KeyEvent) -> DialogKeyOutcome {
        if !event.down || self.closing.get() {
            return DialogKeyOutcome::Consumed;
        }
        if self.input.is_some() && self.input_focused.get() {
            if self.handle_input_key(event) {
                return DialogKeyOutcome::Consumed;
            }
            let m = event.modifiers;
            if (!m.ctrl && !m.meta && !m.alt) || m.alt_graph {
                return DialogKeyOutcome::PassToIme;
            }
            return DialogKeyOutcome::Consumed;
        }
        self.key(event);
        DialogKeyOutcome::Consumed
    }
}

pub(crate) fn key(surface: &Rc<Surface>, event: &KeyEvent) -> DialogKeyOutcome {
    let root = current_root(surface);
    if let Some(dialog) = topmost_dialog_on(surface, root) {
        return dialog.key_outcome(event);
    }
    if event.down && event.vk == VK_ESCAPE && close_edit_menu_on(surface, root) {
        DialogKeyOutcome::Consumed
    } else {
        DialogKeyOutcome::NotOpen
    }
}
