//! The picture: the guest's scanout drawn into the window's swapchain.
//!
//! A dmabuf scanout (the guest's surfaces on the host GPU, which DXVK and
//! vkd3d-proton draw into) is imported as a Vulkan image with its DRM format
//! modifier, once per buffer, and each frame is one GPU blit from it into the
//! swapchain's image: no CPU copy, scaled only where the window is not the
//! guest's size. A memory scanout (firmware, boot) goes through a staging
//! buffer into an image of the viewer's own and is drawn the same way.
//!
//! The swapchain is MAILBOX where the compositor offers it, else FIFO, so the
//! window never tears and a frame is shown at the screen's next refresh after
//! it arrives.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

use anyhow::{Context, Result, anyhow, bail};
use ash::{khr, vk};

/// DRM fourccs QEMU passes for 32-bit scanouts.
const DRM_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const DRM_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");
const DRM_XBGR8888: u32 = u32::from_le_bytes(*b"XB24");
const DRM_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
/// pixman's x8r8g8b8 and a8r8g8b8: BGRA bytes in memory.
pub const PIXMAN_X8R8G8B8: u32 = 0x2002_0888;
pub const PIXMAN_A8R8G8B8: u32 = 0x2002_8888;

/// `DMA_BUF_IOCTL_EXPORT_SYNC_FILE`: the fences of a dmabuf's writers as a
/// sync file, which the blit waits for.
const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::c_ulong = 0xC008_6202;
const DMA_BUF_SYNC_READ: u32 = 1;
/// `DRM_FORMAT_MOD_INVALID`: the buffer's layout is in its own metadata
/// (GL textures), which Vulkan has no import for.
pub const DRM_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[repr(C)]
struct DmaBufExportSyncFile {
    flags: u32,
    fd: i32,
}

/// Where the guest's frame goes in the window, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The guest's `fw` × `fh` frame fitted to a `ww` × `wh` window, keeping its
/// ratio, centred on whole pixels.
pub fn fit(fw: u32, fh: u32, ww: u32, wh: u32) -> Rect {
    if fw == 0 || fh == 0 || ww == 0 || wh == 0 {
        return Rect::default();
    }
    if fw == ww && fh == wh {
        return Rect { x: 0, y: 0, w: ww as i32, h: wh as i32 };
    }
    let s = (ww as f64 / fw as f64).min(wh as f64 / fh as f64);
    let w = ((fw as f64 * s).round() as i32).clamp(1, ww as i32);
    let h = ((fh as f64 * s).round() as i32).clamp(1, wh as i32);
    Rect { x: (ww as i32 - w) / 2, y: (wh as i32 - h) / 2, w, h }
}

struct Imported {
    image: vk::Image,
    memory: vk::DeviceMemory,
    /// Kept for the sync file of each frame.
    fd: OwnedFd,
    last_used: u64,
}

struct Memory2d {
    image: vk::Image,
    image_memory: vk::DeviceMemory,
    buffer: vk::Buffer,
    buffer_memory: vk::DeviceMemory,
    map: *mut u8,
    width: u32,
    height: u32,
    /// Changed since the last copy into the image: x0, y0, x1, y1.
    dirty: Option<(u32, u32, u32, u32)>,
    initialized: bool,
}

/// What the window shows.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    None,
    Dmabuf { key: u64, width: u32, height: u32, format: vk::Format, y0_top: bool },
    Memory,
}

struct Swapchain {
    handle: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    /// One per image: signalled by the blit, waited on by its present.
    rendered: Vec<vk::Semaphore>,
    extent: vk::Extent2D,
}

pub enum Drawn {
    Shown,
    /// Not drawn now: no image came in time, or the window is not ready.
    Skipped,
}

pub struct Renderer {
    _entry: ash::Entry,
    instance: ash::Instance,
    surface_fn: khr::surface::Instance,
    surface: vk::SurfaceKHR,
    pdev: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    family: u32,
    swapchain_fn: khr::swapchain::Device,
    mem_fd_fn: khr::external_memory_fd::Device,
    sem_fd_fn: khr::external_semaphore_fd::Device,
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    written: vk::Semaphore,
    /// Draws whose copy may still be running: `draw` returns once its copy
    /// is submitted, so QEMU (which holds the guest's display commands
    /// until the window answers) waits for the submission only.
    flights: [Flight; FLIGHTS],
    next_flight: usize,
    swapchain: Option<Swapchain>,
    present_mode: vk::PresentModeKHR,
    stale: bool,
    imported: HashMap<u64, Imported>,
    memory2d: Option<Memory2d>,
    source: Source,
    frame: u64,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    /// Where draw time goes, summed since the last `take_timing` (trace).
    timing: Timing,
    /// Wait for the writers' implicit fences on the frame's dmabuf before
    /// copying it (LYON_VIEW_IMPLICIT_SYNC=1). Off by default: viogpu3d
    /// scans a frame out only once the host has finished it (its present
    /// fence retired), so the frame is complete; but the buffer's fences
    /// also carry every later job of the process that owns it, so with a
    /// game in exclusive fullscreen the copy waited ~10 ms for the game's
    /// frame in flight each time.
    implicit_sync: bool,
}

/// Draws in flight. The guest's buffer is shared with implicit sync, so a
/// later write of it by the guest's GPU work waits for a copy still reading
/// it; the window answers QEMU at submission and never has to wait for the
/// copy (which, on a GPU a game keeps busy, waits for the game's job in
/// flight on that buffer: ~8 ms a frame, and with it the guest's next flip).
const FLIGHTS: usize = 3;

struct Flight {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    acquired: vk::Semaphore,
    busy: bool,
}

/// Draw time split for LYON_VIEW_TRACE: swapchain acquire, waits for a
/// copy (a reused slot's, or this one's when the draw must wait), and how
/// often the frame's buffer still had a GPU job in flight on it.
#[derive(Default, Clone, Copy)]
pub struct Timing {
    pub acquire_us: u64,
    pub copy_us: u64,
    pub pending: u32,
}

fn has_ext(avail: &[vk::ExtensionProperties], name: &CStr) -> bool {
    avail.iter().any(|e| e.extension_name_as_c_str() == Ok(name))
}

impl Renderer {
    /// `instance_exts` are the window system's (SDL's); `make_surface` makes
    /// the window's surface on the instance.
    pub fn new(
        instance_exts: &[*const c_char],
        make_surface: impl FnOnce(&ash::Instance) -> Result<vk::SurfaceKHR>,
    ) -> Result<Renderer> {
        let entry = unsafe { ash::Entry::load() }.context("loading Vulkan")?;
        let app = vk::ApplicationInfo::default()
            .application_name(c"lyon-view")
            .api_version(vk::API_VERSION_1_3);
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(&app)
                    .enabled_extension_names(instance_exts),
                None,
            )
        }
        .context("creating the Vulkan instance")?;
        let surface_fn = khr::surface::Instance::new(&entry, &instance);
        let surface = make_surface(&instance)?;

        let wanted: [&CStr; 6] = [
            khr::swapchain::NAME,
            khr::external_memory_fd::NAME,
            ash::ext::external_memory_dma_buf::NAME,
            ash::ext::image_drm_format_modifier::NAME,
            khr::external_semaphore_fd::NAME,
            ash::ext::queue_family_foreign::NAME,
        ];
        let mut chosen = None;
        for pdev in unsafe { instance.enumerate_physical_devices()? } {
            let avail = unsafe { instance.enumerate_device_extension_properties(pdev)? };
            if !wanted.iter().all(|n| has_ext(&avail, n)) {
                continue;
            }
            let families = unsafe { instance.get_physical_device_queue_family_properties(pdev) };
            for (i, f) in families.iter().enumerate() {
                let present = unsafe {
                    surface_fn.get_physical_device_surface_support(pdev, i as u32, surface)?
                };
                if present && f.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                    chosen = Some((pdev, i as u32));
                    break;
                }
            }
            if chosen.is_some() {
                break;
            }
        }
        let (pdev, family) = chosen.ok_or_else(|| {
            anyhow!("no GPU here presents to this window and imports dmabufs with modifiers")
        })?;
        let props = unsafe { instance.get_physical_device_properties(pdev) };
        eprintln!(
            "lyon-view: drawing on {}",
            props.device_name_as_c_str().unwrap_or(c"?").to_string_lossy()
        );

        let names: Vec<*const c_char> = wanted.iter().map(|n| n.as_ptr()).collect();
        let prio = [1.0f32];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&prio)];
        let device = unsafe {
            instance.create_device(
                pdev,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&names),
                None,
            )
        }
        .context("creating the Vulkan device")?;
        let queue = unsafe { device.get_device_queue(family, 0) };
        let swapchain_fn = khr::swapchain::Device::new(&instance, &device);
        let mem_fd_fn = khr::external_memory_fd::Device::new(&instance, &device);
        let sem_fd_fn = khr::external_semaphore_fd::Device::new(&instance, &device);
        let pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?
        };
        let cmd = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )?[0]
        };
        let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None)? };
        let flight_cmds = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(FLIGHTS as u32),
            )?
        };
        let mut flights = Vec::with_capacity(FLIGHTS);
        for cmd in flight_cmds {
            flights.push(Flight {
                cmd,
                fence: unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None)? },
                acquired: unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)? },
                busy: false,
            });
        }
        let flights: [Flight; FLIGHTS] = flights.try_into().map_err(|_| anyhow!("flights"))?;
        let written = unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)? };
        let modes = unsafe { surface_fn.get_physical_device_surface_present_modes(pdev, surface)? };
        let present_mode = if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        };
        eprintln!("lyon-view: presenting with {present_mode:?}");
        let mem_props = unsafe { instance.get_physical_device_memory_properties(pdev) };
        Ok(Renderer {
            _entry: entry,
            instance,
            surface_fn,
            surface,
            pdev,
            device,
            queue,
            family,
            swapchain_fn,
            mem_fd_fn,
            sem_fd_fn,
            pool,
            cmd,
            fence,
            written,
            flights,
            next_flight: 0,
            swapchain: None,
            present_mode,
            stale: true,
            imported: HashMap::new(),
            memory2d: None,
            source: Source::None,
            frame: 0,
            mem_props,
            timing: Timing::default(),
            implicit_sync: std::env::var_os("LYON_VIEW_IMPLICIT_SYNC").is_some_and(|v| v == "1"),
        })
    }

    /// The draw-time split since the last call (LYON_VIEW_TRACE).
    pub fn take_timing(&mut self) -> Timing {
        std::mem::take(&mut self.timing)
    }

    /// The guest's frame size, if there is a frame.
    pub fn frame_size(&self) -> Option<(u32, u32)> {
        match self.source {
            Source::None => None,
            Source::Dmabuf { width, height, .. } => Some((width, height)),
            Source::Memory => self.memory2d.as_ref().map(|m| (m.width, m.height)),
        }
    }

    /// Waits for every draw in flight, before what they read is changed.
    fn wait_flights(&mut self) -> Result<()> {
        for f in self.flights.iter_mut().filter(|f| f.busy) {
            unsafe {
                self.device.wait_for_fences(&[f.fence], true, 1_000_000_000)?;
                self.device.reset_fences(&[f.fence])?;
            }
            f.busy = false;
        }
        Ok(())
    }

    /// Writes the current frame as a PPM (a debugging aid: `LYON_VIEW_DUMP_DIR`).
    pub fn dump(&mut self, path: &std::path::Path) -> Result<()> {
        self.wait_flights()?;
        let (image, w, h, foreign, format) = match self.source {
            Source::None => bail!("no frame"),
            Source::Dmabuf { key, width, height, format, .. } => (self.imported[&key].image, width, height, true, format),
            Source::Memory => {
                let m = self.memory2d.as_ref().unwrap();
                if !m.initialized {
                    bail!("no frame drawn yet");
                }
                (m.image, m.width, m.height, false, vk::Format::B8G8R8A8_UNORM)
            }
        };
        let d = &self.device;
        let size = w as u64 * h as u64 * 4;
        let buffer = unsafe {
            d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST), None)?
        };
        let reqs = unsafe { d.get_buffer_memory_requirements(buffer) };
        let ti = self
            .memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)
            .ok_or_else(|| anyhow!("no host-visible memory"))?;
        let memory = unsafe {
            d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(reqs.size).memory_type_index(ti), None)?
        };
        unsafe { d.bind_buffer_memory(buffer, memory, 0)? };
        let color = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let (src_q, dst_q, old) = if foreign {
            (vk::QUEUE_FAMILY_FOREIGN_EXT, self.family, vk::ImageLayout::GENERAL)
        } else {
            (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED, vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        };
        let b = |o, n, sq, dq| {
            vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(o)
                .new_layout(n)
                .src_queue_family_index(sq)
                .dst_queue_family_index(dq)
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .subresource_range(color)
        };
        unsafe {
            d.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())?;
            d.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default())?;
            d.cmd_pipeline_barrier(self.cmd, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(), &[], &[], &[b(old, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, src_q, dst_q)]);
            d.cmd_copy_image_to_buffer(self.cmd, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buffer, &[vk::BufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 },
                image_offset: vk::Offset3D::default(),
                image_extent: vk::Extent3D { width: w, height: h, depth: 1 },
            }]);
            d.cmd_pipeline_barrier(self.cmd, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(), &[], &[], &[b(vk::ImageLayout::TRANSFER_SRC_OPTIMAL, old, dst_q, src_q)]);
            d.end_command_buffer(self.cmd)?;
            let cmds = [self.cmd];
            d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cmds)], self.fence)?;
            d.wait_for_fences(&[self.fence], true, 1_000_000_000)?;
            d.reset_fences(&[self.fence])?;
        }
        let map = unsafe { d.map_memory(memory, 0, size, vk::MemoryMapFlags::empty())? } as *const u8;
        let px = unsafe { std::slice::from_raw_parts(map, size as usize) };
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        out.reserve((w * h * 3) as usize);
        let bgra = format == vk::Format::B8G8R8A8_UNORM;
        for c in px.as_chunks::<4>().0 {
            if bgra { out.extend_from_slice(&[c[2], c[1], c[0]]) } else { out.extend_from_slice(&c[..3]) }
        }
        unsafe {
            d.unmap_memory(memory);
            d.destroy_buffer(buffer, None);
            d.free_memory(memory, None);
        }
        std::fs::write(path, out)?;
        Ok(())
    }

    /// The window's pixels changed: the swapchain is made again at the next
    /// draw.
    pub fn resized(&mut self) {
        self.stale = true;
    }

    pub fn disable(&mut self) {
        self.source = Source::None;
    }

    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mem_props.memory_type_count).find(|&i| {
            bits & (1 << i) != 0
                && self.mem_props.memory_types[i as usize].property_flags.contains(flags)
        })
    }

    /// The scanout is now this dmabuf. A buffer seen before (the guest flips
    /// between a few) is not imported again: it is known by its inode.
    #[allow(clippy::too_many_arguments)]
    pub fn scanout_dmabuf(
        &mut self,
        fd: OwnedFd,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
        modifier: u64,
        y0_top: bool,
    ) -> Result<()> {
        let format = match fourcc {
            DRM_XRGB8888 | DRM_ARGB8888 => vk::Format::B8G8R8A8_UNORM,
            DRM_XBGR8888 | DRM_ABGR8888 => vk::Format::R8G8B8A8_UNORM,
            other => {
                self.source = Source::None;
                bail!("scanout format {:?} is not drawn", other.to_le_bytes().map(|b| b as char));
            }
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            bail!("fstat of a scanout dmabuf: {}", std::io::Error::last_os_error());
        }
        let key = st.st_ino;
        self.frame += 1;
        if let Some(im) = self.imported.get_mut(&key) {
            im.last_used = self.frame;
        } else {
            let im = self
                .import(fd, width, height, stride, format, modifier)
                .with_context(|| format!("importing a {width}x{height} scanout, modifier {modifier:#x}"))?;
            self.imported.insert(key, im);
            self.evict(key);
        }
        self.source = Source::Dmabuf { key, width, height, format, y0_top };
        Ok(())
    }

    fn evict(&mut self, keep: u64) {
        if self.imported.len() > 8 {
            // A copy in flight may read the image about to go.
            let _ = self.wait_flights();
        }
        while self.imported.len() > 8 {
            let Some((&old, _)) = self
                .imported
                .iter()
                .filter(|(k, _)| **k != keep)
                .min_by_key(|(_, im)| im.last_used)
            else {
                break;
            };
            let im = self.imported.remove(&old).unwrap();
            unsafe {
                self.device.destroy_image(im.image, None);
                self.device.free_memory(im.memory, None);
            }
        }
    }

    fn import(
        &self,
        fd: OwnedFd,
        width: u32,
        height: u32,
        stride: u32,
        format: vk::Format,
        modifier: u64,
    ) -> Result<Imported> {
        let planes = [vk::SubresourceLayout { offset: 0, size: 0, row_pitch: stride as u64, ..Default::default() }];
        let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier)
            .plane_layouts(&planes);
        let mut external = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        if modifier == DRM_MOD_INVALID {
            bail!("a dmabuf without a modifier is not imported");
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut explicit);
        let image = unsafe { self.device.create_image(&info, None)? };
        let reqs = unsafe { self.device.get_image_memory_requirements(image) };
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        unsafe {
            self.mem_fd_fn.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                fd.as_raw_fd(),
                &mut fd_props,
            )?
        };
        let bits = reqs.memory_type_bits & fd_props.memory_type_bits;
        let Some(type_index) = self.memory_type(bits, vk::MemoryPropertyFlags::empty()) else {
            unsafe { self.device.destroy_image(image, None) };
            bail!("no memory type takes this dmabuf");
        };
        // Vulkan takes ownership of the fd it imports: give it a duplicate.
        let dup = fd.try_clone()?;
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(dup.into_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(type_index)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        let memory = match unsafe { self.device.allocate_memory(&alloc, None) } {
            Ok(m) => m,
            Err(e) => {
                unsafe {
                    libc::close(import.fd);
                    self.device.destroy_image(image, None);
                }
                return Err(e.into());
            }
        };
        unsafe { self.device.bind_image_memory(image, memory, 0)? };
        Ok(Imported { image, memory, fd, last_used: self.frame })
    }

    fn make_memory2d(&self, width: u32, height: u32) -> Result<Memory2d> {
        let d = &self.device;
        let image = unsafe {
            d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::B8G8R8A8_UNORM)
                    .extent(vk::Extent3D { width, height, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?
        };
        let reqs = unsafe { d.get_image_memory_requirements(image) };
        let ti = self
            .memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .ok_or_else(|| anyhow!("no device-local memory"))?;
        let image_memory = unsafe {
            d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(reqs.size).memory_type_index(ti), None)?
        };
        unsafe { d.bind_image_memory(image, image_memory, 0)? };
        let size = width as u64 * height as u64 * 4;
        let buffer = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )?
        };
        let breqs = unsafe { d.get_buffer_memory_requirements(buffer) };
        let bi = self
            .memory_type(
                breqs.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
            .ok_or_else(|| anyhow!("no host-visible memory"))?;
        let buffer_memory = unsafe {
            d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(breqs.size).memory_type_index(bi), None)?
        };
        unsafe { d.bind_buffer_memory(buffer, buffer_memory, 0)? };
        let map = unsafe { d.map_memory(buffer_memory, 0, size, vk::MemoryMapFlags::empty())? } as *mut u8;
        Ok(Memory2d {
            image,
            image_memory,
            buffer,
            buffer_memory,
            map,
            width,
            height,
            dirty: None,
            initialized: false,
        })
    }

    fn drop_memory2d(&mut self) {
        if let Some(m) = self.memory2d.take() {
            unsafe {
                let _ = self.device.device_wait_idle();
                self.device.destroy_image(m.image, None);
                self.device.free_memory(m.image_memory, None);
                self.device.destroy_buffer(m.buffer, None);
                self.device.free_memory(m.buffer_memory, None);
            }
        }
    }

    /// A memory scanout: the whole of it.
    pub fn scanout_memory(&mut self, width: u32, height: u32, stride: u32, format: u32, data: &[u8]) -> Result<()> {
        if format != PIXMAN_X8R8G8B8 && format != PIXMAN_A8R8G8B8 {
            self.source = Source::None;
            bail!("memory scanout format {format:#x} is not drawn");
        }
        if width == 0 || height == 0 {
            self.source = Source::None;
            return Ok(());
        }
        if self.memory2d.as_ref().is_none_or(|m| m.width != width || m.height != height) {
            self.drop_memory2d();
            self.memory2d = Some(self.make_memory2d(width, height)?);
        }
        self.source = Source::Memory;
        self.write_memory(0, 0, width, height, stride, data);
        Ok(())
    }

    /// A part of the memory scanout.
    #[allow(clippy::too_many_arguments)]
    pub fn update_memory(&mut self, x: i32, y: i32, w: i32, h: i32, stride: u32, format: u32, data: &[u8]) {
        if format != PIXMAN_X8R8G8B8 && format != PIXMAN_A8R8G8B8 {
            return;
        }
        if x < 0 || y < 0 || w <= 0 || h <= 0 {
            return;
        }
        self.write_memory(x as u32, y as u32, w as u32, h as u32, stride, data);
    }

    fn write_memory(&mut self, x: u32, y: u32, w: u32, h: u32, stride: u32, data: &[u8]) {
        let Some(m) = self.memory2d.as_mut() else { return };
        let w = w.min(m.width.saturating_sub(x));
        let h = h.min(m.height.saturating_sub(y));
        if w == 0 || h == 0 {
            return;
        }
        let row = w as usize * 4;
        for r in 0..h as usize {
            let src = r * stride as usize;
            if src + row > data.len() {
                break;
            }
            let dst = ((y as usize + r) * m.width as usize + x as usize) * 4;
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(src), m.map.add(dst), row) };
        }
        let (x1, y1) = (x + w, y + h);
        m.dirty = Some(match m.dirty {
            None => (x, y, x1, y1),
            Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x1), d.max(y1)),
        });
    }

    fn make_swapchain(&mut self, want: vk::Extent2D) -> Result<bool> {
        let caps = unsafe {
            self.surface_fn.get_physical_device_surface_capabilities(self.pdev, self.surface)?
        };
        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: want.width.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: want.height.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        if extent.width == 0 || extent.height == 0 {
            return Ok(false);
        }
        let formats = unsafe { self.surface_fn.get_physical_device_surface_formats(self.pdev, self.surface)? };
        let format = formats
            .iter()
            .find(|f| f.format == vk::Format::B8G8R8A8_UNORM && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .or_else(|| formats.iter().find(|f| f.format == vk::Format::R8G8B8A8_UNORM))
            .copied()
            .ok_or_else(|| anyhow!("the window offers no 8-bit UNORM format"))?;
        let mut count = caps.min_image_count.max(4);
        if caps.max_image_count != 0 {
            count = count.min(caps.max_image_count);
        }
        let old = self.swapchain.take();
        let handle = unsafe {
            self.swapchain_fn.create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .surface(self.surface)
                    .min_image_count(count)
                    .image_format(format.format)
                    .image_color_space(format.color_space)
                    .image_extent(extent)
                    .image_array_layers(1)
                    .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                    .present_mode(self.present_mode)
                    .clipped(true)
                    .old_swapchain(old.as_ref().map_or(vk::SwapchainKHR::null(), |s| s.handle)),
                None,
            )?
        };
        if let Some(old) = old {
            self.destroy_swapchain(old);
        }
        let images = unsafe { self.swapchain_fn.get_swapchain_images(handle)? };
        let rendered = images
            .iter()
            .map(|_| unsafe { self.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) })
            .collect::<Result<Vec<_>, _>>()?;
        self.swapchain = Some(Swapchain { handle, images, rendered, extent });
        self.stale = false;
        Ok(true)
    }

    fn destroy_swapchain(&self, s: Swapchain) {
        unsafe {
            let _ = self.device.device_wait_idle();
            for sem in s.rendered {
                self.device.destroy_semaphore(sem, None);
            }
            self.swapchain_fn.destroy_swapchain(s.handle, None);
        }
    }

    /// The writers' fences of the dmabuf being read, as a semaphore payload
    /// when `wait` (else only looked at). Returns whether it imported a sync
    /// file, and whether a write was still in flight then.
    fn import_sync_file(&self, fd: &OwnedFd, wait: bool) -> (bool, bool) {
        let mut arg = DmaBufExportSyncFile { flags: DMA_BUF_SYNC_READ, fd: -1 };
        if unsafe { libc::ioctl(fd.as_raw_fd(), DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &mut arg) } != 0 {
            return (false, false);
        }
        let sync = unsafe { OwnedFd::from_raw_fd(arg.fd) };
        let mut pfd = libc::pollfd { fd: sync.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let busy = unsafe { libc::poll(&mut pfd, 1, 0) } == 0;
        if !wait {
            return (false, busy);
        }
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(self.written)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .fd(sync.as_raw_fd());
        match unsafe { self.sem_fd_fn.import_semaphore_fd(&info) } {
            Ok(()) => {
                // Imported: the semaphore owns it now.
                let _ = sync.into_raw_fd();
                (true, busy)
            }
            Err(_) => (false, busy),
        }
    }

    /// Draws the current frame into a `width` × `height` pixel window.
    /// Returns once the GPU has copied the frame, so the guest may draw into
    /// its buffer again.
    pub fn draw(&mut self, width: u32, height: u32) -> Result<Drawn> {
        let want = vk::Extent2D { width, height };
        if self.stale || self.swapchain.as_ref().is_none_or(|s| s.extent != want) {
            unsafe { self.device.device_wait_idle()? };
            if !self.make_swapchain(want)? {
                return Ok(Drawn::Skipped);
            }
        }
        // This draw's slot: the oldest, whose copy is usually long done.
        let slot = self.next_flight;
        if self.flights[slot].busy {
            let t_slot = std::time::Instant::now();
            let f = &mut self.flights[slot];
            unsafe {
                self.device.wait_for_fences(&[f.fence], true, 1_000_000_000)?;
                self.device.reset_fences(&[f.fence])?;
            }
            f.busy = false;
            self.timing.copy_us += t_slot.elapsed().as_micros() as u64;
        }
        let slot_acquired = self.flights[slot].acquired;
        let sc = self.swapchain.as_ref().unwrap();
        let t_acquire = std::time::Instant::now();
        let acquired = unsafe {
            self.swapchain_fn.acquire_next_image(
                sc.handle,
                100_000_000,
                slot_acquired,
                vk::Fence::null(),
            )
        };
        self.timing.acquire_us += t_acquire.elapsed().as_micros() as u64;
        let (index, _) = match acquired {
            Ok(r) => r,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                return Ok(Drawn::Skipped);
            }
            Err(vk::Result::TIMEOUT) | Err(vk::Result::NOT_READY) => return Ok(Drawn::Skipped),
            Err(e) => return Err(e.into()),
        };
        let target = sc.images[index as usize];
        let rendered = sc.rendered[index as usize];
        let extent = sc.extent;
        let handle = sc.handle;

        let d = &self.device;
        let cmd = self.flights[slot].cmd;
        unsafe {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
        }
        let color = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let layers = vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let barrier = |image, old, new, src_access, dst_access, src_q, dst_q| {
            vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(old)
                .new_layout(new)
                .src_access_mask(src_access)
                .dst_access_mask(dst_access)
                .src_queue_family_index(src_q)
                .dst_queue_family_index(dst_q)
                .subresource_range(color)
        };
        let ign = vk::QUEUE_FAMILY_IGNORED;
        unsafe {
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier(
                    target,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::AccessFlags::empty(),
                    vk::AccessFlags::TRANSFER_WRITE,
                    ign,
                    ign,
                )],
            );
        }

        // The frame's image, made ready to read.
        let mut waits = vec![slot_acquired];
        let mut wait_stages = vec![vk::PipelineStageFlags::TRANSFER];
        let mut foreign = None;
        let src: Option<(vk::Image, u32, u32, bool)> = match self.source {
            Source::None => None,
            Source::Dmabuf { key, width, height, y0_top, .. } => {
                let im = &self.imported[&key];
                let (imported, busy) = self.import_sync_file(&im.fd, self.implicit_sync);
                self.timing.pending += busy as u32;
                if imported {
                    waits.push(self.written);
                    wait_stages.push(vk::PipelineStageFlags::TRANSFER);
                }
                // Taken from the "foreign" queue family (the renderer's
                // device, which wrote it) and handed back after the blit.
                unsafe {
                    d.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier(
                            im.image,
                            vk::ImageLayout::GENERAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::TRANSFER_READ,
                            vk::QUEUE_FAMILY_FOREIGN_EXT,
                            self.family,
                        )],
                    );
                }
                foreign = Some(im.image);
                Some((im.image, width, height, y0_top))
            }
            Source::Memory => {
                let m = self.memory2d.as_mut().unwrap();
                let old = if m.initialized {
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL
                } else {
                    vk::ImageLayout::UNDEFINED
                };
                let dirty = if m.initialized { m.dirty.take() } else { Some((0, 0, m.width, m.height)) };
                m.dirty = None;
                m.initialized = true;
                let (image, buffer, mw, mh) = (m.image, m.buffer, m.width, m.height);
                if let Some((x0, y0, x1, y1)) = dirty {
                    unsafe {
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &[barrier(
                                image,
                                old,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                vk::AccessFlags::TRANSFER_READ,
                                vk::AccessFlags::TRANSFER_WRITE,
                                ign,
                                ign,
                            )],
                        );
                        d.cmd_copy_buffer_to_image(
                            cmd,
                            buffer,
                            image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &[vk::BufferImageCopy {
                                buffer_offset: (y0 as u64 * mw as u64 + x0 as u64) * 4,
                                buffer_row_length: mw,
                                buffer_image_height: mh,
                                image_subresource: layers,
                                image_offset: vk::Offset3D { x: x0 as i32, y: y0 as i32, z: 0 },
                                image_extent: vk::Extent3D { width: x1 - x0, height: y1 - y0, depth: 1 },
                            }],
                        );
                        d.cmd_pipeline_barrier(
                            cmd,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &[barrier(
                                image,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                vk::AccessFlags::TRANSFER_WRITE,
                                vk::AccessFlags::TRANSFER_READ,
                                ign,
                                ign,
                            )],
                        );
                    }
                }
                Some((image, mw, mh, false))
            }
        };

        let rect = src.map(|(_, w, h, _)| fit(w, h, extent.width, extent.height));
        let covers = rect.is_some_and(|r| r.x == 0 && r.y == 0 && r.w as u32 == extent.width && r.h as u32 == extent.height);
        if !covers {
            unsafe {
                d.cmd_clear_color_image(
                    cmd,
                    target,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] },
                    &[color],
                );
            }
        }
        if let (Some((image, w, h, y0_top)), Some(r)) = (src, rect) {
            // QEMU's y0_top is GL's: false is a buffer whose first row is the
            // picture's top, as Vulkan reads it; true is one drawn bottom up.
            let (sy0, sy1) = if y0_top { (h as i32, 0) } else { (0, h as i32) };
            let filter = if r.w as u32 == w && r.h as u32 == h { vk::Filter::NEAREST } else { vk::Filter::LINEAR };
            unsafe {
                d.cmd_blit_image(
                    cmd,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    target,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::ImageBlit {
                        src_subresource: layers,
                        src_offsets: [vk::Offset3D { x: 0, y: sy0, z: 0 }, vk::Offset3D { x: w as i32, y: sy1, z: 1 }],
                        dst_subresource: layers,
                        dst_offsets: [
                            vk::Offset3D { x: r.x, y: r.y, z: 0 },
                            vk::Offset3D { x: r.x + r.w, y: r.y + r.h, z: 1 },
                        ],
                    }],
                    filter,
                );
            }
        }
        unsafe {
            let mut after = vec![barrier(
                target,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::PRESENT_SRC_KHR,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::empty(),
                ign,
                ign,
            )];
            if let Some(image) = foreign {
                after.push(barrier(
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                    vk::AccessFlags::TRANSFER_READ,
                    vk::AccessFlags::empty(),
                    self.family,
                    vk::QUEUE_FAMILY_FOREIGN_EXT,
                ));
            }
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &after,
            );
            d.end_command_buffer(cmd)?;
            let cmds = [cmd];
            let signal = [rendered];
            d.queue_submit(
                self.queue,
                &[vk::SubmitInfo::default()
                    .wait_semaphores(&waits)
                    .wait_dst_stage_mask(&wait_stages)
                    .command_buffers(&cmds)
                    .signal_semaphores(&signal)],
                self.flights[slot].fence,
            )?;
        }
        let swapchains = [handle];
        let indices = [index];
        let signal = [rendered];
        match unsafe {
            self.swapchain_fn.queue_present(
                self.queue,
                &vk::PresentInfoKHR::default()
                    .wait_semaphores(&signal)
                    .swapchains(&swapchains)
                    .image_indices(&indices),
            )
        } {
            Ok(false) => {}
            Ok(true) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.stale = true,
            Err(e) => return Err(e.into()),
        }
        self.flights[slot].busy = true;
        self.next_flight = (slot + 1) % FLIGHTS;
        // QEMU's 2D surface is host memory it rewrites once answered, and
        // the single `written` semaphore serves one draw at a time: wait.
        if self.implicit_sync || matches!(self.source, Source::Memory) {
            let t_copy = std::time::Instant::now();
            let f = &mut self.flights[slot];
            unsafe {
                self.device.wait_for_fences(&[f.fence], true, 1_000_000_000)?;
                self.device.reset_fences(&[f.fence])?;
            }
            f.busy = false;
            self.timing.copy_us += t_copy.elapsed().as_micros() as u64;
        }
        Ok(Drawn::Shown)
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
        }
        self.drop_memory2d();
        if let Some(s) = self.swapchain.take() {
            self.destroy_swapchain(s);
        }
        unsafe {
            for (_, im) in self.imported.drain() {
                self.device.destroy_image(im.image, None);
                self.device.free_memory(im.memory, None);
            }
            self.device.destroy_semaphore(self.written, None);
            self.device.destroy_fence(self.fence, None);
            for f in &self.flights {
                self.device.destroy_fence(f.fence, None);
                self.device.destroy_semaphore(f.acquired, None);
            }
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.surface_fn.destroy_surface(self.surface, None);
            self.instance.destroy_instance(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_the_window_s_size_fills_it() {
        assert_eq!(fit(1920, 1080, 1920, 1080), Rect { x: 0, y: 0, w: 1920, h: 1080 });
    }

    #[test]
    fn a_frame_of_another_ratio_is_centred_between_bars() {
        assert_eq!(fit(1024, 768, 1920, 1080), Rect { x: 240, y: 0, w: 1440, h: 1080 });
        assert_eq!(fit(1920, 1080, 1920, 1200), Rect { x: 0, y: 60, w: 1920, h: 1080 });
    }
}
