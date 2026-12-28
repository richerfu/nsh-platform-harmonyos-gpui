//! The platform's part of `nsh test --attach` (`nsh_testing::agent`):
//! where a node's view is in the window, and the input a user's hands give
//! there, through the handlers real input goes through ([`crate::synth`]).
//! The agent calls from a thread of its own; each call does its work on
//! GPUI's main thread ([`crate::rt::invoke`], then with the app) and
//! returns once it is done. Pointer input goes to the window the agent
//! targets last ([`Native::target_window`]: the main one or one of the
//! app's own), keys to the focused window.

use std::{
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Context, Window, WindowHandle};
use nsh_core::{
    NodeId, ROOT_ID,
    desktop::WindowState,
    geometry::{Bounds, Point, Points, Size, point},
};
use nsh_testing::agent::{Key, Native};

use crate::{
    app::AppView,
    input::{Modifiers, PointerEvent, PointerKind, WheelEvent},
    surface::Surface,
    synth,
};

/// How long a call waits for the main thread at most.
const MAIN: Duration = Duration::from_secs(10);
/// A press's hold, as a quick click's.
const CLICK: Duration = Duration::from_millis(60);
/// A precise scroll's events, a display frame apart.
const FRAME: Duration = Duration::from_millis(16);
/// How far one scroll event moves at most, in points.
const SCROLL_STEP: f32 = 20.0;
/// How soon after a primary press the next one is its next click (the
/// macOS and Windows default double-click time; headless counts by it too).
const CLICK_INTERVAL: Duration = Duration::from_millis(500);
/// How far from a primary press the next one may be to be its next click,
/// in points either way.
const CLICK_DISTANCE: f32 = 5.0;

/// The surface the agent acts on, by key (its calls must be `Send`).
pub(crate) struct GpuiNative {
    key: u64,
    /// The root node of the window pointer input goes to.
    target: AtomicU32,
    /// The last primary press, which the next one may follow.
    last_click: Mutex<Option<Click>>,
    /// Modifier keys held down via [`Native::hold_keys`].
    held_modifiers: Mutex<Modifiers>,
    /// Active drag held open by [`Native::drag_and_hold`] until [`Native::drop_at`]:
    /// `(last_point, clicks, touch)`.
    dragging: Mutex<Option<(Point<Points>, u32, bool)>>,
}

/// A primary press: where and when, and its place in a run of clicks.
#[derive(Clone, Copy)]
struct Click {
    target: NodeId,
    x: f32,
    y: f32,
    time: Instant,
    count: u32,
}

/// The click count of a primary press at `(x, y)` in the window `target` at
/// `now`, after `last`: one in the same window near the last within
/// [`CLICK_INTERVAL`] and [`CLICK_DISTANCE`] is its next click, as the
/// platforms count real presses, so presses in a row double and triple
/// click.
fn next_click(last: Option<Click>, target: NodeId, x: f32, y: f32, now: Instant) -> Click {
    let count = match last {
        Some(last)
            if last.target == target
                && now.saturating_duration_since(last.time) <= CLICK_INTERVAL
                && (x - last.x).abs() <= CLICK_DISTANCE
                && (y - last.y).abs() <= CLICK_DISTANCE =>
        {
            last.count + 1
        }
        _ => 1,
    };
    Click {
        target,
        x,
        y,
        time: now,
        count,
    }
}

/// The window showing the surface `key`.
fn window_of(key: u64, cx: &App) -> Option<WindowHandle<AppView>> {
    cx.windows().into_iter().find_map(|handle| {
        let handle = handle.downcast::<AppView>()?;
        let shows = handle
            .read_with(cx, |view, _| view.surface().key() == key)
            .unwrap_or(false);
        shows.then_some(handle)
    })
}

impl GpuiNative {
    pub(crate) fn new(key: u64) -> Self {
        GpuiNative {
            key,
            target: AtomicU32::new(ROOT_ID),
            last_click: Mutex::new(None),
            held_modifiers: Mutex::new(Modifiers::default()),
            dragging: Mutex::new(None),
        }
    }

    fn held_modifiers(&self) -> Modifiers {
        *self
            .held_modifiers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn is_mobile(&self) -> bool {
        !self.mouse()
    }

    /// The click count of a primary press at `at` now ([`next_click`]).
    fn click_count(&self, at: Point<Points>) -> u32 {
        let mut last = self.last_click.lock().unwrap_or_else(|e| e.into_inner());
        let click = next_click(*last, self.target(), at.x.0, at.y.0, Instant::now());
        *last = Some(click);
        click.count
    }

    /// Ends the run of clicks: the next press is a first one.
    fn forget_click(&self) {
        *self.last_click.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn target(&self) -> NodeId {
        self.target.load(Ordering::Relaxed)
    }

    /// `f` with the surface and the app on the main thread, outside any
    /// window's update (what it changed drawn after); `None` once the main
    /// window is gone.
    fn in_app<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Rc<Surface>, &mut App) -> R + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::channel();
        let key = self.key;
        crate::rt::invoke(move || {
            crate::rt::on_app(move |cx| {
                let surface = window_of(key, cx)
                    .and_then(|h| h.read_with(cx, |view, _| view.surface().clone()).ok());
                let r = surface.map(|surface| {
                    let r = f(&surface, cx);
                    crate::rt::flush(cx);
                    r
                });
                let _ = tx.send(r);
            });
        });
        rx.recv_timeout(MAIN).ok().flatten()
    }

    /// `f` in the window with the keyboard focus, as a keyboard's input
    /// goes: the main window (`None`) or one of the app's own (its root
    /// node and GPUI window; its input root entered).
    fn in_focused<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Rc<Surface>, Option<(NodeId, &mut Window)>, &mut App) -> R + Send + 'static,
    ) -> Option<R> {
        self.in_app(
            move |surface, cx| match crate::window::focused(surface, cx) {
                None => Some(f(surface, None, cx)),
                Some(id) => crate::window::act_in(surface, id, false, cx, |surface, window, cx| {
                    f(surface, Some((id, window)), cx)
                }),
            },
        )
        .flatten()
    }

    /// Runs `press` in the focused window (the main one, or the app's own
    /// one entered for it); `escape`: Escape nothing took closes a window
    /// of the app's own that says so, as a real one does.
    fn press_in_focus(
        &self,
        press: impl FnOnce(&Rc<Surface>) -> bool + Send + 'static,
        escape: bool,
    ) -> Option<()> {
        self.in_focused(move |surface, own, cx| {
            if let Some((id, _)) = &own
                && crate::window::blocked(surface, Some(*id), cx)
            {
                return;
            }
            let taken = press(surface);
            if let Some((id, window)) = own
                && !taken
                && escape
            {
                crate::window::escape(surface, Some(id), window, cx);
            }
        })
    }

    /// Finish a simulated edit before sending the next one. Return may move
    /// focus, and a controlled Editor writes its value back after each edit.
    fn edit_in_focus(
        &self,
        edit: impl FnOnce(&Rc<Surface>) + Send + 'static,
    ) -> Result<(), String> {
        let (done, handled) = std::sync::mpsc::channel();
        self.press_in_focus(
            move |surface| {
                edit(surface);
                surface.control(|engine| {
                    engine.flush(move |_| {
                        let _ = done.send(());
                    })
                });
                true
            },
            false,
        )
        .ok_or_else(|| "the focused window did not take the keyboard edit".to_owned())?;
        handled.recv_timeout(MAIN).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                "timed out waiting for a keyboard edit".to_owned()
            }
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                "the keyboard edit was not acknowledged".to_owned()
            }
        })
    }

    /// `f` with the window's view on the main thread, waited for (what it
    /// changed drawn after); `None` once the window is gone.
    fn on_main<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut AppView, &mut Window, &mut Context<AppView>) -> R + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::channel();
        let key = self.key;
        crate::rt::invoke(move || {
            crate::rt::on_app(move |cx| {
                let r = window_of(key, cx).and_then(|handle| {
                    handle
                        .update(cx, |view, window, cx| {
                            let r = f(view, window, cx);
                            crate::rt::flush(cx);
                            r
                        })
                        .ok()
                });
                let _ = tx.send(r);
            });
        });
        rx.recv_timeout(MAIN).ok().flatten()
    }

    /// Draws the surface's window at once when its newest dialog has not
    /// been drawn: the dialog is laid out as it draws, and a window covered
    /// by others (a background app's, under the app the user works in)
    /// draws no frames of its own.
    fn draw_dialog(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        let key = self.key;
        crate::rt::invoke(move || {
            crate::rt::on_app(move |cx| {
                if let Some(handle) = window_of(key, cx)
                    && handle
                        .read_with(cx, |view, _| !crate::system::dialog_drawn(view.surface()))
                        .unwrap_or(false)
                {
                    // The window's, not the view's: drawing renders the view.
                    let window: gpui::AnyWindowHandle = handle.into();
                    let _ = window.update(cx, |_, window, cx| window.draw(cx).clear(cx));
                }
                let _ = tx.send(());
            });
        });
        let _ = rx.recv_timeout(MAIN);
    }

    /// `f` with the surface, on the main thread.
    fn with_surface<R: Send + 'static>(
        &self,
        f: impl FnOnce(&Rc<Surface>) -> R + Send + 'static,
    ) -> Option<R> {
        self.on_main(move |view, _, _| f(&view.surface().clone()))
    }

    /// A press or release of `button` at `at`, or a move to it with `button`
    /// held when `held`; `touch` chooses a touch pointer (`pointer: 2`) on
    /// mobile Phone/Pad targets rather than a mouse (`pointer: 1`).
    fn pointer_event(
        &self,
        kind: PointerKind,
        at: Point<Points>,
        button: u8,
        held: bool,
        clicks: u32,
        touch: bool,
    ) {
        let (x, y) = (at.x.0, at.y.0);
        let modifiers = self.held_modifiers();
        let event = move |surface: &Surface| PointerEvent {
            kind,
            x,
            y,
            button,
            pointer: if touch { 2 } else { 1 },
            touch,
            pen: false,
            time: surface.clock(),
            modifiers,
            clicks,
            pressed_button: held.then_some(button),
        };
        let down = kind == PointerKind::Down;
        let clear_touch_hover = touch && matches!(kind, PointerKind::Up | PointerKind::Cancel);
        let target = self.target();
        if target != ROOT_ID {
            self.in_app(move |surface, cx| {
                crate::window::act_in(surface, target, down, cx, |surface, window, cx| {
                    if down {
                        if crate::window::blocked(surface, Some(target), cx) {
                            return;
                        }
                        if !crate::window::is_active(window, cx) {
                            crate::window::focus_window(window, cx);
                        }
                    }
                    crate::input::pointer(surface, event(surface));
                    if clear_touch_hover {
                        crate::input::clear_hover(surface, modifiers);
                    }
                });
            });
            return;
        }
        self.on_main(move |view, window, cx| {
            let surface = view.surface().clone();
            if down {
                if crate::window::blocked(&surface, None, cx) {
                    return;
                }
                if !crate::window::is_active(window, cx) {
                    crate::window::focus_window(window, cx);
                }
                let focus = gpui::Focusable::focus_handle(view, cx);
                if !focus.is_focused(window) {
                    window.focus(&focus, cx);
                }
            }
            crate::input::pointer(&surface, event(&surface));
            if clear_touch_hover {
                crate::input::clear_hover(&surface, modifiers);
            }
        });
    }

    fn click(&self, at: Point<Points>, hold: Duration, button: u8, touch: bool) {
        // Quick primary presses in a row are a double or triple click; a
        // held one (a long press) or another button starts none.
        let clicks = if button == 0 && hold <= CLICK {
            self.click_count(at)
        } else {
            self.forget_click();
            1
        };
        self.pointer_event(PointerKind::Down, at, button, false, clicks, touch);
        std::thread::sleep(hold);
        self.pointer_event(PointerKind::Up, at, button, false, clicks, touch);
    }
}

impl Native for GpuiNative {
    fn bounds(&self, id: NodeId) -> Option<Bounds<Points>> {
        self.with_surface(move |surface| {
            let view = surface.mounter.borrow().views.get(id)?;
            let to_root = view.to_root()?;
            let size = view.state().frame.size;
            mapped_bounds(
                |x, y| to_root.map(x, y),
                (0.0, 0.0, size.width.0, size.height.0),
            )
        })
        .flatten()
    }

    fn text_bounds(&self, text: NodeId, start: u32, end: u32) -> Option<Bounds<Points>> {
        self.with_surface(move |surface| {
            let view = surface.mounter.borrow().views.get(text)?;
            let rect = crate::text::range_rect(&view.state(), start, end)?;
            let to_root = view.to_root()?;
            mapped_bounds(|x, y| to_root.map(x, y), rect)
        })
        .flatten()
    }

    fn viewport(&self) -> Size<Points> {
        self.on_main(|_, window, _| {
            let size = window.viewport_size();
            Size::new(
                Points(f32::from(size.width)),
                Points(f32::from(size.height)),
            )
        })
        .unwrap_or(Size::new(Points(0.0), Points(0.0)))
    }

    fn did_settle(&self, elapsed: Duration) {
        // The agent's wait for the app to settle after a step is not the
        // user's time between clicks: a press after it still follows the
        // last one.
        let mut last = self.last_click.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = last.as_mut() {
            last.time += elapsed;
        }
    }

    fn press(&self, at: Point<Points>) {
        self.click(at, CLICK, 0, self.is_mobile());
    }

    fn long_press(&self, at: Point<Points>, hold: Duration) {
        self.click(at, hold, 0, self.is_mobile());
    }

    fn scroll(&self, at: Point<Points>, delta: Point<Points>) {
        let (x, y) = (at.x.0, at.y.0);
        let (dx, dy) = (delta.x.0, delta.y.0);
        // A precise touchpad's events, a frame apart, adding up to it.
        let n = (dx.abs().max(dy.abs()) / SCROLL_STEP).ceil().max(1.0) as u32;
        let target = self.target();
        let modifiers = self.held_modifiers();
        for _ in 0..n {
            let wheel = move |surface: &Rc<Surface>| {
                crate::input::wheel(
                    surface,
                    WheelEvent {
                        x,
                        y,
                        dx: dx / n as f32,
                        dy: dy / n as f32,
                        precise: true,
                        modifiers,
                        time: surface.clock(),
                    },
                );
            };
            if target == ROOT_ID {
                self.with_surface(wheel);
            } else {
                self.in_app(move |surface, cx| {
                    crate::window::act_in(surface, target, false, cx, |s, _, _| wheel(s));
                });
            }
            std::thread::sleep(FRAME);
        }
    }

    fn wheel(&self, at: Point<Points>, delta: Point<Points>) -> Result<(), String> {
        let (x, y) = (at.x.0, at.y.0);
        let (dx, dy) = (delta.x.0, delta.y.0);
        let target = self.target();
        let modifiers = self.held_modifiers();
        let send = move |surface: &Rc<Surface>| {
            crate::input::wheel(
                surface,
                WheelEvent {
                    x,
                    y,
                    dx,
                    dy,
                    precise: false,
                    modifiers,
                    time: surface.clock(),
                },
            );
        };
        if target == ROOT_ID {
            self.with_surface(send)
                .ok_or_else(|| "the window is gone".to_owned())
        } else {
            self.in_app(move |surface, cx| {
                crate::window::act_in(surface, target, false, cx, |s, _, _| send(s));
            })
            .ok_or_else(|| "the window is gone".to_owned())
        }
    }

    fn drag(
        &self,
        from: Point<Points>,
        to: Point<Points>,
        options: nsh_testing::DragOptions,
    ) -> Result<(), String> {
        nsh_testing::agent::refuse_custom_drag("drag", options)?;
        let touch = self.is_mobile();
        if !touch {
            self.pointer_event(PointerKind::Move, from, 0, false, 1, false);
        }
        // A drag's press counts as a click does (the macOS target's):
        // two drags that do not move in a row double click.
        let clicks = self.click_count(from);
        self.pointer_event(PointerKind::Down, from, 0, false, clicks, touch);
        std::thread::sleep(nsh_testing::agent::LANDING);
        let mut last = from;
        for at in nsh_testing::agent::drag_path(from, to) {
            std::thread::sleep(FRAME);
            self.pointer_event(PointerKind::Move, at, 0, true, clicks, touch);
            last = at;
        }
        self.pointer_event(PointerKind::Up, last, 0, false, clicks, touch);
        Ok(())
    }

    fn drag_and_hold(
        &self,
        from: Point<Points>,
        to: Point<Points>,
        options: nsh_testing::DragOptions,
    ) -> Result<(), String> {
        nsh_testing::agent::refuse_custom_drag("dragAndHold", options)?;
        let touch = self.is_mobile();
        if !touch {
            self.pointer_event(PointerKind::Move, from, 0, false, 1, false);
        }
        let clicks = self.click_count(from);
        self.pointer_event(PointerKind::Down, from, 0, false, clicks, touch);
        std::thread::sleep(nsh_testing::agent::LANDING);
        let mut last = from;
        for at in nsh_testing::agent::drag_path(from, to) {
            std::thread::sleep(FRAME);
            self.pointer_event(PointerKind::Move, at, 0, true, clicks, touch);
            last = at;
        }
        *self.dragging.lock().unwrap_or_else(|e| e.into_inner()) = Some((last, clicks, touch));
        Ok(())
    }

    fn drop_at(&self, at: Point<Points>) -> Result<(), String> {
        let held = self
            .dragging
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let (last, clicks, touch) = held.unwrap_or((at, 1, self.is_mobile()));
        if (at.x.0 - last.x.0).abs() > 0.01 || (at.y.0 - last.y.0).abs() > 0.01 {
            self.pointer_event(PointerKind::Move, at, 0, true, clicks, touch);
        }
        self.pointer_event(PointerKind::Up, at, 0, false, clicks, touch);
        Ok(())
    }

    fn drop_files(&self, at: Point<Points>, uris: Vec<String>) -> Result<(), String> {
        let paths: Vec<std::path::PathBuf> =
            uris.iter().filter_map(|uri| decode_file_url(uri)).collect();
        let (x, y) = (at.x.0, at.y.0);
        let target = self.target();
        let drop = move |surface: &Rc<Surface>| {
            crate::file_drop::perform(surface, x, y, &paths);
        };
        if target == ROOT_ID {
            self.with_surface(drop)
                .ok_or_else(|| "the window is gone".to_owned())
        } else {
            self.in_app(move |surface, cx| {
                crate::window::act_in(surface, target, false, cx, |s, _, _| drop(s));
            })
            .ok_or_else(|| "the window is gone".to_owned())
        }
    }

    fn type_text(&self, text: &str) {
        if let Err(error) = self.try_type_text(text) {
            log::warn!("test: {error}");
        }
    }

    fn try_type_text(&self, text: &str) -> Result<(), String> {
        for ch in text.chars() {
            self.edit_in_focus(move |surface| {
                let mut buf = [0; 4];
                let s = ch.encode_utf8(&mut buf);
                if crate::system::dialog_ime::active(surface) {
                    crate::system::dialog_ime::char_input(surface, s);
                } else {
                    crate::text_input::char_input(surface, s);
                }
            })?;
        }
        Ok(())
    }

    fn key(&self, key: Key) {
        if let Err(error) = self.try_key(key) {
            log::warn!("test: {error}");
        }
    }

    fn try_key(&self, key: Key) -> Result<(), String> {
        let (vk, command) = match key {
            Key::Return => (0x0D, false),
            Key::Backspace => (0x08, false),
            Key::SelectAll => (u16::from(b'A'), true),
        };
        // The platform's command key: Command on macOS, else Ctrl.
        let modifiers = Modifiers {
            meta: command && cfg!(target_os = "macos"),
            ctrl: command && !cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        self.edit_in_focus(move |surface| {
            synth::press(surface, vk, modifiers);
        })
    }

    fn mouse(&self) -> bool {
        self.with_surface(|surface| surface.environment.get().desktop())
            .unwrap_or(true)
    }

    fn plugs_mouse(&self) -> bool {
        true
    }

    fn focused(&self) -> Option<NodeId> {
        self.in_app(|surface, _| {
            crate::text_input::focused(surface)
                .or_else(|| {
                    crate::key_focus::focused(surface).filter(crate::key_focus::wants_text_input)
                })
                .map(|view| view.id())
        })
        .flatten()
    }

    fn compose(&self, text: &str) -> Result<(), String> {
        let text = text.to_owned();
        let (done, result) = std::sync::mpsc::channel();
        self.edit_in_focus(move |surface| {
            let outcome = if crate::system::dialog_ime::active(surface) {
                crate::system::dialog_ime::replace_and_mark_text_in_range(
                    surface, None, &text, None,
                );
                Ok(())
            } else if crate::text_input::focused(surface).is_some() {
                crate::text_input::ime::replace_and_mark_text_in_range(surface, None, &text, None);
                Ok(())
            } else if crate::key_focus::wants_text(surface) {
                crate::key_focus::ime::replace_and_mark_text_in_range(surface, None, &text, None);
                Ok(())
            } else {
                Err("no focused input to compose in".to_owned())
            };
            let _ = done.send(outcome);
        })?;
        result
            .try_recv()
            .unwrap_or_else(|_| Err("the focused window did not take the composition".into()))
    }

    fn hold_keys(&self, keys: &str, down: bool) -> Result<(), String> {
        let updated = {
            let mut held = self
                .held_modifiers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut next = *held;
            for name in keys.split('+') {
                match name.trim().to_ascii_lowercase().as_str() {
                    "mod" | "ctrl" | "control" => next.ctrl = down,
                    "alt" | "option" => next.alt = down,
                    "shift" => next.shift = down,
                    "meta" | "cmd" | "command" | "super" => next.meta = down,
                    other => {
                        return Err(format!(
                            "`{other}` is no modifier key: mod, shift, alt, ctrl or meta"
                        ));
                    }
                }
            }
            *held = next;
            next
        };
        self.with_surface(move |surface| {
            crate::input::modifiers_changed(surface, updated);
        })
        .ok_or_else(|| "the window is gone".to_owned())
    }

    fn paste(&self, content: &nsh_core::PasteEvent) -> Result<(), String> {
        // As the user's paste of `content` does, without the system's
        // clipboard: reported, then its text inserted as `pasteBehavior`
        // says.
        let content = content.clone();
        let (done, result) = std::sync::mpsc::channel();
        self.edit_in_focus(move |surface| {
            let _ = done.send(crate::text_input::paste_focused(surface, content));
        })?;
        result
            .try_recv()
            .unwrap_or_else(|_| Err("the focused window did not take the paste".into()))
    }

    fn right_click(&self, at: Point<Points>) -> Result<(), String> {
        // The secondary button (plugged mouse).
        self.click(at, CLICK, 1, false);
        Ok(())
    }

    fn press_button(&self, at: Point<Points>, button: nsh_core::MouseButton) -> Result<(), String> {
        let code = match button {
            nsh_core::MouseButton::Left => 0,
            nsh_core::MouseButton::Right => 1,
            nsh_core::MouseButton::Middle => 2,
            nsh_core::MouseButton::Back => 3,
            nsh_core::MouseButton::Forward => 4,
        };
        self.click(at, CLICK, code, false);
        Ok(())
    }

    fn choose_menu_item(&self, path: &[String]) -> Result<(), String> {
        let path = path.to_vec();
        self.with_surface(move |surface| crate::chrome::choose_menu_path(surface, &path))
            .unwrap_or_else(|| Err("the window is gone".to_owned()))
    }

    fn close_menu(&self) -> Result<(), String> {
        self.with_surface(|surface| crate::chrome::close_menu(surface))
            .unwrap_or_else(|| Err("the window is gone".to_owned()))
    }

    fn hover(&self, at: Point<Points>) -> Result<(), String> {
        self.pointer_event(PointerKind::Move, at, 0, false, 1, false);
        Ok(())
    }

    fn press_keys(&self, keys: &str) -> Result<(), String> {
        use nsh_core::platform::Os;
        let os = if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        };
        // The step's keystroke is the source of the key (its raw event
        // carries it; `physical` is `None`), so the press and release take
        // the same router real keys do.
        let stroke = nsh_core::keymap::Keystroke::parse(keys, os).map_err(|e| e.to_string())?;
        self.press_in_focus(
            move |surface| synth::press_keys(surface, &stroke),
            stroke.key == nsh_core::keymap::Key::Escape,
        )
        .ok_or_else(|| "the window is gone".to_owned())
    }

    fn target_window(&self, window: NodeId) -> Result<(), String> {
        let open = window == ROOT_ID
            || self
                .in_app(move |surface, _| crate::window::is_open(surface, window))
                .unwrap_or(false);
        if !open {
            return Err(format!("no window of node {window} is open"));
        }
        self.target.store(window, Ordering::Relaxed);
        Ok(())
    }

    fn window_state(&self, window: NodeId) -> Result<Option<WindowState>, String> {
        self.in_app(move |surface, cx| crate::window::state_now(surface, window, cx))
            .ok_or_else(|| "the window is gone".to_owned())
    }

    fn press_window_close(&self, window: NodeId) -> Result<(), String> {
        self.in_app(move |surface, _| crate::window::press_close_button(surface, window))
            .unwrap_or_else(|| Err("the window is gone".to_owned()))
    }

    fn input_text(&self, id: NodeId) -> Option<String> {
        self.with_surface(move |surface| {
            let view = surface.mounter.borrow().views.get(id)?;
            crate::text_input::current_text(&view)
        })
        .flatten()
    }

    fn back(&self) -> Result<(), String> {
        let target = self.target();
        self.in_app(move |surface, _| {
            let root = if target != ROOT_ID {
                Some(target)
            } else {
                crate::window::active_back_root(surface)
            };
            crate::ohos::dispatch_back(surface, root);
        })
        .ok_or_else(|| "the window is gone".to_owned())
    }

    fn answer_dialog(&self, button: Option<&str>) -> Result<(), String> {
        self.draw_dialog();
        let button = button.map(str::to_owned);
        let (x, y) = self
            .with_surface(move |surface| crate::system::dialog_point(surface, button.as_deref()))
            .unwrap_or_else(|| Err("the window is gone".into()))?;
        self.click(point(Points(x), Points(y)), CLICK, 0, self.is_mobile());
        Ok(())
    }

    fn animating(&self) -> bool {
        self.with_surface(|surface| surface.animating())
            .unwrap_or(false)
    }

    fn screenshot(&self) -> Result<Vec<u8>, String> {
        // The window the app shows: the targeted one, else the frontmost
        // of the app's own. A desktop app's content is in a window of its
        // own (its implicit `<Window>`), and the surface's own window shows
        // none of it.
        let target = self.target();
        let window = if target != ROOT_ID {
            target
        } else {
            self.in_app(|surface, cx| crate::window::shown_front(surface, cx))
                .flatten()
                .unwrap_or(ROOT_ID)
        };
        self.window_screenshot(window)
    }

    fn window_screenshot(&self, window: NodeId) -> Result<Vec<u8>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.in_app(move |surface, cx| {
            let handle = if window == ROOT_ID {
                surface.main_window.get()?
            } else {
                crate::window::handle_of(surface, window)?
            };
            let app = surface.ability.clone()?;
            cx.spawn(async move |cx| {
                let result = async {
                    // Let local (asset/file/data) decoded images settle before
                    // waiting for the final drawn frame.
                    for _ in 0..50 {
                        if !cx.update(|_| crate::image::has_pending_local_loads()) {
                            break;
                        }
                        synth::sleep(cx, 10).await;
                    }
                    anyhow::ensure!(synth::drawn(handle, cx).await, "the window closed");
                    let client = openharmony_ability_plugin_window::WindowClient::new(&app)?;
                    let mut platform = None;
                    for _ in 0..50 {
                        platform = cx.update_window(handle, |_, window, _| {
                            crate::bridge::window_id(&app, window)
                        })?;
                        if platform.is_some() {
                            break;
                        }
                        synth::sleep(cx, 20).await;
                    }
                    let id = client
                        .get_real_window_id(platform.ok_or_else(|| {
                            anyhow::anyhow!("the window has no attached HarmonyOS surface")
                        })?)
                        .await?;
                    Ok::<_, anyhow::Error>(i32::try_from(id)?)
                }
                .await;
                let _ = tx.send(result);
            })
            .detach();
            Some(())
        })
        .flatten()
        .ok_or("the requested Ability window is gone")?;
        let id = rx
            .recv_timeout(MAIN * 2)
            .map_err(|_| "the window drew no picture")?
            .map_err(|e| e.to_string())?;
        // Snapshot and PNG encoding both run on the agent thread.
        let frame = openharmony_ability::window::snapshot_window(id).map_err(|e| e.to_string())?;
        let image = ::image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
            .ok_or("invalid window pixel buffer")?;
        let mut png = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, ::image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Ok(png.into_inner())
    }

    fn resize(&self, width: Points, height: Points) -> Result<(), String> {
        self.on_main(move |_, window, _| {
            window.resize(gpui::size(gpui::px(width.0), gpui::px(height.0)));
        })
        .ok_or_else(|| "the window is gone".to_owned())
    }

    fn set_dark(&self, dark: bool) -> Result<(), String> {
        self.on_main(move |_, window, _| {
            crate::system::simulate_system_scheme(dark);
            window.refresh();
        })
        .ok_or_else(|| "the window is gone".to_owned())
    }

    fn quit(&self) {
        // In an attached single-Ability HarmonyOS session, removing the main
        // window tears down the Ability's XComponent and breaks subsequent
        // multi-file test sessions; stop the app surface cleanly instead.
        self.on_main(|view, window, _| {
            if view.surface().ability.is_some() {
                view.surface().stop();
            } else {
                window.remove_window();
            }
        });
    }
}

/// Converts a `file://` URL (or bare absolute path) into a local `PathBuf`.
fn decode_file_url(uri: &str) -> Option<std::path::PathBuf> {
    let raw = if let Some(rest) = uri.strip_prefix("file://localhost/") {
        format!("/{rest}")
    } else if let Some(rest) = uri.strip_prefix("file://") {
        rest.to_owned()
    } else {
        uri.to_owned()
    };
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let path = std::path::PathBuf::from(String::from_utf8(out).ok()?);
    path.is_absolute().then_some(path)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The box `(x, y, width, height)` of a view (in its coordinates) in the
/// root's, through `map`, the view's transform to the root: the box
/// around its mapped corners.
fn mapped_bounds(
    map: impl Fn(f32, f32) -> Option<(f32, f32)>,
    (x, y, width, height): (f32, f32, f32, f32),
) -> Option<Bounds<Points>> {
    let corners = [
        (x, y),
        (x + width, y),
        (x, y + height),
        (x + width, y + height),
    ];
    let mapped: Vec<(f32, f32)> = corners
        .iter()
        .map(|&(x, y)| map(x, y))
        .collect::<Option<_>>()?;
    let (x0, y0) = mapped
        .iter()
        .fold((f32::MAX, f32::MAX), |(a, b), &(x, y)| (a.min(x), b.min(y)));
    let (x1, y1) = mapped
        .iter()
        .fold((f32::MIN, f32::MIN), |(a, b), &(x, y)| (a.max(x), b.max(y)));
    Some(Bounds::new(
        point(Points(x0), Points(y0)),
        Size::new(Points(x1 - x0), Points(y1 - y0)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presses_near_each_other_in_time_count_up() {
        let start = Instant::now();
        let first = next_click(None, ROOT_ID, 10.0, 10.0, start);
        assert_eq!(first.count, 1);
        let soon = start + Duration::from_millis(100);
        let second = next_click(Some(first), ROOT_ID, 12.0, 9.0, soon);
        assert_eq!(second.count, 2);
        let third = next_click(Some(second), ROOT_ID, 12.0, 9.0, soon + CLICK);
        assert_eq!(third.count, 3);
    }

    #[test]
    fn a_late_far_or_other_window_press_is_a_first_click() {
        let start = Instant::now();
        let first = next_click(None, ROOT_ID, 10.0, 10.0, start);
        let late = start + CLICK_INTERVAL + Duration::from_millis(1);
        assert_eq!(next_click(Some(first), ROOT_ID, 10.0, 10.0, late).count, 1);
        let soon = start + Duration::from_millis(100);
        assert_eq!(next_click(Some(first), ROOT_ID, 16.0, 10.0, soon).count, 1);
        assert_eq!(
            next_click(Some(first), ROOT_ID + 1, 10.0, 10.0, soon).count,
            1
        );
    }

    #[test]
    fn the_agents_quick_presses_double_click_and_others_end_the_run() {
        let native = GpuiNative::new(0);
        let at = point(Points(20.0), Points(20.0));
        assert_eq!(native.click_count(at), 1);
        assert_eq!(native.click_count(at), 2);
        native.forget_click();
        assert_eq!(native.click_count(at), 1);
    }

    #[test]
    fn the_agents_wait_for_the_app_to_settle_is_not_time_between_clicks() {
        let native = GpuiNative::new(0);
        let at = point(Points(20.0), Points(20.0));
        assert_eq!(native.click_count(at), 1);
        // As if the last press had been a whole interval ago, and the
        // agent had waited that long for the app to settle since.
        if let Some(last) = native.last_click.lock().unwrap().as_mut() {
            last.time -= CLICK_INTERVAL * 2;
        }
        native.did_settle(CLICK_INTERVAL * 2);
        assert_eq!(native.click_count(at), 2);
    }
}
