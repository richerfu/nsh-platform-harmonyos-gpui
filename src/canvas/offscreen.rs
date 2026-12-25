//! `Command::RenderCanvas` (`OffscreenCanvas`'s `convertToBlob`): a drawing
//! replayed as a canvas view's is ([`record`]), into pixmaps of its own on
//! a thread of its own, and encoded as PNG. The images it names load
//! first, on the main thread, through the canvas' loader ([`load_image`]);
//! the image goes to the engine as one root [`EventKind::CanvasImage`],
//! from the main thread's queue ([`crate::rt::invoke`]).
//!
//! The replay is the on-screen one with the view's transform the scale
//! alone (y down, `scale` pixels per point, animated values at 0), into
//! one pixmap the size of the image: glyphs drawn as GPUI glyphs on screen
//! (those without an outline: emoji, fonts whose file is not found) are
//! not in the image, so the drawing never splits into layers. Only what
//! needs pixels of its own allocates more, sized to what it touches: a
//! shadow, a composite operation other than `source-over`, a gradient.
//! Text waits for the system's fonts to be found.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::WindowTextSystem;
use nsh_core::{
    EventKind, EventPayload, ROOT_ID,
    canvas::{
        CanvasOp, Drawing,
        render::{ImageFormat, RenderFailure},
    },
};
use rustc_hash::FxHashMap;
use tiny_skia as sk;

use super::{IRect, Key, Replay, load_image, wait_for_fonts_here};
use crate::surface::Surface;

type Images = FxHashMap<Arc<str>, Option<super::CanvasBitmap>>;

/// The longest a render waits for the system's fonts.
const FONTS_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Renders `drawing` into a `width` × `height` pixel image at `scale`
/// pixels per point and answers request `id`.
pub(crate) fn render(
    surface: &Rc<Surface>,
    id: u32,
    drawing: Arc<Drawing>,
    (width, height): (u32, u32),
    scale: f32,
    format: ImageFormat,
) {
    let key = surface.key();
    // Without the app's (a surface not drawn yet), text draws no glyphs.
    let system =
        surface.text_system.borrow().clone().unwrap_or_else(|| {
            Arc::new(gpui::TextSystem::new(Arc::new(gpui::NoopTextSystem::new())))
        });
    let mut uris: Vec<Arc<str>> = drawing.images().map(|i| i.uri.clone()).collect();
    uris.sort_unstable();
    uris.dedup();
    let job = move |images: Images| {
        let job = Job {
            drawing,
            images,
            system,
            width,
            height,
            scale,
            format,
        };
        let answer = move |result: Result<Vec<u8>, RenderFailure>| {
            crate::rt::invoke(move || {
                if let Some(surface) = Surface::by_key(key) {
                    surface.event(
                        ROOT_ID,
                        EventKind::CanvasImage,
                        EventPayload::CanvasImage { id, result },
                    );
                }
            });
        };
        let spawned = std::thread::Builder::new()
            .name("nsh-canvas-offscreen".into())
            .spawn(move || answer(job.encode()));
        if let Err(e) = spawned {
            answer(Err(format!(
                "cannot start a thread to render the canvas: {e}"
            )
            .into()));
        }
    };
    if uris.is_empty() {
        job(Images::default());
        return;
    }
    let waiting = Rc::new(RefCell::new((uris.len(), Images::default(), Some(job))));
    for uri in uris {
        let waiting = waiting.clone();
        let key = uri.clone();
        load_image(surface, &uri, scale, move |result| {
            let mut w = waiting.borrow_mut();
            let image = result
                .inspect_err(|e| log::warn!("offscreen canvas: {e}"))
                .ok();
            w.1.insert(key, image);
            w.0 -= 1;
            if w.0 == 0
                && let Some(job) = w.2.take()
            {
                let images = std::mem::take(&mut w.1);
                drop(w);
                job(images);
            }
        });
    }
}

/// What a background thread paints and encodes.
struct Job {
    drawing: Arc<Drawing>,
    images: Images,
    /// The app's text system (fonts are resolved and text shaped in it).
    system: Arc<gpui::TextSystem>,
    width: u32,
    height: u32,
    scale: f32,
    format: ImageFormat,
}

impl Job {
    fn encode(self) -> Result<Vec<u8>, RenderFailure> {
        let format = self.format;
        let pixmap = self.paint()?;
        encode(pixmap, format)
    }

    /// The drawing replayed into a transparent pixmap, y down, `scale`
    /// pixels per point (premultiplied); [`RenderFailure::TooLarge`] when
    /// the memory for it, or for a layer of its size, could not be
    /// allocated.
    fn paint(self) -> Result<sk::Pixmap, RenderFailure> {
        let text =
            |op: &CanvasOp| matches!(op, CanvasOp::FillText { .. } | CanvasOp::StrokeText { .. });
        if self.drawing.ops.iter().any(text) {
            wait_for_fonts_here(FONTS_LIMIT);
        }
        let s = self.scale;
        let key = Key {
            linear: [s, 0.0, 0.0, s],
            scale: s,
            size: (self.width as f32 / s, self.height as f32 / s),
        };
        let (width, height) = (self.width, self.height);
        let too_large = || {
            RenderFailure::TooLarge(format!(
                "the system could not allocate a {width}×{height} bitmap"
            ))
        };
        let region = IRect {
            x0: 0,
            y0: 0,
            x1: i32::try_from(width).map_err(|_| too_large())?,
            y1: i32::try_from(height).map_err(|_| too_large())?,
        };
        let shaping = WindowTextSystem::new(self.system.clone());
        let text = (&shaping, &self.system);
        // Without GPUI's glyphs, everything paints into the one pixmap the
        // replay starts with: no layer of its own per run of glyphs.
        let mut replay = Replay::new(&[], &self.images, text, key, region, (0.0, 0.0), false);
        for op in &self.drawing.ops {
            replay.op(op);
        }
        if replay.out_of_memory {
            return Err(too_large());
        }
        replay
            .pixmap
            .take()
            .ok_or_else(|| "the canvas could not be drawn".into())
    }
}

/// `pixmap` (premultiplied) encoded as `format`, its pixels made straight
/// in place (no second copy of a large image).
fn encode(pixmap: sk::Pixmap, format: ImageFormat) -> Result<Vec<u8>, RenderFailure> {
    let format = match format {
        ImageFormat::Png => image::ImageFormat::Png,
        other => return Err(format!("unsupported image format {other:?}").into()),
    };
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = pixmap.take();
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = p[3];
        if a != 0 && a != 255 {
            let c =
                sk::PremultipliedColorU8::from_rgba(p[0], p[1], p[2], a).map(|c| c.demultiply());
            if let Some(c) = c {
                *p = [c.red(), c.green(), c.blue(), a];
            }
        }
    }
    let image =
        image::RgbaImage::from_raw(width, height, rgba).ok_or("the image could not be encoded")?;
    let mut out = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut out, format)
        .map_err(|e| RenderFailure::from(format!("the image could not be encoded: {e}")))?;
    Ok(out.into_inner())
}
