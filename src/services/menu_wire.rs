//! ArkTS menu and status bar payloads shared by both renderers.
use nsh_core::{
    desktop::{MenuItem, MenuLabels, MenuRole},
    platform::Os,
};
use serde::{Deserialize, Serialize};

/// Returns whether `role` is macOS-only and omitted on HarmonyOS desktop,
/// logging a one-time warning per unsupported role.
pub(crate) fn is_unsupported_menu_role(role: Option<MenuRole>) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    let bit = match role {
        Some(MenuRole::HideOthers) => 1u8,
        Some(MenuRole::ShowAll) => 2u8,
        _ => return false,
    };
    static WARNED: AtomicU8 = AtomicU8::new(0);
    if WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        let name = role.map(role_name).unwrap_or_default();
        log::warn!("menu role `{name}` is not supported on HarmonyOS desktop and was omitted");
    }
    true
}

/// Converts a `MenuRole` to its wire name used across the ArkTS bridge.
pub(crate) fn role_name(role: MenuRole) -> &'static str {
    match role {
        MenuRole::About => "about",
        MenuRole::Hide => "hide",
        MenuRole::HideOthers => "hideOthers",
        MenuRole::ShowAll => "showAll",
        MenuRole::Quit => "quit",
        MenuRole::Undo => "undo",
        MenuRole::Redo => "redo",
        MenuRole::Cut => "cut",
        MenuRole::Copy => "copy",
        MenuRole::Paste => "paste",
        MenuRole::SelectAll => "selectAll",
        MenuRole::Minimize => "minimize",
        MenuRole::Zoom => "zoom",
        MenuRole::ToggleFullScreen => "toggleFullScreen",
        MenuRole::Close => "close",
    }
}

/// Parses a `MenuRole` from its wire name.
pub(crate) fn parse_role(name: &str) -> Option<MenuRole> {
    Some(match name {
        "about" => MenuRole::About,
        "hide" => MenuRole::Hide,
        "hideOthers" => MenuRole::HideOthers,
        "showAll" => MenuRole::ShowAll,
        "quit" => MenuRole::Quit,
        "undo" => MenuRole::Undo,
        "redo" => MenuRole::Redo,
        "cut" => MenuRole::Cut,
        "copy" => MenuRole::Copy,
        "paste" => MenuRole::Paste,
        "selectAll" => MenuRole::SelectAll,
        "minimize" => MenuRole::Minimize,
        "zoom" => MenuRole::Zoom,
        "toggleFullScreen" => MenuRole::ToggleFullScreen,
        "close" => MenuRole::Close,
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMenuItem {
    pub kind: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub destructive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<WireTrayIcon>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<WireMenuItem>,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}
pub(super) fn is_false(v: &bool) -> bool {
    !*v
}
pub(super) fn default_true() -> bool {
    true
}

/// Expands inline sections, omits macOS-only menu roles, and converts menu items
/// into the ArkTS wire format without resolving image assets.
#[cfg(test)]
pub(crate) fn serialize_menu_items(items: &[MenuItem], labels: &MenuLabels) -> Vec<WireMenuItem> {
    serialize_menu_items_with_icons(items, labels, &mut |_| None)
}

/// Expands inline sections, omits macOS-only menu roles, and converts menu items
/// into the ArkTS wire format, resolving `MenuAction.icon` and `MenuItem::Submenu.icon`
/// via `resolve_icon`.
pub(crate) fn serialize_menu_items_with_icons(
    items: &[MenuItem],
    labels: &MenuLabels,
    resolve_icon: &mut dyn FnMut(&nsh_core::ImageSource) -> Option<WireTrayIcon>,
) -> Vec<WireMenuItem> {
    serialize_menu_items_inner(items, labels, resolve_icon, false)
}

/// Like [`serialize_menu_items_with_icons`], but omits icons on top-level menu bar
/// submenus (menu bar headers display their titles alone; nested submenus keep icons).
#[cfg(test)]
pub(crate) fn serialize_menu_bar_items_with_icons(
    items: &[MenuItem],
    labels: &MenuLabels,
    resolve_icon: &mut dyn FnMut(&nsh_core::ImageSource) -> Option<WireTrayIcon>,
) -> Vec<WireMenuItem> {
    serialize_menu_items_inner(items, labels, resolve_icon, true)
}

fn serialize_menu_items_inner(
    items: &[MenuItem],
    labels: &MenuLabels,
    resolve_icon: &mut dyn FnMut(&nsh_core::ImageSource) -> Option<WireTrayIcon>,
    omit_top_submenu_icons: bool,
) -> Vec<WireMenuItem> {
    fn convert(
        items: &[MenuItem],
        labels: &MenuLabels,
        resolve_icon: &mut dyn FnMut(&nsh_core::ImageSource) -> Option<WireTrayIcon>,
        omit_submenu_icons: bool,
    ) -> Vec<WireMenuItem> {
        let mut out: Vec<WireMenuItem> = Vec::with_capacity(items.len());
        let mut omitted_after_last = false;
        for item in items {
            match item {
                MenuItem::Separator => {
                    if !omitted_after_last || out.last().is_none_or(|last| last.kind != "separator")
                    {
                        out.push(WireMenuItem {
                            kind: "separator".into(),
                            id: 0,
                            label: String::new(),
                            enabled: true,
                            checked: None,
                            shortcut: None,
                            role: None,
                            destructive: false,
                            icon: None,
                            items: Vec::new(),
                        });
                    }
                    omitted_after_last = false;
                }
                MenuItem::Action(action) => {
                    if is_unsupported_menu_role(action.role) {
                        omitted_after_last = true;
                        continue;
                    }
                    omitted_after_last = false;
                    let label = if !action.label.is_empty() {
                        action.label.clone()
                    } else if let Some(role) = action.role {
                        labels.label(role).to_owned()
                    } else {
                        String::new()
                    };
                    let shortcut = action
                        .shortcut
                        .or_else(|| action.role.and_then(|role| role.shortcut(false)))
                        .map(|s| s.label_for(Os::Linux));
                    let icon = action.icon.as_ref().and_then(&mut *resolve_icon);
                    out.push(WireMenuItem {
                        kind: "action".into(),
                        id: action.id,
                        label,
                        enabled: action.enabled,
                        checked: action.checked,
                        shortcut,
                        role: action.role.map(|r| role_name(r).to_owned()),
                        destructive: action.destructive,
                        icon,
                        items: Vec::new(),
                    });
                }
                MenuItem::Submenu {
                    label,
                    enabled,
                    items,
                    icon,
                    ..
                } => {
                    omitted_after_last = false;
                    let icon = if omit_submenu_icons {
                        None
                    } else {
                        icon.as_ref().and_then(&mut *resolve_icon)
                    };
                    out.push(WireMenuItem {
                        kind: "submenu".into(),
                        id: 0,
                        label: label.clone(),
                        enabled: *enabled,
                        checked: None,
                        shortcut: None,
                        role: None,
                        destructive: false,
                        icon,
                        items: convert(items, labels, resolve_icon, false),
                    });
                }
            }
        }
        if omitted_after_last {
            while out.last().is_some_and(|last| last.kind == "separator") {
                out.pop();
            }
        }
        out
    }
    let expanded = MenuItem::with_inline_expanded(items);
    convert(&expanded, labels, resolve_icon, omit_top_submenu_icons)
}

/// Serialized tray or menu-action icon crossed to `NativeDesktop.ets`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireTrayIcon {
    pub format: std::borrow::Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub white_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub black_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

/// Concatenates tray title runs into plain text for platforms that display a single label.
pub(crate) fn tray_title_text(runs: &[nsh_core::desktop::TrayTitleRun]) -> String {
    let mut out = String::new();
    for run in runs {
        out.push_str(&run.text);
    }
    out
}
