//! Navigation stacks, screens with their headers, modals.
//!
//! A stack's screens are its child views; only the top one shows (and the
//! one below it while a transition runs): the others are
//! [`ViewState::concealed`](crate::view::ViewState::concealed), so they are
//! neither drawn nor hit. Changes of the app's screens are reconciled at
//! the end of each batch, once every item is applied: a new top screen
//! shows at once, or with its `animation`: a `"slide"` comes in from the
//! right over the previous one (which moves left a bit and dims), and a top
//! screen the app removes slides out as it last showed.
//!
//! GPUI has no offscreen pictures to record that last image into (the
//! Windows backend draws it into a Direct2D command list), so a departing
//! screen or modal keeps its views instead: once the batch starts tearing
//! one down ([`removing`]), the mounter's detaching of its descendants is
//! deferred ([`defer_detach`]). At the end of the batch the screen or modal
//! either stayed (then the deferred views are detached after all,
//! [`take_deferred`]) or was removed: then its whole subtree, still
//! intact, goes into a layer view that ignores the pointer and is drawn
//! moving out until the transition ends, when the layer is dropped with
//! everything in it. Views inside a departing layer are never detached
//! one by one (the app may delete them while it leaves). Native surfaces
//! (web views, videos) are destroyed when the app deletes their views, so
//! they are missing from a departing screen.
//!
//! NSH draws no header: a screen's `header` (the app's view,
//! [`ScreenConfig::header_view`]) is a child of the screen whose frame the
//! core sets at its top (as wide as the screen, as tall as it lays out),
//! with the content laid out below it; it is kept above the content. The
//! other header items (the native header's slots on iOS and Android) stay
//! concealed. Under the app's content each screen has an opaque backdrop in
//! the window's color, so a screen sliding over another hides it; a page
//! with `contentBackground={false}` has none (its backdrop is laid out empty), and
//! what is under the stack shows through it.
//!
//! Going back (Escape, Alt+Left, Command+[ on macOS, the Browser Back key,
//! the mouse's back button; Escape in a focused text field only leaves it)
//! sends `onBackPress` (`BackRequest`) to the top screen when the app
//! listens, then pops natively unless its `popOnBack` is false, then sends
//! `onDismiss`, which removes the route in JS; until the app removes the
//! screen it is `popped` and ignored. The answer comes from props mounted
//! beforehand, never from JS. The newest modal comes first: a stack inside
//! it pops, else it gets `onRequestClose` (reason `"cancel"`; with
//! `closeOnEscape` it also closes natively, and gets `onDismiss` right
//! after).
//!
//! Modals are children of the surface's root, kept above the app's views,
//! at the size of the surface: transparent layers with no look of their own
//! (the runtime renders the app's popup and backdrop in them; the
//! presentation is ignored). They slide up or fade in, then get `onShow`;
//! when the app removes one it leaves as it last showed (its views kept, as
//! a departing screen's), then gets `onDismiss`.
//!
//! Transitions run on the surface's frame clock ([`Surface::on_frame`])
//! and only move views (`shift`, `fade`): nothing is laid out again while
//! they run. Their ends (a screen settled, `onShow` / `onDismiss`) come on
//! time while no frames are drawn: the frame client tells when the next one
//! is due ([`Transitions::deadline`]).

use std::{cell::Cell, rc::Rc, time::Duration};

use nsh_core::{
    Bounds, Color, EdgeInsets, EventKind, EventPayload, ModalConfig, NavShader, NodeId,
    PayloadValue, Points, ROOT_ID, ScreenAnimation, ScreenConfig, Size, ViewKind,
    navigation::{
        Back, FADE, Reported, SLIDE, Stack, Tick, Transitions, back_target, dim, innermost,
        insets_payload, modal_in_offset, modal_motion, modal_out_offset, pop_offsets, push_offsets,
        transition_payload,
    },
};
use rustc_hash::FxHashMap;

use crate::{
    geom::rect,
    input::{KeyEvent, Modifiers},
    render::DrawCx,
    surface::{Next, Surface},
    view::{Hosted, NshView},
};

/// The node id of the views navigation makes itself (backgrounds, images
/// of leaving screens): never one of the app's (JS ids are even and small,
/// the core's odd and small) and never in the mounter.
const LAYER_ID: NodeId = NodeId::MAX;

const VK_ESCAPE: u16 = 0x1B;
const VK_LEFT: u16 = 0x25;
const VK_BROWSER_BACK: u16 = 0xA6;
/// `[` (Command+[ goes back on macOS).
const VK_OEM_4: u16 = 0xDB;

/// The window's color, under a screen's content (the platform's, so a
/// screen moving over another hides it).
fn window_color(dark: bool) -> Color {
    if dark {
        Color::rgba(0, 0, 0, 255)
    } else {
        Color::rgba(255, 255, 255, 255)
    }
}

/// `color` with its alpha scaled by `f`.
fn with_alpha(color: Color, f: f32) -> Color {
    let (r, g, b, a) = color.to_f64();
    let c = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::rgba(c(r), c(g), c(b), c(a * f64::from(f)))
}

/// A view navigation makes itself (see [`LAYER_ID`]).
fn layer_view() -> NshView {
    NshView::new(LAYER_ID, ViewKind::View)
}

fn set_frame(view: &NshView, frame: Bounds<Points>) {
    let changed = std::mem::replace(&mut view.state_mut().frame, frame) != frame;
    if changed {
        view.moved();
    }
}

/// Tells the page a [`Motion::Push`] or [`Motion::Pop`] moves that its
/// transition started or ended (`kind`), when it listens.
fn page_event(surface: &Surface, motion: &Motion, kind: EventKind) {
    let (page, closing) = match motion {
        Motion::Push { entering, .. } => (entering, false),
        Motion::Pop {
            leaving: Leaving::View(v),
            ..
        } => (v, true),
        _ => return,
    };
    if page.state().events.contains(kind) {
        surface.event(page.id(), kind, transition_payload(closing));
    }
}

/// A page that came or went at once: its transition starts and ends
/// together.
fn page_events_at_once(surface: &Surface, page: &NshView, closing: bool) {
    for kind in [EventKind::TransitionStart, EventKind::TransitionEnd] {
        if page.state().events.contains(kind) {
            surface.event(page.id(), kind, transition_payload(closing));
        }
    }
}

fn set_shift(view: &NshView, shift: (f32, f32)) {
    let changed = std::mem::replace(&mut view.state_mut().shift, shift) != shift;
    if changed {
        view.moved();
    }
}

fn set_fade(view: &NshView, fade: f32) {
    let changed = std::mem::replace(&mut view.state_mut().fade, fade) != fade;
    if changed {
        view.changed();
    }
}

/// True when `ancestor` is `view` or one of its ancestors.
fn is_ancestor(ancestor: &NshView, view: &NshView) -> bool {
    let mut v = Some(view.clone());
    while let Some(current) = v {
        if &current == ancestor {
            return true;
        }
        v = current.parent_view();
    }
    false
}

/// True when `view` is drawn: in a surface, and neither it nor an
/// ancestor is concealed or hidden.
fn is_shown(view: &NshView) -> bool {
    let mut v = view.clone();
    loop {
        {
            let s = v.state();
            if s.concealed || s.style.hidden {
                return false;
            }
        }
        match v.parent_view() {
            Some(p) => v = p,
            None => return v.attached(),
        }
    }
}

/// Shared-element screen fade duration (180 ms), matching mobile platforms.
const SHARED_FADE: Duration = Duration::from_millis(180);

/// Duration and fade flag for screen transitions: mobile (`!desktop`) uses a
/// horizontal slide for [`ScreenAnimation::Default`], desktop switches at
/// once, and [`ScreenAnimation::Shared`] uses a 180 ms fade.
fn screen_motion(
    animation: ScreenAnimation,
    desktop: bool,
    reduce_motion: bool,
) -> Option<(Duration, bool)> {
    match animation {
        ScreenAnimation::None => None,
        ScreenAnimation::Default => {
            if desktop {
                None
            } else if reduce_motion {
                Some((FADE, true))
            } else {
                Some((SLIDE, false))
            }
        }
        ScreenAnimation::Shared => Some((SHARED_FADE, true)),
        ScreenAnimation::Fade => Some((FADE, true)),
        ScreenAnimation::Slide if reduce_motion => Some((FADE, true)),
        ScreenAnimation::Slide => Some((SLIDE, false)),
    }
}

/// Focus saved when a modal is presented and restored when it closes.
enum SavedFocus {
    Input(NshView),
    Key(NshView),
}

fn save_and_blur_focus(surface: &Rc<Surface>, modal: &NshView) -> Option<SavedFocus> {
    if let Some(field) = crate::text_input::focused(surface).filter(|f| !is_ancestor(modal, f)) {
        crate::text_input::blur(&field);
        return Some(SavedFocus::Input(field));
    }
    if let Some(view) = crate::key_focus::focused(surface).filter(|v| !is_ancestor(modal, v)) {
        crate::key_focus::blur(surface, &view);
        return Some(SavedFocus::Key(view));
    }
    None
}

fn restore_focus(surface: &Rc<Surface>, saved: Option<SavedFocus>, scope: Option<&NshView>) {
    let Some(saved) = saved else { return };
    if crate::text_input::focused(surface).is_some() || crate::key_focus::focused(surface).is_some()
    {
        return;
    }
    let view = match &saved {
        SavedFocus::Input(v) | SavedFocus::Key(v) => v,
    };
    if !view.attached() {
        return;
    }
    if let Some(scope) = scope
        && !is_ancestor(scope, view)
    {
        return;
    }
    match saved {
        SavedFocus::Input(field) => crate::text_input::focus(&field),
        SavedFocus::Key(view) => crate::key_focus::focus(surface, &view),
    }
}

/// Takes the keyboard focus away from a field or key-focused view inside
/// `view` before it is concealed or removed: typing must not go to a view
/// nobody sees.
fn drop_focus(surface: &Surface, view: &NshView) {
    if let Some(field) = crate::text_input::focused(surface)
        && is_ancestor(view, &field)
    {
        crate::text_input::blur(&field);
    }
    if let Some(focused) = crate::key_focus::focused(surface)
        && is_ancestor(view, &focused)
    {
        crate::key_focus::blur(surface, &focused);
    }
}

/// Conceals `view` (or shows it again).
fn set_concealed(surface: &Surface, view: &NshView, concealed: bool) {
    if view.state().concealed == concealed {
        return;
    }
    if concealed {
        drop_focus(surface, view);
    }
    view.state_mut().concealed = concealed;
    view.changed();
}

/// Moves `tail` to the end of `parent`'s children (drawn last), unless it
/// is there already.
fn keep_last(parent: &NshView, tail: &[NshView]) {
    let in_place =
        parent.with_children(|c| c.len() >= tail.len() && c[c.len() - tail.len()..] == *tail);
    if !in_place {
        for v in tail {
            v.insert_before(parent, None);
        }
    }
}

fn reduce_motion(surface: &Surface) -> bool {
    surface.environment.get().reduce_motion
}

fn is_desktop(surface: &Surface) -> bool {
    surface.environment.get().desktop()
}

fn is_rtl(surface: &Surface) -> bool {
    surface.mounter.try_borrow().is_ok_and(|m| m.rtl) || surface.environment.get().rtl
}

/// The surface's safe-area insets.
fn safe_area(surface: &Surface) -> EdgeInsets {
    let safe = surface.environment.get().safe_area;
    EdgeInsets {
        top: safe.top,
        right: safe.right,
        bottom: safe.bottom,
        left: safe.left,
    }
}

/// Reports root `id`'s size and insets when they changed.
fn report(
    surface: &Surface,
    id: NodeId,
    last: &mut Reported,
    size: Size<Points>,
    insets: EdgeInsets,
) {
    let Some(insets_changed) = last.update(size, insets) else {
        return;
    };
    surface.control(|c| c.set_root_size(id, size, insets));
    if insets_changed {
        surface.event(id, EventKind::Insets, insets_payload(insets));
    }
}

/// Escape, Alt+Left and the Browser Back key go back (no other modifier
/// held), and Command+[ on macOS.
fn is_back_key(vk: u16, m: Modifiers) -> bool {
    let others = m.shift || m.ctrl || m.meta;
    match vk {
        VK_ESCAPE | VK_BROWSER_BACK => !others && !m.alt,
        VK_LEFT => m.alt && !others,
        VK_OEM_4 => cfg!(target_os = "macos") && m.meta && !m.shift && !m.ctrl && !m.alt,
        _ => false,
    }
}

/// A layer that holds the subtree of a screen or modal while it leaves
/// (see the module doc): `size` covers the stack or the window, the
/// subtree sits in it at its own frame, and nothing in it takes the
/// pointer.
fn departing_layer(view: &NshView, size: (f32, f32)) -> NshView {
    let layer = layer_view();
    set_frame(&layer, rect(0.0, 0.0, size.0, size.1));
    layer.state_mut().props.pointer_events = nsh_core::PointerEvents::None;
    view.insert_before(&layer, None);
    layer
}

/// The dimming of the screen under a pushed one: a plain fill.
struct Fill {
    color: Cell<Color>,
}

impl Fill {
    fn set_color(&self, color: Color, owner: &NshView) {
        if self.color.replace(color) != color {
            owner.changed();
        }
    }
}

impl Hosted for Fill {
    fn draw(&self, cx: &mut DrawCx<'_>, size: (f32, f32)) {
        let color = self.color.get();
        if color.is_transparent() {
            return;
        }
        cx.fill_rect(rect(0.0, 0.0, size.0, size.1), [0.0; 4], color);
    }

    // The pointer goes on to the screens, as over a plain view.
    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        false
    }
}

/// A screen's backdrop: the window's color in the appearance drawn.
struct Backdrop;

impl Hosted for Backdrop {
    fn draw(&self, cx: &mut DrawCx<'_>, size: (f32, f32)) {
        cx.fill_rect(
            rect(0.0, 0.0, size.0, size.1),
            [0.0; 4],
            window_color(cx.dark),
        );
    }

    // The pointer goes on to the screen, as over a plain view.
    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        false
    }
}

/// One screen.
struct ScreenNav {
    view: NshView,
    config: ScreenConfig,
    /// Its opaque background, under the app's content (its first child),
    /// hosting a [`Backdrop`].
    backdrop: NshView,
    backdrop_item: Rc<dyn Hosted>,
    /// The header items the app inserted (only the `header` one shows).
    items: Vec<NshView>,
    /// Optional custom WGSL transition shader (`MountItem::NavShader`).
    shader: Option<NavShader>,
    /// The size and insets last reported.
    reported: Reported,
}

impl ScreenNav {
    fn new(view: &NshView) -> Self {
        let backdrop = layer_view();
        let first = view.with_children(|c| c.first().cloned());
        backdrop.insert_before(view, first.as_ref());
        ScreenNav {
            view: view.clone(),
            config: ScreenConfig::default(),
            backdrop,
            backdrop_item: Rc::new(Backdrop),
            items: Vec::new(),
            shader: None,
            reported: Reported::default(),
        }
    }

    /// Reports the screen's size (its stack's) and insets: the window's
    /// safe area, but the top's when its `header` covers it.
    fn report(&mut self, surface: &Surface, stack: &NshView) {
        let f = stack.state().frame;
        let mut insets = safe_area(surface);
        if self.config.header_view.is_some() {
            insets.top = Points::ZERO;
        }
        let id = self.view.id();
        let size = f.size;
        report(surface, id, &mut self.reported, size, insets);
    }

    /// Places the background, and shows the `header` item (where the core
    /// put it) and only that one.
    fn layout(&mut self, surface: &Surface) {
        let (w, h) = {
            let f = self.view.state().frame;
            (f.size.width.0, f.size.height.0)
        };
        // `contentBackground={false}`: none, so what is under the stack shows through.
        let (w, h) = if self.config.content_background {
            (w, h)
        } else {
            (0.0, 0.0)
        };
        set_frame(&self.backdrop, rect(0.0, 0.0, w, h));
        self.backdrop
            .set_native(&self.backdrop_item, rect(0.0, 0.0, w, h));
        for item in &self.items {
            let shown = Some(item.id()) == self.config.header_view;
            set_concealed(surface, item, !shown);
        }
    }

    /// Keeps the `header` over the app's content (which the app may insert
    /// after it), and the background under it.
    fn raise_header(&self) {
        let first = self.view.with_children(|c| c.first().cloned());
        if first.as_ref() != Some(&self.backdrop) {
            self.backdrop.insert_before(&self.view, first.as_ref());
        }
        let header = self
            .items
            .iter()
            .find(|v| Some(v.id()) == self.config.header_view);
        if let Some(header) = header {
            keep_last(&self.view, std::slice::from_ref(header));
        }
    }
}

/// One stack.
struct StackNav {
    view: NshView,
    /// Its screens as shown, and those the user popped.
    screens: Stack,
}

/// One modal (kept while its node lives: the app may show it again).
#[derive(Default)]
struct ModalNav {
    config: ModalConfig,
    /// Its view while it is presented.
    view: Option<NshView>,
    /// The user closed it natively (`closeOnEscape`) and it was reported:
    /// the app's removal only forgets it.
    closed: bool,
    /// Optional custom WGSL transition shader (`MountItem::NavShader`).
    shader: Option<NavShader>,
    reported: Reported,
    /// The field or key-focused view that had focus when it was presented:
    /// restored when the modal closes.
    restore: Option<SavedFocus>,
}

impl ModalNav {
    /// The window it shows in: one of the app's own (its root node), else
    /// the main window ([`ROOT_ID`]).
    fn window(&self) -> NodeId {
        self.config.window
    }
}

/// The view modals of window `window` show in: the root of that window of
/// the app's own, else the surface's root.
fn host(surface: &Surface, window: NodeId) -> NshView {
    if window != ROOT_ID
        && let Some(root) = crate::window::root_view(surface, window)
    {
        return root;
    }
    surface.root.clone()
}

/// The height of the view `view` shows in (its parent, else the surface's
/// root): where a modal slides in from and out to.
fn host_height(surface: &Surface, view: &NshView) -> f32 {
    view.parent_view()
        .unwrap_or_else(|| surface.root.clone())
        .state()
        .frame
        .size
        .height
        .0
}

/// The screen under the moving one darkening (a fill it hosts while the
/// transition runs).
struct Dim {
    view: NshView,
    fill: Rc<Fill>,
    item: Rc<dyn Hosted>,
}

impl Dim {
    fn new(view: &NshView) -> Dim {
        let fill = Rc::new(Fill {
            color: Cell::new(Color::TRANSPARENT),
        });
        let item: Rc<dyn Hosted> = fill.clone();
        let f = view.state().frame;
        view.set_native(&item, rect(0.0, 0.0, f.size.width.0, f.size.height.0));
        Dim {
            view: view.clone(),
            fill,
            item,
        }
    }

    /// Dims at `amount` (0 to 1).
    fn set(&self, amount: f32) {
        self.fill
            .set_color(with_alpha(Color::BLACK, dim(amount)), &self.view);
    }

    fn remove(&self) {
        self.view.remove_native(&self.item);
    }
}

/// What leaves the screen during a pop.
enum Leaving {
    /// The screen itself (popped by the user).
    View(NshView),
    /// A layer view (on top of the stack) holding a screen the app
    /// removed, with its views as they last showed.
    Departed(NshView),
}

/// Active custom WGSL transition overlay mounted above a stack or modal host.
struct ShaderOverlay {
    layer: NshView,
    overlay: Rc<crate::shader::NavOverlay>,
}

impl ShaderOverlay {
    fn mount(parent: &NshView, size: (f32, f32), overlay: Rc<crate::shader::NavOverlay>) -> Self {
        let layer = layer_view();
        set_frame(&layer, rect(0.0, 0.0, size.0, size.1));
        layer.state_mut().props.pointer_events = nsh_core::PointerEvents::None;
        let hosted: Rc<dyn Hosted> = overlay.clone();
        layer.set_native(&hosted, rect(0.0, 0.0, size.0, size.1));
        layer.insert_before(parent, None);
        Self { layer, overlay }
    }

    fn step(&self) {
        if self.overlay.step(std::time::Instant::now()) {
            self.layer.changed();
        }
    }

    fn remove(self) {
        self.layer.unparent();
    }
}

enum Motion {
    Push {
        stack: NshView,
        entering: NshView,
        below: Option<NshView>,
        dim: Option<Dim>,
        shader: Option<ShaderOverlay>,
        fade: bool,
    },
    Pop {
        stack: NshView,
        leaving: Leaving,
        below: Option<NshView>,
        dim: Option<Dim>,
        shader: Option<ShaderOverlay>,
        fade: bool,
        /// The screen the user popped: concealed and reported at the end.
        popped: Option<NodeId>,
    },
    ModalIn {
        view: NshView,
        shader: Option<ShaderOverlay>,
        fade: bool,
    },
    ModalOut {
        /// The modal to report `onDismiss` for at the end (`None`: it was
        /// reported when the user closed it).
        dismiss: Option<NodeId>,
        /// A layer view on top of the root, covering it, holding the
        /// modal with its views as they last showed.
        layer: NshView,
        /// The modal (in the layer, unless the app presented it again).
        view: NshView,
        /// The modal's top edge (it slides down from there).
        top: f32,
        shader: Option<ShaderOverlay>,
        fade: bool,
    },
}

impl Motion {
    fn stack(&self) -> Option<&NshView> {
        match self {
            Motion::Push { stack, .. } | Motion::Pop { stack, .. } => Some(stack),
            _ => None,
        }
    }
}

/// The navigation state of a surface.
#[derive(Default)]
pub(crate) struct Nav {
    stacks: FxHashMap<NodeId, StackNav>,
    screens: FxHashMap<NodeId, ScreenNav>,
    modals: FxHashMap<NodeId, ModalNav>,
    /// Presented modals, oldest first.
    order: Vec<NodeId>,
    /// Stacks whose screens changed in this batch.
    dirty: Vec<NodeId>,
    /// Modals presented in this batch.
    presenting: Vec<NodeId>,
    transitions: Transitions<Motion>,
    ticking: bool,
    /// Top screens and presented modals this batch started tearing down:
    /// their descendants stay attached until the end of the batch, so they
    /// can leave as they showed (see the module doc).
    keeping: Vec<NshView>,
    /// Views whose detaching was deferred: (view, its parent then, the
    /// kept screen or modal it is in).
    deferred: Vec<(NshView, NshView, NshView)>,
    /// The roots of the windows of the app's own (`crate::window`): their
    /// stacks and modals go back in their window, not the main one.
    windows: Vec<NshView>,
}

impl Nav {
    /// Forgets the app's views (it stopped; the surface drops its frame
    /// callbacks too).
    pub(crate) fn reset(&mut self) {
        *self = Nav::default();
    }

    fn screen(&mut self, view: &NshView) -> &mut ScreenNav {
        self.screens
            .entry(view.id())
            .or_insert_with(|| ScreenNav::new(view))
    }

    /// Takes kept screen or modal `id` (see [`Nav::keeping`]).
    fn take_kept(&mut self, id: NodeId) -> Option<NshView> {
        let i = self.keeping.iter().position(|v| v.id() == id)?;
        Some(self.keeping.swap_remove(i))
    }

    /// True when `view` is in the layer of a screen or modal leaving.
    fn in_departing(&self, view: &NshView) -> bool {
        self.transitions.iter().any(|motion| match motion {
            Motion::Pop {
                leaving: Leaving::Departed(layer),
                ..
            }
            | Motion::ModalOut { layer, .. } => is_ancestor(layer, view),
            _ => false,
        })
    }

    /// Whether the mounter's detaching of `view` waits (see
    /// [`defer_detach`]).
    fn defers(&mut self, view: &NshView) -> bool {
        let Some(parent) = view.parent_view() else {
            return false;
        };
        if self.in_departing(&parent) {
            return true;
        }
        let kept = self
            .keeping
            .iter()
            .find(|k| *k != view && is_ancestor(k, &parent))
            .cloned();
        match kept {
            Some(kept) => {
                self.deferred.push((view.clone(), parent, kept));
                true
            }
            None => false,
        }
    }

    /// The deferred views to detach after all: those whose screen or modal
    /// stayed (still shown where it was, not leaving) and that are still
    /// where they were. The screens and modals that stayed are no longer
    /// kept.
    fn stayed(&mut self) -> Vec<NshView> {
        let gone = |nav: &Nav, k: &NshView| !k.attached() || nav.in_departing(k);
        let stayed: Vec<NshView> = self
            .keeping
            .iter()
            .filter(|k| !gone(self, k))
            .cloned()
            .collect();
        self.keeping.retain(|k| !stayed.contains(k));
        let mut detach = Vec::new();
        self.deferred.retain(|(view, parent, kept)| {
            if !stayed.contains(kept) {
                return true;
            }
            if view.parent_view().as_ref() == Some(parent) {
                detach.push(view.clone());
            }
            false
        });
        detach
    }

    /// Ends the transitions `which` selects at once.
    fn finish(&mut self, surface: &Surface, which: impl Fn(&Motion) -> bool) {
        for motion in self.transitions.take(which) {
            self.end(surface, motion);
        }
    }

    /// Puts the views of `motion` where they are at eased progress `e`.
    fn apply(surface: &Surface, motion: &Motion, e: f32) {
        let dir = if is_rtl(surface) { -1.0 } else { 1.0 };
        match motion {
            Motion::Push {
                stack,
                entering,
                below,
                dim,
                shader,
                fade,
            } => {
                if let Some(shader) = shader {
                    shader.step();
                    return;
                }
                let (x, below_x) = push_offsets(stack.state().frame.size.width, e);
                if *fade {
                    set_fade(entering, e);
                } else {
                    set_shift(entering, (x.0 * dir, 0.0));
                    if let Some(below) = below {
                        set_shift(below, (below_x.0 * dir, 0.0));
                    }
                }
                if let Some(dim) = dim {
                    dim.set(e);
                }
            }
            Motion::Pop {
                stack,
                leaving,
                below,
                dim,
                shader,
                fade,
                ..
            } => {
                if let Some(shader) = shader {
                    shader.step();
                    return;
                }
                let (x, below_x) = pop_offsets(stack.state().frame.size.width, e);
                let v = match leaving {
                    Leaving::View(v) | Leaving::Departed(v) => v,
                };
                if *fade {
                    set_fade(v, 1.0 - e);
                } else {
                    set_shift(v, (x.0 * dir, 0.0));
                    if let Some(below) = below {
                        set_shift(below, (below_x.0 * dir, 0.0));
                    }
                }
                if let Some(dim) = dim {
                    dim.set(1.0 - e);
                }
            }
            Motion::ModalIn { view, shader, fade } => {
                if let Some(shader) = shader {
                    shader.step();
                    return;
                }
                if *fade {
                    set_fade(view, e);
                } else {
                    // From below the window's bottom edge.
                    let h = host_height(surface, view);
                    let y = view.state().frame.origin.y.0;
                    set_shift(view, (0.0, modal_in_offset(Points(h - y), e).0));
                }
            }
            Motion::ModalOut {
                layer,
                top,
                shader,
                fade,
                ..
            } => {
                if let Some(shader) = shader {
                    shader.step();
                    return;
                }
                if *fade {
                    set_fade(layer, 1.0 - e);
                } else {
                    let h = host_height(surface, layer);
                    set_shift(layer, (0.0, modal_out_offset(Points(h - top), e).0));
                }
            }
        }
    }

    fn end(&mut self, surface: &Surface, motion: Motion) {
        Self::apply(surface, &motion, 1.0);
        page_event(surface, &motion, EventKind::TransitionEnd);
        match motion {
            Motion::Push {
                stack, dim, shader, ..
            } => {
                if let Some(shader) = shader {
                    shader.remove();
                }
                if let Some(dim) = dim {
                    dim.remove();
                }
                self.settle(surface, stack.id());
            }
            Motion::Pop {
                stack,
                leaving,
                dim,
                shader,
                popped,
                ..
            } => {
                if let Some(shader) = shader {
                    shader.remove();
                }
                if let Some(dim) = dim {
                    dim.remove();
                }
                match leaving {
                    Leaving::View(v) => {
                        set_concealed(surface, &v, true);
                        set_shift(&v, (0.0, 0.0));
                        set_fade(&v, 1.0);
                    }
                    Leaving::Departed(layer) => layer.unparent(),
                }
                self.settle(surface, stack.id());
                if let Some(id) = popped {
                    surface.event(id, EventKind::Dismiss, EventPayload::None);
                }
            }
            Motion::ModalIn { view, shader, .. } => {
                if let Some(shader) = shader {
                    shader.remove();
                }
                set_shift(&view, (0.0, 0.0));
                set_fade(&view, 1.0);
                surface.event(view.id(), EventKind::Show, EventPayload::None);
            }
            Motion::ModalOut {
                dismiss,
                layer,
                shader,
                ..
            } => {
                if let Some(shader) = shader {
                    shader.remove();
                }
                layer.unparent();
                if let Some(id) = dismiss {
                    surface.event(id, EventKind::Dismiss, EventPayload::None);
                }
            }
        }
    }

    /// Shows only the top screen of `stack`, where it belongs.
    fn settle(&mut self, surface: &Surface, stack: NodeId) {
        let Some(st) = self.stacks.get(&stack) else {
            return;
        };
        let top = st.screens.top();
        for view in st.view.child_views() {
            if view.kind() != ViewKind::Screen {
                continue;
            }
            set_concealed(surface, &view, Some(view.id()) != top);
            set_shift(&view, (0.0, 0.0));
            set_fade(&view, 1.0);
        }
    }

    fn start(&mut self, surface: &Rc<Surface>, duration: Duration, motion: Motion) {
        page_event(surface, &motion, EventKind::TransitionStart);
        Self::apply(surface, &motion, 0.0);
        self.transitions.push(duration, motion);
        if self.ticking {
            return;
        }
        self.ticking = true;
        surface.on_frame(|surface, now| {
            let Ok(mut nav) = surface.nav.try_borrow_mut() else {
                return Next::At(now);
            };
            nav.tick(surface, now);
            match nav.transitions.deadline(now) {
                Some(at) => Next::At(at),
                None => {
                    nav.ticking = false;
                    Next::Done
                }
            }
        });
    }

    fn tick(&mut self, surface: &Surface, now: f64) {
        for tick in self.transitions.tick(now) {
            match tick {
                Tick::Ended(motion) => self.end(surface, motion),
                Tick::At(i, e) => Self::apply(surface, &self.transitions[i], e),
            }
        }
    }

    /// Shows the app's screens of `stack` after a batch changed them.
    fn reconcile(&mut self, surface: &Rc<Surface>, stack_id: NodeId) {
        self.finish(surface, |m| m.stack().is_some_and(|s| s.id() == stack_id));
        let Some(st) = self.stacks.get_mut(&stack_id) else {
            return;
        };
        let stack = st.view.clone();
        let children: Vec<NshView> = stack
            .child_views()
            .into_iter()
            .filter(|v| v.kind() == ViewKind::Screen)
            .collect();
        let find = |id: NodeId| children.iter().find(|c| c.id() == id).cloned();
        let ids: Vec<NodeId> = children.iter().map(NshView::id).collect();
        let prev = st.screens.reconcile(&ids);
        let desired = st.screens.shown().to_vec();
        let (old, new) = (prev.last().copied(), desired.last().copied());
        let frame = stack.state().frame;
        // The top screen the app removed, with its views as they showed.
        let departed = match old {
            Some(old) if Some(old) != new && find(old).is_none() => self.take_kept(old),
            _ => None,
        };
        let leaving_animation = old
            .and_then(|id| self.screens.get(&id))
            .map(|s| s.config.animation);
        let leaving_shader = old
            .and_then(|id| self.screens.get(&id))
            .and_then(|s| s.shader.clone());
        for id in &prev {
            if find(*id).is_none() {
                self.screens.remove(id);
            }
        }
        for &id in &desired {
            let Some(view) = find(id) else { continue };
            let s = self.screen(&view);
            // Every time (it only reports changes): the stack may have been
            // sized before its screens were known to it.
            s.report(surface, &stack);
        }
        if children.is_empty() && stack.parent_view().is_none() {
            // The stack is gone.
            self.stacks.remove(&stack_id);
            return;
        }
        self.settle(surface, stack_id);
        let (Some(old), Some(new)) = (old, new) else {
            return;
        };
        if old == new || frame.size.width.0 <= 0.0 {
            return;
        }
        let pushing = !prev.contains(&new);
        let animation = if pushing {
            self.screens.get(&new).map(|s| s.config.animation)
        } else {
            leaving_animation
        };
        let custom_shader = if reduce_motion(surface) {
            None
        } else if pushing {
            self.screens.get(&new).and_then(|s| s.shader.clone())
        } else {
            leaving_shader
        };
        let below = if pushing { find(old) } else { find(new) };
        if let Some(nav_shader) = custom_shader {
            let upper = if pushing {
                find(new)
            } else {
                find(old).or_else(|| departed.clone())
            };
            if let Some(overlay) = crate::shader::NavOverlay::new(
                surface,
                below.as_ref(),
                upper.as_ref(),
                None,
                frame.size,
                &nav_shader,
                !pushing,
            ) {
                let overlay = ShaderOverlay::mount(
                    &stack,
                    (frame.size.width.0, frame.size.height.0),
                    overlay,
                );
                if pushing {
                    let Some(entering) = find(new) else { return };
                    let motion = Motion::Push {
                        stack,
                        entering,
                        below,
                        dim: None,
                        shader: Some(overlay),
                        fade: true,
                    };
                    self.start(surface, nav_shader.duration, motion);
                } else {
                    let leaving = match find(old) {
                        Some(v) => Leaving::View(v),
                        None => {
                            let Some(view) = departed else {
                                overlay.remove();
                                self.settle(surface, stack_id);
                                return;
                            };
                            let layer =
                                departing_layer(&view, (frame.size.width.0, frame.size.height.0));
                            Leaving::Departed(layer)
                        }
                    };
                    let motion = Motion::Pop {
                        stack,
                        leaving,
                        below,
                        dim: None,
                        shader: Some(overlay),
                        fade: true,
                        popped: None,
                    };
                    self.start(surface, nav_shader.duration, motion);
                }
                return;
            }
        }
        let Some((duration, fade)) = screen_motion(
            animation.unwrap_or_default(),
            is_desktop(surface),
            reduce_motion(surface),
        ) else {
            // At once: the page still hears it came or went.
            let page = if pushing { find(new) } else { find(old) };
            if let Some(page) = page {
                page_events_at_once(surface, &page, !pushing);
            }
            return;
        };
        if let Some(b) = &below {
            set_concealed(surface, b, false);
        }
        let dim = below.as_ref().filter(|_| !fade).map(Dim::new);
        if pushing {
            let Some(entering) = find(new) else { return };
            let motion = Motion::Push {
                stack,
                entering,
                below,
                dim,
                shader: None,
                fade,
            };
            self.start(surface, duration, motion);
        } else {
            let leaving = match find(old) {
                Some(v) => {
                    set_concealed(surface, &v, false);
                    Leaving::View(v)
                }
                None => {
                    let Some(view) = departed else {
                        if let Some(dim) = dim {
                            dim.remove();
                        }
                        self.settle(surface, stack_id);
                        return;
                    };
                    let layer = departing_layer(&view, (frame.size.width.0, frame.size.height.0));
                    layer.insert_before(&stack, None);
                    Leaving::Departed(layer)
                }
            };
            let motion = Motion::Pop {
                stack,
                leaving,
                below,
                dim,
                shader: None,
                fade,
                popped: None,
            };
            self.start(surface, duration, motion);
        }
    }

    /// The user goes back in `stack`: tells the top screen when the app
    /// listens (`onBackPress`), then pops it natively unless it prevents it
    /// (`popOnBack` false), and tells the app once it is gone.
    fn back(&mut self, surface: &Rc<Surface>, stack_id: NodeId) {
        self.finish(surface, |m| m.stack().is_some_and(|s| s.id() == stack_id));
        let Some(st) = self.stacks.get_mut(&stack_id) else {
            return;
        };
        let Some(top) = st.screens.top() else { return };
        if let Some(s) = self.screens.get(&top) {
            if s.view.state().events.contains(EventKind::BackRequest) {
                surface.event(top, EventKind::BackRequest, EventPayload::None);
            }
            if s.config.prevent_back {
                return;
            }
        }
        if st.screens.pop().is_none() {
            return;
        }
        let stack = st.view.clone();
        let children = stack.child_views();
        let find = |id: NodeId| children.iter().find(|c| c.id() == id).cloned();
        let below = st.screens.top().and_then(find);
        let animation = self.screens.get(&top).map(|s| s.config.animation);
        let custom_shader = if reduce_motion(surface) {
            None
        } else {
            self.screens.get(&top).and_then(|s| s.shader.clone())
        };
        if let (Some(nav_shader), Some(leaving)) = (custom_shader, find(top)) {
            let f = stack.state().frame;
            if let Some(overlay) = crate::shader::NavOverlay::new(
                surface,
                below.as_ref(),
                Some(&leaving),
                None,
                f.size,
                &nav_shader,
                true,
            ) {
                let overlay =
                    ShaderOverlay::mount(&stack, (f.size.width.0, f.size.height.0), overlay);
                let motion = Motion::Pop {
                    stack,
                    leaving: Leaving::View(leaving),
                    below,
                    dim: None,
                    shader: Some(overlay),
                    fade: true,
                    popped: Some(top),
                };
                self.start(surface, nav_shader.duration, motion);
                return;
            }
        }
        match (
            screen_motion(
                animation.unwrap_or_default(),
                is_desktop(surface),
                reduce_motion(surface),
            ),
            find(top),
        ) {
            (Some((duration, fade)), Some(leaving)) => {
                if let Some(b) = &below {
                    set_concealed(surface, b, false);
                }
                let dim = below.as_ref().filter(|_| !fade).map(Dim::new);
                let motion = Motion::Pop {
                    stack,
                    leaving: Leaving::View(leaving),
                    below,
                    dim,
                    shader: None,
                    fade,
                    popped: Some(top),
                };
                self.start(surface, duration, motion);
            }
            (_, leaving) => {
                // At once: the page still hears it went.
                if let Some(leaving) = &leaving {
                    page_events_at_once(surface, leaving, true);
                }
                self.settle(surface, stack_id);
                surface.event(top, EventKind::Dismiss, EventPayload::None);
            }
        }
    }

    /// The stack going back acts on: the innermost shown one that can pop
    /// or asks first, inside `within` (the newest modal) when given.
    fn back_stack(&self, within: Option<&NshView>) -> Option<NodeId> {
        let wants = |st: &StackNav| {
            // The main window's: none in a window of the app's own.
            within.map_or_else(
                || !self.windows.iter().any(|w| is_ancestor(w, &st.view)),
                |w| is_ancestor(w, &st.view),
            ) && st.screens.takes_back(|top| {
                self.screens
                    .get(&top)
                    .is_some_and(|s| s.config.prevent_back)
            }) && is_shown(&st.view)
                && nsh_core::navigation::shown_in_layout(
                    std::iter::successors(Some(st.view.clone()), NshView::parent_view)
                        .filter(|v| v.parent_view().is_some())
                        .map(|v| v.state().frame),
                )
        };
        let candidates: Vec<&StackNav> = self.stacks.values().filter(|s| wants(s)).collect();
        innermost(&candidates, |c, o| is_ancestor(&c.view, &o.view)).map(|c| c.view.id())
    }

    /// Takes modal `id` away natively (it leaves as it last showed, its
    /// views kept), then reports `onDismiss` unless `reported` already.
    fn close_modal(&mut self, surface: &Rc<Surface>, id: NodeId, reported: bool) {
        self.finish(
            surface,
            |m| matches!(m, Motion::ModalIn { view, .. } if view.id() == id),
        );
        self.order.retain(|&m| m != id);
        // Its descendants were kept for this; once it is in its departing
        // layer, they stay with it.
        self.take_kept(id);
        let Some(m) = self.modals.get_mut(&id) else {
            return;
        };
        let Some(view) = m.view.take() else { return };
        let restore = m.restore.take();
        let window = m.window();
        let custom_shader = if reduce_motion(surface) {
            None
        } else {
            m.shader.clone()
        };
        let motion = modal_motion(m.config.animation, reduce_motion(surface));
        let frame = view.state().frame;
        let shown = frame.size.width.0 > 0.0 && is_shown(&view);
        let leaves = motion.filter(|_| shown);
        // It leaves in the window it showed in.
        let parent = view.parent_view().unwrap_or_else(|| surface.root.clone());
        drop_focus(surface, &view);
        view.unparent();
        set_shift(&view, (0.0, 0.0));
        set_fade(&view, 1.0);
        let scope = self.focus_scope(surface, window);
        restore_focus(surface, restore, Some(&scope));
        if shown && let Some(nav_shader) = custom_shader {
            let f = parent.state().frame;
            if let Some(overlay) = crate::shader::NavOverlay::new(
                surface,
                Some(&parent),
                Some(&view),
                None,
                f.size,
                &nav_shader,
                true,
            ) {
                let shader =
                    ShaderOverlay::mount(&parent, (f.size.width.0, f.size.height.0), overlay);
                let layer = departing_layer(&view, (f.size.width.0, f.size.height.0));
                let motion = Motion::ModalOut {
                    dismiss: (!reported).then_some(id),
                    view,
                    layer,
                    top: frame.origin.y.0,
                    shader: Some(shader),
                    fade: true,
                };
                self.start(surface, nav_shader.duration, motion);
                return;
            }
        }
        match leaves {
            Some((duration, fade)) => {
                let f = parent.state().frame;
                let layer = departing_layer(&view, (f.size.width.0, f.size.height.0));
                layer.insert_before(&parent, None);
                let motion = Motion::ModalOut {
                    dismiss: (!reported).then_some(id),
                    view,
                    layer,
                    top: frame.origin.y.0,
                    shader: None,
                    fade,
                };
                self.start(surface, duration, motion);
            }
            None => {
                if !reported {
                    surface.event(id, EventKind::Dismiss, EventPayload::None);
                }
            }
        }
    }

    /// Animates presented modal `id` in, then reports `onShow`.
    fn show_modal(&mut self, surface: &Rc<Surface>, id: NodeId) {
        let Some(m) = self.modals.get(&id) else {
            return;
        };
        let Some(view) = m.view.clone() else { return };
        let custom_shader = if reduce_motion(surface) {
            None
        } else {
            m.shader.clone()
        };
        // `present` hid it: a fade starts it transparent again, a slide
        // moves it in as it is, without an animation it shows at once.
        set_fade(&view, 1.0);
        if let Some(nav_shader) = custom_shader {
            let parent = view.parent_view().unwrap_or_else(|| surface.root.clone());
            let f = parent.state().frame;
            if let Some(overlay) = crate::shader::NavOverlay::new(
                surface,
                Some(&parent),
                Some(&view),
                Some(&view),
                f.size,
                &nav_shader,
                false,
            ) {
                let shader =
                    ShaderOverlay::mount(&parent, (f.size.width.0, f.size.height.0), overlay);
                self.start(
                    surface,
                    nav_shader.duration,
                    Motion::ModalIn {
                        view,
                        shader: Some(shader),
                        fade: true,
                    },
                );
                return;
            }
        }
        match modal_motion(m.config.animation, reduce_motion(surface)) {
            Some((duration, fade)) => {
                self.start(
                    surface,
                    duration,
                    Motion::ModalIn {
                        view,
                        shader: None,
                        fade,
                    },
                );
            }
            None => surface.event(id, EventKind::Show, EventPayload::None),
        }
    }

    /// The user asks modal `id` to close (going back): it hears
    /// `onRequestClose` (reason `"cancel"`). With `closeOnEscape` it also
    /// leaves natively and hears `onDismiss` right after, as on iOS (the
    /// runtime keeps the handler of a modal the app removed in between).
    fn request_close(&mut self, surface: &Rc<Surface>, id: NodeId) {
        let reason = EventPayload::Map(vec![("reason", PayloadValue::Str("cancel".into()))]);
        surface.event(id, EventKind::RequestClose, reason);
        if let Some(m) = self.modals.get_mut(&id)
            && m.config.close_on_escape
            && m.view.is_some()
        {
            m.closed = true;
            surface.event(id, EventKind::Dismiss, EventPayload::None);
            self.close_modal(surface, id, true);
        }
    }

    /// Going back: a stack inside the newest modal pops, else the modal
    /// asks to close; without a modal the app's `onBackPress` hears it
    /// first when it listens (it sends `Command::Back` when no listener
    /// takes it), else the innermost stack pops. Whether something took it.
    fn go_back(&mut self, surface: &Rc<Surface>) -> bool {
        self.go_back_to(
            surface,
            surface.root.state().events.contains(EventKind::BackPress),
        )
    }

    /// Goes back to what [`Nav::back_target`] names, in the window whose
    /// input is handled now.
    fn go_back_to(&mut self, surface: &Rc<Surface>, back_press: bool) -> bool {
        let target = match crate::window::entered(surface) {
            Some(window) => self.back_target_in(surface, Some(window), false),
            None => self.back_target(surface, back_press),
        };
        match target {
            Some(Back::Stack(stack)) => self.back(surface, stack),
            Some(Back::Modal(id)) => self.request_close(surface, id),
            Some(Back::App) => surface.event(ROOT_ID, EventKind::BackPress, EventPayload::None),
            None => return false,
        }
        true
    }

    /// The newest modal presented in window `window`.
    fn newest_modal(&self, window: NodeId) -> Option<NodeId> {
        self.order
            .iter()
            .rev()
            .find(|id| self.modals.get(id).is_some_and(|m| m.window() == window))
            .copied()
    }

    /// Where the keyboard focus may go in window `window`: its newest
    /// modal, else the whole window.
    fn focus_scope(&self, surface: &Surface, window: NodeId) -> NshView {
        self.newest_modal(window)
            .and_then(|id| self.modals.get(&id))
            .and_then(|m| m.view.clone())
            .unwrap_or_else(|| host(surface, window))
    }

    /// What going back acts on in the main window (`back_press`: the app
    /// listens to `onBackPress`, and hears it before the stacks).
    fn back_target(&self, surface: &Surface, back_press: bool) -> Option<Back> {
        self.back_target_in(surface, None, back_press)
    }

    /// What going back acts on in window `window` of the app's own (none:
    /// the main window): its newest modal, else its innermost stack.
    fn back_target_in(
        &self,
        surface: &Surface,
        window: Option<NodeId>,
        back_press: bool,
    ) -> Option<Back> {
        let root = window.and_then(|id| {
            self.windows
                .iter()
                .find(|w| w.id() == id)
                .cloned()
                .or_else(|| crate::window::root_view(surface, id))
        });
        back_target(
            self.newest_modal(window.unwrap_or(ROOT_ID)),
            back_press && window.is_none(),
            |modal| match modal.and_then(|id| self.modals.get(&id)?.view.clone()) {
                Some(view) => self.back_stack(Some(&view)),
                None if window.is_some() => root.as_ref().and_then(|r| self.back_stack(Some(r))),
                None => self.back_stack(None),
            },
        )
    }

    /// Keeps the presented modals (and those leaving) over the app's
    /// views, each sheet right above its scrim.
    fn raise_modals(&self, surface: &Surface) {
        // Per window: the surface's root and the roots of the app's own.
        let mut tails: Vec<(NshView, Vec<NshView>)> = vec![(surface.root.clone(), Vec::new())];
        let mut add = |view: &NshView| {
            let parent = view.parent_view().unwrap_or_else(|| surface.root.clone());
            match tails.iter_mut().find(|(p, _)| *p == parent) {
                Some((_, tail)) => tail.push(view.clone()),
                None => tails.push((parent, vec![view.clone()])),
            }
        };
        for m in self.order.iter().filter_map(|id| self.modals.get(id)) {
            if let Some(view) = &m.view {
                add(view);
            }
        }
        for motion in self.transitions.iter() {
            match motion {
                Motion::ModalOut { layer, shader, .. } => {
                    if let Some(shader) = shader {
                        add(&shader.layer);
                    } else {
                        add(layer);
                    }
                }
                Motion::ModalIn {
                    shader: Some(shader),
                    ..
                } => add(&shader.layer),
                _ => {}
            }
        }
        for (parent, tail) in tails {
            keep_last(&parent, &tail);
        }
    }

    /// Sizes modal `id` to the surface and reports it (with the surface's
    /// safe area).
    fn size_modal(&mut self, surface: &Surface, id: NodeId) {
        let presenting = self.presenting.contains(&id);
        let Some(m) = self.modals.get_mut(&id) else {
            return;
        };
        let Some(view) = &m.view else { return };
        // The window it shows in: the main one has the surface's safe area.
        let window = m.window();
        let host = host(surface, window);
        let f = host.state().frame;
        let frame = rect(0.0, 0.0, f.size.width.0, f.size.height.0);
        set_frame(view, frame);
        let size = frame.size;
        let insets = if host.id() == ROOT_ID {
            safe_area(surface)
        } else {
            EdgeInsets::default()
        };
        // Reported once its batch is applied ([`end_batch`]): a window
        // of the app's own (`Window.open`) is presented first and only
        // claimed by the batch's commands, and must not be laid out at the
        // surface's size in between.
        if presenting {
            return;
        }
        report(surface, id, &mut m.reported, size, insets);
    }

    /// Keeps the views of `view` (a top screen or a presented modal)
    /// until the end of the batch, unless it would leave without a
    /// transition anyway.
    fn keep(&mut self, view: &NshView, animated: bool) {
        if animated && !self.keeping.contains(view) {
            self.keeping.push(view.clone());
        }
    }
}

/// `Command::Back`: goes back as without the app's listeners, once the
/// batch being applied is in.
pub(crate) fn default_back(surface: &Rc<Surface>) {
    let key = surface.key();
    crate::rt::invoke(move || {
        if let Some(surface) = Surface::by_key(key)
            && let Ok(mut nav) = surface.nav.try_borrow_mut()
        {
            nav.go_back_to(&surface, false);
        }
    });
}

/// Goes back (the newest modal, the innermost stack or the app's
/// `onBackPress`): whether something took it.
pub(crate) fn go_back(surface: &Rc<Surface>) -> bool {
    match surface.nav.try_borrow_mut() {
        Ok(mut nav) => nav.go_back(surface),
        Err(_) => false,
    }
}

/// A key nothing in the window used: Escape, Alt+Left and the Browser Back
/// key go back. Whether it was taken. Escape in a focused text field only
/// leaves the field (a desktop convention: it never navigates away from
/// what is being typed); Alt+Left and the Back key still go back. A key
/// held down goes back once.
pub(crate) fn key_pressed(surface: &Rc<Surface>, event: &KeyEvent) -> bool {
    if !event.down || event.repeat || !is_back_key(event.vk, event.modifiers) {
        return false;
    }
    if event.vk == VK_ESCAPE
        && let Some(field) = crate::text_input::focused(surface)
    {
        crate::text_input::blur(&field);
        return true;
    }
    go_back(surface)
}

/// A view is about to be removed or deleted: when it is (or is inside) the
/// top screen of a stack or a presented modal, that screen's or modal's
/// views are kept until the end of the batch ([`defer_detach`]), to leave
/// as they showed if the app removes it (later in the batch, in whatever
/// order the app releases its views).
pub(crate) fn removing(surface: &Rc<Surface>, view: &NshView) {
    let Ok(mut nav) = surface.nav.try_borrow_mut() else {
        return;
    };
    if nav.stacks.is_empty() && nav.order.is_empty() {
        return;
    }
    let reduce = reduce_motion(surface);
    let mut child = view.clone();
    loop {
        let parent = child.parent_view();
        let id = child.id();
        match child.kind() {
            ViewKind::Screen => {
                let on_top = parent.as_ref().is_some_and(|p| {
                    nav.stacks
                        .get(&p.id())
                        .is_some_and(|st| st.screens.top() == Some(id))
                });
                if on_top {
                    let desktop = is_desktop(surface);
                    let animated = nav.screens.get(&id).is_none_or(|s| {
                        (!reduce && s.shader.is_some())
                            || screen_motion(s.config.animation, desktop, reduce).is_some()
                    });
                    nav.keep(&child, animated);
                }
            }
            ViewKind::Modal => {
                let presented = nav.modals.get(&id).and_then(|m| {
                    m.view
                        .as_ref()
                        .map(|v| (v == &child, m.config.animation, m.shader.is_some()))
                });
                if let Some((true, animation, has_shader)) = presented {
                    let animated =
                        (!reduce && has_shader) || modal_motion(animation, reduce).is_some();
                    nav.keep(&child, animated);
                }
            }
            _ => {}
        }
        match parent {
            Some(p) => child = p,
            None => break,
        }
    }
}

/// The mounter detaches `view` (removed or deleted): true when that waits,
/// because `view` is inside a top screen or modal the batch started
/// tearing down (it may leave as it showed; [`take_deferred`] hands back
/// the views to detach after all) or inside one leaving (it goes with
/// it).
pub(crate) fn defer_detach(surface: &Surface, view: &NshView) -> bool {
    match surface.nav.try_borrow_mut() {
        Ok(mut nav) => nav.defers(view),
        Err(_) => false,
    }
}

/// The batch is applied, before [`end_batch`]: the views whose detaching
/// waited and that the mounter detaches now (their screen or modal
/// stayed).
pub(crate) fn take_deferred(surface: &Surface) -> Vec<NshView> {
    match surface.nav.try_borrow_mut() {
        Ok(mut nav) => nav.stayed(),
        Err(_) => Vec::new(),
    }
}

/// A screen was pushed (`added`) or popped in `stack`.
pub(crate) fn stack_changed(surface: &Rc<Surface>, stack: &NshView, added: Option<&NshView>) {
    let mut nav = surface.nav.borrow_mut();
    let id = stack.id();
    nav.stacks.entry(id).or_insert_with(|| StackNav {
        view: stack.clone(),
        screens: Stack::default(),
    });
    if let Some(screen) = added.filter(|v| v.kind() == ViewKind::Screen) {
        nav.screen(screen);
        // Until the end of the batch decides which screen shows: a screen
        // pushed under the top one must not flash.
        if nav.stacks[&id]
            .screens
            .top()
            .is_some_and(|top| top != screen.id())
        {
            set_concealed(surface, screen, true);
        }
    }
    if !nav.dirty.contains(&id) {
        nav.dirty.push(id);
    }
}

/// A stack's frame changed.
pub(crate) fn stack_resized(surface: &Rc<Surface>, stack: &NshView) {
    let mut nav = surface.nav.borrow_mut();
    let nav = &mut *nav;
    let Some(st) = nav.stacks.get(&stack.id()) else {
        return;
    };
    for id in st.screens.shown() {
        if let Some(s) = nav.screens.get_mut(id) {
            s.report(surface, stack);
        }
    }
}

/// `ScreenConfig`.
pub(crate) fn screen_config(surface: &Rc<Surface>, view: &NshView, config: &ScreenConfig) {
    let mut nav = surface.nav.borrow_mut();
    let s = nav.screen(view);
    s.config = config.clone();
    s.layout(surface);
    if let Some(stack) = view.parent_view().filter(|p| p.kind() == ViewKind::Stack) {
        s.report(surface, &stack);
    }
}

/// `MountItem::NavShader`: attaches or clears a custom WGSL transition shader
/// on a screen or modal.
pub(crate) fn nav_shader(surface: &Rc<Surface>, view: &NshView, shader: Option<NavShader>) {
    let mut nav = surface.nav.borrow_mut();
    match view.kind() {
        ViewKind::Screen => {
            nav.screen(view).shader = shader;
        }
        ViewKind::Modal => {
            nav.modals.entry(view.id()).or_default().shader = shader;
        }
        _ => {}
    }
}

/// `ModalConfig`.
pub(crate) fn modal_config(surface: &Rc<Surface>, view: &NshView, config: &ModalConfig) {
    let mut nav = surface.nav.borrow_mut();
    let id = view.id();
    let m = nav.modals.entry(id).or_default();
    m.config = config.clone();
    // Presented in a window of the app's own: it shows there (a window's
    // own root leaves for its window when it opens).
    if let Some(view) = &m.view {
        let host = host(surface, config.window);
        if view.parent_view().as_ref() != Some(&host) {
            view.insert_before(&host, None);
        }
    }
    nav.size_modal(surface, id);
}

/// A modal was inserted: present it.
pub(crate) fn present(surface: &Rc<Surface>, view: &NshView) {
    let mut nav = surface.nav.borrow_mut();
    let id = view.id();
    if nav.modals.get(&id).is_some_and(|m| m.view.is_some()) {
        return;
    }
    // Presented again while it leaves: it stops leaving.
    nav.finish(
        surface,
        |m| matches!(m, Motion::ModalOut { view: v, .. } if v == view),
    );
    let m = nav.modals.entry(id).or_default();
    // The field or key-focused view under the modal leaves focus (until the
    // modal closes); one of the modal's own keeps it.
    m.restore = save_and_blur_focus(surface, view);
    m.view = Some(view.clone());
    m.closed = false;
    m.reported = Reported::default();
    // Into the window its options name: they come before its insertion
    // (`ModalConfig` precedes `Insert` in a batch), and a dialog of a
    // `<Window>` shows over that window's content, not in the main one.
    view.insert_before(&host(surface, m.window()), None);
    nav.order.push(id);
    nav.presenting.push(id);
    nav.size_modal(surface, id);
    // Shown at the end of the batch, as the options it brings say (its
    // `ModalConfig` comes after this item); until then it does not show.
    set_fade(view, 0.0);
}

/// Where the keyboard focus may go (Tab): the newest modal, else the whole
/// surface.
pub(crate) fn focus_scope(surface: &Surface) -> NshView {
    let window = crate::window::entered(surface).unwrap_or(ROOT_ID);
    surface.nav.borrow().focus_scope(surface, window)
}

/// Whether the focus scope ([`focus_scope`]) is a modal: Tab then wraps
/// around in it instead of leaving it for the window's other tab stops.
pub(crate) fn focus_in_modal(surface: &Surface) -> bool {
    let window = crate::window::entered(surface).unwrap_or(ROOT_ID);
    let nav = surface.nav.borrow();
    nav.newest_modal(window)
        .and_then(|id| nav.modals.get(&id))
        .is_some_and(|m| m.view.is_some())
}

/// Whether `view` is in the focus scope ([`focus_scope`]): not under the
/// newest modal.
pub(crate) fn in_focus_scope(surface: &Surface, view: &NshView) -> bool {
    is_ancestor(&focus_scope(surface), view)
}

/// Modal `view` is shown in a window of its own (`crate::window`): it
/// leaves the main window's modals and tree, and shows at once (no
/// presenting fade).
pub(crate) fn release(surface: &Rc<Surface>, view: &NshView) {
    let mut nav = surface.nav.borrow_mut();
    let id = view.id();
    nav.order.retain(|&m| m != id);
    nav.presenting.retain(|&m| m != id);
    let restore = nav.modals.remove(&id).and_then(|m| m.restore);
    if !nav.windows.contains(view) {
        nav.windows.push(view.clone());
    }
    drop(nav);
    view.unparent();
    set_fade(view, 1.0);
    restore_focus(surface, restore, None);
}

/// A modal was removed: dismiss it.
pub(crate) fn dismiss(surface: &Rc<Surface>, view: &NshView) {
    if crate::window::removed(surface, view) {
        return;
    }
    let mut nav = surface.nav.borrow_mut();
    let id = view.id();
    match nav.modals.get_mut(&id) {
        // The user closed it already, and it was reported.
        Some(m) if m.closed => m.closed = false,
        Some(_) => nav.close_modal(surface, id, false),
        None => {
            drop_focus(surface, view);
            view.unparent();
        }
    }
}

/// A header item was inserted into `parent` (a screen).
pub(crate) fn header_item(surface: &Rc<Surface>, parent: &NshView, child: &NshView) {
    let mut nav = surface.nav.borrow_mut();
    if child.parent_view().as_ref() != Some(parent) {
        child.insert_before(parent, None);
    }
    let s = nav.screen(parent);
    if !s.items.contains(child) {
        s.items.push(child.clone());
    }
    // Shown by the screen's layout at the end of the batch when it is the
    // `header` (the core places it).
    set_concealed(surface, child, true);
}

/// A header item was removed.
pub(crate) fn header_item_removed(surface: &Rc<Surface>, view: &NshView) {
    let mut nav = surface.nav.borrow_mut();
    if let Some(screen) = view.parent_view()
        && let Some(s) = nav.screens.get_mut(&screen.id())
    {
        s.items.retain(|v| v != view);
    }
    view.unparent();
    set_shift(view, (0.0, 0.0));
}

/// The surface was resized (modals follow).
pub(crate) fn surface_resized(surface: &Surface, _width: f32, _height: f32) {
    let Ok(mut nav) = surface.nav.try_borrow_mut() else {
        return;
    };
    for id in nav.order.clone() {
        nav.size_modal(surface, id);
    }
}

/// Window `window` of the app's own was resized: its modals follow.
pub(crate) fn window_resized(surface: &Surface, window: NodeId) {
    let Ok(mut nav) = surface.nav.try_borrow_mut() else {
        return;
    };
    let ids: Vec<NodeId> = nav
        .order
        .iter()
        .filter(|id| nav.modals.get(id).is_some_and(|m| m.window() == window))
        .copied()
        .collect();
    for id in ids {
        nav.size_modal(surface, id);
    }
}

/// Window `window` of the app's own closed: its stacks go back in no
/// window.
pub(crate) fn window_closed(surface: &Surface, window: NodeId) {
    if let Ok(mut nav) = surface.nav.try_borrow_mut() {
        nav.windows.retain(|w| w.id() != window);
    }
}

/// A batch was applied.
pub(crate) fn end_batch(surface: &Rc<Surface>) {
    let mut nav = surface.nav.borrow_mut();
    for stack in std::mem::take(&mut nav.dirty) {
        nav.reconcile(surface, stack);
    }
    for id in std::mem::take(&mut nav.presenting) {
        // A window opened later in the batch (an implicit `<Window>`'s
        // `OpenWindow` comes after the dialogs inside it): its modals
        // move into it now.
        if let Some((view, host)) = nav.modals.get(&id).and_then(|m| {
            let host = host(surface, m.window());
            let view = m.view.as_ref()?;
            (view.parent_view().as_ref() != Some(&host)).then(|| (view.clone(), host))
        }) {
            view.insert_before(&host, None);
        }
        nav.size_modal(surface, id);
        nav.show_modal(surface, id);
    }
    // Screen sizes change with the app's layout.
    for s in nav.screens.values_mut() {
        s.layout(surface);
        s.raise_header();
    }
    if !nav.order.is_empty() || !nav.transitions.is_empty() {
        nav.raise_modals(surface);
    }
    // Screens and modals that left took their views along.
    nav.keeping.clear();
    nav.deferred.clear();
}
