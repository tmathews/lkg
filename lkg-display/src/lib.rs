//! Fullscreen lenticular renderer for Looking Glass panels.
//!
//! Finds the panel among the DRM connectors (EDID manufacturer "LKG"),
//! opens a fullscreen xdg_toplevel on the matching wl_output, and renders a
//! quilt through the lenticular fragment shader - the GPU twin of
//! lkg-core's composite_rgba.
//!
//!   lkg-display <quilt.png> <cols> <rows> [--calibration file.json]
//!               [--connector DP-4] [--windowed]
//!
//! With no --calibration, the calibration of the panel this project was
//! developed against is used (fine for that unit; wrong for any other -
//! M2 replaces this with a HID read).

use std::os::raw::c_void;

use wayland_client::protocol::{
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_registry,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

use lkg_core::QuiltLayout;

pub const DEFAULT_CALIBRATION: &str = include_str!("../../lkg-core/testdata-go-calibration.json");

// ---------------------------------------------------------------- wayland

#[derive(Default)]
pub struct App {
    pub compositor: Option<WlCompositor>,
    pub wm_base: Option<XdgWmBase>,
    pub outputs: Vec<(WlOutput, Option<String>)>,
    pub xdg_surface: Option<XdgSurface>,
    /// Size from the latest xdg_toplevel configure (0,0 = compositor
    /// doesn't care).
    pub pending: (i32, i32),
    /// Set on each acked xdg_surface configure; cleared by the main loop.
    pub configured: bool,
    pub closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut App,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => {
                    app.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()));
                }
                "xdg_wm_base" => {
                    app.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(2), qh, ()));
                }
                "wl_output" => {
                    // v4 for the name event (the connector, e.g. "DP-4").
                    let output = registry.bind::<WlOutput, _, _>(name, version.min(4), qh, ());
                    app.outputs.push((output, None));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for App {
    fn event(
        app: &mut App,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_output::Event::Name { name } = event {
            for (o, slot) in &mut app.outputs {
                if o.id() == output.id() {
                    *slot = Some(name.clone());
                }
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(
        _: &mut App,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for App {
    fn event(
        app: &mut App,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            app.configured = true;
        }
    }
}

impl Dispatch<XdgToplevel, ()> for App {
    fn event(
        app: &mut App,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                app.pending = (width, height);
            }
            xdg_toplevel::Event::Close => app.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlCompositor, ()> for App {
    fn event(_: &mut App, _: &WlCompositor, _: <WlCompositor as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {}
}
impl Dispatch<WlSurface, ()> for App {
    fn event(_: &mut App, _: &WlSurface, _: <WlSurface as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {}
}

// -------------------------------------------------------------- platform

/// A fullscreen (or windowed) surface on the Looking Glass output, ready
/// for a Vulkan swapchain. Owns the Wayland connection and event queue.
pub struct Platform {
    pub conn: Connection,
    pub queue: wayland_client::EventQueue<App>,
    pub app: App,
    pub surface: WlSurface,
    pub toplevel: XdgToplevel,
    pub fullscreen_output: Option<WlOutput>,
}

impl Platform {
    /// Connect, find the target output by connector name, and map a
    /// toplevel (fullscreen on that output unless `windowed`).
    pub fn connect(target: Option<&str>, windowed: bool) -> Result<Platform, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut app = App::default();
        // Two roundtrips: one for globals, one for wl_output names.
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;
        queue.roundtrip(&mut app).map_err(|e| e.to_string())?;

        let compositor = app.compositor.clone().ok_or("no wl_compositor")?;
        let wm_base = app.wm_base.clone().ok_or("no xdg_wm_base")?;
        let fullscreen_output = target.and_then(|want| {
            app.outputs
                .iter()
                .find(|(_, name)| name.as_deref() == Some(want))
                .map(|(o, _)| o.clone())
        });

        let surface = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title("lkg-display".into());
        toplevel.set_app_id("lkg-display".into());
        if !windowed {
            if let Some(out) = &fullscreen_output {
                toplevel.set_fullscreen(Some(out));
            }
        }
        surface.commit();
        app.xdg_surface = Some(xdg);

        Ok(Platform { conn, queue, app, surface, toplevel, fullscreen_output })
    }

    /// Block until the first xdg configure; returns the configured size,
    /// falling back to `fallback` when the compositor sent 0x0.
    pub fn wait_configured(&mut self, fallback: (i32, i32)) -> Result<(i32, i32), String> {
        while !self.app.configured {
            self.queue.blocking_dispatch(&mut self.app).map_err(|e| e.to_string())?;
        }
        let (w, h) = self.app.pending;
        Ok(if w <= 0 || h <= 0 { fallback } else { (w, h) })
    }

    /// Some compositors place a fresh window on the focused output and only
    /// honor fullscreen-on-output once mapped - call after the first draw.
    pub fn reassert_fullscreen(&self) {
        if let Some(out) = &self.fullscreen_output {
            self.toplevel.set_fullscreen(Some(out));
            self.surface.commit();
        }
    }

    /// Raw pointers for VK_KHR_wayland_surface.
    pub fn vk_ptrs(&self) -> (*mut c_void, *mut c_void) {
        (
            self.conn.backend().display_ptr() as *mut c_void,
            self.surface.id().as_ptr() as *mut c_void,
        )
    }
}

/// Push constants must match lenticular.frag's PC block field-for-field.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Pc {
    pub tilt: f32,
    pub pitch: f32,
    pub subp: f32,
    pub center: f32,
    /// Raw calibration slope; used when the caller selects the raw y-term.
    pub slope: f32,
    /// 1 invView (forward-order phase, not a reflection) | 2 flipX
    /// | 4 flipY | 8 flipSubp | 128 reflect view order (client invert);
    /// 16/32/64 are the A/B flags, see lenticular.frag.
    pub flags: u32,
    pub cols: u32,
    pub rows: u32,
    pub total: u32,
    pub view_w: u32,
    pub view_h: u32,
}

pub fn push_constants(d: &lkg_core::Derived, l: &QuiltLayout) -> Pc {
    let mut flags = 0u32;
    if d.inv_view { flags |= 1 }
    if d.flip_x { flags |= 2 }
    if d.flip_y { flags |= 4 }
    if d.ri == 2 { flags |= 8 }
    Pc {
        tilt: d.tilt as f32,
        pitch: d.pitch as f32,
        subp: d.subp as f32,
        center: d.center as f32,
        slope: d.slope as f32,
        flags,
        cols: l.columns,
        rows: l.rows,
        total: l.total_views(),
        view_w: l.view_width,
        view_h: l.view_height,
    }
}

pub fn read_png(path: &str) -> (u32, u32, Vec<u8>) {
    let dec = png::Decoder::new(std::fs::File::open(path).expect("open png"));
    let mut reader = dec.read_info().expect("png info");
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("png frame");
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("unsupported png color type {other:?}"),
    };
    (info.width, info.height, rgba)
}

// ------------------------------------------------------------------ vulkan

pub mod vk {
    use super::Pc;
    use ash::vk;
    use std::os::raw::c_void;

    const VERT: &[u8] = include_bytes!("../shaders/lenticular.vert.spv");
    const FRAG: &[u8] = include_bytes!("../shaders/lenticular.frag.spv");

    pub struct Renderer {
        _entry: ash::Entry,
        instance: ash::Instance,
        surface_loader: ash::khr::surface::Instance,
        surface: vk::SurfaceKHR,
        phys: vk::PhysicalDevice,
        device: ash::Device,
        queue: vk::Queue,
        swapchain_loader: ash::khr::swapchain::Device,
        swapchain: vk::SwapchainKHR,
        format: vk::Format,
        extent: vk::Extent2D,
        images: Vec<vk::Image>,
        views: Vec<vk::ImageView>,
        pipeline_layout: vk::PipelineLayout,
        pipeline: vk::Pipeline,
        dsl: vk::DescriptorSetLayout,
        dpool: vk::DescriptorPool,
        dset: vk::DescriptorSet,
        sampler: vk::Sampler,
        quilt_image: vk::Image,
        quilt_memory: vk::DeviceMemory,
        quilt_view: vk::ImageView,
        quilt_w: u32,
        quilt_h: u32,
        // Persistent, permanently-mapped staging buffer. set_quilt memcpys
        // into it and the next draw records the buffer-to-image copy, so a
        // same-size frame costs one memcpy and zero allocations.
        staging_buffer: vk::Buffer,
        staging_memory: vk::DeviceMemory,
        staging_ptr: *mut u8,
        staging_capacity: u64,
        upload_pending: bool,
        cmd_pool: vk::CommandPool,
        cmd: vk::CommandBuffer,
        sem_acquire: vk::Semaphore,
        sem_render: vk::Semaphore,
        fence: vk::Fence,
        pc: Pc,
    }

    impl Renderer {
        pub unsafe fn new(
            display_ptr: *mut c_void,
            surface_ptr: *mut c_void,
            w: u32,
            h: u32,
            quilt_w: u32,
            quilt_h: u32,
            quilt_rgba: &[u8],
            pc: Pc,
        ) -> Result<Renderer, String> {
            let entry = ash::Entry::load().map_err(|e| format!("load vulkan: {e}"))?;
            let app_info = vk::ApplicationInfo::default()
                .application_name(c"lkg-display")
                .api_version(vk::API_VERSION_1_3);
            let exts = [
                ash::khr::surface::NAME.as_ptr(),
                ash::khr::wayland_surface::NAME.as_ptr(),
            ];
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default()
                        .application_info(&app_info)
                        .enabled_extension_names(&exts),
                    None,
                )
                .map_err(|e| format!("create instance: {e}"))?;

            let wayland_loader = ash::khr::wayland_surface::Instance::new(&entry, &instance);
            let surface = wayland_loader
                .create_wayland_surface(
                    &vk::WaylandSurfaceCreateInfoKHR::default()
                        .display(display_ptr)
                        .surface(surface_ptr),
                    None,
                )
                .map_err(|e| format!("wayland surface: {e}"))?;
            let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);

            // Any Vulkan 1.3 device that can present to this surface.
            let mut picked = None;
            for phys in instance.enumerate_physical_devices().map_err(|e| e.to_string())? {
                let props = instance.get_physical_device_properties(phys);
                if props.api_version < vk::API_VERSION_1_3 {
                    continue;
                }
                for (i, fam) in instance
                    .get_physical_device_queue_family_properties(phys)
                    .iter()
                    .enumerate()
                {
                    let ok = fam.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                        && surface_loader
                            .get_physical_device_surface_support(phys, i as u32, surface)
                            .unwrap_or(false);
                    if ok {
                        picked = Some((phys, i as u32));
                        break;
                    }
                }
                if picked.is_some() {
                    break;
                }
            }
            let (phys, queue_family) = picked.ok_or("no suitable Vulkan device")?;

            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true);
            let qprio = [1.0f32];
            let qinfo = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(queue_family)
                .queue_priorities(&qprio)];
            let dev_exts = [ash::khr::swapchain::NAME.as_ptr()];
            let device = instance
                .create_device(
                    phys,
                    &vk::DeviceCreateInfo::default()
                        .queue_create_infos(&qinfo)
                        .enabled_extension_names(&dev_exts)
                        .push_next(&mut f13),
                    None,
                )
                .map_err(|e| format!("create device: {e}"))?;
            let queue = device.get_device_queue(queue_family, 0);
            let swapchain_loader = ash::khr::swapchain::Device::new(&instance, &device);

            // UNORM so the shader's bytes reach the wire untouched - the
            // CPU reference and the GPU output stay directly diffable.
            let formats = surface_loader
                .get_physical_device_surface_formats(phys, surface)
                .map_err(|e| e.to_string())?;
            let format = formats
                .iter()
                .find(|f| {
                    f.format == vk::Format::B8G8R8A8_UNORM
                        || f.format == vk::Format::R8G8B8A8_UNORM
                })
                .or(formats.first())
                .ok_or("no surface formats")?
                .format;

            let cmd_pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(queue_family)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(|e| e.to_string())?;
            let cmd = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(cmd_pool)
                        .command_buffer_count(1),
                )
                .map_err(|e| e.to_string())?[0];

            // Quilt texture + persistent staging; the first draw records
            // the actual upload.
            let (quilt_image, quilt_memory, quilt_view) =
                create_quilt_image(&instance, phys, &device, quilt_w, quilt_h)?;
            let (staging_buffer, staging_memory, staging_ptr, staging_capacity) =
                create_staging(&instance, phys, &device, quilt_rgba.len() as u64)?;
            std::ptr::copy_nonoverlapping(quilt_rgba.as_ptr(), staging_ptr, quilt_rgba.len());
            let sampler = device
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::NEAREST)
                        .min_filter(vk::Filter::NEAREST),
                    None,
                )
                .map_err(|e| e.to_string())?;

            // Descriptors: one combined image sampler.
            let bindings = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
            let dsl = device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(|e| e.to_string())?;
            let pool_sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)];
            let dpool = device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(1)
                        .pool_sizes(&pool_sizes),
                    None,
                )
                .map_err(|e| e.to_string())?;
            let dset = device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(dpool)
                        .set_layouts(std::slice::from_ref(&dsl)),
                )
                .map_err(|e| e.to_string())?[0];
            let image_info = [vk::DescriptorImageInfo::default()
                .sampler(sampler)
                .image_view(quilt_view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(dset)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&image_info)],
                &[],
            );

            // Pipeline.
            let pc_ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                .size(std::mem::size_of::<Pc>() as u32)];
            let pipeline_layout = device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(std::slice::from_ref(&dsl))
                        .push_constant_ranges(&pc_ranges),
                    None,
                )
                .map_err(|e| e.to_string())?;
            let pipeline = create_pipeline(&device, pipeline_layout, format)?;

            let sem = |d: &ash::Device| d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None);
            let sem_acquire = sem(&device).map_err(|e| e.to_string())?;
            let sem_render = sem(&device).map_err(|e| e.to_string())?;
            let fence = device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(|e| e.to_string())?;

            let mut r = Renderer {
                _entry: entry,
                instance,
                surface_loader,
                surface,
                phys,
                device,
                queue,
                swapchain_loader,
                swapchain: vk::SwapchainKHR::null(),
                format,
                extent: vk::Extent2D { width: w, height: h },
                images: Vec::new(),
                views: Vec::new(),
                pipeline_layout,
                pipeline,
                dsl,
                dpool,
                dset,
                sampler,
                quilt_image,
                quilt_memory,
                quilt_view,
                quilt_w,
                quilt_h,
                staging_buffer,
                staging_memory,
                staging_ptr,
                staging_capacity,
                upload_pending: true,
                cmd_pool,
                cmd,
                sem_acquire,
                sem_render,
                fence,
                pc,
            };
            r.create_swapchain()?;
            Ok(r)
        }

        unsafe fn create_swapchain(&mut self) -> Result<(), String> {
            let caps = self
                .surface_loader
                .get_physical_device_surface_capabilities(self.phys, self.surface)
                .map_err(|e| e.to_string())?;
            let extent = if caps.current_extent.width != u32::MAX {
                caps.current_extent
            } else {
                self.extent
            };
            let old = self.swapchain;
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count((caps.min_image_count + 1).min(if caps.max_image_count == 0 { u32::MAX } else { caps.max_image_count }))
                .image_format(self.format)
                .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                .pre_transform(caps.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                .present_mode(vk::PresentModeKHR::FIFO)
                .clipped(true)
                .old_swapchain(old);
            self.swapchain = self
                .swapchain_loader
                .create_swapchain(&info, None)
                .map_err(|e| format!("swapchain: {e}"))?;
            if old != vk::SwapchainKHR::null() {
                self.swapchain_loader.destroy_swapchain(old, None);
            }
            for v in self.views.drain(..) {
                self.device.destroy_image_view(v, None);
            }
            self.extent = extent;
            self.images = self
                .swapchain_loader
                .get_swapchain_images(self.swapchain)
                .map_err(|e| e.to_string())?;
            for &img in &self.images {
                let view = self
                    .device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(img)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(self.format)
                            .subresource_range(color_range()),
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                self.views.push(view);
            }
            Ok(())
        }

        /// Replace the quilt pixels and the push constants that describe
        /// their layout. Same-size frames go straight into the persistent
        /// staging buffer (one memcpy, no allocation, no stall); the GPU
        /// copy is recorded by the next draw. Only a size change rebuilds
        /// the image.
        ///
        /// Overwriting the staging buffer here is safe because draw() waits
        /// its submit fence before returning - by the time the caller gets
        /// control back, the GPU is done reading it.
        pub unsafe fn set_quilt(
            &mut self,
            w: u32,
            h: u32,
            rgba: &[u8],
            pc: Pc,
        ) -> Result<(), String> {
            let size = rgba.len() as u64;
            debug_assert_eq!(size, w as u64 * h as u64 * 4);
            if (w, h) != (self.quilt_w, self.quilt_h) {
                self.device.device_wait_idle().ok();
                self.device.destroy_image_view(self.quilt_view, None);
                self.device.destroy_image(self.quilt_image, None);
                self.device.free_memory(self.quilt_memory, None);
                let (img, mem, view) =
                    create_quilt_image(&self.instance, self.phys, &self.device, w, h)?;
                self.quilt_image = img;
                self.quilt_memory = mem;
                self.quilt_view = view;
                (self.quilt_w, self.quilt_h) = (w, h);
                if size > self.staging_capacity {
                    self.device.destroy_buffer(self.staging_buffer, None);
                    self.device.free_memory(self.staging_memory, None);
                    let (buf, mem, ptr, cap) =
                        create_staging(&self.instance, self.phys, &self.device, size)?;
                    self.staging_buffer = buf;
                    self.staging_memory = mem;
                    self.staging_ptr = ptr;
                    self.staging_capacity = cap;
                }
                let image_info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                self.device.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(self.dset)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&image_info)],
                    &[],
                );
            }
            std::ptr::copy_nonoverlapping(rgba.as_ptr(), self.staging_ptr, rgba.len());
            self.upload_pending = true;
            self.pc = pc;
            Ok(())
        }

        pub unsafe fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
            self.device.device_wait_idle().ok();
            self.extent = vk::Extent2D { width: w, height: h };
            self.create_swapchain()
        }

        pub unsafe fn draw(&mut self) -> Result<(), String> {
            let (index, _) = match self.swapchain_loader.acquire_next_image(
                self.swapchain,
                u64::MAX,
                self.sem_acquire,
                vk::Fence::null(),
            ) {
                Ok(v) => v,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.create_swapchain()?;
                    return self.draw();
                }
                Err(e) => return Err(e.to_string()),
            };
            let d = &self.device;
            let cmd = self.cmd;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()).ok();
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| e.to_string())?;

            // Flush a staged quilt update in the same submission as the
            // draw that samples it - one queue trip per frame, no idle
            // waits. UNDEFINED as the old layout is fine: the copy
            // overwrites the whole image.
            if self.upload_pending {
                barrier2(
                    d,
                    cmd,
                    self.quilt_image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TOP_OF_PIPE,
                    vk::AccessFlags2::empty(),
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                );
                d.cmd_copy_buffer_to_image(
                    cmd,
                    self.staging_buffer,
                    self.quilt_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: self.quilt_w,
                            height: self.quilt_h,
                            depth: 1,
                        })],
                );
                barrier2(
                    d,
                    cmd,
                    self.quilt_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                    vk::PipelineStageFlags2::FRAGMENT_SHADER,
                    vk::AccessFlags2::SHADER_READ,
                );
                self.upload_pending = false;
            }

            barrier2(
                d,
                cmd,
                self.images[index as usize],
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags2::TOP_OF_PIPE,
                vk::AccessFlags2::empty(),
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            );

            let attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(self.views[index as usize])
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)];
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: self.extent,
                    })
                    .layer_count(1)
                    .color_attachments(&attachment),
            );
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipeline_layout,
                0,
                &[self.dset],
                &[],
            );
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: self.extent.width as f32,
                    height: self.extent.height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            d.cmd_set_scissor(
                cmd,
                0,
                &[vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: self.extent,
                }],
            );
            d.cmd_push_constants(
                cmd,
                self.pipeline_layout,
                vk::ShaderStageFlags::FRAGMENT,
                0,
                bytemuck::bytes_of(&self.pc),
            );
            d.cmd_draw(cmd, 3, 1, 0, 0);
            d.cmd_end_rendering(cmd);

            barrier2(
                d,
                cmd,
                self.images[index as usize],
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::PRESENT_SRC_KHR,
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
                vk::AccessFlags2::empty(),
            );
            d.end_command_buffer(cmd).map_err(|e| e.to_string())?;

            let wait = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sem_acquire)
                .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let signal = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sem_render)
                .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            d.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&wait)
                    .command_buffer_infos(&cmds)
                    .signal_semaphore_infos(&signal)],
                self.fence,
            )
            .map_err(|e| e.to_string())?;

            let swapchains = [self.swapchain];
            let indices = [index];
            let sems = [self.sem_render];
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&sems)
                .swapchains(&swapchains)
                .image_indices(&indices);
            let presented = self.swapchain_loader.queue_present(self.queue, &present);
            // One frame in flight, sized for a static image: wait it out.
            d.wait_for_fences(&[self.fence], true, u64::MAX).ok();
            d.reset_fences(&[self.fence]).ok();
            match presented {
                Ok(_) | Err(vk::Result::SUBOPTIMAL_KHR) => {}
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.create_swapchain()?,
                Err(e) => return Err(e.to_string()),
            }
            Ok(())
        }

        pub unsafe fn destroy(&mut self) {
            let d = &self.device;
            d.device_wait_idle().ok();
            d.destroy_fence(self.fence, None);
            d.destroy_semaphore(self.sem_acquire, None);
            d.destroy_semaphore(self.sem_render, None);
            for v in self.views.drain(..) {
                d.destroy_image_view(v, None);
            }
            self.swapchain_loader.destroy_swapchain(self.swapchain, None);
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.pipeline_layout, None);
            d.destroy_descriptor_pool(self.dpool, None);
            d.destroy_descriptor_set_layout(self.dsl, None);
            d.destroy_sampler(self.sampler, None);
            d.destroy_image_view(self.quilt_view, None);
            d.destroy_image(self.quilt_image, None);
            d.free_memory(self.quilt_memory, None);
            d.destroy_buffer(self.staging_buffer, None);
            d.free_memory(self.staging_memory, None);
            d.destroy_command_pool(self.cmd_pool, None);
            d.destroy_device(None);
            self.surface_loader.destroy_surface(self.surface, None);
            self.instance.destroy_instance(None);
        }
    }

    fn color_range() -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn barrier2(
        d: &ash::Device,
        cmd: vk::CommandBuffer,
        image: vk::Image,
        from: vk::ImageLayout,
        to: vk::ImageLayout,
        src_stage: vk::PipelineStageFlags2,
        src_access: vk::AccessFlags2,
        dst_stage: vk::PipelineStageFlags2,
        dst_access: vk::AccessFlags2,
    ) {
        let barrier = [vk::ImageMemoryBarrier2::default()
            .image(image)
            .old_layout(from)
            .new_layout(to)
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst_access)
            .subresource_range(color_range())];
        d.cmd_pipeline_barrier2(
            cmd,
            &vk::DependencyInfo::default().image_memory_barriers(&barrier),
        );
    }

    unsafe fn find_memory_type(
        instance: &ash::Instance,
        phys: vk::PhysicalDevice,
        type_bits: u32,
        props: vk::MemoryPropertyFlags,
    ) -> Option<u32> {
        let mem = instance.get_physical_device_memory_properties(phys);
        (0..mem.memory_type_count).find(|&i| {
            type_bits & (1 << i) != 0
                && mem.memory_types[i as usize].property_flags.contains(props)
        })
    }

    /// Create an R8G8B8A8_UNORM sampled texture (contents undefined until
    /// the first staged upload).
    unsafe fn create_quilt_image(
        instance: &ash::Instance,
        phys: vk::PhysicalDevice,
        d: &ash::Device,
        w: u32,
        h: u32,
    ) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView), String> {
        let image = d
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED),
                None,
            )
            .map_err(|e| e.to_string())?;
        let req = d.get_image_memory_requirements(image);
        let mem_type = find_memory_type(instance, phys, req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .ok_or("no device-local memory type")?;
        let memory = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mem_type),
                None,
            )
            .map_err(|e| e.to_string())?;
        d.bind_image_memory(image, memory, 0).map_err(|e| e.to_string())?;

        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .subresource_range(color_range()),
                None,
            )
            .map_err(|e| e.to_string())?;
        Ok((image, memory, view))
    }

    /// Host-visible transfer-source buffer, mapped for the renderer's
    /// lifetime. Returns (buffer, memory, mapped pointer, capacity).
    unsafe fn create_staging(
        instance: &ash::Instance,
        phys: vk::PhysicalDevice,
        d: &ash::Device,
        size: u64,
    ) -> Result<(vk::Buffer, vk::DeviceMemory, *mut u8, u64), String> {
        let buffer = d
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )
            .map_err(|e| e.to_string())?;
        let req = d.get_buffer_memory_requirements(buffer);
        let mem_type = find_memory_type(
            instance,
            phys,
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .ok_or("no host-visible memory type")?;
        let memory = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(mem_type),
                None,
            )
            .map_err(|e| e.to_string())?;
        d.bind_buffer_memory(buffer, memory, 0).map_err(|e| e.to_string())?;
        let ptr = d
            .map_memory(memory, 0, size, vk::MemoryMapFlags::empty())
            .map_err(|e| e.to_string())?;
        Ok((buffer, memory, ptr as *mut u8, size))
    }

    unsafe fn create_pipeline(
        d: &ash::Device,
        layout: vk::PipelineLayout,
        format: vk::Format,
    ) -> Result<vk::Pipeline, String> {
        let module = |code: &[u8]| {
            let words: Vec<u32> = code
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
        };
        let vert = module(super::vk::VERT).map_err(|e| e.to_string())?;
        let frag = module(super::vk::FRAG).map_err(|e| e.to_string())?;
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vert)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(frag)
                .name(c"main"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0);
        let msaa = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_attach = [vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attach);
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let formats = [format];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&msaa)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        let pipeline = d
            .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
            .map_err(|(_, e)| e.to_string())?[0];
        d.destroy_shader_module(vert, None);
        d.destroy_shader_module(frag, None);
        Ok(pipeline)
    }
}
