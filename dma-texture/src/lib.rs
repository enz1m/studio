//! Video memory of the video hardware as textures, without a copy.

use ash::vk;
use gstreamer as gst;
use gstreamer_allocators::DmaBufMemory;
use gstreamer_video::VideoMeta;
use iced_wgpu::wgpu;
use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, IntoRawFd as _, OwnedFd};
use wgpu::hal::api::Vulkan;

/// What is done with a texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Shaders read what the video hardware wrote.
    Read,
    /// Copies fill it for the video hardware.
    Fill,
}

impl Use {
    fn parts(
        self,
    ) -> (
        vk::ImageUsageFlags,
        vk::FormatFeatureFlags,
        wgpu::TextureUses,
        wgpu::TextureUsages,
    ) {
        match self {
            Self::Read => (
                vk::ImageUsageFlags::SAMPLED,
                vk::FormatFeatureFlags::SAMPLED_IMAGE,
                wgpu::TextureUses::RESOURCE,
                wgpu::TextureUsages::TEXTURE_BINDING,
            ),
            Self::Fill => (
                vk::ImageUsageFlags::TRANSFER_DST,
                vk::FormatFeatureFlags::TRANSFER_DST,
                wgpu::TextureUses::COPY_DST,
                wgpu::TextureUsages::COPY_DST,
            ),
        }
    }
}

/// One plane of a picture.
#[derive(Clone, Copy, Debug)]
pub struct Plane<'a> {
    pub fd: BorrowedFd<'a>,
    pub modifier: u64,
    pub offset: u64,
    pub stride: u32,
    pub size: [u32; 2],
    /// Two values in every pixel instead of one.
    pub pair: bool,
}

impl<'a> Plane<'a> {
    /// The light (0) or colour (1) of an NV12 picture of `size` pixels.
    /// `None` when `buffer` is not video memory.
    #[must_use]
    pub fn of(buffer: &'a gst::BufferRef, n: usize, modifier: u64, size: [u32; 2]) -> Option<Self> {
        let meta = buffer.meta::<VideoMeta>()?;
        let at = *meta.offset().get(n)?;
        let stride = u32::try_from(*meta.stride().get(n)?).ok()?;
        let (found, skip) = buffer.find_memory(at..at + 1)?;
        let memory = buffer.peek_memory(found.start);
        let offset = memory.offset() + skip;
        let fd = memory.downcast_memory_ref::<DmaBufMemory>()?.fd();
        Some(Self {
            // SAFETY: the memory keeps its descriptor open while `buffer` lives.
            fd: unsafe { BorrowedFd::borrow_raw(fd) },
            modifier,
            offset: offset as u64,
            stride,
            size: size.map(|v| v.div_ceil(n as u32 + 1)),
            pair: n > 0,
        })
    }

    /// Waits until the video hardware wrote everything.
    ///
    /// # Errors
    ///
    /// Fails when that takes very long.
    pub fn written(&self) -> Result<(), String> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let limit = Timespec {
            tv_sec: 5,
            tv_nsec: 0,
        };
        let mut wait = [PollFd::new(&self.fd, PollFlags::IN)];
        loop {
            match poll(&mut wait, Some(&limit)) {
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.to_string()),
                Ok(0) => return Err("the picture was never written".into()),
                Ok(_) => return Ok(()),
            }
        }
    }
}

const FORMATS: [vk::Format; 2] = [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM];

/// The memory layouts (DRM modifiers) that work for both kinds of planes.
/// Empty when `device` takes no foreign memory.
#[must_use]
pub fn modifiers(device: &wgpu::Device, wanted: Use) -> Vec<u64> {
    let needed = [
        ash::ext::image_drm_format_modifier::NAME,
        ash::ext::external_memory_dma_buf::NAME,
        ash::khr::external_memory_fd::NAME,
    ];
    // SAFETY: only queries on the live hal device, into structures owned here.
    unsafe {
        let Some(hal) = device.as_hal::<Vulkan>() else {
            return Vec::new();
        };
        let enabled = hal.enabled_device_extensions();
        if !needed.iter().all(|name| enabled.contains(name)) {
            return Vec::new();
        }
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let [one, two] = FORMATS.map(|format| usable(instance, physical, format, wanted));
        one.into_iter().filter(|m| two.contains(m)).collect()
    }
}

/// # Safety
/// `instance` and `physical` must be live.
unsafe fn usable(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
    wanted: Use,
) -> Vec<u64> {
    let (usage, feature, ..) = wanted.parts();
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    // SAFETY: the first call only counts.
    unsafe {
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(physical, format, &mut properties);
    }
    let count = list.drm_format_modifier_count as usize;
    let mut entries = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut entries);
    // SAFETY: `entries` has the room that the first call reported.
    unsafe {
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        instance.get_physical_device_format_properties2(physical, format, &mut properties);
    }
    let importable = |modifier: u64| {
        let mut layout = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(modifier)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut outside = vk::PhysicalDeviceExternalImageFormatInfo::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .push_next(&mut layout)
            .push_next(&mut outside);
        let mut external = vk::ExternalImageFormatProperties::default();
        let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external);
        // SAFETY: both chains live to the end of the call.
        let known = unsafe {
            instance.get_physical_device_image_format_properties2(physical, &info, &mut properties)
        };
        known.is_ok()
            && external
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
    };
    entries
        .iter()
        .filter(|entry| entry.drm_format_modifier_plane_count == 1)
        .filter(|entry| entry.drm_format_modifier_tiling_features.contains(feature))
        .map(|entry| entry.drm_format_modifier)
        .filter(|modifier| importable(*modifier))
        .collect()
}

/// The memory of `plane` as a texture of `device`. `keep` lives as long as the
/// graphics device uses the memory.
///
/// # Errors
///
/// Fails when the driver refuses the memory.
pub fn import(
    device: &wgpu::Device,
    plane: Plane<'_>,
    wanted: Use,
    keep: impl Send + Sync + 'static,
) -> Result<wgpu::Texture, String> {
    let (usage, _, state, usages) = wanted.parts();
    let format = FORMATS[usize::from(plane.pair)];
    let kind = if plane.pair {
        wgpu::TextureFormat::Rg8Unorm
    } else {
        wgpu::TextureFormat::R8Unorm
    };
    let [width, height] = plane.size;
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let refused = |what: &str, error: vk::Result| format!("{what}: {error}");
    // Vulkan takes the descriptor it imports.
    let fd = plane
        .fd
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    // SAFETY: the image is made on the live device for the layout that the
    // plane declares, its memory comes from a descriptor owned here, is bound
    // once and freed with the image by the callback that wgpu runs when nothing
    // uses the texture any more. Failures destroy what was made before.
    unsafe {
        let hal = device.as_hal::<Vulkan>().ok_or("not a Vulkan device")?;
        let raw = hal.raw_device().clone();
        let layouts = [vk::SubresourceLayout {
            offset: plane.offset,
            size: 0,
            row_pitch: u64::from(plane.stride),
            array_pitch: 0,
            depth_pitch: 0,
        }];
        let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(plane.modifier)
            .plane_layouts(&layouts);
        let mut external = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut explicit);
        let image = raw
            .create_image(&info, None)
            .map_err(|error| refused("no image for the picture", error))?;
        let instance = hal.shared_instance().raw_instance();
        let memory = match memory(instance, &raw, hal.raw_physical_device(), image, fd) {
            Ok(memory) => memory,
            Err(error) => {
                raw.destroy_image(image, None);
                return Err(error);
            }
        };
        if let Err(error) = raw.bind_image_memory(image, memory, 0) {
            raw.destroy_image(image, None);
            raw.free_memory(memory, None);
            return Err(refused("the picture does not fit its memory", error));
        }
        let texture = hal.texture_from_raw(
            image,
            &wgpu::hal::TextureDescriptor {
                label: Some("video memory"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: kind,
                usage: state,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            },
            Some(Box::new(move || {
                raw.destroy_image(image, None);
                raw.free_memory(memory, None);
                drop(keep);
            })),
            wgpu::hal::vulkan::TextureMemory::External,
        );
        drop(hal);
        Ok(device.create_texture_from_hal::<Vulkan>(
            texture,
            &wgpu::TextureDescriptor {
                label: Some("video memory"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: kind,
                usage: usages,
                view_formats: &[],
            },
            wgpu::TextureUses::UNINITIALIZED,
        ))
    }
}

/// # Safety
/// `raw` and `image` must be live and `image` unbound.
unsafe fn memory(
    instance: &ash::Instance,
    raw: &ash::Device,
    physical: vk::PhysicalDevice,
    image: vk::Image,
    fd: OwnedFd,
) -> Result<vk::DeviceMemory, String> {
    let kind = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    let mut known = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: queries about live objects; `fd` is owned here.
    let (needed, types) = unsafe {
        ash::khr::external_memory_fd::Device::new(instance, raw)
            .get_memory_fd_properties(kind, fd.as_raw_fd(), &mut known)
            .map_err(|error| format!("unknown memory: {error}"))?;
        (
            raw.get_image_memory_requirements(image),
            instance.get_physical_device_memory_properties(physical),
        )
    };
    let fitting = needed.memory_type_bits & known.memory_type_bits;
    let index = (0..types.memory_type_count)
        .find(|index| fitting & (1 << index) != 0)
        .ok_or("no memory type fits the picture")?;
    let fd = fd.into_raw_fd();
    let mut import = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(kind)
        .fd(fd);
    let mut alone = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let info = vk::MemoryAllocateInfo::default()
        .allocation_size(needed.size)
        .memory_type_index(index)
        .push_next(&mut import)
        .push_next(&mut alone);
    // SAFETY: Vulkan owns `fd` once this worked; otherwise it is closed here.
    unsafe {
        raw.allocate_memory(&info, None).map_err(|error| {
            drop(OwnedFd::from_raw_fd(fd));
            format!("the memory was refused: {error}")
        })
    }
}
