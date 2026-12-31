//! Draws the controllers on the PC's GPU. Skipped (with a note) without
//! Vulkan. `SNAIL_CONTROLLER_PICTURE=<file.png>` also saves what the left eye
//! gets, over the grey of the guide's room.

use super::*;
use snail_core::ControllerInputSnapshot;

const RASTER: [u32; 2] = [1680, 1760];
const FOV: [f32; 4] = [-0.9, 0.75, 0.8, -0.9];

fn eyes() -> [Eye; 2] {
    [-0.032, 0.032].map(|x| Eye {
        pose: RigidPose {
            position: [x, 0.0, 0.0],
            ..RigidPose::IDENTITY
        },
        fov: if x < 0.0 {
            FOV
        } else {
            [-FOV[1], -FOV[0], FOV[2], FOV[3]]
        },
    })
}

/// Turned `yaw` and then `pitch` degrees, as in the web prototype.
fn pose(position: [f32; 3], pitch: f32, yaw: f32) -> RigidPose {
    let (sp, cp) = (pitch.to_radians() * 0.5).sin_cos();
    let (sy, cy) = (yaw.to_radians() * 0.5).sin_cos();
    RigidPose {
        position,
        orientation: [cy * sp, sy * cp, -sy * sp, cy * cp],
    }
}

fn model(right: bool, ghost: bool, pose: RigidPose) -> ControllerModel {
    ControllerModel {
        right,
        pose,
        scale: if ghost { 2.3 } else { 1.0 },
        ghost,
        opacity: 1.0,
        input: ControllerInputSnapshot::ZERO,
        lit: [0.0; ControllerPart::COUNT],
    }
}

#[test]
fn the_mesh_buffers_hold_both_controllers() {
    let meshes = Meshes::read().unwrap();
    for side in &meshes.sides {
        assert_eq!(side.parts.len(), 6);
        assert!(side.radius > 0.05 && side.radius < 0.12, "{}", side.radius);
        for part in &side.parts {
            let range = part.first as usize..(part.first + part.count) as usize;
            let most = meshes.indices[range].iter().max().unwrap();
            assert!((part.base as usize + usize::from(*most)) < meshes.vertices.len());
        }
        assert_eq!(side.parts.iter().filter(|part| part.menu).count(), 1);
    }
}

#[test]
fn the_picture_shrinks_down_to_one_pixel() {
    let (side, levels) = picture(PICTURES[0]).unwrap();
    assert_eq!((side, levels.len()), (1024, 11));
    assert_eq!(levels[10].len(), 1);
}

#[test]
fn a_controller_sits_where_the_hand_is() {
    // The tip of the drawn controller is the origin of the aim pose, whatever
    // its size.
    for (right, scale) in [(false, 1.0), (true, 1.0), (true, 2.3)] {
        let mut model = model(right, false, pose([0.2, -0.3, -0.5], 20.0, 35.0));
        model.scale = scale;
        let tip = rendermodel::apply(&rendermodel::aim_in_raw(!right), [0.0; 3]);
        let shown = rendermodel::apply(&placed(&model), tip);
        for (got, want) in shown.iter().zip(model.pose.position) {
            assert!((got - want).abs() < 1e-5, "{shown:?}");
        }
    }
}

#[test]
fn only_the_covered_part_of_the_eye_is_drawn() {
    let eye = eyes()[0];
    let ahead = region(eye, &[([0.0, 0.0, -1.0], 0.1)], RASTER, RASTER).unwrap();
    assert!(ahead.size[0] < 300 && ahead.size[1] < 300, "{ahead:?}");
    // Same pixels per degree as the whole eye: sizes match to the pixel.
    let tan = ahead.eye.fov.map(f32::tan);
    let whole = eye.fov.map(f32::tan);
    let per = RASTER[0] as f32 / (whole[1] - whole[0]);
    assert!(((tan[1] - tan[0]) * per - ahead.size[0] as f32).abs() < 0.01);
    // Behind, or out of view: nothing.
    assert_eq!(region(eye, &[([0.0, 0.0, 1.0], 0.1)], RASTER, RASTER), None);
    assert_eq!(
        region(eye, &[([9.0, 0.0, -1.0], 0.1)], RASTER, RASTER),
        None
    );
    assert_eq!(region(eye, &[], RASTER, RASTER), None);
    // Around the eye: all of it.
    let around = region(eye, &[([0.0; 3], 0.3)], RASTER, RASTER).unwrap();
    assert_eq!(around.size, RASTER);
}

#[test]
fn bad_models_are_left_out() {
    let good = model(true, false, RigidPose::IDENTITY);
    let mut lost = good;
    lost.pose.position[1] = f32::NAN;
    let mut faded = good;
    faded.opacity = 0.0;
    assert_eq!(shown(&[lost, good, faded]).count(), 1);
    assert_eq!(shown(&[good; 9]).count(), MAX_CONTROLLERS);
}

struct Host {
    _entry: ash::Entry,
    instance: ash::Instance,
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    limits: vk::PhysicalDeviceLimits,
}

impl Host {
    fn new() -> Option<Self> {
        // SAFETY: loads the system loader and makes a plain device, destroyed
        // in Drop.
        unsafe {
            let entry = ash::Entry::load().ok()?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let info = vk::InstanceCreateInfo::default().application_info(&app);
            let instance = entry.create_instance(&info, None).ok()?;
            let queue = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(0)
                .queue_priorities(&[1.0])];
            let info = vk::DeviceCreateInfo::default().queue_create_infos(&queue);
            let made = instance
                .enumerate_physical_devices()
                .ok()
                .and_then(|all| all.first().copied())
                .and_then(|physical| {
                    let device = instance.create_device(physical, &info, None).ok()?;
                    Some((physical, device))
                });
            let Some((physical, device)) = made else {
                instance.destroy_instance(None);
                return None;
            };
            Some(Self {
                memory: instance.get_physical_device_memory_properties(physical),
                limits: instance.get_physical_device_properties(physical).limits,
                _entry: entry,
                instance,
                device,
            })
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the tests leave the device idle and destroy what they made.
        unsafe {
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Draws the left eye: the region and its RGBA, premultiplied, sRGB.
fn draw(host: &Host, models: &[ControllerModel]) -> (Region, Vec<u8>) {
    let d = &host.device;
    let format = vk::Format::R8G8B8A8_SRGB;
    let gpu = Gpu {
        device: d,
        memory: host.memory,
        limits: host.limits,
    };
    let allocate = |needs: vk::MemoryRequirements, flags| {
        let kind = (0..host.memory.memory_type_count)
            .find(|&i| {
                needs.memory_type_bits & (1 << i) != 0
                    && host.memory.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .unwrap();
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind);
        // SAFETY: a plain allocation on the live device.
        unsafe { d.allocate_memory(&info, None) }.unwrap()
    };
    // SAFETY: test-only objects on a live device, idle before they go.
    unsafe {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width: RASTER[0],
                height: RASTER[1],
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(2)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC);
        let image = d.create_image(&info, None).unwrap();
        let memory = allocate(
            d.get_image_memory_requirements(image),
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        );
        d.bind_image_memory(image, memory, 0).unwrap();
        let bytes = RASTER[0] as usize * RASTER[1] as usize * 4;
        let info = vk::BufferCreateInfo::default()
            .size(bytes as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_DST);
        let back = d.create_buffer(&info, None).unwrap();
        let back_memory = allocate(
            d.get_buffer_memory_requirements(back),
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        );
        d.bind_buffer_memory(back, back_memory, 0).unwrap();

        let mut painter = Painter::new(&gpu, format, RASTER, &[(image, 0), (image, 1)]).unwrap();
        let regions = painter.regions(models, eyes(), RASTER).unwrap();
        let info = vk::CommandPoolCreateInfo::default();
        let pool = d.create_command_pool(&info, None).unwrap();
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .command_buffer_count(1);
        let c = d.allocate_command_buffers(&info).unwrap()[0];
        d.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        for (eye, region) in regions.into_iter().enumerate() {
            painter.record(c, eye, region, models, eyes()[0]);
        }
        let turn = [vk::ImageMemoryBarrier::default()
            .image(image)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })];
        d.cmd_pipeline_barrier(
            c,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &turn,
        );
        let size = regions[0].size;
        let copy = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            })
            .image_extent(vk::Extent3D {
                width: size[0],
                height: size[1],
                depth: 1,
            })];
        let from = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        d.cmd_copy_image_to_buffer(c, image, from, back, &copy);
        d.end_command_buffer(c).unwrap();
        let commands = [c];
        let submit = [vk::SubmitInfo::default().command_buffers(&commands)];
        d.queue_submit(d.get_device_queue(0, 0), &submit, vk::Fence::null())
            .unwrap();
        d.device_wait_idle().unwrap();
        let mapped = d
            .map_memory(back_memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
            .unwrap();
        let count = (size[0] * size[1] * 4) as usize;
        let pixels = std::slice::from_raw_parts(mapped.cast::<u8>(), count).to_vec();
        drop(painter);
        d.destroy_command_pool(pool, None);
        d.destroy_buffer(back, None);
        d.free_memory(back_memory, None);
        d.destroy_image(image, None);
        d.free_memory(memory, None);
        (regions[0], pixels)
    }
}

/// The pixel of `region` that shows a point of the room.
fn pixel(region: Region, pixels: &[u8], point: [f32; 3]) -> [u8; 4] {
    let tan = region.eye.fov.map(f32::tan);
    let from_eye: [f32; 3] = std::array::from_fn(|i| point[i] - region.eye.pose.position[i]);
    let x = (from_eye[0] / -from_eye[2] - tan[0]) / (tan[1] - tan[0]);
    let y = (tan[2] - from_eye[1] / -from_eye[2]) / (tan[2] - tan[3]);
    let at = (y * region.size[1] as f32) as usize * region.size[0] as usize
        + (x * region.size[0] as f32) as usize;
    pixels[at * 4..at * 4 + 4].try_into().unwrap()
}

/// Middle of a part, in the room.
fn middle(meshes: &Meshes, model: &ControllerModel, lit: ControllerPart) -> [f32; 3] {
    let part = meshes.sides[usize::from(model.right)]
        .parts
        .iter()
        .find(|part| part.lit == lit)
        .unwrap();
    let range = part.first as usize..(part.first + part.count) as usize;
    let all = &meshes.indices[range];
    let sum = all.iter().fold([0.0_f32; 3], |sum, &i| {
        let p = meshes.vertices[part.base as usize + usize::from(i)].position;
        std::array::from_fn(|k| sum[k] + p[k])
    });
    rendermodel::apply(&placed(model), sum.map(|v| v / all.len() as f32))
}

#[test]
fn controllers_are_drawn_on_the_pc() {
    let Some(host) = Host::new() else {
        eprintln!("no Vulkan here: skipped");
        return;
    };
    // The hold of the first lesson, and the ≡ button beside it.
    let mut hold = model(true, true, pose([0.02, -0.17, -1.0], 50.0, -6.0));
    hold.input.buttons_pressed = buttons::THUMBSTICK_CLICK as u16;
    hold.lit[ControllerPart::Stick as usize] = 1.0;
    let mut menu = model(false, true, pose([-0.38, -0.17, -1.0], 50.0, 8.0));
    menu.lit[ControllerPart::Menu as usize] = 1.0;
    let mut hand = model(true, false, pose([0.3, -0.28, -0.6], 30.0, 12.0));
    hand.lit[ControllerPart::Grip as usize] = 0.6;
    let left = model(false, false, pose([-0.3, -0.30, -0.6], 30.0, -12.0));
    let models = [hold, menu, hand, left];
    let (region, pixels) = draw(&host, &models);

    let meshes = Meshes::read().unwrap();
    let see = |model, part| pixel(region, &pixels, middle(&meshes, model, part));
    let stick = see(&hold, ControllerPart::Stick);
    assert!(stick[2] > stick[0].saturating_add(90), "blue: {stick:?}");
    let body = see(&hold, ControllerPart::Menu);
    assert!((100..200).contains(&body[3]), "see-through: {body:?}");
    let solid = see(&left, ControllerPart::Menu);
    assert!(solid[3] > 250, "solid: {solid:?}");
    // Nothing at the edge: the region holds all of them.
    let row = region.size[0] as usize * 4;
    assert!(pixels[..row].iter().all(|&b| b == 0));
    assert!(pixels[pixels.len() - row..].iter().all(|&b| b == 0));

    if let Some(path) = std::env::var_os("SNAIL_CONTROLLER_PICTURE") {
        // Composed as the headset does: in linear light.
        let linear = |v: u8| (f32::from(v) / 255.0).powf(2.2);
        let shown: Vec<u8> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let through = 1.0 - f32::from(p[3]) / 255.0;
                [0, 1, 2].map(|i| {
                    let light = linear(p[i]) + linear([58, 74, 88][i]) * through;
                    (light.min(1.0).powf(1.0 / 2.2) * 255.0) as u8
                })
            })
            .collect();
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, region.size[0], region.size[1]);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&shown)
            .unwrap();
    }
}
