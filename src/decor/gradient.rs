//! Gradient backgrounds: CSS's linear, radial and conic gradients (and
//! their repeating forms).
//!
//! GPUI's own gradients have two stops and are linear only, so a gradient
//! is drawn into an image once (on the CPU, interpolating premultiplied
//! colors as CSS does) and painted with `paint_image`, which rounds its
//! corners like a quad. Images are kept by what they look like: redrawing
//! a view, or another with the same gradient and size, makes nothing new.
//! The pass's opacity and color filters are in the image's colors (GPUI's
//! image opacity is not public), so a gradient whose opacity animates is
//! drawn again each frame; images are at most [`MAX_SIDE`] pixels a side,
//! stretched beyond (a gradient has no detail finer than its stops), and
//! repeating ones at most [`MAX_REPEATING_SIDE`].
//!
//! A rotated, skewed or projected view cannot paint an image in its plane:
//! its gradient is filled as bands of solid color (strips across a linear
//! gradient, rings of a radial one, wedges of a conic one), cut to the
//! rounded box.

use std::{cell::RefCell, hash::Hasher, sync::Arc};

use gpui::{Bounds, Pixels, RenderImage};
use nsh_core::{
    Color, Gradient, GradientKind, GradientSize,
    canvas::FillRule,
    geometry::{Points, Radians, Size, deg},
};
use rustc_hash::{FxHashMap, FxHasher};
use tiny_skia as sk;

use super::shape::{self, Pt, circular, clip_convex};
use crate::{
    geom::rect,
    render::{DrawCx, PolyClip, corners},
};

/// Most pixels along a side of a gradient's image.
const MAX_SIDE: f32 = 768.0;

/// Most pixels along a side of a repeating gradient's image: its bands
/// are as fine as their period (a 1 px hatch line), so stretching the
/// image would blur and widen them.
const MAX_REPEATING_SIDE: f32 = 4096.0;

/// How many images are kept before those not drawn lately are let go.
const MAX_KEPT: usize = 96;

/// How many drawing passes an image stays after it was last drawn. An
/// image drawn in the current pass (or one GPUI may still show from a
/// recent frame) must stay in the atlas: freeing it would let an image
/// made later reuse its tile, which the earlier sprite then shows.
const KEEP_PASSES: u64 = 120;

/// Gradient images by content, with the drawing pass they were last drawn
/// in.
#[derive(Default)]
struct Kept {
    pass: u64,
    images: FxHashMap<u64, (Arc<RenderImage>, u64)>,
}

impl Kept {
    /// The image kept under `key`, marked drawn in this pass.
    fn get(&mut self, key: u64) -> Option<Arc<RenderImage>> {
        let pass = self.pass;
        self.images.get_mut(&key).map(|(image, used)| {
            *used = pass;
            image.clone()
        })
    }

    /// Keeps `image` under `key`; returns the images let go to make room
    /// (none drawn in the last [`KEEP_PASSES`] passes: over the limit
    /// while all are recent, more are kept).
    fn insert(&mut self, key: u64, image: Arc<RenderImage>) -> Vec<Arc<RenderImage>> {
        let mut dropped = Vec::new();
        if self.images.len() >= MAX_KEPT {
            let pass = self.pass;
            self.images.retain(|_, (image, used)| {
                let keep = *used + KEEP_PASSES >= pass;
                if !keep {
                    dropped.push(image.clone());
                }
                keep
            });
        }
        self.images.insert(key, (image, self.pass));
        dropped
    }
}

thread_local! {
    static KEPT: RefCell<Kept> = RefCell::new(Kept::default());
}

/// Where in a gradient each point of the box is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Geometry {
    /// Along the line from `a` (0) to `b` (1).
    Linear { a: Pt, b: Pt },
    /// Out from `c` to the ellipse with radii `r` (1).
    Radial { c: Pt, r: Pt },
    /// Around `c`, a turn clockwise from `from` degrees.
    Conic { c: Pt, from: f32 },
}

impl Geometry {
    fn of(kind: GradientKind, w: f32, h: f32) -> Geometry {
        match kind {
            GradientKind::Radial { circle, size, x, y } => {
                let c = (x.0 * w, y.0 * h);
                let (rx, ry) = radial_radii(circle, size, c.0, c.1, w, h);
                Geometry::Radial {
                    c,
                    r: (rx.max(0.01), ry.max(0.01)),
                }
            }
            GradientKind::Conic { from, x, y } => Geometry::Conic {
                c: (x.0 * w, y.0 * h),
                from: from.to_degrees(),
            },
            kind => {
                let angle = kind
                    .linear_angle(Size::new(Points(w), Points(h)))
                    .unwrap_or(deg(180.0));
                let (a, b) = linear_line(angle, w, h);
                Geometry::Linear { a, b }
            }
        }
    }

    /// Where `p` is in the gradient (stop positions' units).
    fn t(&self, p: Pt) -> f32 {
        match *self {
            Geometry::Linear { a, b } => {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len2 = dx * dx + dy * dy;
                if len2 <= 0.0 {
                    return 0.0;
                }
                ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2
            }
            Geometry::Radial { c, r } => ((p.0 - c.0) / r.0).hypot((p.1 - c.1) / r.1),
            Geometry::Conic { c, from } => conic_t(p.0 - c.0, p.1 - c.1, from),
        }
    }
}

/// A gradient's colors: premultiplied stops, sorted.
struct Ramp {
    stops: Vec<([f32; 4], f32)>,
    repeating: bool,
}

impl Ramp {
    /// The ramp of `g` over a `w` x `h` box, its colors passed through
    /// `color` (the pass's filters and opacity, as straight RGBA).
    fn new(g: &Gradient, w: f32, h: f32, color: impl Fn(Color) -> [f32; 4]) -> Ramp {
        let resolved = g.resolved_stops(Size::new(Points(w), Points(h)));
        let stops: Vec<([f32; 4], f32)> = resolved
            .iter()
            .map(|&(c, p)| {
                let [r, g, b, a] = color(c);
                ([r * a, g * a, b * a, a], p.0)
            })
            .collect();
        let period = match (stops.first(), stops.last()) {
            (Some(f), Some(l)) => l.1 - f.1,
            _ => 0.0,
        };
        Ramp {
            stops,
            repeating: g.repeating && period > 1e-4,
        }
    }

    /// The premultiplied color at `t`.
    fn at(&self, t: f32) -> [f32; 4] {
        let stops = &self.stops;
        let Some(&(first, p0)) = stops.first() else {
            return [0.0; 4];
        };
        let t = if self.repeating {
            let last = stops[stops.len() - 1].1;
            p0 + (t - p0).rem_euclid(last - p0)
        } else {
            t
        };
        if t <= p0 {
            return first;
        }
        for pair in stops.windows(2) {
            let ((a, pa), (b, pb)) = (pair[0], pair[1]);
            if t <= pb {
                let k = if pb - pa > 1e-6 {
                    (t - pa) / (pb - pa)
                } else {
                    1.0
                };
                return std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k);
            }
        }
        stops[stops.len() - 1].0
    }
}

/// A premultiplied color as straight BGRA bytes (GPUI's images).
fn bgra(c: [f32; 4]) -> [u8; 4] {
    let a = c[3].clamp(0.0, 1.0);
    let ch = |v: f32| {
        let straight = if a > 0.0 { v / a } else { 0.0 };
        (straight * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [ch(c[2]), ch(c[1]), ch(c[0]), (a * 255.0).round() as u8]
}

/// A premultiplied color as nsh's (straight RGBA).
fn straight(c: [f32; 4]) -> Color {
    let [b, g, r, a] = bgra(c);
    Color(u32::from_be_bytes([r, g, b, a]))
}

/// Prepared CSS background color + stacked gradients for sampling at
/// points in the owning view's box coordinates (`backgroundClip: "text"`
/// and offscreen shader snapshots).
pub(crate) struct BackgroundSampler {
    base: [f32; 4],
    layers: Vec<(Geometry, Ramp)>,
}

impl BackgroundSampler {
    /// Builds a sampler for `bg` and `gradients` (CSS order: topmost first)
    /// over a `w` × `h` box, transforming colors through `color`.
    pub(crate) fn new(
        bg: Color,
        gradients: &[Gradient],
        w: f32,
        h: f32,
        color: impl Fn(Color) -> [f32; 4],
    ) -> Self {
        let [r, g, b, a] = color(bg);
        let base = [r * a, g * a, b * a, a];
        let mut layers = Vec::with_capacity(gradients.len());
        if w > 0.0 && h > 0.0 {
            for grad in gradients.iter().rev() {
                if grad.stops.len() >= 2 {
                    layers.push((Geometry::of(grad.kind, w, h), Ramp::new(grad, w, h, &color)));
                }
            }
        }
        Self { base, layers }
    }

    /// True when neither background color nor any gradient paints visible
    /// pixels.
    pub(crate) fn is_empty(&self) -> bool {
        self.base[3] <= 0.0 && self.layers.is_empty()
    }

    /// Samples premultiplied RGBA at point `p` in box coordinates.
    pub(crate) fn sample(&self, p: Pt) -> [f32; 4] {
        let mut out = self.base;
        for (geom, ramp) in &self.layers {
            let src = ramp.at(geom.t(p));
            let inv = 1.0 - src[3];
            out = [
                src[0] + out[0] * inv,
                src[1] + out[1] * inv,
                src[2] + out[2] * inv,
                src[3] + out[3] * inv,
            ];
        }
        out
    }

    /// Hashes the sampler's colors and geometry for atlas caching.
    pub(crate) fn hash_into(&self, hasher: &mut FxHasher) {
        for v in self.base {
            hasher.write_u32(v.to_bits());
        }
        hasher.write_usize(self.layers.len());
        for (geom, ramp) in &self.layers {
            hash_geometry(hasher, *geom);
            hasher.write_u8(ramp.repeating as u8);
            for (c, p) in &ramp.stops {
                for v in c.iter().chain([p]) {
                    hasher.write_u32(v.to_bits());
                }
            }
        }
    }
}

/// Converts a premultiplied RGBA color modulated by an 8-bit coverage `mask`
/// into straight BGRA bytes for GPUI `RenderImage`.
pub(crate) fn bgra_with_mask(c: [f32; 4], mask: u8) -> [u8; 4] {
    if mask == 0 {
        return [0; 4];
    }
    let m = f32::from(mask) / 255.0;
    bgra([c[0] * m, c[1] * m, c[2] * m, c[3] * m])
}

/// Looks up or inserts a cached `RenderImage` under `key`, releasing any
/// evicted images from GPUI's texture atlas.
pub(crate) fn cached_image(
    cx: &mut DrawCx<'_>,
    key: u64,
    make: impl FnOnce() -> Option<RenderImage>,
) -> Option<Arc<RenderImage>> {
    let result = KEPT.with_borrow_mut(|kept| {
        if let Some(image) = kept.get(key) {
            return Some((image, Vec::new()));
        }
        let image = Arc::new(make()?);
        let dropped = kept.insert(key, image.clone());
        Some((image, dropped))
    });
    let (image, dropped) = result?;
    for old in dropped {
        cx.app.drop_image(old, Some(&mut *cx.window));
    }
    Some(image)
}

/// Hashes `placed` and all active `PolyClip`s into `hasher`.
pub(crate) fn hash_poly_clips(hasher: &mut FxHasher, placed: Bounds<Pixels>, clips: &[PolyClip]) {
    hasher.write_usize(clips.len());
    if clips.is_empty() {
        return;
    }
    for v in [
        f32::from(placed.origin.x),
        f32::from(placed.origin.y),
        f32::from(placed.size.width),
        f32::from(placed.size.height),
    ] {
        hasher.write_u32(v.to_bits());
    }
    for clip in clips {
        hasher.write_u8(match clip.fill_rule {
            FillRule::NonZero => 0,
            FillRule::EvenOdd => 1,
        });
        hasher.write_usize(clip.outline.len());
        for &(x, y) in clip.outline.iter() {
            hasher.write_u32(x.to_bits());
            hasher.write_u32(y.to_bits());
        }
    }
}

/// Multiplies the alpha channel of a straight BGRA pixel buffer `buf`
/// (`size.0 × size.1`) by anti-aliased `tiny-skia` masks for every active
/// `PolyClip` mapped from window coordinates into `placed`.
pub(crate) fn apply_poly_mask(
    buf: &mut [u8],
    size: (u32, u32),
    placed: Bounds<Pixels>,
    clips: &[PolyClip],
) {
    if clips.is_empty() || size.0 == 0 || size.1 == 0 {
        return;
    }
    let bw = f32::from(placed.size.width);
    let bh = f32::from(placed.size.height);
    if bw <= 0.0 || bh <= 0.0 {
        return;
    }
    let bx = f32::from(placed.origin.x);
    let by = f32::from(placed.origin.y);
    let sx = size.0 as f32 / bw;
    let sy = size.1 as f32 / bh;
    for clip in clips {
        let Some(mut mask) = sk::Mask::new(size.0, size.1) else {
            return;
        };
        let mut pb = sk::PathBuilder::new();
        let mut first = true;
        for &(wx, wy) in clip.outline.iter() {
            let px = (wx - bx) * sx;
            let py = (wy - by) * sy;
            if first {
                pb.move_to(px, py);
                first = false;
            } else {
                pb.line_to(px, py);
            }
        }
        pb.close();
        let rule = match clip.fill_rule {
            FillRule::NonZero => sk::FillRule::Winding,
            FillRule::EvenOdd => sk::FillRule::EvenOdd,
        };
        if let Some(path) = pb.finish() {
            mask.fill_path(&path, rule, true, sk::Transform::identity());
        }
        let data = mask.data();
        for (px, &cov) in buf.as_chunks_mut::<4>().0.iter_mut().zip(data.iter()) {
            if cov == 0 {
                px.copy_from_slice(&[0, 0, 0, 0]);
            } else if cov < 255 {
                let a = (u16::from(px[3]) * u16::from(cov) + 127) / 255;
                px[3] = a as u8;
                if px[3] == 0 {
                    px.copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
}

fn hash_geometry(hasher: &mut FxHasher, geometry: Geometry) {
    let floats: [f32; 6] = match geometry {
        Geometry::Linear { a, b } => [0.0, a.0, a.1, b.0, b.1, 0.0],
        Geometry::Radial { c, r } => [1.0, c.0, c.1, r.0, r.1, 0.0],
        Geometry::Conic { c, from } => [2.0, c.0, c.1, from, 0.0, 0.0],
    };
    for v in floats {
        hasher.write_u32(v.to_bits());
    }
}

/// A drawing pass starts (images drawn in recent passes are kept).
pub(crate) fn new_pass() {
    KEPT.with_borrow_mut(|kept| kept.pass += 1);
}

/// Draws gradient `g` over the view's `w` x `h` box with corner `radii`
/// (current coordinates).
pub(crate) fn draw(cx: &mut DrawCx<'_>, g: &Gradient, w: f32, h: f32, radii: [f32; 4]) {
    if g.stops.len() < 2 || w <= 0.0 || h <= 0.0 || cx.culled() {
        return;
    }
    let color = |c: Color| {
        let rgba = gpui::Rgba::from(cx.color(c));
        [rgba.r, rgba.g, rgba.b, rgba.a]
    };
    let ramp = Ramp::new(g, w, h, color);
    let geometry = Geometry::of(g.kind, w, h);
    if cx.axis_aligned() {
        draw_image(cx, &ramp, geometry, w, h, radii);
    } else {
        draw_bands(cx, &ramp, geometry, w, h, radii);
    }
}

/// Paints the gradient as an image (axis-aligned views).
fn draw_image(
    cx: &mut DrawCx<'_>,
    ramp: &Ramp,
    geometry: Geometry,
    w: f32,
    h: f32,
    radii: [f32; 4],
) {
    let b = cx.rect(0.0, 0.0, w, h);
    let max = if ramp.repeating {
        MAX_REPEATING_SIDE
    } else {
        MAX_SIDE
    };
    let size = (
        (f32::from(b.size.width) * cx.scale).clamp(1.0, max).ceil() as u32,
        (f32::from(b.size.height) * cx.scale).clamp(1.0, max).ceil() as u32,
    );
    let poly_clips = cx.poly_clips().to_vec();
    let key = image_key(ramp, geometry, w, h, size, b, &poly_clips);
    let Some(image) = cached_image(cx, key, || {
        rasterize(ramp, geometry, w, h, size, b, &poly_clips)
    }) else {
        return;
    };
    let k = cx.transform_scale();
    let (visible, radii) = cx.clip_rounded(b, corners(radii, k));
    cx.paint(|window, _| {
        if let Err(err) = window.paint_image(visible, b, radii, image, 0, false) {
            log::debug!("decor: gradient not drawn: {err}");
        }
    });
}

/// The key of a gradient image: everything its pixels depend on.
fn image_key(
    ramp: &Ramp,
    geometry: Geometry,
    w: f32,
    h: f32,
    size: (u32, u32),
    placed: Bounds<Pixels>,
    clips: &[PolyClip],
) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write_u32(size.0);
    hasher.write_u32(size.1);
    hash_geometry(&mut hasher, geometry);
    for v in [w, h] {
        hasher.write_u32(v.to_bits());
    }
    hasher.write_u8(ramp.repeating as u8);
    for (c, p) in &ramp.stops {
        for v in c.iter().chain([p]) {
            hasher.write_u32(v.to_bits());
        }
    }
    hash_poly_clips(&mut hasher, placed, clips);
    hasher.finish()
}

/// The gradient over a `w` x `h` box drawn into an image of `size` pixels.
fn rasterize(
    ramp: &Ramp,
    geometry: Geometry,
    w: f32,
    h: f32,
    size: (u32, u32),
    placed: Bounds<Pixels>,
    clips: &[PolyClip],
) -> Option<RenderImage> {
    let (pw, ph) = (size.0 as usize, size.1 as usize);
    let mut buf = vec![0u8; pw * ph * 4];
    let point = |col: usize, row: usize| {
        (
            (col as f32 + 0.5) * w / pw as f32,
            (row as f32 + 0.5) * h / ph as f32,
        )
    };
    let fill_row = |row: usize, buf: &mut [u8]| {
        for col in 0..pw {
            let px = bgra(ramp.at(geometry.t(point(col, row))));
            buf[(row * pw + col) * 4..][..4].copy_from_slice(&px);
        }
    };
    match geometry {
        // Rows of a gradient running across the box are all the same.
        Geometry::Linear { a, b } if (a.1 - b.1).abs() < 1e-4 => {
            fill_row(0, &mut buf);
            let (first, rest) = buf.split_at_mut(pw * 4);
            for row in rest.chunks_exact_mut(pw * 4) {
                row.copy_from_slice(first);
            }
        }
        // As are the pixels of each row of one running down it.
        Geometry::Linear { a, b } if (a.0 - b.0).abs() < 1e-4 => {
            for row in 0..ph {
                let px = bgra(ramp.at(geometry.t(point(0, row))));
                for col in 0..pw {
                    buf[(row * pw + col) * 4..][..4].copy_from_slice(&px);
                }
            }
        }
        _ => {
            for row in 0..ph {
                fill_row(row, &mut buf);
            }
        }
    }
    if !clips.is_empty() {
        apply_poly_mask(&mut buf, size, placed, clips);
    }
    let image = image::RgbaImage::from_raw(size.0, size.1, buf)?;
    Some(RenderImage::new(vec![image::Frame::new(image)]))
}

/// Fills the gradient as bands of solid color cut to the rounded box
/// (views that are not axis-aligned).
fn draw_bands(
    cx: &mut DrawCx<'_>,
    ramp: &Ramp,
    geometry: Geometry,
    w: f32,
    h: f32,
    radii: [f32; 4],
) {
    let px = cx.transform_scale() * cx.scale;
    let shape = shape::rounded(rect(0.0, 0.0, w, h), circular(radii), px);
    let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    let ts = corners.map(|p| geometry.t(p));
    let (lo, hi) = ts
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), &t| (lo.min(t), hi.max(t)));
    let diagonal = w.hypot(h);
    match geometry {
        Geometry::Linear { a, b } => {
            let n = ((diagonal * px / 3.0) as usize).clamp(8, 128);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            // A long side across the line, and the line's point at `t`.
            let len = dx.hypot(dy).max(1e-6);
            let across = (-dy / len * diagonal * 2.0, dx / len * diagonal * 2.0);
            let at = |t: f32| (a.0 + dx * t, a.1 + dy * t);
            let overlap = 1.0 / (len * px);
            for i in 0..n {
                let (t0, t1) = (
                    lo + (hi - lo) * i as f32 / n as f32,
                    lo + (hi - lo) * (i + 1) as f32 / n as f32,
                );
                // Each band reaches a pixel into the next, which covers the
                // seam antialiasing would leave between them.
                let (p0, p1) = (at(t0), at(t1 + overlap));
                let band = [
                    (p0.0 - across.0, p0.1 - across.1),
                    (p1.0 - across.0, p1.1 - across.1),
                    (p1.0 + across.0, p1.1 + across.1),
                    (p0.0 + across.0, p0.1 + across.1),
                ];
                let part = clip_convex(&shape, &band);
                cx.fill_contours(&[part], straight(ramp.at((t0 + t1) / 2.0)));
            }
        }
        Geometry::Radial { c, r } => {
            let n = ((hi * r.0.max(r.1) * px / 3.0) as usize).clamp(8, 96);
            let ellipse = |t: f32| -> Vec<Pt> {
                let k = shape::circle((0.0, 0.0), 1.0, (t * r.0.max(r.1) * px).max(1.0));
                k.into_iter()
                    .map(|(x, y)| (c.0 + x * r.0 * t, c.1 + y * r.1 * t))
                    .collect()
            };
            let overlap = 1.0 / (r.0.max(r.1) * px);
            let mut inner: Vec<Pt> = Vec::new();
            for i in 0..n {
                let (t0, t1) = (hi * i as f32 / n as f32, hi * (i + 1) as f32 / n as f32);
                // Each ring reaches a pixel into the next (covering the seam
                // between them); the last one past the corners.
                let reach = if i + 1 == n { t1 * 1.05 } else { t1 + overlap };
                let mut ring = vec![clip_convex(&shape, &ellipse(reach))];
                if !inner.is_empty() {
                    ring.push(clip_convex(&shape, &inner));
                }
                cx.fill_contours(&ring, straight(ramp.at((t0 + t1) / 2.0)));
                inner = ellipse(t1);
            }
        }
        Geometry::Conic { c, from } => {
            let n = 90;
            let reach = diagonal * 2.0;
            for i in 0..n {
                let (t0, t1) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
                // `t` turns clockwise from `from`, 0 pointing up.
                let dir = |t: f32| {
                    let a = (from + t * 360.0).to_radians();
                    (c.0 + a.sin() * reach, c.1 - a.cos() * reach)
                };
                // A little past the next wedge, over the seam between them.
                let wedge = [c, dir(t0), dir(t1 + 0.002)];
                let part = clip_convex(&shape, &wedge);
                cx.fill_contours(&[part], straight(ramp.at((t0 + t1) / 2.0)));
            }
        }
    }
}

/// Where a conic gradient is at offset `(dx, dy)` from its center
/// (`0..1`, a turn clockwise from `from` degrees, 0 pointing up).
fn conic_t(dx: f32, dy: f32, from: f32) -> f32 {
    let deg = dx.atan2(-dy).to_degrees();
    ((deg - from) / 360.0).rem_euclid(1.0)
}

/// The ends of a CSS linear gradient line at `angle` (0 up, clockwise)
/// through the center of a `w` x `h` box: long enough that the corners
/// get the end colors.
fn linear_line(angle: Radians, w: f32, h: f32) -> (Pt, Pt) {
    let (s, c) = angle.sin_cos();
    let len = (w * s).abs() + (h * c).abs();
    let (dx, dy) = (s * len / 2.0, -c * len / 2.0);
    let (cx, cy) = (w / 2.0, h / 2.0);
    ((cx - dx, cy - dy), (cx + dx, cy + dy))
}

/// The horizontal and vertical radii of a radial gradient's ending shape
/// centered at `(cx, cy)` in a `w` x `h` box.
fn radial_radii(circle: bool, size: GradientSize, cx: f32, cy: f32, w: f32, h: f32) -> (f32, f32) {
    let near = (cx.min(w - cx).abs(), cy.min(h - cy).abs());
    let far = (cx.max(w - cx).abs(), cy.max(h - cy).abs());
    if circle {
        let r = match size {
            GradientSize::ClosestSide => near.0.min(near.1),
            GradientSize::FarthestSide => far.0.max(far.1),
            GradientSize::ClosestCorner => near.0.hypot(near.1),
            GradientSize::FarthestCorner => far.0.hypot(far.1),
        };
        return (r, r);
    }
    // An ellipse to a corner keeps the side ellipse's aspect ratio.
    let s = std::f32::consts::SQRT_2;
    match size {
        GradientSize::ClosestSide => near,
        GradientSize::FarthestSide => far,
        GradientSize::ClosestCorner => (near.0 * s, near.1 * s),
        GradientSize::FarthestCorner => (far.0 * s, far.1 * s),
    }
}
