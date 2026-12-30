//! Open the native OHOS Vulkan loader or a private, render-thread EGL context.
use ash::vk;
use khronos_egl as egl;
use nsh_gpu::wgpu;
use pollster::block_on;
use std::{ffi::c_void, marker::PhantomData, rc::Rc, sync::Arc};

pub(super) struct Device {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) adapter: wgpu::Adapter,
    pub(super) instance: wgpu::Instance,
    // Must outlive all wgpu objects in the GL path.
    _egl: Option<EglContext>,
}
struct EglContext {
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    context: egl::Context,
    pbuffer: egl::Surface,
    _not_send: PhantomData<Rc<()>>,
}

impl EglContext {
    fn new() -> Option<Self> {
        let egl = egl::Instance::new(egl::Static);
        if egl.bind_api(egl::OPENGL_ES_API).is_err() {
            return None;
        }
        // SAFETY: EGL_DEFAULT_DISPLAY is the platform's default display sentinel.
        let display = unsafe { egl.get_display(egl::DEFAULT_DISPLAY) }?;
        egl.initialize(display).ok()?;
        let choose = |surface_type, renderable| {
            egl.choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    surface_type,
                    egl::RENDERABLE_TYPE,
                    renderable,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    egl::ALPHA_SIZE,
                    8,
                    egl::NONE,
                ],
            )
            .ok()
            .flatten()
        };
        // EGL_OPENGL_ES3_BIT_KHR (0x0040), falling back to ES2 bit when needed.
        let both = egl::WINDOW_BIT | egl::PBUFFER_BIT;
        let config = choose(both, 0x0040)
            .or_else(|| choose(both, egl::OPENGL_ES2_BIT))
            .or_else(|| choose(egl::PBUFFER_BIT, 0x0040))
            .or_else(|| choose(egl::PBUFFER_BIT, egl::OPENGL_ES2_BIT))?;
        let pbuffer = egl
            .create_pbuffer_surface(display, config, &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE])
            .ok()?;
        let mut context = None;
        for minor in [2, 1, 0] {
            if let Ok(ctx) = egl.create_context(
                display,
                config,
                None,
                &[
                    egl::CONTEXT_MAJOR_VERSION,
                    3,
                    egl::CONTEXT_MINOR_VERSION,
                    minor,
                    egl::NONE,
                ],
            ) {
                context = Some(ctx);
                break;
            }
        }
        let Some(context) = context else {
            let _ = egl.destroy_surface(display, pbuffer);
            return None;
        };
        if egl
            .make_current(display, Some(pbuffer), Some(pbuffer), Some(context))
            .is_err()
        {
            let _ = egl.destroy_context(display, context);
            let _ = egl.destroy_surface(display, pbuffer);
            return None;
        }
        Some(Self {
            egl,
            display,
            context,
            pbuffer,
            _not_send: PhantomData,
        })
    }

    fn proc_address(&self, name: &str) -> *const c_void {
        self.egl
            .get_proc_address(name)
            .map_or(std::ptr::null(), |f| f as *const c_void)
    }

    fn make_pbuffer_current(&self) {
        let _ = self.egl.make_current(
            self.display,
            Some(self.pbuffer),
            Some(self.pbuffer),
            Some(self.context),
        );
    }
}

impl Drop for EglContext {
    fn drop(&mut self) {
        self.make_pbuffer_current();
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_surface(self.display, self.pbuffer);
        let _ = self.egl.destroy_context(self.display, self.context);
        // Do NOT terminate `self.display`: `EGL_DEFAULT_DISPLAY` is shared
        // with ArkUI Rosen and the GLES shader compositor.
    }
}

fn request_device(adapter: &wgpu::Adapter) -> Option<(wgpu::Device, wgpu::Queue)> {
    let descriptor = wgpu::DeviceDescriptor {
        label: Some("nsh GPU views"),
        required_features: adapter.features() - wgpu::Features::all_experimental_mask(),
        required_limits: adapter.limits(),
        ..Default::default()
    };
    match block_on(adapter.request_device(&descriptor)) {
        Ok((device, queue)) => {
            device.on_uncaptured_error(Arc::new(|err: wgpu::Error| {
                log::warn!("OHOS GPU views: {err}");
            }));
            log::info!("OHOS GPU views: {:?}", adapter.get_info());
            Some((device, queue))
        }
        Err(err) => {
            log::warn!(
                "OHOS GPU views: request_device failed on {:?} ({err})",
                adapter.get_info().backend
            );
            None
        }
    }
}

// The OHOS loader is libvulkan.so, not the Linux soname libvulkan.so.1.
fn open_vulkan_device() -> Option<Device> {
    // SAFETY: loads the system Vulkan loader shared library if available.
    let entry = match unsafe { ash::Entry::load_from("libvulkan.so") } {
        Ok(entry) => entry,
        Err(err) => {
            log::debug!("OHOS GPU views: libvulkan.so unavailable ({err})");
            return None;
        }
    };
    // SAFETY: `entry` was loaded from `libvulkan.so`.
    let instance_api_version = match unsafe { entry.try_enumerate_instance_version() } {
        Ok(Some(version)) => version,
        Ok(None) => vk::API_VERSION_1_0,
        Err(err) => {
            log::debug!("OHOS GPU views: vkEnumerateInstanceVersion failed ({err})");
            return None;
        }
    };
    let flags = wgpu::InstanceFlags::empty().with_env();
    let extensions = match wgpu::hal::vulkan::Instance::desired_extensions(
        &entry,
        instance_api_version,
        flags,
    ) {
        Ok(ext) => ext,
        Err(err) => {
            log::debug!("OHOS GPU views: Vulkan extension query failed ({err})");
            return None;
        }
    };
    let api_version = instance_api_version.min(vk::API_VERSION_1_3);
    let app_info = vk::ApplicationInfo::default()
        .application_name(c"nsh-gpu-views")
        .application_version(1)
        .engine_name(c"wgpu-hal")
        .engine_version(2)
        .api_version(api_version);
    let ext_ptrs: Vec<*const std::ffi::c_char> =
        extensions.iter().map(|ext| ext.as_ptr()).collect();
    let create_info = vk::InstanceCreateInfo::default()
        .application_info(&app_info)
        .enabled_extension_names(&ext_ptrs);
    // SAFETY: `create_info` references stack-local `app_info` and `ext_ptrs` for this call.
    let raw_instance = match unsafe { entry.create_instance(&create_info, None) } {
        Ok(inst) => inst,
        Err(err) => {
            log::debug!("OHOS GPU views: vkCreateInstance failed ({err})");
            return None;
        }
    };
    // SAFETY: `raw_instance` was created from `entry` with `extensions` and `api_version`;
    // `drop_callback` is `None` so `wgpu-hal` owns destroying `raw_instance`.
    let hal_instance = match unsafe {
        wgpu::hal::vulkan::Instance::from_raw(
            entry,
            raw_instance,
            instance_api_version,
            0,
            None,
            extensions,
            flags,
            wgpu::MemoryBudgetThresholds::default(),
            false,
            None,
        )
    } {
        Ok(inst) => inst,
        Err(err) => {
            log::debug!("OHOS GPU views: wgpu-hal Vulkan init failed ({err})");
            return None;
        }
    };
    // SAFETY: `hal_instance` is a valid `wgpu_hal::vulkan::Instance`.
    let instance = unsafe { wgpu::Instance::from_hal::<wgpu::hal::api::Vulkan>(hal_instance) };
    let adapter = match block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    })) {
        Ok(adapter) => adapter,
        Err(err) => {
            log::debug!("OHOS GPU views: no Vulkan adapter ({err})");
            return None;
        }
    };
    let (device, queue) = request_device(&adapter)?;
    Some(Device {
        device,
        queue,
        adapter,
        instance,
        _egl: None,
    })
}
fn open_gles_device() -> Option<Device> {
    let egl = EglContext::new()?;
    // SAFETY: `egl`'s OpenGL ES 3.x context is current on this render thread
    // and stays current until all returned `wgpu` objects drop.
    let exposed = unsafe {
        wgpu::hal::gles::Adapter::new_external(
            |name| egl.proc_address(name),
            wgpu::GlBackendOptions::default(),
        )
    }?;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::empty(),
        flags: wgpu::InstanceFlags::empty().with_env(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    // SAFETY: `exposed` is a valid `wgpu_hal::gles::Adapter` created on this thread.
    let adapter = unsafe { instance.create_adapter_from_hal::<wgpu::hal::api::Gles>(exposed) };
    let (device, queue) = request_device(&adapter)?;
    Some(Device {
        device,
        queue,
        adapter,
        instance,
        _egl: Some(egl),
    })
}

pub(super) fn open() -> Option<Device> {
    open_vulkan_device().or_else(open_gles_device)
}
