//! The app's keyboard shortcuts (`nsh/keymap`): the table the engine
//! mounts ([`MountItem::Keymap`](nsh_core::MountItem::Keymap)), matched on
//! every key down the window gets ([`crate::input::key`]): after the
//! window's shortcuts and the dialogs the surface shows, before the
//! application menu's shortcuts ([`crate::chrome::shortcut`]: a binding
//! wins over a menu item of the same keystroke), the focused field,
//! selectable text, navigation and scroll views. A key that fires a
//! binding is consumed and reported to JS with the root's `KeyCommand`
//! event; JS runs the handler afterwards.
//!
//! Modifiers are GPUI's: `cmd` is the platform key (Command on macOS, the
//! Super / Windows key elsewhere), so `mod` (Command on macOS, Control
//! elsewhere, resolved by the engine for [`OS`]) matches the key users
//! expect. Keys are matched by virtual key code ([`crate::keys`]): letters
//! and digits by the key GPUI names, punctuation by the US layout's keys.
//! A key GPUI resolves to a symbol it has no code for (`?` for Shift+/)
//! matches by the source's canonical stroke instead (`key_stroke`,
//! `shift+/`), as [`crate::keys::RawKey`] derives it for matching only.
//!
//! Auto-repeats: GPUI marks them on macOS, Windows and Wayland
//! (`KeyDownEvent::is_held`), not on X11, where they come as more key
//! downs of the same key with no release between (GPUI drops the
//! releases X11 makes up). So a key down of the key that went down last
//! and has not been released counts as a repeat too, by virtual key code
//! or by stroke: a binding without `repeat` fires once until the key is
//! released, the modifiers change or the window is deactivated
//! ([`forget_held`]).

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use nsh_core::{
    EventKind, EventPayload, PayloadValue, ROOT_ID,
    keymap::{Key, KeyMatch, Keymap, Keystroke, Modifiers},
};

use crate::{input::KeyEvent, keys, keys::OS, surface::Surface};

/// A surface's table, while it has bindings.
#[derive(Default)]
pub(crate) struct KeymapState {
    table: RefCell<Option<Arc<Keymap>>>,
    /// The key that went down last and is still down (not a modifier): its
    /// virtual key code, or the shortcut stroke of a key nsh has no code
    /// for.
    held: Cell<Option<Held>>,
}

/// The identity of the key that went down last.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A Windows virtual key code.
    Virtual(u16),
    /// The canonical shortcut stroke of a key no virtual key code names
    /// (`shift+/` for GPUI's `?`).
    Stroke(Keystroke),
}

/// `MountItem::Keymap`: replaces the surface's table.
pub(crate) fn set(surface: &Surface, keymap: Arc<Keymap>) {
    let used = !keymap.is_empty() || keymap.takes_typed();
    *surface.keymap.table.borrow_mut() = used.then_some(keymap);
}

/// Drops the table (the app stopped).
pub(crate) fn clear(surface: &Surface) {
    surface.keymap.table.borrow_mut().take();
}

/// A key down: whether one of the bindings consumes it (it fired one, or,
/// held, repeats one). A binding passing the key through fires and leaves
/// it to the window. `editing`: a text field or a native component has
/// the keyboard focus.
///
/// `source`: the canonical shortcut stroke of a key GPUI names but has no
/// virtual key code for (`?` is `shift+/`, from the source's own key and
/// modifiers): the shared table then matches that stroke instead, with
/// the same window, focused-control yielding, repeat and pass-through
/// rules — the platform's own repeat mark (`event.repeat`) counting too,
/// and the held stroke updated either way. A key with a virtual code keeps
/// matching by it.
///
/// `typed`: the characters the key types, in their case, and the
/// modifiers it typed them with ([`crate::keys::RawKey::typed`]). A key
/// no binding takes goes to the bindings of typed characters
/// ([`Keymap::find_typed`]) with them; one that fires reports its id and
/// the text ([`nsh_core::keymap::typed_payload`]).
pub(crate) fn key_stroke(
    surface: &Rc<Surface>,
    event: &KeyEvent,
    editing: bool,
    source: Option<Keystroke>,
    typed: Option<(&str, Modifiers)>,
) -> bool {
    // The key a binding could name: a virtual code's, or the source's
    // stroke for a key without one (a modifier key has neither). A key
    // no binding can name may still type text (`é`, `ж`).
    let stroke = source.or_else(|| keystroke(event));
    if stroke.is_none() && typed.is_none() {
        return false;
    }
    let repeat = match (source, stroke) {
        (Some(stroke), _) => repeats_stroke(&surface.keymap, stroke, event.repeat),
        (None, Some(_)) => repeats(&surface.keymap, event),
        // Only the platform's mark: X11's repeats of such a key fire again.
        (None, None) => event.repeat,
    };
    let Some(table) = surface.keymap.table.borrow().clone() else {
        return false;
    };
    // The dev host's Ctrl+R / Cmd+R reloads, whatever the app binds.
    if cfg!(feature = "dev") && stroke.is_some_and(|k| k.reloads(OS)) {
        return false;
    }
    // Only the bindings of the window the key is in (and JS's) take it.
    let window = surface.input_root().id();
    // Return and Space on a focused control fire only the focus' own
    // bindings; else the control takes them (`key_focus::key`).
    let control = !editing && crate::key_focus::on_control(surface);
    // A focus a dialog covers has no keys of its own: the dialog's take
    // them.
    let mut focus = nsh_core::keymap::KeyFocus::default();
    focus.editing = editing;
    focus.control = control;
    focus.covered = crate::key_focus::covered(surface);
    let found = match stroke {
        Some(keystroke) => table.find_with(window, keystroke, focus, repeat),
        None => KeyMatch::None,
    };
    if let Some(id) = found.fired() {
        surface.event(
            ROOT_ID,
            EventKind::KeyCommand,
            EventPayload::Value(PayloadValue::Number(id as f64)),
        );
        // Escape cancels text waiting for a field. Every other binding may
        // move focus, so text typed straight after it waits for that field.
        if event.vk != keys::VK_ESCAPE {
            crate::text_input::arm(surface);
        }
    }
    if found != KeyMatch::None {
        return found.consumed();
    }
    // No binding took the key: the characters it types, for a binding of
    // typed characters (a list's typeahead). While a field edits, only one
    // that fires in text takes them (a menu the pointer opened over the
    // field); while an input method composes, the key is its own.
    let Some((text, modifiers)) =
        typed.filter(|_| table.takes_typed() && !crate::text_input::composing(surface))
    else {
        return false;
    };
    let apple = cfg!(target_os = "macos");
    match table.find_typed(window, text, modifiers, focus, repeat, apple) {
        KeyMatch::Fire(id) => {
            surface.event(
                ROOT_ID,
                EventKind::KeyCommand,
                nsh_core::keymap::typed_payload(id, text),
            );
            true
        }
        KeyMatch::Held => true,
        KeyMatch::None | KeyMatch::Notify(_) => false,
    }
}

/// Whether a key down is an auto-repeat (see the module docs), noting the
/// key held.
fn repeats(state: &KeymapState, event: &KeyEvent) -> bool {
    if modifier(event.vk) {
        return event.repeat;
    }
    let held = Held::Virtual(event.vk);
    state.held.replace(Some(held)) == Some(held) || event.repeat
}

/// Whether a key down of a key nsh has no virtual code for is an
/// auto-repeat: the same shortcut stroke again, unreleased (X11 marks no
/// repeats), or the repeat the platform marks (`is_held`, on macOS, Windows
/// and Wayland) even where the held state is gone (a window that was
/// deactivated, its key released elsewhere). The held key is updated
/// either way, as for a key with a code.
fn repeats_stroke(state: &KeymapState, stroke: Keystroke, repeat: bool) -> bool {
    let held = Held::Stroke(stroke);
    state.held.replace(Some(held)) == Some(held) || repeat
}

/// A modifier key (which does not end another key's auto-repeat).
pub(crate) fn modifier(vk: u16) -> bool {
    matches!(
        vk,
        keys::VK_SHIFT | keys::VK_CONTROL | keys::VK_MENU | keys::VK_LWIN
    )
}

/// A key up: the key held is released.
pub(crate) fn released(surface: &Surface, event: &KeyEvent) {
    let held = &surface.keymap.held;
    if held.get() == Some(Held::Virtual(event.vk)) {
        held.set(None);
    }
}

/// A key up of a key nsh has no virtual code for: the key its stroke held
/// is released.
pub(crate) fn released_stroke(surface: &Surface, stroke: &Keystroke) {
    let held = &surface.keymap.held;
    if held.get() == Some(Held::Stroke(*stroke)) {
        held.set(None);
    }
}

/// Whether the surface's table has bindings of typed characters: a key
/// is then needed as the source reported it, for the text it types.
pub(crate) fn takes_typed(surface: &Surface) -> bool {
    surface
        .keymap
        .table
        .borrow()
        .as_ref()
        .is_some_and(|t| t.takes_typed())
}

/// Whether the surface has a table of bindings (a key with no virtual
/// code is only needed as a raw key when one could match its stroke).
pub(crate) fn mounted(surface: &Surface) -> bool {
    surface.keymap.table.borrow().is_some()
}

/// The window was deactivated (the key held may be released elsewhere),
/// or the modifiers changed: GPUI's X11 backend loses a key's release
/// when another release follows in the same batch of events (releasing
/// K and then Ctrl of Ctrl+K), so the next Ctrl+K must not count as a
/// repeat.
pub(crate) fn forget_held(surface: &Surface) {
    surface.keymap.held.set(None);
}

/// The keystroke of a key down.
fn keystroke(event: &KeyEvent) -> Option<Keystroke> {
    let m = event.modifiers;
    let modifiers = Modifiers {
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
        cmd: m.meta,
        alt_graph: m.alt_graph,
    };
    Some(Keystroke {
        modifiers,
        key: key_of(event.vk)?,
    })
}

/// The key of virtual key code `vk` (`VK_*`).
fn key_of(vk: u16) -> Option<Key> {
    Key::from_virtual_key(vk)
}
