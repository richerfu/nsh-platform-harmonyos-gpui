//! Input as a user's hands give it, made in process (GPUI's main thread):
//! pointers through the handlers real input goes through
//! ([`crate::input`]), keys and text ([`crate::text_input`]), and the
//! test agent used by `nsh test --attach`
//! ([`crate::agent`]).
//!
//! A test step's own key ([`press_keys`]) is a source like GPUI's: the
//! step names the keystroke explicitly, so the press and release go
//! through the same router a window's keys do ([`crate::input::window_key`])
//! with a raw key built from that keystroke (`code` is empty, and the
//! step generates exactly the down and up it names). The programmatic keys
//! the agent presses for a step (`selectAll`, a line break, `clear`) take
//! [`press`]: they are the platform's action, not a key a user typed, and
//! send no raw notification.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Window};

use crate::{
    input::{KeyEvent, Modifiers},
    surface::Surface,
};

/// Runs `f` in window `window` (the main one or one of the app's own) on
/// the main thread, then redraws what changed. `None` when it is gone.
fn in_window<R>(
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Option<R> {
    cx.update_window(window, |_, window, cx| {
        let r = f(window, cx);
        crate::rt::flush(cx);
        r
    })
    .ok()
}

pub(crate) async fn sleep(cx: &mut AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

/// Waits until the window drew a frame with everything changed so far
/// (false when the window closed). A window that draws no frames (hidden,
/// minimized) is given up on after a second; a background app's (covered
/// by the app in use) is drawn then.
pub(crate) async fn drawn(window: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    // Next-frame callbacks run before their frame is drawn: the second
    // one runs once the frame the first one asked for is drawn.
    let done = Rc::new(Cell::new(false));
    let flag = done.clone();
    let Some(()) = in_window(window, cx, move |window, _| {
        window.refresh();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| flag.set(true));
        });
    }) else {
        return false;
    };
    let start = std::time::Instant::now();
    while !done.get() {
        if start.elapsed() > Duration::from_secs(1) {
            if !cx.update(|cx| crate::window::in_background(cx)) {
                log::warn!("test: the window draws no frames");
                break;
            }
            // Covered by other windows (a background app's under the app
            // the user works in), hidden or minimized: drawn here, so its
            // frame has everything changed so far.
            log::debug!("test: the window draws no frames; drawing it");
            return in_window(window, cx, |window, cx| window.draw(cx).clear(cx)).is_some();
        }
        sleep(cx, 4).await;
    }
    true
}

/// Presses and releases the key a test step names (`keyboard.press`/`up`,
/// `app.press`): the step's explicit keystroke is the source, so the key
/// goes through the router real keys do ([`crate::input::window_key`]) with
/// the raw key built from it ([`crate::keys::RawKey::requested`], no
/// DOM code, a down then an up as the step generates them). A
/// printable key nothing took types its character, as GPUI's input handler
/// would. True when the press was taken.
pub(crate) fn press_keys(surface: &Rc<Surface>, stroke: &nsh_core::keymap::Keystroke) -> bool {
    let m = stroke.modifiers;
    let modifiers = Modifiers {
        shift: m.shift,
        ctrl: m.ctrl,
        alt: m.alt,
        meta: m.cmd,
        alt_graph: m.alt_graph,
    };
    let vk = stroke.key.virtual_key().unwrap_or(0);
    let handled = crate::input::window_key(
        surface,
        KeyEvent {
            vk,
            down: true,
            repeat: false,
            modifiers,
        },
        Some(crate::keys::RawKey::requested(stroke, true)),
    );
    // Unhandled printable keys type their character, as GPUI's input
    // handler would get it (including AltGr combinations).
    if !handled
        && (!(modifiers.ctrl || modifiers.alt || modifiers.meta) || modifiers.alt_graph)
        && let Some(ch) = typed(stroke)
    {
        let s = ch.to_string();
        if crate::system::dialog_ime::active(surface) {
            crate::system::dialog_ime::char_input(surface, &s);
        } else {
            crate::text_input::char_input(surface, &s);
        }
    }
    crate::input::window_key(
        surface,
        KeyEvent {
            vk,
            down: false,
            repeat: false,
            modifiers,
        },
        Some(crate::keys::RawKey::requested(stroke, false)),
    );
    handled
}

/// The character `stroke` types on the US layout, when it types one.
fn typed(stroke: &nsh_core::keymap::Keystroke) -> Option<char> {
    match stroke.key {
        nsh_core::keymap::Key::Char(c) if stroke.modifiers.shift => {
            Some(nsh_core::keymap::shifted(c))
        }
        nsh_core::keymap::Key::Char(c) => Some(c),
        _ => None,
    }
}

/// Presses and releases a programmatic key `vk` in the surface's input
/// root, as the platform's own action (a menu role, a line break, select
/// all): no raw notification follows, as no key source reported it. True
/// when the press was taken.
pub(crate) fn press(surface: &Rc<Surface>, vk: u16, modifiers: Modifiers) -> bool {
    let mut taken = false;
    for down in [true, false] {
        let handled = crate::input::key(
            surface,
            KeyEvent {
                vk,
                down,
                repeat: false,
                modifiers,
            },
        );
        if down {
            taken = handled;
        }
        // Unhandled printable keys type their character, as GPUI's input
        // handler would get it.
        if down
            && !handled
            && (!(modifiers.ctrl || modifiers.alt || modifiers.meta) || modifiers.alt_graph)
        {
            let ch = match vk {
                0x20 => Some(' '),
                // The US layout's character, Shift's for `shift+8` (`*`).
                _ => match nsh_core::keymap::Key::from_virtual_key(vk) {
                    Some(nsh_core::keymap::Key::Char(c)) if modifiers.shift => {
                        Some(nsh_core::keymap::shifted(c))
                    }
                    Some(nsh_core::keymap::Key::Char(c)) => Some(c),
                    _ => None,
                },
            };
            if let Some(ch) = ch {
                let s = ch.to_string();
                if crate::system::dialog_ime::active(surface) {
                    crate::system::dialog_ime::char_input(surface, &s);
                } else {
                    crate::text_input::char_input(surface, &s);
                }
            }
        }
    }
    taken
}
