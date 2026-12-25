//! Window attributes delegated to gpui-ohos.
use gpui::Window;
use nsh_core::desktop::{TitleBarStyle, WindowAttributes, WindowKind};

/// Additional desktop attributes are managed by the Ability.
pub(crate) fn apply(_window: &Window, _a: &WindowAttributes) {}

/// The window manager draws the frame.
pub(crate) fn set_scheme(_window: &Window, _dark: Option<bool>) {}

/// Client-side decorations for a hidden title bar or no frame.
pub(crate) fn set_title_bar(window: &mut Window, style: TitleBarStyle, frameless: bool) {
    window.request_decorations(if frameless || style == TitleBarStyle::Hidden {
        gpui::WindowDecorations::Client
    } else {
        gpui::WindowDecorations::Server
    });
}

/// The input region does it ([`Window::set_input_region`]).
pub(crate) fn set_click_through(_window: &Window, _through: bool) {}

/// GPUI shows its windows as they open.
pub(crate) fn show(_window: &Window, _activate: bool, _keep: bool) {}

/// [`show`] leaves nothing to a later turn.
pub(crate) fn removing(_window: &Window) {}

/// GPUI's displays, the primary one first.
pub(crate) fn displays(cx: &gpui::App) -> Vec<(gpui::DisplayId, gpui::Bounds<gpui::Pixels>)> {
    super::gpui_displays(cx)
}

/// No display reports a cutout here.
pub(crate) fn cutouts(
    _id: gpui::DisplayId,
    _bounds: nsh_core::Bounds<nsh_core::Points>,
) -> Vec<nsh_core::Bounds<nsh_core::Points>> {
    Vec::new()
}

/// Nothing to set: a background app's windows open without the focus
/// and are never activated.
pub(crate) fn run_in_background() {}

/// GPUI cannot hide a window: it minimizes.
pub(crate) fn hide(window: &Window) {
    window.minimize_window();
}

pub(crate) fn restore(window: &Window) {
    window.activate_window();
}

pub(crate) fn minimized(_window: &Window) -> bool {
    false
}

/// GPUI shows its windows as they open, and minimizes them for `hide`.
pub(crate) fn visible(_window: &Window) -> bool {
    true
}

/// The window manager places windows.
pub(crate) fn set_origin(_window: &Window, _x: Option<f32>, _y: Option<f32>) {}

/// Where the coordinates of `window`'s bounds start: GPUI's are screen
/// coordinates here.
pub(crate) fn bounds_origin(_window: &Window) -> gpui::Point<gpui::Pixels> {
    gpui::Point::default()
}

pub(crate) fn request_attention(window: &Window, _critical: bool) {
    window.request_attention();
}

pub(crate) fn set_parent(
    _window: &Window,
    _parent: Option<&Window>,
    _modal: bool,
    _kind: WindowKind,
) {
}

pub(crate) fn enable(_window: &Window, _enabled: bool) {}
