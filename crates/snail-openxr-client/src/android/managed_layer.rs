//! Monitor layer whose colours follow `XR_FB_color_space`.
//!
//! The usual monitor layer ([`super::surface_layer`]) hands the runtime a
//! decoder surface, and the runtime shows its video with colours of its own:
//! the colour space of the session does not reach it. This one gives the
//! decoder an `AImageReader` instead and draws each picture, 1:1, into a
//! swapchain of the application, which the colour space does apply to.
//!
//! It costs one draw per new picture, and nothing while the monitor is still.
//! Nothing here waits: what is not ready is tried again in the next frame.

use std::ffi::c_void;
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::{self, NonNull};
use std::time::{Duration, Instant};

use ash::vk::{self, Handle};
use openxr as xr;

use super::hardware_buffer::{
    create_ycbcr_conversion, create_ycbcr_sampler, create_ycbcr_view, import_hardware_buffer,
};
use super::{sync_fence_signalled, BootstrapError, ConversionFormatKey, VulkanContext};
use crate::direct_present::{eye_rect, DirectEye, DirectProgram, DirectTargets};
use crate::headset::PictureGate;
use crate::NativeWindow;

/// `AIMAGE_FORMAT_PRIVATE`.
const FORMAT_PRIVATE: i32 = 0x22;
/// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE`.
const USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
/// `AMEDIA_OK`.
const OK: i32 = 0;
/// `AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE`.
const NO_BUFFER_AVAILABLE: i32 = -30_001;
/// One picture on the GPU, one waiting and two while skipping to the newest;
/// the rest keeps the decoder from running out of buffers.
const MAX_IMAGES: i32 = 6;

#[repr(C)]
struct HardwareBufferDesc {
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
    usage: u64,
    stride: u32,
    reserved0: u32,
    reserved1: u64,
}

#[link(name = "mediandk")]
unsafe extern "C" {
    fn AImageReader_newWithUsage(
        width: i32,
        height: i32,
        format: i32,
        usage: u64,
        max_images: i32,
        reader: *mut *mut c_void,
    ) -> i32;
    fn AImageReader_getWindow(reader: *mut c_void, window: *mut *mut c_void) -> i32;
    fn AImageReader_acquireLatestImageAsync(
        reader: *mut c_void,
        image: *mut *mut c_void,
        acquire_fence: *mut i32,
    ) -> i32;
    fn AImageReader_delete(reader: *mut c_void);
    fn AImage_getHardwareBuffer(image: *const c_void, buffer: *mut *mut c_void) -> i32;
    fn AImage_deleteAsync(image: *mut c_void, release_fence: i32);
}

#[link(name = "android")]
unsafe extern "C" {
    fn AHardwareBuffer_describe(buffer: *const c_void, description: *mut HardwareBufferDesc);
}

fn media(step: &'static str, status: i32) -> Result<(), BootstrapError> {
    if status == OK {
        Ok(())
    } else {
        Err(BootstrapError::new(step, format!("media status {status}")))
    }
}

/// The decoder's side: it renders into `window` and the pictures come out.
struct Reader(NonNull<c_void>);

impl Reader {
    fn create(width: u32, height: u32) -> Result<Self, BootstrapError> {
        let size = |value| {
            i32::try_from(value)
                .map_err(|error| BootstrapError::new("create monitor image reader", error))
        };
        let mut reader = ptr::null_mut();
        // SAFETY: plain creation with a writable output.
        let status = unsafe {
            AImageReader_newWithUsage(
                size(width)?,
                size(height)?,
                FORMAT_PRIVATE,
                USAGE_GPU_SAMPLED_IMAGE,
                MAX_IMAGES,
                &mut reader,
            )
        };
        media("create monitor image reader", status)?;
        NonNull::new(reader)
            .map(Self)
            .ok_or_else(|| BootstrapError::new("create monitor image reader", "null"))
    }

    fn window(&self) -> Result<NativeWindow, BootstrapError> {
        let mut window = ptr::null_mut();
        // SAFETY: live reader and writable output.
        let status = unsafe { AImageReader_getWindow(self.0.as_ptr(), &mut window) };
        media("get monitor reader window", status)?;
        if window.is_null() {
            return Err(BootstrapError::new("get monitor reader window", "null"));
        }
        // SAFETY: the reader owns a live window; this takes a reference more.
        Ok(unsafe { NativeWindow::from_borrowed(window) })
    }

    /// The newest picture, giving back the older ones.
    fn newest(&self) -> Result<Option<Picture>, BootstrapError> {
        let (mut image, mut fence) = (ptr::null_mut(), -1);
        // SAFETY: live reader and writable outputs.
        let status = unsafe {
            AImageReader_acquireLatestImageAsync(self.0.as_ptr(), &mut image, &mut fence)
        };
        if status == NO_BUFFER_AVAILABLE {
            return Ok(None);
        }
        media("take monitor picture", status)?;
        // SAFETY: a nonnegative fence was just handed over to this call.
        let written = (fence >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fence) });
        Ok(NonNull::new(image).map(|image| Picture { image, written }))
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: its pictures were given back first (field order of the
        // layer) and this is its only owner.
        unsafe { AImageReader_delete(self.0.as_ptr()) };
    }
}

/// One decoded picture, given back on drop.
struct Picture {
    image: NonNull<c_void>,
    /// Signals when the decoder finished writing it.
    written: Option<OwnedFd>,
}

impl Picture {
    fn is_written(&self) -> Result<bool, BootstrapError> {
        self.written.as_ref().map_or(Ok(true), |fence| {
            sync_fence_signalled(fence, Duration::ZERO)
        })
    }

    /// Its buffer, alive as long as the picture, and the buffer's whole size.
    fn buffer(&self) -> Result<(NonNull<c_void>, (u32, u32)), BootstrapError> {
        let mut buffer = ptr::null_mut();
        // SAFETY: live image and writable output.
        let status = unsafe { AImage_getHardwareBuffer(self.image.as_ptr(), &mut buffer) };
        media("get monitor hardware buffer", status)?;
        let buffer = NonNull::new(buffer)
            .ok_or_else(|| BootstrapError::new("get monitor hardware buffer", "null"))?;
        let mut description = HardwareBufferDesc {
            width: 0,
            height: 0,
            layers: 0,
            format: 0,
            usage: 0,
            stride: 0,
            reserved0: 0,
            reserved1: 0,
        };
        // SAFETY: live buffer and a writable description of the NDK's layout.
        unsafe { AHardwareBuffer_describe(buffer.as_ptr(), &mut description) };
        if description.layers != 1 || description.width == 0 || description.height == 0 {
            return Err(BootstrapError::new(
                "describe monitor hardware buffer",
                format!(
                    "{}x{} with {} layers",
                    description.width, description.height, description.layers
                ),
            ));
        }
        Ok((buffer, (description.width, description.height)))
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: the only owner gives it back once, with no GPU work reading
        // it any more (or none ever submitted), hence without a fence.
        unsafe { AImage_deleteAsync(self.image.as_ptr(), -1) };
    }
}

/// A picture as a Vulkan image.
struct Imported {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    /// Dropped after the Vulkan objects made from its buffer.
    _picture: Picture,
}

impl Drop for Imported {
    fn drop(&mut self) {
        // SAFETY: the owner checked that no submitted work reads them; null
        // handles are ignored.
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// The drawing of one decoder format.
struct Program {
    device: ash::Device,
    key: ConversionFormatKey,
    conversion: vk::SamplerYcbcrConversion,
    sampler: vk::Sampler,
    draw: Option<DirectProgram>,
}

impl Program {
    fn create(
        vulkan: &VulkanContext,
        format: &super::AndroidHardwareBufferFormatReport,
        target: vk::Format,
        slots: u32,
    ) -> Result<Self, BootstrapError> {
        let device = vulkan.device().clone();
        let mut program = Self {
            key: ConversionFormatKey::from(*format),
            conversion: vk::SamplerYcbcrConversion::null(),
            sampler: vk::Sampler::null(),
            draw: None,
            device,
        };
        // SAFETY: the format was reported by this device; the sampler outlives
        // `draw` (see Drop). On error `program` drops what exists so far.
        unsafe {
            program.conversion = create_ycbcr_conversion(&program.device, format)?;
            program.sampler = create_ycbcr_sampler(&program.device, program.conversion)?;
            program.draw = Some(
                DirectProgram::new(&program.device, target, program.sampler, slots)
                    .map_err(|error| BootstrapError::new("create monitor program", error))?,
            );
        }
        Ok(program)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.draw = None;
        // SAFETY: only used by `draw`, gone, and by views of pictures the
        // owner dropped first; null handles are ignored.
        unsafe {
            self.device.destroy_sampler(self.sampler, None);
            self.device
                .destroy_sampler_ycbcr_conversion(self.conversion, None);
        }
    }
}

/// See the module. The fields drop in order: what is drawn, how, and last the
/// reader the pictures belong to.
pub(super) struct ManagedLayer {
    /// The picture the last submission reads, until its fence signals.
    drawing: Option<Imported>,
    /// Taken from the decoder, which is still writing it.
    waiting: Option<Picture>,
    program: Option<Program>,
    targets: DirectTargets,
    swapchain: xr::Swapchain<xr::Vulkan>,
    images: Vec<vk::Image>,
    device: ash::Device,
    queue: vk::Queue,
    queue_family_index: u32,
    command_pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    format: vk::Format,
    gate: PictureGate,
    window: NativeWindow,
    reader: Reader,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl ManagedLayer {
    pub(super) fn create(
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        width: u32,
        height: u32,
    ) -> Result<Self, BootstrapError> {
        let reader = Reader::create(width, height)?;
        let window = reader.window()?;
        let swapchain = session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::SAMPLED
                    | xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                format: format.as_raw() as u32,
                sample_count: 1,
                width,
                height,
                face_count: 1,
                array_size: 1,
                mip_count: 1,
            })
            .map_err(|error| BootstrapError::new("create monitor swapchain", error))?;
        let images: Vec<vk::Image> = swapchain
            .enumerate_images()
            .map_err(|error| BootstrapError::new("enumerate monitor swapchain", error))?
            .into_iter()
            .map(vk::Image::from_raw)
            .collect();
        let device = vulkan.device().clone();
        // SAFETY: created on `device` over the live images of `swapchain`,
        // which outlive the targets (field order). What an error leaves
        // behind is destroyed on the spot.
        unsafe {
            let targets = DirectTargets::new(
                &device,
                format,
                vk::Extent2D { width, height },
                &images,
                1,
                None,
            )
            .map_err(|error| BootstrapError::new("create monitor targets", error))?;
            let command_pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(vulkan.queue_family_index)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(|error| BootstrapError::new("create monitor command pool", error))?;
            let command_and_fence = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(command_pool)
                        .command_buffer_count(1),
                )
                .and_then(|commands| {
                    let signalled =
                        vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
                    Ok((commands[0], device.create_fence(&signalled, None)?))
                });
            let (command, fence) = match command_and_fence {
                Ok(made) => made,
                Err(error) => {
                    device.destroy_command_pool(command_pool, None);
                    return Err(BootstrapError::new("create monitor command", error));
                }
            };
            Ok(Self {
                drawing: None,
                waiting: None,
                program: None,
                targets,
                swapchain,
                images,
                device,
                queue: vulkan.queue,
                queue_family_index: vulkan.queue_family_index,
                command_pool,
                command,
                fence,
                format,
                gate: PictureGate::default(),
                window,
                reader,
                width,
                height,
            })
        }
    }

    /// The window the decoder renders into.
    pub(super) fn window(&self) -> NativeWindow {
        self.window.clone()
    }

    /// The swapchain, once it holds a picture to show.
    pub(super) fn ready(&self) -> Option<&xr::Swapchain<xr::Vulkan>> {
        self.gate.shows(Instant::now()).then_some(&self.swapchain)
    }

    /// Draws the newest picture of the decoder, if there is one. Called every
    /// frame, `visible` or not, so the decoder never waits for a buffer.
    pub(super) fn update(
        &mut self,
        vulkan: &VulkanContext,
        visible: bool,
    ) -> Result<(), BootstrapError> {
        self.gate.set_visible(Instant::now(), visible);
        if self.drawing.is_some() {
            // SAFETY: the fence belongs to this device.
            let done = unsafe { self.device.get_fence_status(self.fence) }
                .map_err(|error| BootstrapError::new("poll monitor fence", error))?;
            if !done {
                return Ok(());
            }
            self.drawing = None;
        }
        if self.waiting.is_none() {
            self.waiting = self.reader.newest()?;
        }
        let Some(picture) = self.waiting.take() else {
            return Ok(());
        };
        if !picture.is_written()? {
            self.waiting = Some(picture);
            return Ok(());
        }
        self.draw(vulkan, picture)?;
        self.gate.drawn(Instant::now());
        Ok(())
    }

    /// Only called with no drawing in flight.
    fn draw(&mut self, vulkan: &VulkanContext, picture: Picture) -> Result<(), BootstrapError> {
        let (buffer, physical) = picture.buffer()?;
        if physical.0 < self.width || physical.1 < self.height {
            return Err(BootstrapError::new(
                "draw monitor picture",
                format!(
                    "a buffer of {}x{} for {}x{}",
                    physical.0, physical.1, self.width, self.height
                ),
            ));
        }
        // SAFETY: `picture` keeps the buffer alive.
        let format = unsafe { vulkan.hardware_buffer_format(buffer) }?;
        if format.external_format == 0
            || !vk::FormatFeatureFlags::from_raw(format.format_features)
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
        {
            return Err(BootstrapError::new(
                "draw monitor picture",
                format!("the GPU cannot read its format {}", format.format),
            ));
        }
        let key = ConversionFormatKey::from(format);
        if self.program.as_ref().is_none_or(|it| it.key != key) {
            // The old one first: no drawing uses it.
            self.program = None;
            let slots = self.images.len() as u32;
            self.program = Some(Program::create(vulkan, &format, self.format, slots)?);
            log::info!(
                "SnailXR monitor drawn by the app: {}x{} in buffers of {}x{}, external_format={}",
                self.width,
                self.height,
                physical.0,
                physical.1,
                format.external_format
            );
        }
        let Some((conversion, draw)) = self
            .program
            .as_ref()
            .and_then(|program| Some((program.conversion, program.draw.as_ref()?)))
        else {
            return Err(BootstrapError::new("draw monitor picture", "no program"));
        };
        let mut imported = Imported {
            device: self.device.clone(),
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            _picture: picture,
        };
        // SAFETY: the picture keeps the buffer alive, `physical` and `format`
        // are its own; `imported` owns whatever is created.
        unsafe {
            let _ = import_hardware_buffer(
                &self.device,
                buffer,
                &format,
                physical,
                &mut imported.image,
                &mut imported.memory,
            )?;
            imported.view = create_ycbcr_view(&self.device, imported.image, conversion)?;
        }

        let slot = self
            .swapchain
            .acquire_image()
            .map_err(|error| BootstrapError::new("acquire monitor swapchain image", error))?;
        self.swapchain
            .wait_image(xr::Duration::INFINITE)
            .map_err(|error| BootstrapError::new("wait monitor swapchain image", error))?;
        let picture_of_eye = [DirectEye {
            src_rect: eye_rect((0, self.width as i32), self.height, physical),
            fov: [0.5, 0.5, 1.0, 1.0],
        }];
        // The decoder overwrites the whole image each time: it is never given
        // back in Vulkan terms (as in `submit_direct`).
        let taken = vk::ImageMemoryBarrier::default()
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::GENERAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(self.queue_family_index)
            .image(imported.image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let (command, fence) = (self.command, self.fence);
        // SAFETY: OpenXR completed wait_image for `slot`; the last submission
        // completed, so the command buffer, the fence and the descriptor sets
        // are idle; the decoder finished writing the picture, and `drawing`
        // keeps it until the fence of this submission signals.
        let submitted = unsafe {
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            self.device
                .reset_command_buffer(command, vk::CommandBufferResetFlags::empty())
                .and_then(|()| self.device.begin_command_buffer(command, &begin))
                .map_err(|error| error.to_string())
                .and_then(|()| {
                    self.device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::FRAGMENT_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[taken],
                    );
                    draw.record(
                        command,
                        &mut self.targets,
                        slot as usize,
                        imported.view,
                        physical,
                        &picture_of_eye,
                        true,
                    )
                })
                .and_then(|_| {
                    let commands = [command];
                    self.device
                        .end_command_buffer(command)
                        .and_then(|()| self.device.reset_fences(&[fence]))
                        .and_then(|()| {
                            self.device.queue_submit(
                                self.queue,
                                &[vk::SubmitInfo::default().command_buffers(&commands)],
                                fence,
                            )
                        })
                        .map_err(|error| error.to_string())
                })
        };
        if submitted.is_ok() {
            self.drawing = Some(imported);
        }
        // Released after a failure too, so the swapchain stays usable.
        let released = self.swapchain.release_image();
        submitted.map_err(|error| BootstrapError::new("draw monitor picture", error))?;
        released.map_err(|error| BootstrapError::new("release monitor swapchain image", error))
    }
}

impl Drop for ManagedLayer {
    fn drop(&mut self) {
        // SAFETY: every handle was created on `self.device`, which outlives
        // this owner. The wait ends the last drawing; without one in flight
        // the fence may never signal, so it is not waited for.
        unsafe {
            if self.drawing.is_some() {
                let _ = self
                    .device
                    .wait_for_fences(&[self.fence], true, 1_000_000_000);
            }
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_command_pool(self.command_pool, None);
        }
    }
}
