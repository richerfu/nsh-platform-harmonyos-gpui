//! Shader views: WGSL shaders mounted via [`MountItem::Shader`],
//! [`MountItem::ShaderTransition`], [`MountItem::ShaderInput`], and
//! [`MountItem::NavShader`], rendered by `nsh_engine::shader` and painted as
//! GPUI images.
//!
//! Supported roles ([`ShaderRole`]):
//! - [`ShaderRole::Fill`]: draws under the view's children, clipped to its
//!   rounded box (or expanded by `overflow`), honoring `frameRate` pacing
//!   inside [`ShaderView::render_with_refusal`].
//! - [`ShaderRole::Effect`]: draws instead of the view's children, capturing
//!   the children subtree into `sample_content` via a `tiny-skia` software
//!   snapshotter (and what sits behind the view into `sample_backdrop` when
//!   read).
//! - [`ShaderRole::Transition`]: snapshots the pre-batch subtree as
//!   `sample_from` on [`start_transition`], runs `nsh.progress` over
//!   `duration` while capturing the post-batch subtree as `sample_to`, then
//!   hands drawing back to the children.
//! - [`ShaderRole::Screen`] / [`ShaderRole::ScreenTransition`]: routed onto
//!   `surface.root` (tracked by `owner`), detaching cleanly on [`deleted`].
//! - [`NavOverlay`]: full-screen page/dialog transition overlay driven by
//!   `MountItem::NavShader` in [`crate::navigation`].

use std::{
    cell::{Cell, RefCell},
    hash::Hasher as _,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Corners, RenderImage};
use nsh_core::{
    ClipPath, NodeId, Points, Size,
    animation::AnimationValue,
    canvas::FillRule,
    shader::{ShaderInput, ShaderLayer, ShaderRole},
};
use nsh_engine::shader::{Renderer, ShaderView, SizeChange};
use rustc_hash::FxHasher;
use tiny_skia as sk;

use crate::{
    geom::Mat4,
    image::Texture,
    render::DrawCx,
    surface::{Next, Surface},
    view::{Hosted, NshView, ViewState},
};

/// Maximum side (pixels) of software-captured input textures (`Content`,
/// `Backdrop`, `From`, `To`) to keep CPU readback fast while linear GPU
/// filtering preserves visual smoothness.
const SNAPSHOT_MAX_SIDE: f32 = 768.0;

/// What a shader view shows.
#[derive(Default)]
pub(crate) struct ShaderState {
    renderer: Option<Rc<Renderer>>,
    view: ShaderView,
    /// Its surface's key ([`Surface::by_key`]): the animator's writes and
    /// drawing have no surface at hand.
    surface: u64,
    /// Its frame client runs.
    ticking: bool,
    /// Drawn (and not culled) since its frame client last ran.
    seen: Cell<bool>,
    /// Stopped because it was not drawn: drawing it starts it again.
    hidden: Cell<bool>,
    /// The window's scale factor it was last drawn at: a new one renders
    /// a frame at it.
    scale: Cell<f32>,
    /// The last GPU frame uploaded to GPUI.
    shown: RefCell<Option<Shown>>,
    /// Fallback snapshot shown before an effect/transition's first GPU frame
    /// finishes compiling/reading back, preventing a blank flash.
    fallback: RefCell<Option<Shown>>,
    /// For a layer hosted on `surface.root` (`Screen` / `ScreenTransition`),
    /// the node id of the view that mounted it.
    owner: Option<NodeId>,
    /// True on the view that mounted a `Screen` or `ScreenTransition` layer
    /// (its actual `ShaderView` lives on `surface.root`).
    screen: bool,
    /// Input pictures (`Content`, `To`, `Backdrop`) need re-capture.
    input_dirty: Cell<bool>,
    /// Hash of last uploaded `Content`/`To` snapshot pixels.
    children_hash: Cell<Option<u64>>,
    /// Hash of last uploaded `Backdrop` snapshot pixels.
    backdrop_hash: Cell<Option<u64>>,
}

impl ShaderState {
    fn role(&self) -> Option<ShaderRole> {
        self.view.layer().map(|l| l.role)
    }

    fn reads(&self, input: ShaderInput) -> bool {
        self.view
            .layer()
            .is_some_and(|l| l.shader.inputs().contains(input))
    }

    fn replaces(&self) -> bool {
        if self.renderer.is_none() {
            return false;
        }
        match self.role() {
            Some(ShaderRole::Effect | ShaderRole::Screen) => true,
            Some(ShaderRole::Transition | ShaderRole::ScreenTransition) => {
                self.view.is_transitioning(Instant::now())
            }
            _ => false,
        }
    }

    fn children_input(&self) -> ShaderInput {
        match self.role() {
            Some(ShaderRole::Transition | ShaderRole::ScreenTransition) => ShaderInput::To,
            _ => ShaderInput::Content,
        }
    }
}

/// A frame uploaded as a GPUI image.
struct Shown {
    /// The frame's [`nsh_engine::shader::Frame::serial`].
    serial: u64,
    /// The opacity multiplied in.
    opacity: f32,
    /// The image (`None`: the frame is transparent).
    texture: Option<Texture>,
}

fn is_screen(role: Option<ShaderRole>) -> bool {
    matches!(
        role,
        Some(ShaderRole::Screen | ShaderRole::ScreenTransition)
    )
}

/// Resolves the view whose [`ShaderState`] owns `view`'s layer (`surface.root`
/// for screen effects/transitions while `view` still owns it, else `view`).
fn target(surface: &Surface, view: &NshView) -> Option<NshView> {
    if !view.state().shader.as_ref().is_some_and(|s| s.screen) {
        return Some(view.clone());
    }
    let owns = surface
        .root
        .state()
        .shader
        .as_ref()
        .is_some_and(|s| s.owner == Some(view.id()));
    owns.then(|| surface.root.clone())
}

fn target_from_view(view: &NshView) -> Option<NshView> {
    if !view.state().shader.as_ref().is_some_and(|s| s.screen) {
        return Some(view.clone());
    }
    let mut root = view.clone();
    while let Some(parent) = root.parent_view() {
        root = parent;
    }
    let owns = root
        .state()
        .shader
        .as_ref()
        .is_some_and(|s| s.owner == Some(view.id()));
    owns.then_some(root)
}

/// Returns true when `state`'s shader renders in place of its children
/// (`Effect`, `Screen`, or an active `Transition` / `ScreenTransition`).
pub(crate) fn replaces_children(state: &ViewState) -> bool {
    state.shader.as_ref().is_some_and(ShaderState::replaces)
}

/// `view` was deleted: detaches any `Screen` / `ScreenTransition` layer it
/// mounted on `surface.root`.
pub(crate) fn deleted(surface: &Rc<Surface>, view: &NshView) {
    if view.state().shader.as_ref().is_some_and(|s| s.screen) {
        set(surface, view, None);
    }
}

/// Mounts `layer` on `view` (`None`: it shows nothing of its own).
pub(crate) fn set(surface: &Rc<Surface>, view: &NshView, layer: Option<Arc<ShaderLayer>>) {
    if is_screen(layer.as_ref().map(|l| l.role)) {
        view.state_mut()
            .shader
            .get_or_insert_with(Default::default)
            .screen = true;
    }
    let screen = view.state().shader.as_ref().is_some_and(|s| s.screen);
    let target = if screen {
        let owner = surface.root.state().shader.as_ref().and_then(|s| s.owner);
        if layer.is_none() && owner != Some(view.id()) {
            return;
        }
        surface.root.clone()
    } else {
        view.clone()
    };
    {
        let mut state = target.state_mut();
        if layer.is_none() && state.shader.is_none() {
            return;
        }
        let shader = state.shader.get_or_insert_with(Default::default);
        shader.surface = surface.key();
        if layer.is_some() && shader.renderer.is_none() {
            shader.renderer = surface.shader_renderer();
        }
        if layer.is_none() {
            shader.shown.get_mut().take();
            shader.fallback.get_mut().take();
        }
        shader.owner = (screen && layer.is_some()).then(|| view.id());
        shader.input_dirty.set(true);
        shader.children_hash.set(None);
        shader.backdrop_hash.set(None);
        shader.view.set_layer(layer);
    }
    target.changed();
    start(surface, &target);
}

/// The values of the layer's animated slots (called while the animator
/// writes into the views).
pub(crate) fn set_args(view: &NshView, values: &[(u16, AnimationValue)]) {
    let Some(target) = target_from_view(view) else {
        return;
    };
    let key = {
        let mut state = target.state_mut();
        let Some(shader) = state.shader.as_mut() else {
            return;
        };
        for &(slot, value) in values {
            shader.view.set_slot(slot, value);
        }
        shader.surface
    };
    if let Some(surface) = Surface::by_key(key) {
        start(&surface, &target);
    }
}

/// Marks a shader's sampled input textures (`Content`, `To`, `Backdrop`) stale
/// (`MountItem::ShaderInput`).
pub(crate) fn input_changed(surface: &Rc<Surface>, view: &NshView) {
    let Some(target) = target(surface, view) else {
        return;
    };
    {
        let state = target.state();
        let Some(shader) = state.shader.as_ref() else {
            return;
        };
        shader.input_dirty.set(true);
    }
    target.changed();
    start(surface, &target);
}

/// Starts (or reverses) a shader transition (`MountItem::ShaderTransition`,
/// applied before the rest of its batch): captures the pre-batch subtree as
/// `sample_from` and starts `nsh.progress` over `duration`.
pub(crate) fn start_transition(
    surface: &Rc<Surface>,
    view: &NshView,
    duration: Duration,
    reverse: bool,
) {
    let Some(target) = target(surface, view) else {
        return;
    };
    let now = Instant::now();
    let scale = surface.scale();
    let dark = crate::system::dark(surface);

    // Turning an active transition around reuses its existing `from` and holds
    // its `to` picture without recapturing.
    if reverse {
        let reversed = target
            .state_mut()
            .shader
            .as_mut()
            .is_some_and(|s| s.view.reverse_transition(now));
        if reversed {
            target.changed();
            start(surface, &target);
            return;
        }
    }

    let (renderer, size, overflow, from_existing) = {
        let mut state = target.state_mut();
        let size = state.frame.size;
        let Some(shader) = state.shader.as_mut() else {
            return;
        };
        if shader.renderer.is_none() {
            shader.renderer = surface.shader_renderer();
        }
        let Some(renderer) = shader.renderer.clone() else {
            return;
        };
        if matches!(shader.view.update_size(size, scale), SizeChange::Collapsed)
            || shader.view.is_collapsed()
        {
            return;
        }
        let overflow = shader.view.overflow();
        let from_existing = shader.view.is_transitioning(now)
            && shader
                .view
                .set_input_from_frame(&renderer, ShaderInput::From);
        (renderer, size, overflow, from_existing)
    };

    let captured = if from_existing {
        None
    } else {
        let text_system = surface.text_system.borrow().clone();
        snapshot_children(&target, size, overflow, scale, dark, text_system.as_ref())
    };

    {
        let mut state = target.state_mut();
        let Some(shader) = state.shader.as_mut() else {
            return;
        };
        if let Some(pixels) = &captured {
            shader.view.set_input(
                &renderer,
                ShaderInput::From,
                Some((&pixels.bgra, pixels.width, pixels.height, pixels.width * 4)),
            );
            *shader.fallback.borrow_mut() = Some(Shown {
                serial: 0,
                opacity: 1.0,
                texture: upload_premul_bgra(&pixels.bgra, pixels.width, pixels.height, 1.0)
                    .map(Texture::new),
            });
        }
        shader.view.start_transition(duration, now);
        shader.input_dirty.set(true);
        shader.children_hash.set(None);
    }
    target.changed();
    start(surface, &target);
}

/// Its size changed: renders a frame of the new size, or retires frames and
/// transitions synchronously when collapsed to zero area.
pub(crate) fn resized(surface: &Rc<Surface>, view: &NshView) {
    refresh(surface, view);
}

/// Renders a frame at the view's size and the window's scale factor if
/// either changed.
fn refresh(surface: &Surface, view: &NshView) {
    let collapsed = {
        let mut state = view.state_mut();
        let size = state.frame.size;
        let Some(shader) = state.shader.as_mut() else {
            return;
        };
        match shader.view.update_size(size, surface.scale()) {
            SizeChange::Collapsed => {
                shader.shown.get_mut().take();
                shader.fallback.get_mut().take();
                shader.children_hash.set(None);
                shader.backdrop_hash.set(None);
                true
            }
            SizeChange::Resized => {
                shader.input_dirty.set(true);
                false
            }
            SizeChange::Unchanged => false,
        }
    };
    if collapsed {
        view.changed();
    } else {
        start(surface, view);
    }
}

/// Adds the view's frame client if it has a frame to render or a transition
/// deadline to keep.
fn start(surface: &Surface, view: &NshView) {
    {
        let mut state = view.state_mut();
        let Some(shader) = state.shader.as_mut() else {
            return;
        };
        if shader.ticking
            || shader.hidden.get()
            || shader.renderer.is_none()
            || (!shader.view.wants_frame() && !shader.view.has_transition())
        {
            return;
        }
        shader.ticking = true;
        // Its first frame is rendered whether it was drawn or not.
        shader.seen.set(true);
    }
    let view = view.clone();
    // Not `on_draw` / `on_frame`: the animator's writes hold the animation
    // graph, which `ensure_ticking` inspects.
    surface.add_frame_client(move |surface, now_sec| {
        let next = frame(surface, &view, now_sec);
        if matches!(next, Next::Done)
            && let Some(shader) = view.state_mut().shader.as_mut()
        {
            shader.ticking = false;
        }
        next
    });
}

/// One frame of the window (before it is drawn): renders, collects;
/// returns when to run again.
fn frame(surface: &Surface, view: &NshView, now_sec: f64) -> Next {
    let scale = surface.scale();
    let now = Instant::now();
    let (changed, keep_going, transition_deadline) = {
        let mut state = view.state_mut();
        let id = state.id;
        let size = state.frame.size;
        let Some(shader) = state.shader.as_mut() else {
            return Next::Done;
        };
        let was_transitioning = shader.view.has_transition();
        if !shader.seen.replace(false) && !was_transitioning {
            shader.hidden.set(true);
            return Next::Done;
        }
        let Some(renderer) = shader.renderer.clone() else {
            return Next::Done;
        };
        if matches!(shader.view.update_size(size, scale), SizeChange::Collapsed) {
            shader.shown.get_mut().take();
            shader.fallback.get_mut().take();
            return Next::Done;
        }
        let new = shader
            .view
            .render_with_refusal(&renderer, now, &mut |revision| {
                surface.control(|control| control.shader_pipeline_refused(id, revision));
            });
        if let Some(revision) = shader.view.take_first_frame() {
            surface.control(|control| control.shader_first_frame(id, revision));
        }
        let ended_transition = was_transitioning && !shader.view.has_transition();
        if ended_transition {
            shader.fallback.get_mut().take();
        }
        let deadline = shader.view.transition_end().map(|end| {
            let rem = end.saturating_duration_since(now).as_secs_f64();
            now_sec + rem
        });
        let keep_going = shader.view.wants_frame() || shader.view.has_transition();
        (new || ended_transition, keep_going, deadline)
    };
    if changed {
        view.changed();
    }
    if !keep_going {
        Next::Done
    } else if let Some(at) = transition_deadline {
        Next::At(at)
    } else {
        Next::Frame
    }
}

/// Draws a fill shader's last frame over the view's box (plus `overflow`).
pub(crate) fn draw(cx: &mut DrawCx<'_>, view: &NshView, state: &ViewState) {
    let Some(shader) = state.shader.as_ref() else {
        return;
    };
    if shader.role() != Some(ShaderRole::Fill) {
        return;
    }
    let (w, h) = (state.frame.size.width.0, state.frame.size.height.0);
    let ov = shader.view.overflow().0;
    if ov <= 0.0 {
        cx.push_clip_rounded(crate::geom::rect(0.0, 0.0, w, h), state.radii());
    }
    if w > 0.0 && h > 0.0 && !cx.culled() {
        shader.seen.set(true);
        let shown_again = shader.hidden.replace(false);
        let rescaled = shader.scale.replace(cx.scale) != cx.scale;
        if shader.reads(ShaderInput::Backdrop)
            && (shader.input_dirty.get() || shader.backdrop_hash.get().is_none() || rescaled)
        {
            schedule_capture_backdrop(shader.surface, view.id(), cx.scale, cx.dark);
        }
        if shown_again || rescaled {
            let (key, id) = (shader.surface, state.id);
            crate::rt::invoke(move || {
                if let Some(surface) = Surface::by_key(key)
                    && let Some(view) = surface.view(id)
                {
                    refresh(&surface, &view);
                }
            });
        }
        paint(cx, shader, (-ov, -ov, w + 2.0 * ov, h + 2.0 * ov));
    }
    if ov <= 0.0 {
        cx.pop();
    }
}

/// Draws an effect, screen effect, or active transition shader in place of
/// `view`'s children (capturing children/backdrop inputs when stale).
pub(crate) fn draw_effect(cx: &mut DrawCx<'_>, view: &NshView, _world: Mat4) {
    let (surface_key, id, w, h, ov, need_children, need_backdrop, rescaled, shown_again) = {
        let state = view.state();
        let Some(shader) = state.shader.as_ref() else {
            return;
        };
        let (w, h) = (state.frame.size.width.0, state.frame.size.height.0);
        let ov = shader.view.overflow().0;
        shader.seen.set(true);
        let shown_again = shader.hidden.replace(false);
        let rescaled = shader.scale.replace(cx.scale) != cx.scale;
        let dirty = shader.input_dirty.replace(false);
        let child_input = shader.children_input();
        let need_children = shader.reads(child_input)
            && (dirty || rescaled || shader.children_hash.get().is_none());
        let need_backdrop = shader.reads(ShaderInput::Backdrop)
            && (dirty || rescaled || shader.backdrop_hash.get().is_none());
        (
            shader.surface,
            state.id,
            w,
            h,
            ov,
            need_children,
            need_backdrop,
            rescaled,
            shown_again,
        )
    };
    if w <= 0.0 || h <= 0.0 || cx.culled() {
        return;
    }

    if need_children {
        let text_system = cx.app.text_system().clone();
        if let Some(pixels) = snapshot_children(
            view,
            Size::new(Points(w), Points(h)),
            Points(ov),
            cx.scale,
            cx.dark,
            Some(&text_system),
        ) {
            let hash = hash_bytes(&pixels.bgra);
            let mut state = view.state_mut();
            if let Some(shader) = state.shader.as_mut()
                && shader.children_hash.get() != Some(hash)
            {
                shader.children_hash.set(Some(hash));
                let input = shader.children_input();
                if let Some(renderer) = shader.renderer.clone() {
                    shader.view.set_input(
                        &renderer,
                        input,
                        Some((&pixels.bgra, pixels.width, pixels.height, pixels.width * 4)),
                    );
                }
                if shader.view.frame().width == 0 && shader.fallback.borrow().is_none() {
                    *shader.fallback.borrow_mut() = Some(Shown {
                        serial: 0,
                        opacity: 1.0,
                        texture: upload_premul_bgra(
                            &pixels.bgra,
                            pixels.width,
                            pixels.height,
                            cx.opacity,
                        )
                        .map(Texture::new),
                    });
                }
            }
        }
    }

    if need_backdrop {
        schedule_capture_backdrop(surface_key, id, cx.scale, cx.dark);
    }

    if shown_again || rescaled || need_children {
        crate::rt::invoke(move || {
            if let Some(surface) = Surface::by_key(surface_key) {
                let target = if id == nsh_core::ROOT_ID {
                    Some(surface.root.clone())
                } else {
                    surface.view(id)
                };
                if let Some(target) = target {
                    refresh(&surface, &target);
                }
            }
        });
    }

    let state = view.state();
    let Some(shader) = state.shader.as_ref() else {
        return;
    };
    paint(cx, shader, (-ov, -ov, w + 2.0 * ov, h + 2.0 * ov));
}

fn schedule_capture_backdrop(surface_key: u64, id: NodeId, scale: f32, dark: bool) {
    crate::rt::invoke(move || {
        let Some(surface) = Surface::by_key(surface_key) else {
            return;
        };
        let Some(view) = surface.view(id) else {
            return;
        };
        let (size, overflow, renderer) = {
            let state = view.state();
            let Some(shader) = state.shader.as_ref() else {
                return;
            };
            shader.input_dirty.set(false);
            let Some(renderer) = shader.renderer.clone() else {
                return;
            };
            (state.frame.size, shader.view.overflow(), renderer)
        };
        let text_system = surface.text_system.borrow().clone();
        let Some(pixels) = snapshot_backdrop(
            &surface,
            &view,
            size,
            overflow,
            scale,
            dark,
            text_system.as_ref(),
        ) else {
            return;
        };
        let hash = hash_bytes(&pixels.bgra);
        let changed = {
            let mut state = view.state_mut();
            let Some(shader) = state.shader.as_mut() else {
                return;
            };
            if shader.backdrop_hash.get() == Some(hash) {
                false
            } else {
                shader.backdrop_hash.set(Some(hash));
                shader.view.set_input(
                    &renderer,
                    ShaderInput::Backdrop,
                    Some((&pixels.bgra, pixels.width, pixels.height, pixels.width * 4)),
                );
                true
            }
        };
        if changed {
            start(&surface, &view);
        }
    });
}

/// Paints the last frame stretched over `(x, y, w, h)` (points, the view's
/// coordinates), uploading it first if it is new.
fn paint(cx: &mut DrawCx<'_>, shader: &ShaderState, (x, y, w, h): (f32, f32, f32, f32)) {
    crate::image::release_textures(cx);
    let frame = shader.view.frame();
    let mut shown = shader.shown.borrow_mut();
    let opacity = cx.opacity;
    if frame.width > 0 && frame.height > 0 {
        if shown
            .as_ref()
            .is_none_or(|s| s.serial != frame.serial || s.opacity != opacity)
        {
            *shown = Some(Shown {
                serial: frame.serial,
                opacity,
                texture: upload(frame, opacity).map(Texture::new),
            });
        }
    } else {
        *shown = None;
    }
    let fallback = shader.fallback.borrow();
    let texture = shown
        .as_ref()
        .and_then(|s| s.texture.as_ref())
        .or_else(|| fallback.as_ref().and_then(|s| s.texture.as_ref()));
    let Some(texture) = texture else {
        return;
    };
    let placed = cx.rect(x, y, w, h);
    let (bounds, corners) = cx.clip_rounded(placed, Corners::default());
    let image = texture.image().clone();
    cx.paint(|window, _| {
        if let Err(e) = window.paint_image(bounds, placed, corners, image, 0, false) {
            log::debug!("shader: not painted: {e}");
        }
    });
}

/// A navigation transition rendered through a WGSL shader (`MountItem::NavShader`),
/// hosted on a layer view above the stack or modal host.
pub(crate) struct NavOverlay {
    renderer: Rc<Renderer>,
    view: RefCell<ShaderView>,
    shown: RefCell<Option<Shown>>,
    fallback: RefCell<Option<Shown>>,
}

impl NavOverlay {
    /// Creates a navigation transition overlay from `from_view` (lower side)
    /// and `to_view` (upper side) over `size` points. Returns `None` if no GPU
    /// shader renderer is available or `size` is empty.
    pub(crate) fn new(
        surface: &Surface,
        from_view: Option<&NshView>,
        to_view: Option<&NshView>,
        exclude_from: Option<&NshView>,
        size: Size<Points>,
        nav_shader: &nsh_core::NavShader,
        backwards: bool,
    ) -> Option<Rc<Self>> {
        if size.width.0 <= 0.0 || size.height.0 <= 0.0 {
            return None;
        }
        let renderer = surface.shader_renderer()?;
        let scale = surface.scale();
        let dark = crate::system::dark(surface);
        let text_system = surface.text_system.borrow().clone();
        let overflow = nav_shader.layer.overflow;

        let mut shader_view = ShaderView::default();
        shader_view.set_layer(Some(nav_shader.layer.clone()));
        if matches!(shader_view.update_size(size, scale), SizeChange::Collapsed) {
            return None;
        }

        let from_px = from_view.and_then(|v| {
            snapshot_view_box(
                v,
                size,
                overflow,
                scale,
                dark,
                text_system.as_ref(),
                Capture::Box(exclude_from),
            )
        });
        let to_px = to_view.and_then(|v| {
            snapshot_view_box(
                v,
                size,
                overflow,
                scale,
                dark,
                text_system.as_ref(),
                Capture::Box(None),
            )
        });
        if let Some(p) = &from_px {
            shader_view.set_input(
                &renderer,
                ShaderInput::From,
                Some((&p.bgra, p.width, p.height, p.width * 4)),
            );
        }
        if let Some(p) = &to_px {
            shader_view.set_input(
                &renderer,
                ShaderInput::To,
                Some((&p.bgra, p.width, p.height, p.width * 4)),
            );
        }
        let initial = if backwards {
            to_px.as_ref().or(from_px.as_ref())
        } else {
            from_px.as_ref().or(to_px.as_ref())
        };
        let fallback = initial.map(|p| Shown {
            serial: 0,
            opacity: 1.0,
            texture: upload_premul_bgra(&p.bgra, p.width, p.height, 1.0).map(Texture::new),
        });

        let now = Instant::now();
        if backwards {
            shader_view.start_transition_backwards(nav_shader.duration, now);
        } else {
            shader_view.start_transition(nav_shader.duration, now);
        }
        let _ = shader_view.render(&renderer, now);

        Some(Rc::new(Self {
            renderer,
            view: RefCell::new(shader_view),
            shown: RefCell::new(None),
            fallback: RefCell::new(fallback),
        }))
    }

    /// Renders/collects a frame at `now`; returns true if a new GPU frame
    /// arrived.
    pub(crate) fn step(&self, now: Instant) -> bool {
        self.view.borrow_mut().render(&self.renderer, now)
    }
}

impl Hosted for NavOverlay {
    fn draw(&self, cx: &mut DrawCx<'_>, size: (f32, f32)) {
        crate::image::release_textures(cx);
        let view = self.view.borrow();
        let frame = view.frame();
        let ov = view.overflow().0;
        let opacity = cx.opacity;
        let mut shown = self.shown.borrow_mut();
        if frame.width > 0
            && frame.height > 0
            && shown
                .as_ref()
                .is_none_or(|s| s.serial != frame.serial || s.opacity != opacity)
        {
            *shown = Some(Shown {
                serial: frame.serial,
                opacity,
                texture: upload(frame, opacity).map(Texture::new),
            });
        }
        let fallback = self.fallback.borrow();
        let texture = shown
            .as_ref()
            .and_then(|s| s.texture.as_ref())
            .or_else(|| fallback.as_ref().and_then(|s| s.texture.as_ref()));
        let Some(texture) = texture else {
            return;
        };
        let placed = cx.rect(-ov, -ov, size.0 + 2.0 * ov, size.1 + 2.0 * ov);
        let (bounds, corners) = cx.clip_rounded(placed, Corners::default());
        let image = texture.image().clone();
        cx.paint(|window, _| {
            if let Err(e) = window.paint_image(bounds, placed, corners, image, 0, false) {
                log::debug!("shader: nav overlay not painted: {e}");
            }
        });
    }

    fn hit(&self, _x: f32, _y: f32, _size: (f32, f32)) -> bool {
        false
    }
}

/// Premultiplied BGRA snapshot of a view subtree (`PixelFormat::Bgra`).
struct SnapshotPixels {
    bgra: Vec<u8>,
    width: u32,
    height: u32,
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write(bytes);
    hasher.finish()
}

fn snapshot_dimensions(
    size: Size<Points>,
    overflow: Points,
    scale: f32,
) -> Option<(u32, u32, f32)> {
    let w = size.width.0 + 2.0 * overflow.0;
    let h = size.height.0 + 2.0 * overflow.0;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut s = scale.max(0.5);
    let max_side = w.max(h) * s;
    if max_side > SNAPSHOT_MAX_SIDE {
        s *= SNAPSHOT_MAX_SIDE / max_side;
    }
    let pw = (w * s).round().clamp(1.0, SNAPSHOT_MAX_SIDE) as u32;
    let ph = (h * s).round().clamp(1.0, SNAPSHOT_MAX_SIDE) as u32;
    Some((pw, ph, s))
}

fn pixmap_to_premul_bgra(pm: &sk::Pixmap) -> SnapshotPixels {
    let mut bgra = pm.data().to_vec();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    SnapshotPixels {
        bgra,
        width: pm.width(),
        height: pm.height(),
    }
}

/// Captures `view`'s own content (excluding its own shader) and its children
/// into a premultiplied BGRA buffer covering `(-overflow, -overflow, w+2*ov, h+2*ov)`.
fn snapshot_children(
    view: &NshView,
    size: Size<Points>,
    overflow: Points,
    scale: f32,
    dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
) -> Option<SnapshotPixels> {
    snapshot_view_box(
        view,
        size,
        overflow,
        scale,
        dark,
        text_system,
        Capture::Content,
    )
}

#[derive(Clone, Copy)]
enum Capture<'a> {
    /// Shader input without the effect's own background.
    Content,
    /// Include the complete view, optionally excluding a navigation target.
    Box(Option<&'a NshView>),
    /// Apply opacity and clipping once, after compositing the group.
    Group,
}

fn snapshot_view_box(
    view: &NshView,
    size: Size<Points>,
    overflow: Points,
    scale: f32,
    dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
    capture: Capture<'_>,
) -> Option<SnapshotPixels> {
    let (pw, ph, s) = snapshot_dimensions(size, overflow, scale)?;
    let mut pm = sk::Pixmap::new(pw, ph)?;
    let root_xform = sk::Transform::from_scale(s, s)
        .pre_concat(sk::Transform::from_translate(overflow.0, overflow.0));
    let mut pm_mut = pm.as_mut();
    snapshot_node(
        &mut pm_mut,
        view,
        root_xform,
        1.0,
        dark,
        text_system,
        capture,
        None,
    );
    Some(pixmap_to_premul_bgra(&pm))
}

/// Captures everything in `surface.root` painted *behind* `target` in `target`'s
/// local box (plus `overflow`).
fn snapshot_backdrop(
    surface: &Surface,
    target: &NshView,
    size: Size<Points>,
    overflow: Points,
    scale: f32,
    dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
) -> Option<SnapshotPixels> {
    let (pw, ph, s) = snapshot_dimensions(size, overflow, scale)?;
    let to_root = target.to_root()?;
    let [a, b, c, d, tx, ty] = to_root.affine();
    let target_xform = sk::Transform::from_row(a, b, c, d, tx, ty);
    let inv_target = target_xform.invert()?;
    let base_xform = sk::Transform::from_scale(s, s)
        .pre_concat(sk::Transform::from_translate(overflow.0, overflow.0))
        .pre_concat(inv_target);
    let mut pm = sk::Pixmap::new(pw, ph)?;
    let bg = crate::system::window_background(surface);
    if bg.0 & 0xff != 0 && !surface.transparent.get() {
        let (r, g, b, a) = bg.to_f64();
        pm.fill(
            sk::Color::from_rgba(r as f32, g as f32, b as f32, a as f32)
                .unwrap_or(sk::Color::TRANSPARENT),
        );
    }
    let mut stopped = false;
    let mut pm_mut = pm.as_mut();
    snapshot_until(
        &mut pm_mut,
        &surface.root,
        target,
        base_xform,
        1.0,
        dark,
        text_system,
        None,
        &mut stopped,
    );
    Some(pixmap_to_premul_bgra(&pm))
}

fn combine_clip_masks(own: Option<sk::Mask>, outer: Option<&sk::Mask>) -> Option<sk::Mask> {
    match (own, outer) {
        (Some(mut child), Some(parent))
            if child.width() == parent.width() && child.height() == parent.height() =>
        {
            crate::clip_poly::intersect_mask_bytes(child.data_mut(), parent.data());
            Some(child)
        }
        (Some(child), _) => Some(child),
        (None, _) => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn snapshot_until(
    pm: &mut sk::PixmapMut<'_>,
    view: &NshView,
    stop: &NshView,
    transform: sk::Transform,
    opacity: f32,
    dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
    outer_mask: Option<&sk::Mask>,
    stopped: &mut bool,
) {
    if *stopped || view == stop {
        *stopped = true;
        return;
    }
    let state = view.state();
    if state.style.hidden || state.concealed {
        return;
    }
    let op = opacity * state.opacity();
    if op <= 0.0 {
        return;
    }
    let own_mask = build_view_clip_mask(pm.width(), pm.height(), &state, transform);
    let combined = combine_clip_masks(own_mask, outer_mask);
    let active_mask = combined.as_ref().or(outer_mask);
    paint_view_self(pm, &state, transform, op, dark, text_system, active_mask);
    drop(state);
    view.with_children(|children| {
        for child in children {
            if *stopped {
                break;
            }
            let local = view.state().child_matrix(&child.state());
            let [a, b, c, d, tx, ty] = local.affine();
            let child_xform = transform.pre_concat(sk::Transform::from_row(a, b, c, d, tx, ty));
            snapshot_until(
                pm,
                child,
                stop,
                child_xform,
                op,
                dark,
                text_system,
                active_mask,
                stopped,
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn snapshot_node(
    pm: &mut sk::PixmapMut<'_>,
    view: &NshView,
    transform: sk::Transform,
    opacity: f32,
    dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
    capture: Capture<'_>,
    outer_mask: Option<&sk::Mask>,
) {
    let exclude = match capture {
        Capture::Box(exclude) => exclude,
        _ => None,
    };
    let is_child = matches!(capture, Capture::Box(_));
    if exclude.is_some_and(|ex| ex == view) {
        return;
    }
    let state = view.state();
    if is_child && (state.style.hidden || state.concealed) {
        return;
    }
    let op = if !is_child {
        opacity
    } else {
        opacity * state.opacity()
    };
    if op <= 0.0 {
        return;
    }
    let own_mask = if !is_child {
        None
    } else {
        build_view_clip_mask(pm.width(), pm.height(), &state, transform)
    };
    let combined = combine_clip_masks(own_mask, outer_mask);
    let active_mask = combined.as_ref().or(outer_mask);
    if !matches!(capture, Capture::Content) {
        paint_view_self(pm, &state, transform, op, dark, text_system, active_mask);
    } else {
        // Inside an effect view: capture its own text/image/canvas content
        // (background belongs to the view box, already painted before effect).
        paint_view_content(pm, &state, transform, op, text_system, active_mask);
    }
    drop(state);
    view.with_children(|children| {
        for child in children {
            let local = view.state().child_matrix(&child.state());
            let [a, b, c, d, tx, ty] = local.affine();
            let child_xform = transform.pre_concat(sk::Transform::from_row(a, b, c, d, tx, ty));
            snapshot_node(
                pm,
                child,
                child_xform,
                op,
                dark,
                text_system,
                Capture::Box(exclude),
                active_mask,
            );
        }
    });
}

fn build_view_clip_mask(
    pw: u32,
    ph: u32,
    state: &ViewState,
    transform: sk::Transform,
) -> Option<sk::Mask> {
    let (w, h) = (state.frame.size.width.0, state.frame.size.height.0);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    if let Some(clip) = state.style.clip_path() {
        let mut mask = sk::Mask::new(pw, ph)?;
        match clip {
            ClipPath::Inset(inset) => {
                let (rect, radii) = inset.resolve(state.frame.size);
                if let Some(path) = rounded_rect_path(
                    rect.origin.x.0,
                    rect.origin.y.0,
                    rect.size.width.0,
                    rect.size.height.0,
                    radii.to_array().map(|r| r.0),
                ) {
                    mask.fill_path(&path, sk::FillRule::Winding, true, transform);
                    return Some(mask);
                }
            }
            ClipPath::Polygon {
                fill_rule, points, ..
            } => {
                let poly = crate::clip_poly::resolve_polygon(points, state.frame.size);
                let mut pb = sk::PathBuilder::new();
                for (i, &(x, y)) in poly.iter().enumerate() {
                    if i == 0 {
                        pb.move_to(x, y);
                    } else {
                        pb.line_to(x, y);
                    }
                }
                pb.close();
                let rule = match fill_rule {
                    FillRule::NonZero => sk::FillRule::Winding,
                    FillRule::EvenOdd => sk::FillRule::EvenOdd,
                };
                if let Some(path) = pb.finish() {
                    mask.fill_path(&path, rule, true, transform);
                    return Some(mask);
                }
            }
            _ => {}
        }
    }
    if state.clips() {
        let mut mask = sk::Mask::new(pw, ph)?;
        if let Some(path) = rounded_rect_path(0.0, 0.0, w, h, state.radii()) {
            mask.fill_path(&path, sk::FillRule::Winding, true, transform);
            return Some(mask);
        }
    }
    None
}

fn paint_view_self(
    pm: &mut sk::PixmapMut<'_>,
    state: &ViewState,
    transform: sk::Transform,
    opacity: f32,
    _dark: bool,
    text_system: Option<&Arc<gpui::TextSystem>>,
    mask: Option<&sk::Mask>,
) {
    let (w, h) = (state.frame.size.width.0, state.frame.size.height.0);
    if w > 0.0 && h > 0.0 {
        let clip_text = state
            .style
            .effects
            .as_deref()
            .is_some_and(|e| e.background_clip_text);
        if !clip_text {
            let bg = state.background();
            let radii = state.radii();
            if let Some(path) = rounded_rect_path(0.0, 0.0, w, h, radii) {
                if !bg.is_transparent() {
                    let (r, g, b, a) = bg.to_f64();
                    let mut paint = sk::Paint::default();
                    paint.set_color_rgba8(
                        (r * 255.0).round() as u8,
                        (g * 255.0).round() as u8,
                        (b * 255.0).round() as u8,
                        (a as f32 * opacity * 255.0).round().clamp(0.0, 255.0) as u8,
                    );
                    paint.anti_alias = true;
                    pm.fill_path(&path, &paint, sk::FillRule::Winding, transform, mask);
                }
                if let Some(effects) = state.style.effects.as_deref()
                    && !effects.background_images.is_empty()
                {
                    let sampler = crate::decor::gradient::BackgroundSampler::new(
                        nsh_core::Color::TRANSPARENT,
                        &effects.background_images,
                        w,
                        h,
                        |c| {
                            let (r, g, b, a) = c.to_f64();
                            [r as f32, g as f32, b as f32, a as f32 * opacity]
                        },
                    );
                    if !sampler.is_empty()
                        && let Some(mut grad_pm) = sk::Pixmap::new(
                            w.ceil().clamp(1.0, 256.0) as u32,
                            h.ceil().clamp(1.0, 256.0) as u32,
                        )
                    {
                        let (gw, gh) = (grad_pm.width() as usize, grad_pm.height() as usize);
                        let data = grad_pm.data_mut();
                        for row in 0..gh {
                            let py = (row as f32 + 0.5) * h / gh as f32;
                            for col in 0..gw {
                                let px = (col as f32 + 0.5) * w / gw as f32;
                                let c = sampler.sample((px, py));
                                let p = (row * gw + col) * 4;
                                data[p] = (c[0] * 255.0).round().clamp(0.0, 255.0) as u8;
                                data[p + 1] = (c[1] * 255.0).round().clamp(0.0, 255.0) as u8;
                                data[p + 2] = (c[2] * 255.0).round().clamp(0.0, 255.0) as u8;
                                data[p + 3] = (c[3] * 255.0).round().clamp(0.0, 255.0) as u8;
                            }
                        }
                        let paint = sk::Paint {
                            shader: sk::Pattern::new(
                                grad_pm.as_ref(),
                                sk::SpreadMode::Pad,
                                sk::FilterQuality::Bilinear,
                                1.0,
                                sk::Transform::from_scale(w / gw as f32, h / gh as f32),
                            ),
                            anti_alias: true,
                            ..sk::Paint::default()
                        };
                        pm.fill_path(&path, &paint, sk::FillRule::Winding, transform, mask);
                    }
                }
            }
        }
    }
    paint_view_content(pm, state, transform, opacity, text_system, mask);
    if w > 0.0 && h > 0.0 {
        let borders = state.borders();
        if borders.is_visible() {
            let widths = borders.widths.to_array().map(|v| v.0);
            let width = widths.into_iter().fold(0.0f32, f32::max);
            let color = borders
                .colors
                .into_iter()
                .find(|c| !c.is_transparent())
                .unwrap_or(nsh_core::Color::TRANSPARENT);
            if width > 0.0
                && !color.is_transparent()
                && let Some(path) = rounded_rect_path(
                    width * 0.5,
                    width * 0.5,
                    (w - width).max(0.0),
                    (h - width).max(0.0),
                    state.radii().map(|r| (r - width * 0.5).max(0.0)),
                )
            {
                let (r, g, b, a) = color.to_f64();
                let mut paint = sk::Paint::default();
                paint.set_color_rgba8(
                    (r * 255.0).round() as u8,
                    (g * 255.0).round() as u8,
                    (b * 255.0).round() as u8,
                    (a as f32 * opacity * 255.0).round().clamp(0.0, 255.0) as u8,
                );
                paint.anti_alias = true;
                let stroke = sk::Stroke {
                    width,
                    ..sk::Stroke::default()
                };
                pm.stroke_path(&path, &paint, &stroke, transform, mask);
            }
        }
    }
}

fn paint_view_content(
    pm: &mut sk::PixmapMut<'_>,
    state: &ViewState,
    transform: sk::Transform,
    opacity: f32,
    text_system: Option<&Arc<gpui::TextSystem>>,
    mask: Option<&sk::Mask>,
) {
    if let Some(crate::image::SnapshotImage {
        image: img,
        frame,
        rect: (ix, iy, iw, ih),
        alpha,
    }) = crate::image::snapshot_image(state)
        && let Some(bytes) = img.as_bytes(frame)
    {
        let sz = img.size(frame);
        let (bw, bh) = (sz.width.0.max(0) as u32, sz.height.0.max(0) as u32);
        if bw > 0
            && bh > 0
            && let Some(mut img_pm) = sk::Pixmap::new(bw, bh)
        {
            // RenderImage stores straight BGRA -> convert to premultiplied RGBA for tiny-skia.
            let dst = img_pm.data_mut();
            for (s, d) in bytes
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = u16::from(s[3]);
                d[0] = ((u16::from(s[2]) * a + 127) / 255) as u8;
                d[1] = ((u16::from(s[1]) * a + 127) / 255) as u8;
                d[2] = ((u16::from(s[0]) * a + 127) / 255) as u8;
                d[3] = s[3];
            }
            let xform = transform.pre_concat(
                sk::Transform::from_translate(ix, iy)
                    .pre_concat(sk::Transform::from_scale(iw / bw as f32, ih / bh as f32)),
            );
            let paint = sk::PixmapPaint {
                opacity: opacity * alpha,
                quality: sk::FilterQuality::Bilinear,
                blend_mode: sk::BlendMode::SourceOver,
            };
            pm.draw_pixmap(0, 0, img_pm.as_ref(), &paint, xform, mask);
        }
    }
    crate::canvas::snapshot_canvas(state, text_system, pm, transform, opacity, mask);
    if let Some(system) = text_system {
        crate::text::snapshot_text(state, system, pm, transform, opacity, mask);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> Option<sk::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let pts = crate::decor::shape::rounded(
        crate::geom::rect(x, y, w, h),
        crate::decor::shape::circular(radii),
        2.0,
    );
    let mut pb = sk::PathBuilder::new();
    for (i, &(px, py)) in pts.iter().enumerate() {
        if i == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    pb.close();
    pb.finish()
}

/// A frame (premultiplied BGRA) as a GPUI image (straight BGRA) at
/// `opacity`; `None` when it is transparent.
fn upload(frame: &nsh_engine::shader::Frame, opacity: f32) -> Option<Arc<RenderImage>> {
    let mut buf = Vec::with_capacity(frame.width as usize * frame.height as usize * 4);
    let mut any = false;
    for p in frame.rows().flat_map(|row| row.as_chunks::<4>().0) {
        let a = p[3];
        if a == 0 {
            buf.extend_from_slice(&[0; 4]);
            continue;
        }
        any = true;
        let straight = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
        let alpha = (a as f32 * opacity).round() as u8;
        buf.extend_from_slice(&[straight(p[0]), straight(p[1]), straight(p[2]), alpha]);
    }
    if !any {
        return None;
    }
    let image = image::RgbaImage::from_raw(frame.width, frame.height, buf)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

fn upload_premul_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    opacity: f32,
) -> Option<Arc<RenderImage>> {
    let mut buf = Vec::with_capacity(bgra.len());
    let mut any = false;
    for p in bgra.as_chunks::<4>().0 {
        let a = p[3];
        if a == 0 {
            buf.extend_from_slice(&[0; 4]);
            continue;
        }
        any = true;
        let straight = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
        let alpha = (a as f32 * opacity).round() as u8;
        buf.extend_from_slice(&[straight(p[0]), straight(p[1]), straight(p[2]), alpha]);
    }
    if !any {
        return None;
    }
    let image = image::RgbaImage::from_raw(width, height, buf)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

/// Isolate a subtree when the effect needs the rendered pixels. Ordinary
/// views and simple color filters continue through GPUI's normal drawing path.
pub(crate) fn draw_group(cx: &mut DrawCx<'_>, view: &NshView) -> bool {
    let state = view.state();
    let mode = state.style.blend_mode;
    let e = state.style.effects.as_deref();
    let masks = e.map_or(&[][..], |e| e.mask_images.as_slice());
    let filters = e.map_or(&[][..], |e| e.filters.as_slice());
    let backdrop = e.map_or(&[][..], |e| e.backdrop_filters.as_slice());
    let blend = mode != nsh_core::BlendMode::Normal;
    let blur = filters
        .iter()
        .any(|f| matches!(f,nsh_core::Filter::Blur(r) if r.0>0.));
    if !blend && !blur && backdrop.is_empty() && masks.is_empty() {
        return false;
    }
    let size = state.frame.size;
    let (w, h) = (size.width.0, size.height.0);
    if w <= 0. || h <= 0. || cx.culled() {
        return true;
    }
    // Keep the transparent border of unbounded blurs so pixels can spread
    // outside the view rather than being clamped to its first/last texel.
    let overflow = if !state.clips()
        && state.style.clip_path().is_none()
        && !blend
        && backdrop.is_empty()
        && masks.is_empty()
    {
        Points(
            filters
                .iter()
                .map(|f| match f {
                    nsh_core::Filter::Blur(r) => 3. * r.0.max(0.),
                    nsh_core::Filter::DropShadow {
                        offset_x,
                        offset_y,
                        blur,
                        ..
                    } => 3. * blur.0.max(0.) + offset_x.0.abs().max(offset_y.0.abs()),
                    _ => 0.,
                })
                .sum::<f32>()
                .ceil()
                .min(256.),
        )
    } else {
        Points::ZERO
    };
    let Some((pw, ph, scale)) = snapshot_dimensions(size, overflow, cx.scale) else {
        return false;
    };
    let system = cx.app.text_system().clone();
    let back = if blend || !backdrop.is_empty() {
        let Some(surface) = Surface::all_live()
            .into_iter()
            .find(|s| s.view(view.id()).as_ref() == Some(view))
        else {
            return false;
        };
        let Some(pixels) = snapshot_backdrop(
            &surface,
            view,
            size,
            Points::ZERO,
            cx.scale,
            cx.dark,
            Some(&system),
        ) else {
            return false;
        };
        Some(pixels.bgra)
    } else {
        None
    };
    let Some(mut group) = snapshot_view_box(
        view,
        size,
        overflow,
        cx.scale,
        cx.dark,
        Some(&system),
        Capture::Group,
    ) else {
        return false;
    };
    let clip = build_view_clip_mask(pw, ph, &state, sk::Transform::from_scale(scale, scale));
    let opacity = cx.opacity * state.opacity();
    let sampler = crate::decor::gradient::BackgroundSampler::new(
        nsh_core::Color::TRANSPARENT,
        masks,
        w,
        h,
        |c| [0., 0., 0., f32::from(c.0 as u8) / 255.],
    );
    let mut key = FxHasher::default();
    key.write(b"nsh:group");
    key.write_u32(pw);
    key.write_u32(ph);
    key.write_u32(scale.to_bits());
    key.write(&group.bgra);
    if let Some(b) = &back {
        key.write(b);
    }
    key.write(mode.name().as_bytes());
    key.write(format!("{filters:?}{backdrop:?}{:?}", cx.matrix).as_bytes());
    key.write_u32(opacity.to_bits());
    if let Some(mask) = &clip {
        key.write(mask.data());
    }
    sampler.hash_into(&mut key);
    let matrix = cx.matrix;
    let image = crate::decor::gradient::cached_image(cx, key.finish(), || {
        let mut fg = crate::composition::Layer::from_bgra(pw, ph, std::mem::take(&mut group.bgra))?;
        fg.filters(filters, scale);
        if let Some(bytes) = back {
            let mut bg = crate::composition::Layer::from_bgra(pw, ph, bytes)?;
            bg.filters(backdrop, scale);
            bg.over(&fg, mode);
            fg = bg;
        }
        if !masks.is_empty() {
            fg.mask(|x, y| sampler.sample(((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale))[3]);
        }
        if let Some(mask) = &clip {
            fg.mask(|x, y| f32::from(mask.data()[(y * pw + x) as usize]) / 255.);
        }
        if let Some(m) = matrix {
            fg.matrix(&m);
        }
        Some(RenderImage::new(vec![image::Frame::new(
            fg.straight_bgra(opacity),
        )]))
    });
    let Some(image) = image else {
        return false;
    };
    {
        let ov = overflow.0;
        let placed = cx.rect(-ov, -ov, w + ov * 2., h + ov * 2.);
        let radii = if ov > 0. || clip.is_some() {
            [0.; 4]
        } else {
            state.radii()
        };
        let (bounds, corners) = cx.clip_rounded(
            placed,
            Corners {
                top_left: gpui::px(radii[0]),
                top_right: gpui::px(radii[1]),
                bottom_right: gpui::px(radii[2]),
                bottom_left: gpui::px(radii[3]),
            },
        );
        cx.paint(|window, _| {
            let _ = window.paint_image(bounds, placed, corners, image, 0, false);
        });
    }
    true
}
