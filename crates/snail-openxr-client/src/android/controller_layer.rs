//! The 3D controllers of the controller guide, in a projection layer of
//! their own.
//!
//! Made on the first request and freed once nothing asks for a while, so a
//! session that never opens the guide pays nothing.

use std::time::Instant;

use ash::vk::{self, Handle as _};
use openxr as xr;

use super::{BootstrapError, VulkanContext};
use crate::controller_render::{Eye, Gpu, Painter, Region};
use crate::{ControllerModel, RigidPose};

/// Frames without a request before everything is freed (about two seconds).
const IDLE_FRAMES: u32 = 180;

fn err<E: std::fmt::Display>(step: &'static str) -> impl Fn(E) -> BootstrapError {
    move |error| BootstrapError::new(step, error)
}

struct Running {
    device: ash::Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    submitted: bool,
    /// `None` only while dropping: it goes before the swapchain's images.
    painter: Option<Painter>,
    swapchain: xr::Swapchain<xr::Vulkan>,
    size: [u32; 2],
}

impl Drop for Running {
    fn drop(&mut self) {
        // SAFETY: waits for the last submission; everything is of `device`.
        unsafe {
            if self.submitted {
                let _ = self.device.wait_for_fences(&[self.fence], true, u64::MAX);
            }
            self.painter = None;
            self.device.destroy_fence(self.fence, None);
            self.device.destroy_command_pool(self.pool, None);
        }
    }
}

impl Running {
    fn create(
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        size: [u32; 2],
    ) -> Result<Self, BootstrapError> {
        let swapchain = session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                format: format.as_raw() as u32,
                sample_count: 1,
                width: size[0],
                height: size[1],
                face_count: 1,
                array_size: 2,
                mip_count: 1,
            })
            .map_err(err("create controller swapchain"))?;
        let images: Vec<_> = swapchain
            .enumerate_images()
            .map_err(err("enumerate controller swapchain"))?
            .into_iter()
            .map(vk::Image::from_raw)
            .flat_map(|image| [(image, 0), (image, 1)])
            .collect();
        // SAFETY: the physical device belongs to the instance.
        let (memory, limits) = unsafe {
            let instance = &vulkan.instance;
            (
                instance.get_physical_device_memory_properties(vulkan.physical_device),
                instance
                    .get_physical_device_properties(vulkan.physical_device)
                    .limits,
            )
        };
        let device = vulkan.device().clone();
        let gpu = Gpu {
            device: &device,
            memory,
            limits,
        };
        let painter =
            Painter::new(&gpu, format, size, &images).map_err(err("prepare controllers"))?;
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(vulkan.queue_family_index)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: complete structures on a live device; what is made is
        // destroyed here if a later step fails, and by `Drop` afterwards.
        unsafe {
            let pool = device
                .create_command_pool(&info, None)
                .map_err(err("create controller command pool"))?;
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .command_buffer_count(1);
            let made = device.allocate_command_buffers(&info).and_then(|commands| {
                let fence = device.create_fence(&vk::FenceCreateInfo::default(), None)?;
                Ok((commands[0], fence))
            });
            let (command, fence) = made.map_err(|error| {
                device.destroy_command_pool(pool, None);
                BootstrapError::new("create controller commands", error)
            })?;
            Ok(Self {
                queue: vulkan.queue,
                pool,
                command,
                fence,
                submitted: false,
                painter: Some(painter),
                swapchain,
                size,
                device,
            })
        }
    }

    /// Draws both eyes; `None` when neither sees a controller.
    fn draw(
        &mut self,
        models: &[ControllerModel],
        eyes: [Eye; 2],
        raster: [u32; 2],
    ) -> Result<Option<[Region; 2]>, BootstrapError> {
        let Some(painter) = self.painter.as_mut() else {
            return Ok(None);
        };
        let Some(regions) = painter.regions(models, eyes, raster) else {
            return Ok(None);
        };
        let d = &self.device;
        // The commands and the four samples are reused: the frame before has
        // long ended, except when frames pile up.
        if self.submitted {
            // SAFETY: the fence is this layer's and was submitted.
            unsafe { d.wait_for_fences(&[self.fence], true, 100_000_000) }
                .map_err(err("wait for controllers"))?;
            self.submitted = false;
        }
        let image = self
            .swapchain
            .acquire_image()
            .map_err(err("acquire controller image"))?;
        self.swapchain
            .wait_image(xr::Duration::from_nanos(100_000_000))
            .map_err(err("wait for controller image"))?;
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let commands = [self.command];
        let submit = [vk::SubmitInfo::default().command_buffers(&commands)];
        // SAFETY: the last submission ended, so the commands, the fence and
        // the painter are free; the image is acquired and waited for.
        unsafe {
            d.begin_command_buffer(self.command, &begin)
                .map_err(err("begin controller commands"))?;
            for (eye, region) in regions.into_iter().enumerate() {
                let target = image as usize * 2 + eye;
                painter.record(self.command, target, region, models, eyes[0]);
            }
            d.end_command_buffer(self.command)
                .map_err(err("end controller commands"))?;
            d.reset_fences(&[self.fence])
                .map_err(err("reset controller fence"))?;
            d.queue_submit(self.queue, &submit, self.fence)
                .map_err(err("submit controllers"))?;
        }
        self.submitted = true;
        self.swapchain
            .release_image()
            .map_err(err("release controller image"))?;
        Ok(Some(regions))
    }
}

/// The controllers of one session.
#[derive(Default)]
pub(super) struct ControllerLayer {
    running: Option<Running>,
    /// Starting or drawing failed: not retried until the requests stop.
    refused: bool,
    idle_frames: u32,
    drawn: Option<[Region; 2]>,
}

impl ControllerLayer {
    /// Follows this frame's request: draws, or frees everything once nothing
    /// has asked for a while. `eye` is the size of a whole eye.
    pub(super) fn update(
        &mut self,
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        eye: vk::Extent2D,
        models: &[ControllerModel],
        views: &[xr::View],
    ) {
        self.drawn = None;
        if models.is_empty() {
            self.idle_frames = self.idle_frames.saturating_add(1);
            if self.idle_frames > IDLE_FRAMES {
                if self.running.take().is_some() {
                    log::info!("3D controllers freed");
                }
                self.refused = false;
            }
            return;
        }
        self.idle_frames = 0;
        let [left, right] = views else {
            return;
        };
        if self.refused {
            return;
        }
        let size = [eye.width, eye.height];
        if self.running.as_ref().is_some_and(|it| it.size != size) {
            self.running = None;
        }
        if self.running.is_none() {
            let start = Instant::now();
            match Running::create(session, vulkan, format, size) {
                Ok(running) => {
                    log::info!(
                        "3D controllers ready in {} ms, {}x{} per eye",
                        start.elapsed().as_millis(),
                        size[0],
                        size[1]
                    );
                    self.running = Some(running);
                }
                Err(error) => {
                    log::warn!("3D controllers unavailable: {error}");
                    self.refused = true;
                    return;
                }
            }
        }
        let eyes = [left, right].map(|view| Eye {
            pose: RigidPose {
                position: [
                    view.pose.position.x,
                    view.pose.position.y,
                    view.pose.position.z,
                ],
                orientation: [
                    view.pose.orientation.x,
                    view.pose.orientation.y,
                    view.pose.orientation.z,
                    view.pose.orientation.w,
                ],
            },
            fov: [
                view.fov.angle_left,
                view.fov.angle_right,
                view.fov.angle_up,
                view.fov.angle_down,
            ],
        });
        let Some(running) = self.running.as_mut() else {
            return;
        };
        match running.draw(models, eyes, size) {
            Ok(drawn) => self.drawn = drawn,
            Err(error) => {
                log::warn!("3D controllers stopped: {error}");
                self.running = None;
                self.refused = true;
            }
        }
    }

    /// Both eyes of the picture to compose this frame, blended by its
    /// (premultiplied) alpha.
    pub(super) fn composition(
        &self,
    ) -> Option<[xr::CompositionLayerProjectionView<'_, xr::Vulkan>; 2]> {
        let running = self.running.as_ref()?;
        let regions = self.drawn?;
        Some([0, 1].map(|eye| {
            let Region { size, eye: seen } = regions[eye];
            let [angle_left, angle_right, angle_up, angle_down] = seen.fov;
            xr::CompositionLayerProjectionView::new()
                .pose(super::xr_pose(seen.pose))
                .fov(xr::Fovf {
                    angle_left,
                    angle_right,
                    angle_up,
                    angle_down,
                })
                .sub_image(
                    xr::SwapchainSubImage::new()
                        .swapchain(&running.swapchain)
                        .image_array_index(eye as u32)
                        .image_rect(xr::Rect2Di {
                            offset: xr::Offset2Di { x: 0, y: 0 },
                            extent: xr::Extent2Di {
                                width: size[0] as i32,
                                height: size[1] as i32,
                            },
                        }),
                )
        }))
    }
}
