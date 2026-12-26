//! The keyboard focus on views that are not text fields: `focus()` moves
//! it to a stop ([`nsh_core::ViewProps::focus_stop`]), as on macOS, Linux
//! and the web. A focused stop reports `FOCUSED`, `onFocus` and `onBlur`;
//! its keys reach the app's keymap (bound while it has the focus) as with
//! no field focused, but for Return and Space, which only the focus' own
//! bindings take (`Keymap::find_at`); else they press it. A stop the newest
//! modal covers (the app left the focus there) is never pressed, and its
//! own bindings give way to the others (`Keymap::find_with`).
//!
//! Custom views that listen to `onTextInput` / `onCompositionChange` also
//! attach to GPUI's `EntityInputHandler` through [`ime`], opening the
//! on-screen keyboard on mobile and routing IME preedit and committed text
//! without exposing fake backing text (so Backspace/Delete synthesize raw
//! key events when no composition is active).
//!
//! The focus leaves the stop when a field takes it, on `blur()`, when the
//! pointer goes down outside the stop, or when the stop goes away.

use std::{cell::RefCell, ops::Range, rc::Rc};

use nsh_core::{
    EventKind, EventPayload, PayloadValue, PointerEvents, ViewKind, tailwind::state,
    text_edit as model,
};
use rustc_hash::FxHashMap;

use crate::{input::KeyEvent, surface::Surface, view::NshView};

thread_local! {
    /// The focused stop of each surface, by surface key.
    static FOCUSED: RefCell<FxHashMap<u64, NshView>> = RefCell::default();
}

/// Whether `view` can take the focus: it is a stop, attached and shown.
/// Programmatic focus (`Command::Focus` / `FocusInPlace` / Tab) allows
/// `PointerEvents::None` so hidden 0×0 custom-editor focus sinks can take
/// keyboard and IME input; pointer clicks still require hit-testable views.
fn is_stop(view: &NshView, allow_pointer_none: bool) -> bool {
    {
        let s = view.state();
        if s.kind == ViewKind::Input || !s.props.focus_stop(s.events.contains(EventKind::Press)) {
            return false;
        }
    }
    let mut at = Some(view.clone());
    while let Some(v) = at {
        {
            let s = v.state();
            if s.style.hidden
                || s.concealed
                || (!allow_pointer_none && s.props.pointer_events == PointerEvents::None)
            {
                return false;
            }
        }
        at = v.parent_view();
        if at.is_none() && !v.attached() {
            return false;
        }
    }
    true
}

/// Whether `view` can take focus programmatically (allows `PointerEvents::None`).
pub(crate) fn can_focus_programmatic(view: &NshView) -> bool {
    is_stop(view, true)
}

/// Whether `view` can take focus from a pointer press (rejects `PointerEvents::None`).
pub(crate) fn can_focus_pointer(view: &NshView) -> bool {
    is_stop(view, false)
}

/// Whether `view` is a custom (non-`Input`) view listening to text/IME events.
pub(crate) fn wants_text_input(view: &NshView) -> bool {
    let s = view.state();
    s.kind != ViewKind::Input
        && (s.events.contains(EventKind::TextInput)
            || s.events.contains(EventKind::CompositionChange))
}

/// Whether the currently key-focused custom view on `surface` wants text/IME input.
pub(crate) fn wants_text(surface: &Surface) -> bool {
    focused(surface).is_some_and(|v| wants_text_input(&v))
}

/// Whether the currently key-focused custom view on window root `root` wants
/// text/IME input.
pub(crate) fn wants_text_in(surface: &Surface, root: Option<nsh_core::NodeId>) -> bool {
    focused(surface).is_some_and(|v| {
        let owner = crate::window::root_of(surface, &v);
        let owner_root = (owner != nsh_core::ROOT_ID).then_some(owner);
        owner_root == root && wants_text_input(&v)
    })
}

/// Whether the focused custom view on `surface` has an active IME composition.
pub(crate) fn composing(surface: &Surface) -> bool {
    ime::marked_text_range(surface).is_some()
}

/// The stop that has the keyboard focus on `surface`.
pub(crate) fn focused(surface: &Surface) -> Option<NshView> {
    FOCUSED.with_borrow(|f| f.get(&surface.key()).cloned())
}

/// Whether the keyboard focus is on a stop the newest modal covers: a
/// focus the app left there (a popup closing gave it back to its trigger
/// as a dialog opened). That stop's own bindings take no keys
/// ([`nsh_core::keymap::KeyFocus::covered`]).
pub(crate) fn covered(surface: &Surface) -> bool {
    focused(surface).is_some_and(|view| !crate::navigation::in_focus_scope(surface, &view))
}

/// `focus()` on a view that is not an input: it takes the keyboard focus
/// if it is a stop (a field that had it lets go).
pub(crate) fn focus(surface: &Rc<Surface>, view: &NshView) {
    focus_with(surface, view, true, true);
}

/// [`focus`] for the pointer (`Command::FocusInPlace`): the view is where
/// the pointer is, and does not scroll into view.
pub(crate) fn focus_in_place(surface: &Rc<Surface>, view: &NshView) {
    focus_with(surface, view, false, true);
}

/// Pointer press focusing a `focusable={true}` view (rejects `PointerEvents::None`).
pub(crate) fn focus_pointer(surface: &Rc<Surface>, view: &NshView) {
    focus_with(surface, view, true, false);
}

fn focus_with(surface: &Rc<Surface>, view: &NshView, reveal: bool, programmatic: bool) {
    let allowed = if programmatic {
        can_focus_programmatic(view)
    } else {
        can_focus_pointer(view)
    };
    if !allowed || focused(surface).as_ref() == Some(view) {
        return;
    }
    crate::text_input::blur_all(surface);
    clear(surface);
    FOCUSED.with_borrow_mut(|f| f.insert(surface.key(), view.clone()));
    let owner = crate::window::root_of(surface, view);
    surface.request_window_focus((owner != nsh_core::ROOT_ID).then_some(owner));
    crate::input::set_state(surface, view, state::FOCUSED, true);
    surface.event(view.id(), EventKind::Focus, EventPayload::None);
    if reveal {
        crate::scroll::reveal(surface, view);
    }
    crate::access::focus_changed(surface, view);
    view.changed();
    surface.invalidate();
}

/// `blur()` on a view that is not an input, when it has the focus.
pub(crate) fn blur(surface: &Surface, view: &NshView) {
    if focused(surface).as_ref() == Some(view) {
        clear(surface);
    }
}

/// The focused stop, if any, lets go of the focus.
pub(crate) fn clear(surface: &Surface) {
    let Some(old) = FOCUSED.with_borrow_mut(|f| f.remove(&surface.key())) else {
        return;
    };
    ime::cancel(surface, &old, true);
    crate::input::set_state(surface, &old, state::FOCUSED, false);
    surface.event(old.id(), EventKind::Blur, EventPayload::None);
    old.changed();
    surface.invalidate();
}

/// The view's mounted event mask changed: if it is currently focused and
/// stopped listening to text/IME events, cancel any active composition and
/// redraw so the input handler detaches; if it started listening, redraw so
/// the input handler attaches.
pub(crate) fn events_changed(surface: &Surface, view: &NshView) {
    if focused(surface).as_ref() != Some(view) {
        return;
    }
    if !wants_text_input(view) {
        ime::cancel(surface, view, true);
    }
    surface.invalidate();
}

/// The pointer went down on `hit`: a focused stop it is not inside of lets
/// go of the focus.
pub(crate) fn pointer_down(surface: &Surface, hit: &NshView) {
    let Some(stop) = focused(surface) else {
        return;
    };
    let mut at = Some(hit.clone());
    while let Some(v) = at {
        if v == stop {
            return;
        }
        at = v.parent_view();
    }
    clear(surface);
}

/// A view was removed: if it holds the focused stop, the focus goes, at
/// once (a removal animation or a departing screen keeps it attached a
/// while, when Return and Space must not press it).
pub(crate) fn detached(surface: &Surface, view: &NshView) {
    let Some(stop) = focused(surface) else {
        return;
    };
    let mut at = Some(stop.clone());
    while let Some(v) = at {
        if v == *view {
            // Gone: no `onBlur` to a view that no longer exists. Its state
            // is cleared all the same: a kept node may be inserted again.
            FOCUSED.with_borrow_mut(|f| f.remove(&surface.key()));
            ime::cancel(surface, &stop, false);
            crate::input::set_state(surface, &stop, state::FOCUSED, false);
            surface.invalidate();
            return;
        }
        at = v.parent_view();
    }
}

/// Whether the focused stop is a control that Return and Space press (it
/// takes presses): the app's bindings of those keys then give way to it,
/// but for the focus' own (`Keymap::find_at`).
pub(crate) fn on_control(surface: &Surface) -> bool {
    control(surface).is_some()
}

/// The focused stop if Return and Space press it: it takes presses and is
/// in the newest modal over its window. One the modal covers is not
/// pressed, and the app's bindings (the dialog's Return) keep those keys,
/// as on macOS.
fn control(surface: &Surface) -> Option<NshView> {
    focused(surface).filter(|view| {
        view.state().events.contains(EventKind::Press)
            && crate::navigation::in_focus_scope(surface, view)
    })
}

/// Return or Space press the focused stop when it takes presses
/// ([`nsh_core::input::presses_focused_control`]), once the bindings of
/// the focus passed on them: a binding of Return elsewhere does not act
/// instead of the control the focus was moved to. True when handled.
pub(crate) fn key(surface: &Surface, event: &KeyEvent) -> bool {
    use nsh_core::keymap::{Key, Modifiers};

    use crate::keys::{VK_RETURN, VK_SPACE};
    if composing(surface) {
        return false;
    }
    let key = match event.vk {
        VK_RETURN => Key::Enter,
        VK_SPACE => Key::Char(' '),
        _ => return false,
    };
    let m = &event.modifiers;
    let held = Modifiers {
        ctrl: m.ctrl,
        alt: m.alt,
        shift: m.shift,
        cmd: m.meta,
        alt_graph: m.alt_graph,
    };
    if !event.down || !nsh_core::input::presses_focused_control(key, held) {
        return false;
    }
    let Some(view) = control(surface) else {
        return false;
    };
    surface.event(view.id(), EventKind::Press, EventPayload::None);
    true
}

/// The surface is gone.
pub(crate) fn forget(surface: &Surface) {
    FOCUSED.with_borrow_mut(|f| f.remove(&surface.key()));
    ime::forget(surface);
}

/// GPUI `EntityInputHandler` support for custom (non-`Input`) views that
/// listen to `onTextInput` / `onCompositionChange`.
pub(crate) mod ime {
    use super::*;

    #[derive(Default)]
    struct CustomImeState {
        marked: String,
        selected_utf16: Range<usize>,
    }

    thread_local! {
        static STATE: RefCell<FxHashMap<u64, CustomImeState>> = RefCell::default();
    }

    fn target(surface: &Surface) -> Option<NshView> {
        focused(surface).filter(wants_text_input)
    }

    fn emit_text_input(surface: &Surface, view: &NshView, text: &str) {
        if text.is_empty() || !view.state().events.contains(EventKind::TextInput) {
            return;
        }
        surface.event(
            view.id(),
            EventKind::TextInput,
            EventPayload::Map(vec![("text", PayloadValue::Str(text.to_owned()))]),
        );
    }

    fn emit_composition(surface: &Surface, view: &NshView, composing: bool, text: &str) {
        if !view.state().events.contains(EventKind::CompositionChange) {
            return;
        }
        surface.event(
            view.id(),
            EventKind::CompositionChange,
            EventPayload::Map(vec![
                ("composing", PayloadValue::Bool(composing)),
                ("text", PayloadValue::Str(text.to_owned())),
            ]),
        );
    }

    /// Cancels any active composition for `view` (on blur, detach, or listener removal).
    pub(super) fn cancel(surface: &Surface, view: &NshView, emit: bool) {
        let was_composing = STATE.with_borrow_mut(|map| {
            map.remove(&surface.key())
                .is_some_and(|st| !st.marked.is_empty())
        });
        if emit && was_composing {
            emit_composition(surface, view, false, "");
        }
    }

    pub(super) fn forget(surface: &Surface) {
        STATE.with_borrow_mut(|map| {
            map.remove(&surface.key());
        });
    }

    /// `Command::CommitComposition` for a custom view.
    pub(crate) fn commit_composition(surface: &Surface, view: &NshView) {
        if focused(surface).as_ref() != Some(view) {
            return;
        }
        let text = STATE.with_borrow_mut(|map| {
            let st = map.get_mut(&surface.key())?;
            if st.marked.is_empty() {
                return None;
            }
            st.selected_utf16 = 0..0;
            Some(std::mem::take(&mut st.marked))
        });
        if let Some(text) = text {
            emit_text_input(surface, view, &text);
            emit_composition(surface, view, false, "");
            surface.invalidate();
        }
    }

    /// `text_for_range`: returns `None` when no composition is active so
    /// `gpui-ohos` synthesizes `Backspace` / `Delete` `KeyDown` events instead
    /// of trying to edit phantom backing text.
    pub(crate) fn text_for_range(
        surface: &Surface,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
    ) -> Option<String> {
        target(surface)?;
        STATE.with_borrow(|map| {
            let st = map.get(&surface.key())?;
            if st.marked.is_empty() {
                return None;
            }
            let s = model::utf16_to_byte(&st.marked, range.start as u32);
            let e = model::utf16_to_byte(&st.marked, range.end as u32).max(s);
            *adjusted = Some(
                model::byte_to_utf16(&st.marked, s) as usize
                    ..model::byte_to_utf16(&st.marked, e) as usize,
            );
            Some(st.marked[s..e].to_owned())
        })
    }

    /// `selected_text_range`: always returns `Some` while a custom text-input
    /// view is focused so `gpui-ohos`'s `query_accepts_text_input()` opens the
    /// soft keyboard and attaches IME.
    pub(crate) fn selected_text_range(surface: &Surface) -> Option<gpui::UTF16Selection> {
        target(surface)?;
        let range = STATE.with_borrow(|map| {
            map.get(&surface.key())
                .map(|st| st.selected_utf16.clone())
                .unwrap_or(0..0)
        });
        Some(gpui::UTF16Selection {
            range,
            reversed: false,
        })
    }

    /// `marked_text_range`.
    pub(crate) fn marked_text_range(surface: &Surface) -> Option<Range<usize>> {
        target(surface)?;
        STATE.with_borrow(|map| {
            let st = map.get(&surface.key())?;
            if st.marked.is_empty() {
                None
            } else {
                Some(0..model::utf16_len(&st.marked))
            }
        })
    }

    /// `unmark_text`: commits active preedit text (if any) and ends composition.
    pub(crate) fn unmark_text(surface: &Surface) {
        let Some(view) = target(surface) else {
            return;
        };
        let committed = STATE.with_borrow_mut(|map| {
            let st = map.get_mut(&surface.key())?;
            if st.marked.is_empty() {
                return None;
            }
            st.selected_utf16 = 0..0;
            Some(std::mem::take(&mut st.marked))
        });
        if let Some(text) = committed {
            emit_text_input(surface, &view, &text);
            emit_composition(surface, &view, false, "");
            surface.invalidate();
        }
    }

    /// `replace_text_in_range`: edits active preedit when `range` falls inside
    /// it, else emits `EventKind::TextInput` (then ends composition if one was
    /// active). Allows `\n` and `\t` through for custom editors.
    pub(crate) fn replace_text_in_range(
        surface: &Surface,
        range: Option<Range<usize>>,
        raw_text: &str,
    ) {
        let Some(view) = target(surface) else {
            return;
        };
        let plain: String = raw_text
            .chars()
            .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
            .collect();
        if plain.is_empty() && !raw_text.is_empty() {
            return;
        }
        enum Action {
            UpdatePreedit { composing: bool, text: String },
            Commit { text: String, end_comp: bool },
        }
        let action = STATE.with_borrow_mut(|map| {
            let st = map.entry(surface.key()).or_default();
            if !st.marked.is_empty()
                && let Some(r) = range
                && let Some(spliced) =
                    crate::ime_edit::splice_preedit(&st.marked, 0, r, &plain, None)
            {
                if raw_text.is_empty() {
                    st.marked = spliced.text.clone();
                    st.selected_utf16 = if st.marked.is_empty() {
                        0..0
                    } else {
                        spliced.selected_utf16
                    };
                    return Action::UpdatePreedit {
                        composing: !st.marked.is_empty(),
                        text: spliced.text,
                    };
                }
                st.marked.clear();
                st.selected_utf16 = 0..0;
                return Action::Commit {
                    text: spliced.text,
                    end_comp: true,
                };
            }
            let was = !st.marked.is_empty();
            st.marked.clear();
            st.selected_utf16 = 0..0;
            Action::Commit {
                text: plain,
                end_comp: was,
            }
        });
        match action {
            Action::UpdatePreedit { composing, text } => {
                emit_composition(surface, &view, composing, &text);
                surface.invalidate();
            }
            Action::Commit { text, end_comp } => {
                if !text.is_empty() {
                    emit_text_input(surface, &view, &text);
                }
                if end_comp {
                    emit_composition(surface, &view, false, "");
                }
                if !text.is_empty() || end_comp {
                    surface.invalidate();
                }
            }
        }
    }

    /// `replace_and_mark_text_in_range`: updates preedit text (splicing when
    /// `range` edits an existing composition) and emits
    /// `EventKind::CompositionChange`.
    pub(crate) fn replace_and_mark_text_in_range(
        surface: &Surface,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let Some(view) = target(surface) else {
            return;
        };
        let update = STATE.with_borrow_mut(|map| {
            let st = map.entry(surface.key()).or_default();
            let (next_text, next_sel) = if !st.marked.is_empty()
                && let Some(r) = range
                && let Some(spliced) =
                    crate::ime_edit::splice_preedit(&st.marked, 0, r, text, selected.clone())
            {
                let sel = if spliced.text.is_empty() {
                    0..0
                } else {
                    spliced.selected_utf16
                };
                (spliced.text, sel)
            } else {
                let len = model::utf16_len(text);
                let sel = selected
                    .map(|r| r.start.min(len)..r.end.min(len))
                    .unwrap_or(len..len);
                (text.to_owned(), sel)
            };
            let changed = st.marked != next_text || st.selected_utf16 != next_sel;
            st.marked = next_text.clone();
            st.selected_utf16 = next_sel;
            changed.then_some((!st.marked.is_empty(), next_text))
        });
        if let Some((composing, next_text)) = update {
            emit_composition(surface, &view, composing, &next_text);
            surface.invalidate();
        }
    }

    /// `bounds_for_range`: returns the focused custom view's bounds in window
    /// coordinates so HarmonyOS places the IME candidate window near it.
    pub(crate) fn bounds_for_range(
        surface: &Surface,
        _range: Range<usize>,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let view = target(surface)?;
        let size = view.state().frame.size;
        let w = size.width.0.max(1.0);
        let h = size.height.0.max(1.0);
        let m = view.to_root()?;
        let (x, y, bw, bh) = m.bounds(0.0, 0.0, w, h)?;
        let (ox, oy) = surface.origin.get();
        Some(crate::render::bounds(
            ox + x,
            oy + y,
            bw.max(1.0),
            bh.max(1.0),
        ))
    }

    /// `text_length_utf16`.
    pub(crate) fn text_length_utf16(surface: &Surface) -> Option<usize> {
        target(surface)?;
        Some(STATE.with_borrow(|map| {
            map.get(&surface.key())
                .map_or(0, |st| model::utf16_len(&st.marked))
        }))
    }
}
