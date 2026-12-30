//! Render app-owned GPU views off the UI thread. One worker and device are
//! shared by a surface's views and released with the last view. A view has
//! at most one frame in flight, and GPUI keeps drawing the previous image.
mod device;

use crate::{image::Texture, render::DrawCx, surface::Surface};
use nsh_core::{
    EventKind, EventPayload, JsonValue, NodeId, animation::AnimatedPropValue, gpu::GpuSource,
};
use nsh_gpu::{GpuContext, GpuFrame, GpuFrameParts, GpuRenderer, GpuWaker, wgpu};
use rustc_hash::FxHashMap;
use std::{
    cell::{Cell, RefCell},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

type Prop = (Arc<str>, Option<JsonValue>);
type Size = (u32, u32, f32);
pub(crate) struct Worker(mpsc::Sender<Job>);
enum Job {
    Create(u32, GpuSource, Arc<Output>),
    Props(u32, Vec<Prop>),
    Animated(u32, Arc<str>, AnimatedPropValue),
    Frame(u32, Size),
    Remove(u32),
}

struct Output {
    surface: u64,
    node: NodeId,
    dirty: AtomicBool,
    pending: AtomicBool,
    live: AtomicBool,
    image: Mutex<Option<image::RgbaImage>>,
}
impl Output {
    fn wake(&self) {
        let key = self.surface;
        crate::rt::invoke(move || {
            if let Some(s) = Surface::by_key(key) {
                s.invalidate();
            }
        });
    }
}

pub(crate) struct GpuItem {
    id: u32,
    worker: Rc<Worker>,
    output: Arc<Output>,
    size: Cell<Size>,
    pixels: RefCell<Option<image::RgbaImage>>,
    opacity: Cell<f32>,
    texture: RefCell<Option<Texture>>,
}
impl Drop for GpuItem {
    fn drop(&mut self) {
        self.output.live.store(false, Ordering::Release);
        let _ = self.worker.0.send(Job::Remove(self.id));
    }
}
impl GpuItem {
    pub(crate) fn new(surface: &Surface, node: NodeId, source: GpuSource) -> Option<Self> {
        let mut slot = surface.native.gpu_worker.borrow_mut();
        let worker = if let Some(worker) = slot.upgrade() {
            worker
        } else {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("nsh-gpu-views".into())
                .spawn(move || run(rx))
                .ok()?;
            let w = Rc::new(Worker(tx));
            *slot = Rc::downgrade(&w);
            w
        };
        let output = Arc::new(Output {
            surface: surface.key(),
            node,
            dirty: AtomicBool::new(true),
            pending: AtomicBool::new(false),
            live: AtomicBool::new(true),
            image: Mutex::default(),
        });
        let id = crate::bridge::token();
        worker
            .0
            .send(Job::Create(id, source, output.clone()))
            .ok()?;
        Some(Self {
            id,
            worker,
            output,
            size: Cell::default(),
            pixels: RefCell::default(),
            opacity: Cell::default(),
            texture: RefCell::default(),
        })
    }
    pub(crate) fn props(&self, values: &[Prop]) {
        let _ = self.worker.0.send(Job::Props(self.id, values.to_vec()));
        self.output.dirty.store(true, Ordering::Release);
    }
    pub(crate) fn animated(&self, name: Arc<str>, value: AnimatedPropValue) {
        let _ = self.worker.0.send(Job::Animated(self.id, name, value));
        self.output.dirty.store(true, Ordering::Release);
    }
    pub(crate) fn draw(&self, cx: &mut DrawCx<'_>, w: f32, h: f32) {
        if cx.culled() || w <= 0. || h <= 0. {
            return;
        }
        let size = (
            (w * cx.scale).ceil() as u32,
            (h * cx.scale).ceil() as u32,
            cx.scale,
        );
        if self.size.replace(size) != size {
            self.output.dirty.store(true, Ordering::Release);
        }
        if !self.output.pending.load(Ordering::Acquire)
            && self.output.dirty.swap(false, Ordering::AcqRel)
        {
            self.output.pending.store(true, Ordering::Release);
            let _ = self.worker.0.send(Job::Frame(self.id, size));
        }
        let new = self.output.image.lock().unwrap().take();
        if new.is_some() || self.opacity.get() != cx.opacity {
            if let Some(img) = new {
                *self.pixels.borrow_mut() = Some(img);
            }
            if let Some(pixels) = self.pixels.borrow().as_ref() {
                let mut img = pixels.clone();
                for p in img.pixels_mut() {
                    p[3] = (f32::from(p[3]) * cx.opacity).round() as u8;
                }
                *self.texture.borrow_mut() =
                    Some(Texture::new(Arc::new(gpui::RenderImage::new(vec![
                        image::Frame::new(img),
                    ]))));
                self.opacity.set(cx.opacity);
            }
        }
        if let Some(texture) = self.texture.borrow().as_ref() {
            let image = texture.image().clone();
            let placed = cx.rect(0., 0., w, h);
            let (bounds, corners) = cx.clip_rounded(placed, gpui::Corners::default());
            cx.paint(|window, _| {
                let _ = window.paint_image(bounds, placed, corners, image, 0, false);
            });
        }
    }
}

struct Renderer {
    inner: Box<dyn GpuRenderer>,
    output: Arc<Output>,
    start: Instant,
    target: Option<Target>,
}
fn run(rx: mpsc::Receiver<Job>) {
    let Some(device) = device::open() else {
        log::warn!("GpuView: no Vulkan or GLES device");
        return;
    };
    let mut views = FxHashMap::<u32, Renderer>::default();
    for job in rx {
        let id = match &job {
            Job::Create(id, ..)
            | Job::Props(id, ..)
            | Job::Animated(id, ..)
            | Job::Frame(id, ..)
            | Job::Remove(id) => *id,
        };
        let result = catch_unwind(AssertUnwindSafe(|| match job {
            Job::Create(_, source, output) => {
                if let Some(mut inner) = nsh_gpu::make_renderer(&source) {
                    let weak = Arc::downgrade(&output);
                    let waker = GpuWaker::new(move || {
                        if let Some(o) = weak.upgrade()
                            && o.live.load(Ordering::Acquire)
                            && !o.dirty.swap(true, Ordering::AcqRel)
                        {
                            o.wake();
                        }
                    });
                    inner.prepare(
                        &GpuContext::new(&device.device, &device.queue)
                            .with_origin(&device.adapter, &device.instance)
                            .with_waker(waker),
                    );
                    views.insert(
                        id,
                        Renderer {
                            inner,
                            output,
                            start: Instant::now(),
                            target: None,
                        },
                    );
                }
            }
            Job::Props(_, props) => {
                if let Some(view) = views.get_mut(&id) {
                    for (key, value) in props {
                        view.inner.set_prop(&key, value.as_ref());
                    }
                }
            }
            Job::Animated(_, name, value) => {
                if let Some(view) = views.get_mut(&id) {
                    match value {
                        AnimatedPropValue::Number(n) => view.inner.set_animated_number(&name, n),
                        AnimatedPropValue::Color(c) => {
                            let [a, r, g, b] = c.to_be_bytes();
                            view.inner.set_animated_color(
                                &name,
                                nsh_core::Rgba {
                                    r: r as f32 / 255.,
                                    g: g as f32 / 255.,
                                    b: b as f32 / 255.,
                                    a: a as f32 / 255.,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
            Job::Frame(_, size) => {
                if let Some(view) = views.get_mut(&id)
                    && view.output.live.load(Ordering::Acquire)
                {
                    if let Some(image) = view.frame(&device, size) {
                        *view.output.image.lock().unwrap() = Some(image);
                        if view.inner.animating() {
                            view.output.dirty.store(true, Ordering::Release);
                        }
                    }
                    view.output.pending.store(false, Ordering::Release);
                    view.output.wake();
                }
            }
            Job::Remove(_) => {
                views.remove(&id);
            }
        }));
        if result.is_err() {
            log::warn!("GpuView renderer {id} failed");
            views.remove(&id);
        }
    }
}

struct Target {
    texture: wgpu::Texture,
    buffer: wgpu::Buffer,
    stride: u32,
}
impl Target {
    fn new(device: &wgpu::Device, w: u32, h: u32) -> Option<Self> {
        let limit = device.limits();
        if w == 0 || h == 0 || w.max(h) > limit.max_texture_dimension_2d {
            return None;
        }
        let stride = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let bytes = u64::from(stride) * u64::from(h);
        if bytes > limit.max_buffer_size.min(128 << 20) {
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("NSH GPU view"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Some(Self {
            texture,
            buffer,
            stride,
        })
    }
}

impl Renderer {
    fn frame(&mut self, dev: &device::Device, (w, h, scale): Size) -> Option<image::RgbaImage> {
        let (device, queue) = (&dev.device, &dev.queue);
        if self
            .target
            .as_ref()
            .is_none_or(|t| (t.texture.width(), t.texture.height()) != (w, h))
        {
            self.target = Target::new(device, w, h);
        }
        let target = self.target.as_ref()?;
        let mut encoder = device.create_command_encoder(&Default::default());
        let view = target.texture.create_view(&Default::default());
        let mut events = Vec::new();
        let mut frame = GpuFrame::new(GpuFrameParts::new(
            device,
            queue,
            &view,
            target.texture.format(),
            (w, h),
            scale,
            self.start.elapsed(),
            &mut encoder,
            &mut events,
        ));
        self.inner.render(&mut frame);
        let callbacks = frame.take_on_gpu_done();
        drop(frame);
        encoder.copy_texture_to_buffer(
            target.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &target.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.stride),
                    rows_per_image: None,
                },
            },
            target.texture.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        let slice = target.buffer.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .ok()?;
        for callback in callbacks {
            callback();
        }
        rx.recv().ok()?.ok()?;
        let bytes = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for row in bytes.chunks_exact(target.stride as usize) {
            for px in row[..w as usize * 4].as_chunks::<4>().0 {
                let channel = |v: u8| ((v as u32 * 255) / u32::from(px[3].max(1))).min(255) as u8;
                out.extend_from_slice(&[channel(px[2]), channel(px[1]), channel(px[0]), px[3]]);
            }
        }
        drop(bytes);
        target.buffer.unmap();
        if !events.is_empty() {
            let o = self.output.clone();
            crate::rt::invoke(move || {
                if o.live.load(Ordering::Acquire)
                    && let Some(surface) = Surface::by_key(o.surface)
                {
                    for event in events {
                        surface.event(
                            o.node,
                            EventKind::NativeEvent,
                            EventPayload::Native {
                                name: event.name,
                                data: event.data,
                            },
                        );
                    }
                }
            });
        }
        image::RgbaImage::from_raw(w, h, out)
    }
}
