//! Native Shell on HarmonyOS, using the GPUI Fast renderer from gpui-ohos.
//! Use [`run_app`] from an OpenHarmony Ability or embed [`AppView`] in a GPUI window.
//! See NOTICE for the upstream NSH renderer and the platform changes.

#![cfg(target_env = "ohos")]
#![allow(
    clippy::missing_const_for_thread_local,
    reason = "OHOS TLS expansion triggers this lint even for const initializers"
)]

/// The platform name shared by HarmonyOS apps using GPUI or ArkUI.
pub const PLATFORM: &str = "harmonyos";
mod bridge;
mod dialog_policy;
pub mod extensions;
mod hap;
mod quit_request;
mod services;
mod web_downloads;
mod web_policy;
mod web_wire;
pub use bridge::{ShareOutcome, ShareRequest, share};
mod ohos;
mod viewport;
mod web_evaluation;
pub use ohos::{OpenHarmonyApp, init_logging, launch, run_app};
mod access;
#[cfg(feature = "dev")]
mod agent;
mod altgr;
mod animation;
mod app;
mod audio;
mod beyond;
mod canvas;
mod chrome;
mod clip_poly;
mod composition;
mod decor;
#[cfg(feature = "dev")]
pub mod dev;
mod events;
mod file_drop;
mod geom;
#[cfg(feature = "gpu")]
mod gpu;
mod image;
mod ime_edit;
mod input;
mod key_focus;
mod keymap;
mod keys;
mod mount;
mod native;
mod navigation;
mod render;
mod rt;
mod scroll;
mod selectable_view;
mod shader;
mod stats;
mod surface;
#[cfg(feature = "dev")]
mod synth;
mod system;
mod text;
mod text_input;
mod transition;
mod view;
mod window;
mod window_wire;

pub use gpui;
pub use nsh_base::{Theme, ThemeError};
pub use nsh_core::{
    desktop::WindowBackend,
    element::{AdaptiveColor, Color, Hsla, Rgba},
    platform::{Appearance, Locale},
};
pub use nsh_engine::{
    App, AppError, AppErrorKind, Bundle, ByteSize, CacheLocation, CacheOptions, CachePolicy,
    Limits, PackageInfo, Root,
};
/// Signed packages: verifying, unpacking and accepting them
/// (`docs/dev/signed-packages.md`), and what this host offers them
/// ([`host_profile`]).
#[cfg(feature = "js")]
pub use nsh_engine::{LoadedPackage, accept_package, load_package, package, verify_package};

#[cfg(feature = "js")]
pub use crate::app::host_profile;
#[cfg(feature = "dev")]
pub use crate::app::set_root;
pub use crate::{
    app::{
        AppOptions, AppSource, AppView, CloseRequest, WindowDisplay, open_app_window, set_ui_sets,
    },
    chrome::titlebar_options,
    image::AssetBase,
    native::{ComponentContext, ComponentFactory, Components, NativeComponent},
};
