//! Draws an NV12 picture on the PC's GPU and compares it with BT.709 on the
//! CPU. Skipped (with a note) without a Vulkan device that converts YCbCr.

use super::*;

const EYE: (u32, u32) = (64, 48);
/// The decoder's buffer: taller than the picture, as with 1080 lines in 1088.
const PHYSICAL: (u32, u32) = (2 * EYE.0, EYE.1 + 16);
const NV12: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;

struct Host {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    queue: vk::Queue,
    memory: vk::PhysicalDeviceMemoryProperties,
    timing: Option<(f32, u32)>,
}

impl Host {
    fn new() -> Option<Self> {
        // SAFETY: loads the system loader and creates a plain device;
        // everything is destroyed in Drop.
        unsafe {
            let entry = ash::Entry::load().ok()?;
            let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 1, 0));
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default().application_info(&app),
                    None,
                )
                .ok()?;
            let physical = instance.enumerate_physical_devices().ok()?.first().copied();
            let made = physical.and_then(|physical| {
                let families = instance.get_physical_device_queue_family_properties(physical);
                if !families[0].queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                    return None;
                }
                let mut wanted = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
                    .sampler_ycbcr_conversion(true);
                let queues = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(0)
                    .queue_priorities(&[1.0])];
                let device = instance
                    .create_device(
                        physical,
                        &vk::DeviceCreateInfo::default()
                            .queue_create_infos(&queues)
                            .push_next(&mut wanted),
                        None,
                    )
                    .ok()?;
                let period = instance
                    .get_physical_device_properties(physical)
                    .limits
                    .timestamp_period;
                Some((device, physical, (period, families[0].timestamp_valid_bits)))
            });
            let Some((device, physical, timing)) = made else {
                instance.destroy_instance(None);
                return None;
            };
            Some(Self {
                queue: device.get_device_queue(0, 0),
                memory: instance.get_physical_device_memory_properties(physical),
                timing: Some(timing),
                _entry: entry,
                instance,
                device,
            })
        }
    }

    unsafe fn allocate(
        &self,
        need: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> vk::DeviceMemory {
        let index = (0..self.memory.memory_type_count)
            .find(|&i| {
                need.memory_type_bits & (1 << i) != 0
                    && self.memory.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .unwrap();
        // SAFETY: plain allocation on the live test device.
        unsafe {
            self.device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(index),
                None,
            )
        }
        .unwrap()
    }

    unsafe fn image(
        &self,
        format: vk::Format,
        (width, height): (u32, u32),
        layers: u32,
        usage: vk::ImageUsageFlags,
    ) -> (vk::Image, vk::DeviceMemory) {
        // SAFETY: plain creation on the live test device.
        unsafe {
            let image = self
                .device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width,
                            height,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(layers)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .usage(usage),
                    None,
                )
                .unwrap();
            let memory = self.allocate(
                self.device.get_image_memory_requirements(image),
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            );
            self.device.bind_image_memory(image, memory, 0).unwrap();
            (image, memory)
        }
    }

    /// Draws `luma`/`chroma` (whole physical planes) and returns the RGBA of
    /// both eyes at the size of the eye.
    fn draw(
        &self,
        luma: &[u8],
        chroma: &[u8],
        format: vk::Format,
        fov: [f32; 4],
        dither: bool,
    ) -> [Vec<u8>; 2] {
        let device = &self.device;
        let (width, height) = PHYSICAL;
        let out_bytes = (EYE.0 * EYE.1 * 4) as usize;
        let barrier = |image, layers, old, new, src, dst| {
            vk::ImageMemoryBarrier::default()
                .old_layout(old)
                .new_layout(new)
                .src_access_mask(src)
                .dst_access_mask(dst)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: layers,
                })
        };
        let copy = |aspect, layer, offset, (width, height): (u32, u32)| {
            vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: aspect,
                    mip_level: 0,
                    base_array_layer: layer,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
        };
        // SAFETY: test-only objects on the live device; the queue is idle
        // before anything is read back or destroyed.
        unsafe {
            let conversion = device
                .create_sampler_ycbcr_conversion(
                    &vk::SamplerYcbcrConversionCreateInfo::default()
                        .format(NV12)
                        .ycbcr_model(vk::SamplerYcbcrModelConversion::YCBCR_709)
                        .ycbcr_range(vk::SamplerYcbcrRange::ITU_NARROW)
                        .x_chroma_offset(vk::ChromaLocation::MIDPOINT)
                        .y_chroma_offset(vk::ChromaLocation::MIDPOINT)
                        .chroma_filter(vk::Filter::LINEAR),
                    None,
                )
                .unwrap();
            let mut chained = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
            let sampler = device
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .push_next(&mut chained)
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )
                .unwrap();
            let (source, source_memory) = self.image(
                NV12,
                PHYSICAL,
                1,
                vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            );
            let mut chained = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
            let view = device
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .push_next(&mut chained)
                        .image(source)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(NV12)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    None,
                )
                .unwrap();
            let (target, target_memory) = self.image(
                format,
                EYE,
                2,
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            );
            let size = (luma.len() + chroma.len()).max(2 * out_bytes) as u64;
            let staging = device
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(
                        vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
                    ),
                    None,
                )
                .unwrap();
            let staging_memory = self.allocate(
                device.get_buffer_memory_requirements(staging),
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            );
            device
                .bind_buffer_memory(staging, staging_memory, 0)
                .unwrap();
            let mapped = device
                .map_memory(staging_memory, 0, size, vk::MemoryMapFlags::empty())
                .unwrap();
            let bytes = std::slice::from_raw_parts_mut(mapped.cast::<u8>(), size as usize);
            bytes[..luma.len()].copy_from_slice(luma);
            bytes[luma.len()..luma.len() + chroma.len()].copy_from_slice(chroma);

            let mut targets = DirectTargets::new(
                device,
                format,
                vk::Extent2D {
                    width: EYE.0,
                    height: EYE.1,
                },
                &[target],
                2,
                self.timing,
            )
            .unwrap();
            let program = DirectProgram::new(device, format, sampler, 8).unwrap();
            let pool = device
                .create_command_pool(&vk::CommandPoolCreateInfo::default(), None)
                .unwrap();
            let command = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .command_buffer_count(1),
                )
                .unwrap()[0];
            device
                .begin_command_buffer(command, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            let all = vk::PipelineStageFlags::ALL_COMMANDS;
            let barriers = |list: &[vk::ImageMemoryBarrier]| {
                device.cmd_pipeline_barrier(
                    command,
                    all,
                    all,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    list,
                );
            };
            barriers(&[barrier(
                source,
                1,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::AccessFlags::empty(),
                vk::AccessFlags::TRANSFER_WRITE,
            )]);
            device.cmd_copy_buffer_to_image(
                command,
                staging,
                source,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[
                    copy(vk::ImageAspectFlags::PLANE_0, 0, 0, (width, height)),
                    copy(
                        vk::ImageAspectFlags::PLANE_1,
                        0,
                        luma.len() as u64,
                        (width / 2, height / 2),
                    ),
                ],
            );
            barriers(&[barrier(
                source,
                1,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ,
            )]);
            let eyes = [0, 1].map(|eye| DirectEye {
                src_rect: eye_rect(
                    (eye * EYE.0 as i32, (eye + 1) * EYE.0 as i32),
                    EYE.1,
                    PHYSICAL,
                ),
                fov,
            });
            program
                .record(command, &mut targets, 0, view, PHYSICAL, &eyes, dither)
                .unwrap();
            barriers(&[barrier(
                target,
                2,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::TRANSFER_READ,
            )]);
            device.cmd_copy_image_to_buffer(
                command,
                target,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                staging,
                &[
                    copy(vk::ImageAspectFlags::COLOR, 0, 0, EYE),
                    copy(vk::ImageAspectFlags::COLOR, 1, out_bytes as u64, EYE),
                ],
            );
            device.end_command_buffer(command).unwrap();
            device
                .queue_submit(
                    self.queue,
                    &[vk::SubmitInfo::default().command_buffers(&[command])],
                    vk::Fence::null(),
                )
                .unwrap();
            device.device_wait_idle().unwrap();
            assert!(self.timing.is_none() || targets.take_timing(0).is_some());
            let out = [
                bytes[..out_bytes].to_vec(),
                bytes[out_bytes..2 * out_bytes].to_vec(),
            ];
            drop(program);
            drop(targets);
            device.destroy_command_pool(pool, None);
            device.destroy_buffer(staging, None);
            device.free_memory(staging_memory, None);
            device.destroy_image(target, None);
            device.free_memory(target_memory, None);
            device.destroy_image_view(view, None);
            device.destroy_image(source, None);
            device.free_memory(source_memory, None);
            device.destroy_sampler(sampler, None);
            device.destroy_sampler_ycbcr_conversion(conversion, None);
            out
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the tests leave the queue idle.
        unsafe {
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

fn host() -> Option<Host> {
    let host = Host::new();
    if host.is_none() {
        eprintln!("skipped: no Vulkan device with YCbCr conversion");
    }
    host
}

/// Limited-range BT.709, as the PC encodes.
fn rgb([y, u, v]: [u8; 3]) -> [f32; 3] {
    let y = (f32::from(y) - 16.0) * 255.0 / 219.0;
    let u = (f32::from(u) - 128.0) * 255.0 / 224.0;
    let v = (f32::from(v) - 128.0) * 255.0 / 224.0;
    [y + 1.5748 * v, y - 0.1873 * u - 0.4681 * v, y + 1.8556 * u].map(|c| c.clamp(0.0, 255.0))
}

const LEFT: [u8; 2] = [90, 170];
const RIGHT: [u8; 2] = [150, 100];
const LINEAR: [f32; 4] = [0.5, 0.5, 1.0, 1.0];

fn luma_at(x: u32, y: u32) -> u8 {
    (60 + (x * 7 + y * 5) % 120) as u8
}

/// A luma pattern over one colour per eye, and a loud colour in the padding.
fn planes() -> (Vec<u8>, Vec<u8>) {
    let (width, height) = PHYSICAL;
    let luma = (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            if y < EYE.1 {
                luma_at(x, y)
            } else {
                235
            }
        })
        .collect();
    let chroma = (0..width / 2 * (height / 2))
        .flat_map(|i| {
            let (x, y) = (i % (width / 2), i / (width / 2));
            if y >= EYE.1 / 2 {
                [255, 0]
            } else if x < EYE.0 / 2 {
                LEFT
            } else {
                RIGHT
            }
        })
        .collect();
    (luma, chroma)
}

/// Worst channel difference away from where the two colours meet.
fn worst(eyes: &[Vec<u8>; 2]) -> f32 {
    let mut worst = 0.0_f32;
    for (eye, (pixels, chroma)) in eyes.iter().zip([LEFT, RIGHT]).enumerate() {
        for y in 0..EYE.1 - 2 {
            for x in 2..EYE.0 - 2 {
                let want = rgb([luma_at(eye as u32 * EYE.0 + x, y), chroma[0], chroma[1]]);
                let at = ((y * EYE.0 + x) * 4) as usize;
                for channel in 0..3 {
                    worst = worst.max((f32::from(pixels[at + channel]) - want[channel]).abs());
                }
            }
        }
    }
    worst
}

#[test]
fn both_eyes_match_bt709_and_leave_out_the_padding() {
    let Some(host) = host() else { return };
    let (luma, chroma) = planes();
    for format in [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB] {
        let eyes = host.draw(&luma, &chroma, format, LINEAR, false);
        let off = worst(&eyes);
        eprintln!("{}: {off:.2} levels off at worst", format.as_raw());
        assert!(off <= 1.5, "{}: {off}", format.as_raw());
    }
}

#[test]
fn dither_moves_each_pixel_one_level_at_most_and_keeps_the_mean() {
    let Some(host) = host() else { return };
    let (luma, chroma) = planes();
    let format = vk::Format::R8G8B8A8_SRGB;
    let plain = host.draw(&luma, &chroma, format, LINEAR, false);
    let dithered = host.draw(&luma, &chroma, format, LINEAR, true);
    let steps: Vec<i32> = plain
        .iter()
        .flatten()
        .zip(dithered.iter().flatten())
        .map(|(a, b)| i32::from(*b) - i32::from(*a))
        .collect();
    assert!(steps.iter().all(|step| step.abs() <= 1));
    let mean = steps.iter().sum::<i32>() as f32 / steps.len() as f32;
    assert!(mean.abs() < 0.1, "{mean}");
}

#[test]
fn a_foveated_picture_comes_out_linear() {
    let Some(host) = host() else { return };
    let ratio = 0.55;
    let center = 0.5;
    // Horizontal ramp of the linear picture, stored warped.
    let (width, height) = PHYSICAL;
    let luma: Vec<u8> = (0..width * height)
        .map(|i| {
            let encoded = ((i % width % EYE.0) as f32 + 0.5) / EYE.0 as f32;
            (40.0 + 160.0 * snail_core::unwarp_axis(encoded, center, ratio)).round() as u8
        })
        .collect();
    let chroma = vec![128; (width * height / 2) as usize];
    let eyes = host.draw(
        &luma,
        &chroma,
        vk::Format::R8G8B8A8_UNORM,
        [center, center, ratio, ratio],
        false,
    );
    for pixels in &eyes {
        for x in 3..EYE.0 - 3 {
            let linear = (x as f32 + 0.5) / EYE.0 as f32;
            let want = (40.0 + 160.0 * linear - 16.0) * 255.0 / 219.0;
            let got = f32::from(pixels[((EYE.1 / 2 * EYE.0 + x) * 4) as usize]);
            assert!((got - want).abs() <= 3.0, "x {x}: {got} for {want}");
        }
    }
}

#[test]
fn the_visible_rectangle_is_measured_in_the_physical_buffer() {
    assert_eq!(
        eye_rect((1_600, 3_200), 1_792, (3_200, 1_792)),
        [0.5, 0.0, 0.5, 1.0]
    );
    assert_eq!(
        eye_rect((0, 960), 1_080, (1_920, 1_088)),
        [0.0, 0.0, 0.5, 1_080.0 / 1_088.0]
    );
}
